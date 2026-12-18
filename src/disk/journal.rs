//! Use the NTFS journal only to invalidate cached directory listings. All sizes
//! and names still come from the usual directory reader, with the user's access.
use super::*;
use std::mem::offset_of;
use std::sync::Arc;
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Ioctl::*;

// Inactive drives can accumulate a long journal of repeated writes. Bound
// memory by distinct IDs, not journal length or the number of new folders.
const MAX_DIRTY: usize = 1 << 20;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Cursor {
    volume: u32,
    root: u64,
    journal: u64,
    next: i64,
}

#[derive(Clone)]
pub(super) struct Index {
    cursor: Cursor,
    // A flat slice per directory also catches writes via another hard link.
    pub(super) files: Vec<u64>,
    // Repeated writes may be coalesced until the last writer closes a file.
    pending: HashMap<u64, u64>,
}

struct Journal {
    handle: Handle,
    cursor: Cursor,
    first: i64,
}

fn open_root(path: &Path) -> Option<(Handle, (u32, u64))> {
    // A directory handle supports the unprivileged control code. Never
    // request raw disk access or create, modify or delete the journal.
    let handle = Handle(
        unsafe {
            CreateFileW(
                PCWSTR(long_path(path).as_ptr()),
                FILE_READ_ATTRIBUTES.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                None,
            )
        }
        .ok()?,
    );
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe {
        GetFileInformationByHandle(handle.0, &mut info).ok()?;
    }
    if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return None;
    }
    let root = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    Some((handle, (info.dwVolumeSerialNumber, root)))
}

impl Journal {
    fn open(path: &Path) -> Option<Self> {
        let (handle, identity) = open_root(path)?;
        Self::query(handle, identity)
    }

    fn query(handle: Handle, (volume, root): (u32, u64)) -> Option<Self> {
        let mut fs = [0; 16];
        unsafe {
            GetVolumeInformationByHandleW(handle.0, None, None, None, None, Some(&mut fs)).ok()?;
        }
        if !fs.starts_with(&wide("NTFS")) {
            return None;
        }
        let mut data = USN_JOURNAL_DATA_V2::default();
        let mut bytes = 0;
        unsafe {
            DeviceIoControl(
                handle.0,
                FSCTL_QUERY_USN_JOURNAL,
                None,
                0,
                Some((&raw mut data).cast()),
                size_of_val(&data) as u32,
                Some(&mut bytes),
                None,
            )
        }
        .ok()?;
        if bytes < size_of::<USN_JOURNAL_DATA_V0>() as u32 || data.NextUsn < 0 || data.Flags != 0 {
            return None;
        }
        Some(Self {
            handle,
            cursor: Cursor {
                volume,
                root,
                journal: data.UsnJournalID,
                next: data.NextUsn,
            },
            first: data.FirstUsn.max(data.LowestValidUsn),
        })
    }

    fn changes(&self, old: &Index, control: &Control, generation: u64) -> Option<Changes> {
        if !old.cursor.valid_for(self.cursor, self.first) {
            return None;
        }
        let mut changes = Changes::default();
        for (&file, &parent) in &old.pending {
            changes.mark(file, parent, 0)?;
        }
        let mut request = READ_USN_JOURNAL_DATA_V1 {
            StartUsn: old.cursor.next,
            ReasonMask: u32::MAX,
            UsnJournalID: old.cursor.journal,
            MinMajorVersion: 2,
            MaxMajorVersion: 2,
            ..Default::default()
        };
        let mut buffer = vec![0u8; 64 * 1024];
        while request.StartUsn < self.cursor.next {
            if !control.active(generation) {
                return None;
            }
            let mut bytes = 0;
            unsafe {
                DeviceIoControl(
                    self.handle.0,
                    FSCTL_READ_UNPRIVILEGED_USN_JOURNAL,
                    Some((&raw const request).cast()),
                    size_of_val(&request) as u32,
                    Some(buffer.as_mut_ptr().cast()),
                    buffer.len() as u32,
                    Some(&mut bytes),
                    None,
                )
            }
            .ok()?;
            request.StartUsn = changes.parse(
                buffer.get(..bytes as usize)?,
                request.StartUsn,
                self.cursor.next,
            )?;
        }
        Some(changes)
    }
}

