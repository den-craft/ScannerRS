mod journal;
mod storage;
pub use journal::update;

use crate::wide;
use std::cmp::{Ordering, Reverse};
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::ffi::OsString;
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{CloseHandle, ERROR_FILE_NOT_FOUND, ERROR_NO_MORE_FILES, HANDLE};
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
};
use windows::core::PCWSTR;

pub const NONE: u32 = u32::MAX;
const TOP_FILES: usize = 4096;
const FILES_IN_FOLDER: usize = 160;
const PARALLEL_THRESHOLD: usize = 16;
const READ_AHEAD: usize = 4;
const BATCH_SIZE: usize = 512;

#[derive(Clone)]
pub struct Drive {
    pub root: PathBuf,
    pub name: String,
    pub total: u64,
    pub free: u64,
    pub kind: u32,
}

impl Drive {
    pub fn letter(&self) -> String {
        self.root
            .display()
            .to_string()
            .trim_end_matches('\\')
            .to_owned()
    }
}

pub fn drives() -> Vec<Drive> {
    let mut buffer = [0; 128];
    let len = unsafe { GetLogicalDriveStringsW(Some(&mut buffer)) } as usize;
    if len == 0 || len >= buffer.len() {
        return Vec::new();
    }
    buffer[..len]
        .split(|unit| *unit == 0)
        .filter(|name| !name.is_empty())
        .map(|name| {
            let kind = unsafe { GetDriveTypeW(PCWSTR(wide(OsString::from_wide(name)).as_ptr())) };
            let root = PathBuf::from(OsString::from_wide(name));
            let mut drive = Drive {
                root,
                name: String::new(),
                total: 0,
                free: 0,
                kind,
            };
            if matches!(kind, 3 | 6) {
                refresh_drive(&mut drive);
            }
            drive
        })
        .collect()
}

pub fn refresh_drive(drive: &mut Drive) {
    let root = wide(&drive.root);
    let mut name = [0; 261];
    unsafe {
        let _ = GetDiskFreeSpaceExW(
            PCWSTR(root.as_ptr()),
            None,
            Some(&mut drive.total),
            Some(&mut drive.free),
        );
        let _ = GetVolumeInformationW(
            PCWSTR(root.as_ptr()),
            Some(&mut name),
            None,
            None,
            None,
            None,
        );
    }
    drive.name =
        String::from_utf16_lossy(&name[..name.iter().position(|u| *u == 0).unwrap_or(name.len())]);
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum State {
    Normal,
    Unreadable,
    Link,
}

#[derive(Clone)]
pub struct Folder {
    pub parent: u32,
    pub child: u32,
    pub next: u32,
    start: u32,
    len: u16,
    pub state: State,
    // NTFS reference (including the sequence number) and direct file IDs
    // in the journal index. The index is not needed for chart previews.
    reference: u64,
    first_file: u32,
    direct_files: u32,
    approximate: bool,
    has_omitted: bool,
    max_omitted: u64,
    pub direct: u64,
    pub size: u64,
    pub files: u64,
}

impl Folder {
    fn omit(&mut self, size: u64) {
        self.has_omitted = true;
        self.max_omitted = self.max_omitted.max(size);
    }

    fn copy_stats(&mut self, source: &Self) {
        self.state = source.state;
        self.reference = source.reference;
        self.first_file = source.first_file;
        self.direct_files = source.direct_files;
        self.approximate = source.approximate;
        self.has_omitted = source.has_omitted;
        self.max_omitted = source.max_omitted;
        self.direct = source.direct;
        self.size = source.size;
        self.files = source.files;
    }
}

#[derive(Clone, Eq)]
pub struct File {
    pub parent: u32,
    pub size: u64,
    pub name: OsString,
}

impl PartialEq for File {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}
impl PartialOrd for File {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for File {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.size, self.parent, &self.name).cmp(&(other.size, other.parent, &other.name))
    }
}

#[derive(Clone, Copy)]
struct EntryInfo {
    attr: u32,
    size: u64,
    approximate: bool,
    reference: u64,
}

impl EntryInfo {
    fn is_file(self) -> bool {
        self.attr & (FILE_ATTRIBUTE_DIRECTORY.0 | FILE_ATTRIBUTE_REPARSE_POINT.0) == 0
    }
}

#[derive(Clone)]
pub struct Tree {
    pub root: PathBuf,
    pub folders: Vec<Folder>,
    pub files: Vec<File>,
    pub approximate: bool,
    pub incomplete: bool,
    names: Vec<u16>,
    detached: usize,
    identity: Option<(u32, u64)>,
    journal: Option<Box<journal::Index>>,
}

impl Tree {
    fn empty(root: PathBuf) -> Self {
        let mut tree = Self {
            root,
            folders: Vec::new(),
            files: Vec::new(),
            approximate: false,
            incomplete: false,
            names: Vec::new(),
            detached: 0,
            identity: None,
            journal: None,
        };
        tree.add(NONE, &[], State::Normal);
        tree
    }