impl Cursor {
    fn valid_for(self, current: Self, first: i64) -> bool {
        self.volume == current.volume
            && self.root == current.root
            && self.journal == current.journal
            && self.next >= first
            && self.next <= current.next
    }
}

impl Tree {
    pub(super) fn begin_index(&mut self) {
        let Some((handle, identity)) = open_root(&self.root) else {
            return;
        };
        self.identity = Some(identity);
        self.folders[0].reference = identity.1;
        self.journal = Journal::query(handle, identity).map(|journal| {
            Box::new(Index {
                cursor: journal.cursor,
                files: Vec::new(),
                pending: HashMap::new(),
            })
        });
    }
}

impl Index {
    // Ctrl+F5 can replace just one branch. Repack the live file IDs using
    // offsets from both snapshots, keeping the earlier whole-volume cursor
    // so unrelated changes outside this branch will still be replayed.
    pub(super) fn merge_branch(
        &mut self,
        folders: &mut [Folder],
        target: u32,
        first_new: usize,
        branch: &Tree,
    ) -> Option<()> {
        let other = branch.journal.as_ref()?;
        if self.cursor.volume != other.cursor.volume || self.cursor.journal != other.cursor.journal
        {
            return None;
        }
        let mut files = Vec::with_capacity(self.files.len());
        for (i, folder) in folders.iter_mut().enumerate() {
            let source = if i == target as usize || i >= first_new {
                &other.files
            } else {
                &self.files
            };
            let start = folder.first_file as usize;
            folder.first_file = u32::try_from(files.len()).ok()?;
            files.extend_from_slice(source.get(start..start + folder.direct_files as usize)?);
        }
        self.files = files;
        Some(())
    }
}

#[derive(Default)]
struct Changes {
    dirty: HashSet<u64>,
    pending: HashMap<u64, u64>,
}

impl Changes {
    fn mark(&mut self, file: u64, parent: u64, reason: u32) -> Option<()> {
        if file == 0 || parent == 0 {
            return None;
        }
        self.dirty.extend([file, parent]);
        if reason & USN_REASON_CLOSE != 0 {
            self.pending.remove(&file);
        } else {
            self.pending.insert(file, parent);
        }
        (self.dirty.len() <= MAX_DIRTY).then_some(())
    }

    fn parse(&mut self, buffer: &[u8], start: i64, end: i64) -> Option<i64> {
        let next = i64::from_le_bytes(buffer.get(..8)?.try_into().ok()?);
        if next <= start {
            return None;
        }
        let mut data = &buffer[8..];
        let mut lower = start;
        while !data.is_empty() {
            // V2 has a variable-length name, normally redacted for this API.
            // Decode the bounded prefix only, without assuming buffer alignment.
            let len = u32::from_le_bytes(data.get(..4)?.try_into().ok()?) as usize;
            if len < offset_of!(USN_RECORD_V2, FileName) || !len.is_multiple_of(8) {
                return None;
            }
            let r = data.get(..len)?;
            if u16::from_le_bytes(r[4..6].try_into().ok()?) != 2 {
                return None;
            }
            let usn = i64::from_le_bytes(r[24..32].try_into().ok()?);
            if usn < lower || usn >= next {
                return None;
            }
            // The read can race writes past the high-water mark. Replay those
            // on the next refresh rather than advancing past unobserved writes.
            if usn >= end {
                break;
            }
            self.mark(
                u64::from_le_bytes(r[8..16].try_into().ok()?),
                u64::from_le_bytes(r[16..24].try_into().ok()?),
                u32::from_le_bytes(r[40..44].try_into().ok()?),
            )?;
            lower = usn + 1;
            data = &data[len..];
        }
        Some(next)
    }
}