    fn record(
        &mut self,
        heap: &mut BinaryHeap<Reverse<File>>,
        id: u32,
        name: &[u16],
        info: EntryInfo,
    ) {
        if info.reference == 0
            || self
                .journal
                .as_ref()
                .is_some_and(|j| j.files.len() >= u32::MAX as usize)
        {
            // A provider without stable IDs can still be scanned normally.
            self.journal = None;
        }
        if info.attr & FILE_ATTRIBUTE_DIRECTORY.0 != 0 {
            let link = info.attr & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0;
            let child = self.add(id, name, if link { State::Link } else { State::Normal });
            self.folders[child as usize].reference = info.reference;
            self.incomplete |= link;
        } else if info.is_file() {
            let folder = &mut self.folders[id as usize];
            if let Some(index) = self.journal.as_mut() {
                if folder.files == 0 {
                    folder.first_file = index.files.len() as u32;
                }
                index.files.push(info.reference);
                folder.direct_files += 1;
            }
            folder.direct = folder.direct.saturating_add(info.size);
            folder.files += 1;
            folder.approximate |= info.approximate;
            self.approximate |= info.approximate;
            self.rank_file(heap, id, info.size, name);
        }
    }

    fn add(&mut self, parent: u32, name: &[u16], state: State) -> u32 {
        let id = self.folders.len() as u32;
        let next = if parent == NONE {
            NONE
        } else {
            let item = &mut self.folders[parent as usize];
            std::mem::replace(&mut item.child, id)
        };
        let start = self.names.len() as u32;
        self.names.extend_from_slice(name);
        self.folders.push(Folder {
            parent,
            child: NONE,
            next,
            start,
            len: name.len() as u16,
            state,
            reference: 0,
            first_file: 0,
            direct_files: 0,
            approximate: false,
            has_omitted: false,
            max_omitted: 0,
            direct: 0,
            size: 0,
            files: 0,
        });
        id
    }

    pub fn folder(&self, id: u32) -> &Folder {
        &self.folders[id as usize]
    }

    pub fn indexed(&self) -> bool {
        self.journal.is_some()
    }

    fn name_units(&self, id: u32) -> &[u16] {
        let f = self.folder(id);
        &self.names[f.start as usize..f.start as usize + usize::from(f.len)]
    }

    pub fn name(&self, id: u32) -> String {
        if id == 0 {
            self.root
                .file_name()
                .unwrap_or(self.root.as_os_str())
                .to_string_lossy()
                .into_owned()
        } else {
            String::from_utf16_lossy(self.name_units(id))
        }
    }

    pub fn path(&self, mut id: u32) -> PathBuf {
        let mut parts = Vec::new();
        while id != 0 {
            parts.push(self.name_units(id));
            id = self.folder(id).parent;
        }
        let mut path = self.root.clone();
        path.extend(parts.into_iter().rev().map(OsString::from_wide));
        path
    }

    // Keep names in their native UTF-16 representation until the UI needs a PathBuf.
    fn scan_path(&self, root: &[u16], mut id: u32, parts: &mut Vec<u32>) -> Vec<u16> {
        let mut len = root.len();
        while id != 0 {
            let folder = self.folder(id);
            len += 1 + usize::from(folder.len);
            parts.push(id);
            id = folder.parent;
        }
        let mut path = Vec::with_capacity(len);
        path.extend_from_slice(&root[..root.len() - 1]);
        while let Some(part) = parts.pop() {
            if path.last() != Some(&SLASH) {
                path.push(SLASH);
            }
            path.extend_from_slice(self.name_units(part));
        }
        path.push(0);
        path
    }

    pub fn children(&self, id: u32) -> impl Iterator<Item = u32> + '_ {
        let valid = |id| (id != NONE).then_some(id);
        std::iter::successors(valid(self.folder(id).child), move |id| {
            valid(self.folder(*id).next)
        })
    }

    pub fn file_path(&self, file: &File) -> PathBuf {
        self.path(file.parent).join(&file.name)
    }

    pub fn locate(&self, path: &Path) -> Option<u32> {
        let mut position = 0;
        for part in path.strip_prefix(&self.root).ok()?.components() {
            position = self
                .children(position)
                .find(|id| OsString::from_wide(self.name_units(*id)) == part.as_os_str())?;
        }
        Some(position)
    }

    pub fn replace_branch(
        &mut self,
        id: u32,
        branch: Tree,
        control: &Control,
        generation: u64,
    ) -> bool {
        if !control.active(generation) {
            return false;
        }
        let old_size = self.folder(id).size;
        let first_new = self.folders.len();
        let old_files = self.folder(id).files;
        let mut discarded = vec![false; self.folders.len()];
        let mut todo: Vec<_> = self.children(id).collect();
        while let Some(child) = todo.pop() {
            discarded[child as usize] = true;
            self.folders[child as usize].direct_files = 0;
            self.detached += 1;
            todo.extend(self.children(child));
        }
        self.files
            .retain(|file| file.parent != id && !discarded[file.parent as usize]);
        {
            let target = &mut self.folders[id as usize];
            target.child = NONE;
            target.copy_stats(branch.folder(0));
        }
        let mut remap = vec![id; branch.folders.len()];
        for (index, folder) in branch.folders.iter().enumerate().skip(1) {
            let new = self.add(
                remap[folder.parent as usize],
                branch.name_units(index as u32),
                folder.state,
            );
            remap[index] = new;
            self.folders[new as usize].copy_stats(folder);
        }
        if let Some(index) = self.journal.as_mut()
            && index
                .merge_branch(&mut self.folders, id, first_new, &branch)
                .is_none()
        {
            self.journal = None;
        }
        let mut parent = self.folder(id).parent;
        while parent != NONE {
            let folder = &mut self.folders[parent as usize];
            folder.size = folder
                .size
                .saturating_sub(old_size)
                .saturating_add(branch.folder(0).size);
            folder.files = folder
                .files
                .saturating_sub(old_files)
                .saturating_add(branch.folder(0).files);
            parent = folder.parent;
        }
        self.files.extend(branch.files.into_iter().map(|mut file| {
            file.parent = remap[file.parent as usize];
            file
        }));
        self.files.sort_unstable_by(|a, b| b.cmp(a));
        for file in self.files.drain(TOP_FILES.min(self.files.len())..) {
            self.folders[file.parent as usize].omit(file.size);
        }
        // Reclaim detached folders when they become a significant share of the arena.
        if self.detached > self.folders.len() / 4 {
            self.compact();
        }
        self.refresh_file_list(control, generation)
    }

    // Track the largest excluded file per directory. If the cutoff falls after a
    // rescan, only those directories that can fill a slot need to be reopened.
    fn refresh_file_list(&mut self, control: &Control, generation: u64) -> bool {
        let cutoff = (self.files.len() == TOP_FILES).then(|| self.files[TOP_FILES - 1].size);
        let mut candidates = Vec::new();
        let mut incomplete = false;
        let mut approximate = false;
        for (index, id) in self.reachable(0).enumerate() {
            if index.is_multiple_of(4096) && !control.active(generation) {
                return false;
            }
            let folder = self.folder(id);
            incomplete |= folder.state != State::Normal;
            approximate |= folder.approximate;
            if folder.has_omitted && cutoff.is_none_or(|size| folder.max_omitted > size) {
                candidates.push((folder.max_omitted, id));
            }
        }
        self.incomplete = incomplete;
        self.approximate = approximate;
        if candidates.is_empty() {
            return control.active(generation);
        }
        // Rebuild these bounds from rejected entries and evictions. Clear them
        // together because reading one folder can evict a file from another.
        for &(_, id) in &candidates {
            let folder = &mut self.folders[id as usize];
            folder.has_omitted = false;
            folder.max_omitted = 0;
        }
        candidates.sort_unstable_by(|a, b| b.cmp(a));
        let mut known = HashMap::<u32, HashSet<Vec<u16>>>::new();
        for file in &self.files {
            known
                .entry(file.parent)
                .or_default()
                .insert(file.name.encode_wide().collect());
        }
        let mut heap =
            BinaryHeap::from_iter(std::mem::take(&mut self.files).into_iter().map(Reverse));
        let mut reader = DirectoryReader::default();
        for (maximum, id) in candidates {
            if heap.len() == TOP_FILES && maximum <= heap.peek().unwrap().0.size {
                self.folders[id as usize].omit(maximum);
                continue;
            }
            if !control.active(generation) {
                return false;
            }
            let path = self.path(id);
            let existing = known.get(&id);
            let mut entries = 0usize;
            let result = reader.read(&long_path(&path), |name, info| {
                entries += 1;
                if entries.is_multiple_of(128) && !control.active(generation) {
                    return false;
                }
                if info.is_file() && !existing.is_some_and(|names| names.contains(name)) {
                    self.folders[id as usize].approximate |= info.approximate;
                    self.approximate |= info.approximate;
                    self.rank_file(&mut heap, id, info.size, name);
                }
                true
            });
            if result.is_err() {
                self.folders[id as usize].omit(maximum);
                self.incomplete = true;
            }
        }
        self.files = sorted_files(heap);
        control.active(generation)
    }

    fn rank_file(
        &mut self,
        heap: &mut BinaryHeap<Reverse<File>>,
        id: u32,
        size: u64,
        name: &[u16],
    ) {
        if let Some((parent, bytes)) = remember(heap, TOP_FILES, id, size, name) {
            self.folders[parent as usize].omit(bytes);
        }
    }

    pub fn reachable(&self, root: u32) -> impl Iterator<Item = u32> + '_ {
        let mut pending = vec![root];
        std::iter::from_fn(move || {
            let id = pending.pop()?;
            pending.extend(self.children(id));
            Some(id)
        })
    }

    fn total_sizes(&mut self) {
        for id in (0..self.folders.len()).rev() {
            let item = &mut self.folders[id];
            item.size = item.size.saturating_add(item.direct);
            let (p, bytes, files) = (item.parent, item.size, item.files);
            if p != NONE {
                let parent = &mut self.folders[p as usize];
                parent.size = parent.size.saturating_add(bytes);
                parent.files += files;
            }
        }
    }

    fn compact(&mut self) {
        let mut fresh = Self {
            root: self.root.clone(),
            folders: Vec::new(),
            files: Vec::new(),
            approximate: self.approximate,
            incomplete: self.incomplete,
            names: Vec::new(),
            detached: 0,
            identity: self.identity,
            journal: self.journal.take(),
        };
        let mut remap = vec![NONE; self.folders.len()];
        for id in self.reachable(0) {
            let item = self.folder(id);
            let parent = if id == 0 {
                NONE
            } else {
                remap[item.parent as usize]
            };
            let new = fresh.add(parent, self.name_units(id), item.state);
            remap[id as usize] = new;
            fresh.folders[new as usize].copy_stats(item);
        }
        fresh.files = std::mem::take(&mut self.files);
        for file in &mut fresh.files {
            file.parent = remap[file.parent as usize];
        }
        *self = fresh;
    }
}

pub struct Control {
    pub generation: AtomicU64,
    pub paused: AtomicBool,
}

impl Control {
    pub fn active(&self, generation: u64) -> bool {
        while self.generation.load(Relaxed) == generation && self.paused.load(Relaxed) {
            std::thread::sleep(Duration::from_millis(40));
        }
        self.generation.load(Relaxed) == generation
    }
}