pub fn update(
    old: &Arc<Tree>,
    control: &Control,
    generation: u64,
    resume: bool,
) -> Option<Arc<Tree>> {
    let (handle, identity) = open_root(&old.root)?;
    if Some(identity) != old.identity || !control.active(generation) {
        return None;
    }
    // Without a journal, navigation restores a snapshot. Explicit F5 still
    // enumerates the requested directory. Never trust a drive letter alone.
    let Some(index) = &old.journal else {
        return resume.then(|| Arc::clone(old));
    };
    let journal = Journal::query(handle, identity)?;
    if resume
        && index.cursor == journal.cursor
        && index.pending.is_empty()
        && index.cursor.valid_for(journal.cursor, journal.first)
    {
        #[cfg(test)]
        println!("USN unchanged, reused snapshot");
        return Some(Arc::clone(old));
    }
    apply(old, control, generation, journal).map(Arc::new)
}

#[cfg(test)]
pub(super) fn refresh(old: &Tree, control: &Control, generation: u64) -> Option<Tree> {
    apply(old, control, generation, Journal::open(&old.root)?)
}

// Build a separate snapshot in breadth-first order. No mutation of the current
// view or its cursor is visible on cancellation or when fallback is necessary.
fn apply(old: &Tree, control: &Control, generation: u64, journal: Journal) -> Option<Tree> {
    let index = old.journal.as_ref()?;
    let changes = journal.changes(index, control, generation)?;
    let mut tree = Tree::empty(old.root.clone());
    tree.identity = old.identity;
    tree.folders.reserve(old.folders.len());
    tree.names.reserve(old.names.len());
    tree.folders[0].reference = journal.cursor.root;
    tree.journal = Some(Box::new(Index {
        cursor: journal.cursor,
        pending: changes.pending,
        files: Vec::with_capacity(index.files.len()),
    }));

    let mut reader = DirectoryReader::new(true);
    let mut heap = BinaryHeap::new();
    let mut source = Vec::with_capacity(old.folders.len());
    source.push(0);
    let mut reused = vec![NONE; old.folders.len()];
    let mut children = Vec::new();
    let mut parts = Vec::new();
    let root = long_path(&tree.root);
    #[cfg(test)]
    let mut reads = 0;
    let mut pos = 0;
    while pos < source.len() {
        let id = pos as u32;
        let prior = source[pos];
        pos += 1;
        if !control.active(generation) {
            return None;
        }
        if tree.folder(id).state == State::Link {
            continue;
        }
        if prior != NONE {
            let item = old.folder(prior);
            let start = item.first_file as usize;
            let ids = index.files.get(start..start + item.direct_files as usize)?;
            if item.state == State::Normal
                && !changes.dirty.contains(&tree.folder(id).reference)
                && !ids.iter().any(|f| changes.dirty.contains(f))
            {
                let target = &mut tree.folders[id as usize];
                target.copy_stats(item);
                target.size = 0;
                target.files = u64::from(item.direct_files);
                let files = &mut tree.journal.as_mut()?.files;
                target.first_file = u32::try_from(files.len()).ok()?;
                files.extend_from_slice(ids);
                reused[prior as usize] = id;

                // Siblings are linked in reverse enumeration order.
                children.extend(old.children(prior));
                while let Some(child) = children.pop() {
                    let f = old.folder(child);
                    let new = tree.add(id, old.name_units(child), f.state);
                    tree.folders[new as usize].reference = f.reference;
                    source.push(child);
                }
                continue;
            }
        }
        #[cfg(test)]
        {
            reads += 1;
        }
        // Match only children still under this parent and with the same ID.
        // New or moved subtrees are read from disk, deleted ones disappear.
        let mut existing = HashMap::new();
        if prior != NONE {
            for child in old.children(prior) {
                existing.insert(old.folder(child).reference, child);
            }
        }
        tree.folders[id as usize].state = State::Normal;
        let path = tree.scan_path(&root, id, &mut parts);
        let mut count = 0usize;
        let result = reader.read(&path, |name, info| {
            count += 1;
            if count.is_multiple_of(128) && !control.active(generation) {
                return false;
            }
            tree.record(&mut heap, id, name, info);
            if info.attr & FILE_ATTRIBUTE_DIRECTORY.0 != 0 {
                source.push(existing.remove(&info.reference).unwrap_or(NONE));
            }
            true
        });
        tree.journal.as_ref()?;
        if result.is_err() {
            tree.folders[id as usize].state = State::Unreadable;
        }
    }
    for file in &old.files {
        let parent = reused[file.parent as usize];
        if parent != NONE {
            heap.push(Reverse(File {
                parent,
                ..file.clone()
            }));
            if heap.len() > TOP_FILES {
                let dropped = heap.pop()?.0;
                tree.folders[dropped.parent as usize].omit(dropped.size);
            }
        }
    }
    tree.total_sizes();
    tree.files = sorted_files(heap);
    if !tree.refresh_file_list(control, generation) {
        return None;
    }
    let current = Journal::open(&tree.root)?;
    if !journal.cursor.valid_for(current.cursor, current.first) {
        return None;
    }
    #[cfg(test)]
    println!(
        "USN dirty_ids={} directories_read={reads} directories_total={}",
        changes.dirty.len(),
        tree.folders.len()
    );
    Some(tree)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn control() -> Control {
        Control {
            generation: AtomicU64::new(1),
            paused: AtomicBool::new(false),
        }
    }

    #[test]
    fn resume_without_usn_requires_the_same_volume_and_root_and_f5_still_scans() {
        let tmp = tempfile::tempdir().unwrap();
        let mut tree = scan(tmp.path().to_owned(), &control(), 1, false, |_, _| {}).unwrap();
        tree.journal = None;
        let mut tree = Arc::new(tree);
        assert!(Arc::ptr_eq(
            &tree,
            &update(&tree, &control(), 1, true).unwrap()
        ));
        assert!(update(&tree, &control(), 1, false).is_none());
        assert!(update(&tree, &control(), 2, true).is_none());
        let (volume, root) = tree.identity.unwrap();
        Arc::make_mut(&mut tree).identity = Some((volume ^ 1, root));
        assert!(update(&tree, &control(), 1, true).is_none());
        Arc::make_mut(&mut tree).identity = Some((volume, root ^ 1));
        assert!(update(&tree, &control(), 1, true).is_none());
    }

    #[test]
    fn accepts_long_continuous_journals_but_rejects_gaps_and_volume_changes() {
        let c = Cursor {
            volume: 1,
            root: 2,
            journal: 3,
            next: 100,
        };
        let now = Cursor { next: 200, ..c };
        assert!(c.valid_for(now, 100));
        assert!(c.valid_for(
            Cursor {
                next: 64 * 1024 * 1024,
                ..now
            },
            100
        ));
        assert!(!c.valid_for(now, 101));
        for other in [
            Cursor { volume: 0, ..now },
            Cursor { root: 99, ..now },
            Cursor { journal: 55, ..now },
            Cursor { next: 99, ..now },
        ] {
            assert!(!c.valid_for(other, 0));
        }
    }

    fn page() -> Vec<u8> {
        let mut data = 300_i64.to_le_bytes().to_vec();
        for (usn, parent, reason) in [
            (100_i64, 1_u64, USN_REASON_RENAME_OLD_NAME),
            (170, 2, USN_REASON_RENAME_NEW_NAME | USN_REASON_CLOSE),
        ] {
            let mut r = [0u8; 64];
            r[0] = 64;
            r[4] = 2;
            r[8] = 42;
            r[16..24].copy_from_slice(&parent.to_le_bytes());
            r[24..32].copy_from_slice(&usn.to_le_bytes());
            r[40..44].copy_from_slice(&reason.to_le_bytes());
            r[58] = 60;
            data.extend(r);
        }
        data
    }

    #[test]
    fn handles_both_sides_of_move_and_respects_snapshot_boundary() {
        let mut c = Changes::default();
        assert_eq!(c.parse(&page(), 100, 170), Some(300));
        assert_eq!(c.dirty, HashSet::from([1, 42]));
        assert_eq!(c.pending.get(&42), Some(&1));
        assert_eq!(c.parse(&page(), 100, 300), Some(300));
        assert_eq!(c.dirty, HashSet::from([1, 2, 42]));
        assert!(c.pending.is_empty());
    }

    #[test]
    fn rejects_short_unknown_and_non_advancing_journal_pages() {
        let data = page();
        for len in [0, 7, 9, 67, 71, 73, 135] {
            assert!(Changes::default().parse(&data[..len], 100, 300).is_none());
        }
        for (offset, byte) in [
            (8, 0),
            (8, 63),
            (8, 80),
            (12, 3),
            (16, 0),
            (24, 0),
            (32, 99),
        ] {
            let mut bad = page();
            bad[offset] = byte;
            assert!(Changes::default().parse(&bad, 100, 300).is_none());
        }
        assert!(Changes::default().parse(&data, 300, 400).is_none());
    }

    fn assert_matches_full(current: &Tree) {
        let full = scan(current.root.clone(), &control(), 1, false, |_, _| {}).unwrap();
        assert_eq!(
            (current.incomplete, current.approximate),
            (full.incomplete, full.approximate)
        );
        assert_eq!(current.folders.len(), full.folders.len());
        for id in full.reachable(0) {
            let path = full.path(id);
            let actual = current.folder(current.locate(&path).unwrap());
            let expected = full.folder(id);
            assert_eq!(
                (actual.direct, actual.size, actual.files),
                (expected.direct, expected.size, expected.files)
            );
            assert!(actual.state == expected.state);
        }
        let files = |t: &Tree| {
            let mut rows: Vec<_> = t.files.iter().map(|f| (t.file_path(f), f.size)).collect();
            rows.sort_unstable();
            rows
        };
        assert_eq!(files(current), files(&full));
    }

    #[test]
    #[ignore = "requires NTFS with a readable USN journal in TEMP"]
    fn live_ntfs_refresh_matches_full_scan() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path();
        for i in 0..24 {
            let dir = p.join(format!("dir{i}"));
            fs::create_dir(&dir).unwrap();
            fs::write(dir.join("data"), [3; 4096]).unwrap();
        }
        let mut tree = scan(p.to_owned(), &control(), 1, true, |_, _| {}).unwrap();
        assert!(tree.journal.is_some());
        let check = |tree: &mut Tree| {
            *tree = refresh(tree, &control(), 1).expect("expected journal update");
            assert_matches_full(tree);
        };
        check(&mut tree);
        fs::write(p.join("dir3/data"), [7; 24576]).unwrap();
        fs::write(p.join("new.bin"), [7; 16384]).unwrap();
        fs::create_dir_all(p.join("папка/вложенная")).unwrap();
        fs::write(p.join("папка/вложенная/файл"), [8; 8192]).unwrap();
        fs::remove_dir_all(p.join("dir15")).unwrap();
        check(&mut tree);
        fs::rename(p.join("dir3/data"), p.join("dir7/new")).unwrap();
        fs::rename(p.join("папка"), p.join("dir9/перенос")).unwrap();
        fs::remove_file(p.join("new.bin")).unwrap();
        fs::hard_link(p.join("dir5/data"), p.join("dir1/link")).unwrap();
        check(&mut tree);
        fs::write(p.join("dir1/link"), [42; 65536]).unwrap();
        fs::rename(p.join("dir0"), p.join("renamed")).unwrap();
        fs::create_dir(p.join("dir0")).unwrap();
        check(&mut tree);
        fs::write(p.join("dir7/new"), []).unwrap();
        fs::remove_file(p.join("dir1/link")).unwrap();
        assert!(refresh(&tree, &control(), 2).is_none());
        check(&mut tree);
        let mut stale = tree.clone();
        stale.journal.as_mut().unwrap().cursor.journal ^= 1;
        assert!(refresh(&stale, &control(), 1).is_none());
        stale.journal = None;
        assert!(refresh(&stale, &control(), 1).is_none());
    }
}