#[derive(Default, Clone)]
pub struct Progress {
    pub files: u64,
    pub bytes: u64,
    pub path: PathBuf,
}

fn remember(
    heap: &mut BinaryHeap<Reverse<File>>,
    limit: usize,
    parent: u32,
    size: u64,
    name: &[u16],
) -> Option<(u32, u64)> {
    if heap.len() == limit && size <= heap.peek().unwrap().0.size {
        return Some((parent, size));
    }
    let displaced = (heap.len() == limit).then(|| heap.pop().unwrap().0);
    heap.push(Reverse(File {
        parent,
        size,
        name: OsString::from_wide(name),
    }));
    displaced.map(|file| (file.parent, file.size))
}

pub fn scan(
    path: PathBuf,
    control: &Control,
    generation: u64,
    preview: bool,
    progress: impl FnMut(Progress, Option<Tree>),
) -> Option<Tree> {
    scan_with_readers(
        path,
        control,
        generation,
        preview,
        progress,
        storage::reader_count,
    )
}

fn scan_with_readers(
    path: PathBuf,
    control: &Control,
    generation: u64,
    preview: bool,
    mut progress: impl FnMut(Progress, Option<Tree>),
    reader_count: fn(&Path) -> usize,
) -> Option<Tree> {
    if !control.active(generation) {
        return None;
    }
    let mut tree = Tree::empty(path);
    if std::fs::symlink_metadata(&tree.root)
        .is_ok_and(|info| info.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0)
    {
        tree.folders[0].state = State::Link;
        tree.incomplete = true;
        return Some(tree);
    }
    // Start *before* walking, so concurrent writes are replayed on the next F5.
    tree.begin_index();
    let with_ids = tree.journal.is_some();
    let mut heap = BinaryHeap::new();
    let root = long_path(&tree.root);
    let (mut total_files, mut total_bytes) = (0u64, 0u64);
    let mut last = Instant::now();
    let mut preview_sent = false;
    let mut update = |tree: &Tree, heap: &BinaryHeap<Reverse<File>>, id, files, bytes| {
        let show_first_preview = preview && !preview_sent && bytes > 0;
        if !show_first_preview && last.elapsed() < Duration::from_millis(250) {
            return;
        }
        let snapshot = (preview && bytes > 0).then(|| {
            let mut snapshot = Tree {
                root: tree.root.clone(),
                folders: tree.folders.clone(),
                files: sorted_files(heap.clone()),
                approximate: tree.approximate,
                incomplete: tree.incomplete,
                names: tree.names.clone(),
                detached: 0,
                identity: None,
                journal: None,
            };
            snapshot.total_sizes();
            snapshot
        });
        preview_sent |= snapshot.is_some();
        progress(
            Progress {
                files,
                bytes,
                path: tree.path(id),
            },
            snapshot,
        );
        last = Instant::now();
    };
    thread::scope(|scope| {
        let mut reader = DirectoryReader::new(with_ids);
        let mut parts = Vec::new();
        let mut readers = Vec::new();
        let mut tried_parallel = false;
        let mut queued = 0;
        let mut index = 0;
        while index < tree.folders.len() {
            if !control.active(generation) {
                return None;
            }
            if !tried_parallel && tree.folders.len() - index >= PARALLEL_THRESHOLD {
                tried_parallel = true;
                queued = index;
                let count = reader_count(&tree.root);
                if count > 1 {
                    readers
                        .extend((0..count).filter_map(|_| {
                            ReadAhead::start(scope, control, generation, with_ids)
                        }));
                }
            }
            // Consume in discovery order so folder IDs and ties in the largest-files
            // list stay deterministic. Each reader has at most READ_AHEAD jobs.
            let end = tree.folders.len().min(index + READ_AHEAD * readers.len());
            while !readers.is_empty() && queued < end {
                let id = queued as u32;
                if tree.folder(id).state != State::Link {
                    let path = tree.scan_path(&root, id, &mut parts);
                    readers[queued % readers.len()].jobs.send(path).ok()?;
                }
                queued += 1;
            }
            let id = index as u32;
            index += 1;
            if tree.folder(id).state == State::Link {
                continue;
            }
            let path = readers
                .is_empty()
                .then(|| tree.scan_path(&root, id, &mut parts));
            let mut entries = 0u32;
            let entry = |name: &[u16], info: EntryInfo| {
                entries = entries.wrapping_add(1);
                if entries.is_multiple_of(128) {
                    if !control.active(generation) {
                        return false;
                    }
                    update(&tree, &heap, id, total_files, total_bytes);
                }
                if info.is_file() {
                    total_files += 1;
                    total_bytes = total_bytes.saturating_add(info.size);
                }
                tree.record(&mut heap, id, name, info);
                true
            };
            let result = if let Some(path) = path {
                reader.read(&path, entry)
            } else {
                readers[id as usize % readers.len()].consume(entry)?
            };
            if result.is_err() {
                tree.folders[id as usize].state = State::Unreadable;
                tree.incomplete = true;
            }
            update(&tree, &heap, id, total_files, total_bytes);
        }
        Some(())
    })?;
    if !control.active(generation) {
        return None;
    }
    tree.total_sizes();
    tree.files = sorted_files(heap);
    Some(tree)
}

fn sorted_files(heap: BinaryHeap<Reverse<File>>) -> Vec<File> {
    heap.into_sorted_vec()
        .into_iter()
        .map(|entry| entry.0)
        .collect()
}

pub fn folder_files(path: &Path, control: &Control, generation: u64) -> Vec<File> {
    let mut heap = BinaryHeap::new();
    let mut entries = 0u32;
    let _ = DirectoryReader::default().read(&long_path(path), |name, info| {
        entries = entries.wrapping_add(1);
        if info.is_file() {
            remember(&mut heap, FILES_IN_FOLDER, 0, info.size, name);
        }
        !entries.is_multiple_of(128) || control.active(generation)
    });
    sorted_files(heap)
}

struct BatchEntry {
    name_end: usize,
    info: EntryInfo,
}

#[derive(Default)]
struct Batch {
    // Pack the names together to avoid a heap allocation per file.
    names: Vec<u16>,
    entries: Vec<BatchEntry>,
    // Only the last batch of a directory carries its read result.
    result: Option<io::Result<()>>,
}

struct ReadAhead {
    jobs: mpsc::Sender<Vec<u16>>,
    results: mpsc::Receiver<Batch>,
}

impl ReadAhead {
    fn start<'s>(
        scope: &'s thread::Scope<'s, '_>,
        control: &'s Control,
        generation: u64,
        with_ids: bool,
    ) -> Option<Self> {
        let (jobs, paths) = mpsc::channel::<Vec<u16>>();
        let (sender, results) = mpsc::sync_channel(READ_AHEAD);
        thread::Builder::new()
            .name("directory-reader".into())
            .spawn_scoped(scope, move || {
                unsafe {
                    let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
                }
                let mut reader = DirectoryReader::new(with_ids);
                for path in paths {
                    if !control.active(generation) {
                        break;
                    }
                    let mut batch = Batch::default();
                    let result = reader.read(&path, |name, info| {
                        batch.names.extend_from_slice(name);
                        batch.entries.push(BatchEntry {
                            name_end: batch.names.len(),
                            info,
                        });
                        if batch.entries.len().is_multiple_of(128) && !control.active(generation) {
                            return false;
                        }
                        // Bound memory even when a single directory has millions of files.
                        batch.entries.len() < BATCH_SIZE
                            || sender.send(std::mem::take(&mut batch)).is_ok()
                    });
                    batch.result = Some(result);
                    if sender.send(batch).is_err() {
                        break;
                    }
                }
            })
            .ok()?;
        Some(Self { jobs, results })
    }

    fn consume(&self, mut entry: impl FnMut(&[u16], EntryInfo) -> bool) -> Option<io::Result<()>> {
        loop {
            let batch = self.results.recv().ok()?;
            let mut start = 0;
            for item in batch.entries {
                let name = &batch.names[start..item.name_end];
                if !entry(name, item.info) {
                    return None;
                }
                start = item.name_end;
            }
            if batch.result.is_some() {
                return batch.result;
            }
        }
    }
}

struct DirectoryReader {
    buffer: Box<[u64; 4096]>,
    with_ids: bool,
}

impl Default for DirectoryReader {
    fn default() -> Self {
        Self::new(false)
    }
}

impl DirectoryReader {
    fn new(with_ids: bool) -> Self {
        Self {
            buffer: Box::new([0; 4096]),
            with_ids,
        }
    }

    fn read(
        &mut self,
        path: &[u16],
        mut entry: impl FnMut(&[u16], EntryInfo) -> bool,
    ) -> io::Result<()> {
        debug_assert_eq!(path.last(), Some(&0));
        let handle = unsafe {
            CreateFileW(
                PCWSTR(path.as_ptr()),
                FILE_LIST_DIRECTORY.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                None,
            )
        };
        // Querying a directory in batches exposes both the attributes and allocated byte count.
        if let Ok(handle) = handle {
            let _guard = Handle(handle);
            let mut ids = self.with_ids;
            let capacity = std::mem::size_of_val(self.buffer.as_ref());
            let start = self.buffer.as_mut_ptr().cast::<u8>();
            let mut first = true;
            loop {
                let (class, filename_offset) = if ids {
                    (
                        FileIdBothDirectoryInfo,
                        std::mem::offset_of!(FILE_ID_BOTH_DIR_INFO, FileName),
                    )
                } else {
                    (
                        FileFullDirectoryInfo,
                        std::mem::offset_of!(FILE_FULL_DIR_INFO, FileName),
                    )
                };
                let result = unsafe {
                    GetFileInformationByHandleEx(handle, class, start.cast(), capacity as u32)
                };
                if let Err(error) = result {
                    if error.code() == ERROR_NO_MORE_FILES.to_hresult() {
                        return Ok(());
                    }
                    if first && ids {
                        ids = false;
                        continue;
                    }
                    if first {
                        break;
                    }
                    return Err(io::Error::other(error));
                }
                first = false;
                let mut offset = 0usize;
                loop {
                    if offset + filename_offset > capacity || !offset.is_multiple_of(8) {
                        return Err(io::Error::other("Invalid directory metadata"));
                    }
                    // Both directory classes share the fields through FileNameLength.
                    let record = unsafe { start.add(offset).cast::<FILE_FULL_DIR_INFO>() };
                    let next = unsafe { (*record).NextEntryOffset as usize };
                    let len = unsafe { (*record).FileNameLength as usize };
                    if len % 2 != 0
                        || offset + filename_offset + len > capacity
                        || (next != 0 && next < filename_offset + len)
                    {
                        return Err(io::Error::other("Invalid directory entry"));
                    }
                    let name = unsafe {
                        std::slice::from_raw_parts(
                            start.add(offset + filename_offset).cast::<u16>(),
                            len / 2,
                        )
                    };
                    let info = EntryInfo {
                        attr: unsafe { (*record).FileAttributes },
                        size: unsafe { (*record).AllocationSize }.max(0) as u64,
                        approximate: false,
                        reference: if ids {
                            unsafe { (*record.cast::<FILE_ID_BOTH_DIR_INFO>()).FileId as u64 }
                        } else {
                            0
                        },
                    };
                    if name != [46] && name != [46, 46] && !entry(name, info) {
                        return Ok(());
                    }
                    if next == 0 {
                        break;
                    }
                    offset += next;
                }
            }
        }
        read_fallback(path, entry)
    }
}

fn read_fallback(path: &[u16], mut entry: impl FnMut(&[u16], EntryInfo) -> bool) -> io::Result<()> {
    let mut pattern = path[..path.len() - 1].to_vec();
    if pattern.last() != Some(&SLASH) {
        pattern.push(SLASH);
    }
    pattern.extend([b'*' as u16, 0]);
    let mut data = WIN32_FIND_DATAW::default();
    let handle = unsafe {
        FindFirstFileExW(
            PCWSTR(pattern.as_ptr()),
            FindExInfoBasic,
            (&mut data as *mut WIN32_FIND_DATAW).cast(),
            FindExSearchNameMatch,
            None,
            FIND_FIRST_EX_FLAGS(0),
        )
    };
    let handle = match handle {
        Ok(handle) => handle,
        Err(error) if error.code() == ERROR_FILE_NOT_FOUND.to_hresult() => return Ok(()),
        Err(error) => return Err(io::Error::other(error)),
    };
    let _guard = FindHandle(handle);
    loop {
        let len = data
            .cFileName
            .iter()
            .position(|unit| *unit == 0)
            .unwrap_or(data.cFileName.len());
        let name = &data.cFileName[..len];
        let size = (u64::from(data.nFileSizeHigh) << 32) | u64::from(data.nFileSizeLow);
        let info = EntryInfo {
            attr: data.dwFileAttributes,
            size,
            approximate: true,
            reference: 0,
        };
        if name != [46] && name != [46, 46] && !entry(name, info) {
            return Ok(());
        }
        if let Err(error) = unsafe { FindNextFileW(handle, &mut data) } {
            return if error.code() == ERROR_NO_MORE_FILES.to_hresult() {
                Ok(())
            } else {
                Err(io::Error::other(error))
            };
        }
    }
}

const SLASH: u16 = b'\\' as u16;

fn long_path(path: &Path) -> Vec<u16> {
    let units = wide(path);
    if units.starts_with(&[SLASH, SLASH, b'?' as u16, SLASH]) {
        return units;
    }
    let (prefix, suffix) = if units.starts_with(&[SLASH, SLASH]) {
        (r"\\?\UNC\", &units[2..])
    } else {
        (r"\\?\", units.as_slice())
    };
    prefix
        .encode_utf16()
        .chain(suffix.iter().copied())
        .collect()
}

struct Handle(HANDLE);
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

struct FindHandle(HANDLE);
impl Drop for FindHandle {
    fn drop(&mut self) {
        unsafe {
            let _ = FindClose(self.0);
        }
    }
}

pub fn size(bytes: u64, ru: bool) -> String {
    let labels = if ru {
        ["Б", "КБ", "МБ", "ГБ", "ТБ", "ПБ"]
    } else {
        ["B", "KB", "MB", "GB", "TB", "PB"]
    };
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < labels.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    let result = if value >= 100.0 || value.fract() == 0.0 {
        format!("{value:.0}")
    } else {
        format!("{value:.1}")
    };
    format!(
        "{} {}",
        if ru { result.replace('.', ",") } else { result },
        labels[unit]
    )
}

pub fn number(value: u64) -> String {
    let digits = value.to_string();
    let mut formatted = String::new();
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            formatted.push('\u{202f}');
        }
        formatted.push(ch);
    }
    formatted
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::AtomicU32;

    static FIXTURE_COUNTER: AtomicU32 = AtomicU32::new(0);

    struct Fixture(PathBuf);

    impl Fixture {
        fn create() -> Self {
            let path = std::env::temp_dir().join(format!(
                "scanner-rs-test-{}-{}",
                std::process::id(),
                FIXTURE_COUNTER.fetch_add(1, Relaxed),
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn write(&self, relative: &str, bytes: usize) {
            let destination = self.0.join(relative);
            fs::create_dir_all(destination.parent().unwrap()).unwrap();
            fs::write(destination, vec![0x5c; bytes]).unwrap();
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn control() -> Control {
        Control {
            generation: AtomicU64::new(1),
            paused: AtomicBool::new(false),
        }
    }

    #[test]
    #[ignore = "set SCANNER_BENCH_PATH to an NTFS directory with a readable USN journal"]
    fn benchmark_refresh() {
        let path = PathBuf::from(std::env::var_os("SCANNER_BENCH_PATH").unwrap());
        let control = control();
        let start = Instant::now();
        let mut tree = scan(path, &control, 1, true, |_, _| {}).unwrap();
        println!(
            "initial={:.3?} indexed={} files={} dirs={} bytes={}",
            start.elapsed(),
            tree.journal.is_some(),
            tree.folder(0).files,
            tree.folders.len(),
            tree.folder(0).size
        );
        for _ in 0..3 {
            let start = Instant::now();
            tree = journal::refresh(&tree, &control, 1).expect("USN refresh unavailable");
            println!(
                "incremental={:.3?} files={} dirs={} bytes={}",
                start.elapsed(),
                tree.folder(0).files,
                tree.folders.len(),
                tree.folder(0).size
            );
        }
    }

    #[test]
    #[ignore = "set SCANNER_BENCH_PATH to the directory to scan"]
    fn benchmark_scan() {
        let path = PathBuf::from(std::env::var_os("SCANNER_BENCH_PATH").unwrap());
        let start = Instant::now();
        let mut previews = 0;
        let tree = scan(path, &control(), 1, true, |progress, snapshot| {
            if let Some(tree) = snapshot {
                assert_eq!(tree.folder(0).files, progress.files);
                assert_eq!(tree.folder(0).size, progress.bytes);
                previews += 1;
            }
        })
        .unwrap();
        let elapsed = start.elapsed();
        println!(
            "{elapsed:.2?}, {} folders, {} files, {} bytes, {previews} previews, incomplete={}, approximate={}",
            tree.folders.len(),
            tree.folder(0).files,
            tree.folder(0).size,
            tree.incomplete,
            tree.approximate
        );
    }

    #[test]
    fn traverses_empty_and_unicode_folders_and_ranks_files() {
        let fixture = Fixture::create();
        fs::create_dir(fixture.0.join("empty")).unwrap();
        fixture.write("папка/вложение/данные.bin", 16 * 1024);
        fixture.write("top.bin", 32 * 1024);
        let tree = scan(fixture.0.clone(), &control(), 1, false, |_, _| {}).unwrap();
        assert_eq!(tree.folder(0).files, 2);
        assert!(tree.folder(0).size >= 48 * 1024);
        assert_eq!(tree.files[0].name, "top.bin");
        assert_eq!(tree.reachable(0).count(), 4);
        let empty = tree.locate(&fixture.0.join("empty")).unwrap();
        assert_eq!(tree.children(empty).count(), 0);
        let path = fixture.0.join(r"папка\вложение");
        assert_eq!(tree.path(tree.locate(&path).unwrap()), path);
    }

    #[test]
    fn parallel_scan_matches_serial_across_batches_and_nested_folders() {
        let fixture = Fixture::create();
        for i in 0..PARALLEL_THRESHOLD + 3 {
            fixture.write(&format!("папка{i}/вложение/{i}.bin"), 8192);
        }
        let large = fixture.0.join("папка0");
        for i in 0..BATCH_SIZE + 1 {
            fs::write(large.join(format!("{i}.txt")), []).unwrap();
        }
        let run = |readers| {
            scan_with_readers(fixture.0.clone(), &control(), 1, false, |_, _| {}, readers).unwrap()
        };
        let serial = run(|_| 1);
        let parallel = run(|_| 3);
        assert!(!parallel.incomplete);
        assert_eq!(parallel.approximate, serial.approximate);
        assert_eq!(parallel.folders.len(), serial.folders.len());
        assert_eq!(
            parallel.folder(0).files as usize,
            PARALLEL_THRESHOLD + 3 + BATCH_SIZE + 1
        );
        for id in serial.reachable(0) {
            assert_eq!(parallel.path(id), serial.path(id));
            let a = parallel.folder(id);
            let b = serial.folder(id);
            assert_eq!((a.direct, a.size, a.files), (b.direct, b.size, b.files));
        }
        assert!(parallel.files == serial.files);
    }

    #[test]
    fn cancels_parallel_scan_during_preview() {
        let fixture = Fixture::create();
        for i in 0..PARALLEL_THRESHOLD * 2 {
            fixture.write(&format!("{i}/file.bin"), 8192);
        }
        let control = control();
        let result = scan_with_readers(
            fixture.0.clone(),
            &control,
            1,
            true,
            |_, preview| {
                if preview.is_some() {
                    control.generation.store(2, Relaxed);
                }
            },
            |_| 2,
        );
        assert!(result.is_none());
    }

    #[test]
    fn preserves_long_paths_and_unc_prefixes() {
        assert_eq!(long_path(Path::new(r"C:\")), wide(r"\\?\C:\"));
        assert_eq!(
            long_path(Path::new(r"\\server\share")),
            wide(r"\\?\UNC\server\share")
        );
        let verbatim = r"\\?\UNC\server\share\папка";
        assert_eq!(long_path(Path::new(verbatim)), wide(verbatim));
    }

    #[test]
    fn updates_ancestors_when_rescanning_one_branch() {
        let fixture = Fixture::create();
        fixture.write("nested/child/old.bin", 16 * 1024);
        fixture.write("other.bin", 16 * 1024);
        let mut tree = scan(fixture.0.clone(), &control(), 1, false, |_, _| {}).unwrap();
        let initial_size = tree.folder(0).size;
        let branch = fixture.0.join("nested");
        fs::remove_file(branch.join("child/old.bin")).unwrap();
        fixture.write("nested/child/current.bin", 32 * 1024);
        fixture.write("nested/new/second.bin", 16 * 1024);
        let id = tree.locate(&branch).unwrap();
        let changed = scan(branch, &control(), 1, false, |_, _| {}).unwrap();
        assert!(tree.replace_branch(id, changed, &control(), 1));
        assert!(tree.folder(0).size > initial_size);
        assert_eq!(tree.folder(0).files, 3);
        assert!(tree.files.iter().all(|file| file.name != "old.bin"));
        assert_eq!(tree.reachable(0).count(), 4);
    }

    #[test]
    fn scan_remembers_both_evicted_and_rejected_files_for_later_refresh() {
        let fixture = Fixture::create();
        fixture.write("outside.bin", 4096);
        fixture.write("empty.bin", 0);
        let path = fixture.0.join("branch");
        fs::create_dir(&path).unwrap();
        let read = |p: &Path| scan(p.to_owned(), &control(), 1, false, |_, _| {}).unwrap();
        let mut tree = read(&fixture.0);
        let id = tree.locate(&path).unwrap();
        let mut heap = BinaryHeap::new();
        tree.rank_file(
            &mut heap,
            0,
            4096,
            &"outside.bin".encode_utf16().collect::<Vec<_>>(),
        );
        for i in 0..TOP_FILES {
            tree.rank_file(
                &mut heap,
                id,
                8192,
                &i.to_string().encode_utf16().collect::<Vec<_>>(),
            );
        }
        tree.rank_file(
            &mut heap,
            0,
            0,
            &"empty.bin".encode_utf16().collect::<Vec<_>>(),
        );
        tree.files = sorted_files(heap);
        assert_eq!(tree.folder(0).max_omitted, 4096);
        assert!(tree.replace_branch(id, read(&path), &control(), 1));
        assert!(tree.files == read(&fixture.0).files);
    }

    #[test]
    fn restores_omitted_files_even_when_the_merged_list_is_full() {
        let fixture = Fixture::create();
        fixture.write("keep.bin", 32 * 1024);
        fixture.write("recover.bin", 8192);
        fixture.write("empty.bin", 0);
        let path = fixture.0.join("branch");
        fs::create_dir(&path).unwrap();
        let read = |p: &Path| scan(p.to_owned(), &control(), 1, false, |_, _| {}).unwrap();
        let mut tree = read(&fixture.0);
        let id = tree.locate(&path).unwrap();

        // Fill a branch snapshot in memory so the test only needs three disk files.
        let branch = |size| {
            let mut t = read(&path);
            let mut heap = BinaryHeap::new();
            for i in 0..TOP_FILES {
                let name: Vec<_> = format!("{i}.bin").encode_utf16().collect();
                t.rank_file(&mut heap, 0, size, &name);
            }
            t.files = sorted_files(heap);
            t.folders[0].files = TOP_FILES as u64;
            t.folders[0].direct = size * TOP_FILES as u64;
            t.total_sizes();
            t
        };
        assert!(tree.replace_branch(id, branch(16384), &control(), 1));
        assert_eq!(tree.files.len(), TOP_FILES);
        assert_eq!(tree.files.iter().filter(|f| f.parent == 0).count(), 1);
        assert!(tree.replace_branch(id, branch(4096), &control(), 1));
        assert_eq!(tree.files.len(), TOP_FILES);
        assert_eq!(tree.files[0].name, "keep.bin");
        assert_eq!(tree.files[1].name, "recover.bin");
        assert_eq!(tree.files.iter().filter(|f| f.parent == 0).count(), 2);
        assert!(tree.replace_branch(id, read(&path), &control(), 1));
        assert!(tree.files == read(&fixture.0).files);
        assert!(!tree.folder(0).has_omitted);
    }

    #[test]
    fn branch_flags_survive_compaction_and_clear_only_after_both_branches_are_clean() {
        let fixture = Fixture::create();
        fixture.write("a/old/sub/data", 4096);
        fixture.write("b/data", 4096);
        let read = |p: &Path| scan(p.to_owned(), &control(), 1, false, |_, _| {}).unwrap();
        let mut tree = read(&fixture.0);
        for name in ["a/old", "b"] {
            let id = tree.locate(&fixture.0.join(name)).unwrap();
            tree.folders[id as usize].state = State::Unreadable;
            tree.folders[id as usize].approximate = true;
        }
        tree.incomplete = true;
        tree.approximate = true;
        for (name, expected) in [("a", true), ("b", false)] {
            let path = fixture.0.join(name);
            let id = tree.locate(&path).unwrap();
            assert!(tree.replace_branch(id, read(&path), &control(), 1));
            assert_eq!(tree.incomplete, expected);
            assert_eq!(tree.approximate, expected);
            assert_eq!(tree.detached, 0);
        }
    }

    #[test]
    fn ignores_obsolete_scan_requests() {
        let fixture = Fixture::create();
        assert!(scan(fixture.0.clone(), &control(), 0, false, |_, _| {}).is_none());
    }

    #[test]
    fn publishes_chart_data_without_double_counting_the_final_tree() {
        let fixture = Fixture::create();
        fixture.write("nested/child/data.bin", 16 * 1024);
        let mut published = false;
        let tree = scan(
            fixture.0.clone(),
            &control(),
            1,
            true,
            |progress, snapshot| {
                if let Some(tree) = snapshot {
                    let nested = tree.locate(&fixture.0.join("nested")).unwrap();
                    assert_eq!(tree.folder(nested).size, progress.bytes);
                    assert_eq!(tree.folder(0).files, progress.files);
                    assert_eq!(tree.files[0].name, "data.bin");
                    published = true;
                }
            },
        )
        .unwrap();
        assert!(published);
        assert_eq!(tree.folder(0).files, 1);
        let nested = tree.locate(&fixture.0.join("nested")).unwrap();
        assert_eq!(tree.folder(0).size, tree.folder(nested).size);
        let child = tree.locate(&fixture.0.join("nested/child")).unwrap();
        assert_eq!(tree.folder(0).size, tree.folder(child).direct);
    }
}
