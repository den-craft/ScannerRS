use crate::chart::{self, Camera, Entry, Rect, Sector};
use crate::disk::{self, Control, Drive, File, Progress, State, Tree};
use crate::graphics::Graphics;
use crate::{dialog, programs, shell, update, view};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, mpsc};
use windows::Win32::Foundation::*;
use windows::Win32::Globalization::GetUserDefaultUILanguage;
use windows::Win32::Graphics::Direct2D::ID2D1PathGeometry;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Controls::{MARGINS, WM_MOUSEHOVER, WM_MOUSELEAVE};
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{Result, w};

const WORK_READY: u32 = WM_APP + 1;
const BEGIN: u32 = WM_APP + 2;
const SEARCH_DELAY: usize = 1;
const UPDATE_TIMER: usize = 2;

#[derive(Clone, Debug)]
pub enum Action {
    Back,
    Forward,
    Up,
    Refresh,
    Pick,
    Search,
    Summary,
    Drive(usize),
    Programs,
    Bin,
    EmptyBin,
    Settings,
    About,
    Update,
    Min,
    Max,
    Close,
    Minus,
    Plus,
    Fit,
    TogglePanel,
    Page(i32),
    Enter(PathBuf),
    ToggleHidden(PathBuf),
    Rescan(PathBuf),
    Open(PathBuf),
    Reveal(PathBuf),
    Copy(PathBuf),
    Properties(PathBuf),
    Recycle(PathBuf),
    Delete(PathBuf),
    Uninstall(Box<programs::Program>),
    ToggleSummary(usize),
    Pause,
    Cancel,
    Theme,
    Color,
    Export,
    Changes,
    Folders,
    ExplorerIntegration,
}

pub struct Hit {
    pub rect: Rect,
    pub action: Action,
    pub tooltip: Option<&'static str>,
}
pub struct MenuItem {
    pub text: String,
    pub action: Action,
    pub danger: bool,
}
pub struct Menu {
    pub x: f32,
    pub y: f32,
    pub items: Vec<MenuItem>,
    pub hover: Option<usize>,
    pub(crate) popup: Option<MenuPopup>,
}

pub(crate) struct MenuPopup {
    hwnd: HWND,
    graphics: RefCell<Option<(Graphics, u32)>>,
}

impl MenuPopup {
    fn new(owner: HWND) -> Result<Self> {
        unsafe {
            let instance = GetModuleHandleW(None)?;
            let class = w!("ScannerRS.Menu");
            if GetClassInfoW(Some(instance.into()), class, &mut WNDCLASSW::default()).is_err()
                && RegisterClassW(&WNDCLASSW {
                    hInstance: instance.into(),
                    lpszClassName: class,
                    lpfnWndProc: Some(menu_procedure),
                    ..Default::default()
                }) == 0
            {
                return Err(windows::core::Error::from_win32());
            }
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                class,
                w!(""),
                WS_POPUP | WS_THICKFRAME,
                0,
                0,
                0,
                0,
                Some(owner),
                None,
                Some(instance.into()),
                None,
            )?;
            configure_window_frame(hwnd);
            Ok(Self {
                hwnd,
                graphics: RefCell::new(None),
            })
        }
    }

    fn update(&self, app: &App, menu: &Menu) {
        let rect = view::menu_rect(menu, app.width, app.height);
        let scale = app.dpi as f32 / 96.0;
        let pixel = |value: f32| (value * scale).round() as i32;
        let mut origin = POINT {
            x: pixel(rect.x),
            y: pixel(rect.y),
        };
        let width = (pixel((rect.x + rect.w).min(app.width)) - origin.x).max(1);
        let height = (pixel(rect.bottom().min(app.height)) - origin.y).max(1);
        unsafe {
            if !ClientToScreen(app.hwnd, &mut origin).as_bool() {
                return;
            }
            let mut current = RECT::default();
            let _ = GetWindowRect(self.hwnd, &mut current);
            if current.right - current.left != width || current.bottom - current.top != height {
                self.graphics.replace(None);
            }
            if current.left != origin.x
                || current.top != origin.y
                || current.right != origin.x + width
                || current.bottom != origin.y + height
                || !IsWindowVisible(self.hwnd).as_bool()
            {
                let _ = SetWindowPos(
                    self.hwnd,
                    None,
                    origin.x,
                    origin.y,
                    width,
                    height,
                    SWP_NOACTIVATE | SWP_NOZORDER | SWP_SHOWWINDOW,
                );
            }
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    fn paint(&self, app: &App, menu: &Menu) {
        let mut client = RECT::default();
        if unsafe { GetClientRect(self.hwnd, &mut client) }.is_err() {
            return;
        }
        let (width, height) = (client.right.max(1) as u32, client.bottom.max(1) as u32);
        let mut graphics = self.graphics.borrow_mut();
        if graphics.as_ref().is_none_or(|(_, dpi)| *dpi != app.dpi) {
            *graphics = Graphics::new(self.hwnd, width, height, app.dpi)
                .ok()
                .map(|g| (g, app.dpi));
        }
        if let Some((g, _)) = graphics.as_mut() {
            let t = view::Theme::new(app.light);
            let scale = 96.0 / app.dpi as f32;
            g.begin(t.panel);
            view::draw_menu(
                app,
                g,
                t,
                menu,
                Rect::new(0.0, 0.0, width as f32 * scale, height as f32 * scale),
            );
            if g.end().is_err() {
                *graphics = None;
            }
        }
    }
}

impl Drop for MenuPopup {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

#[derive(Clone)]
enum RowTarget {
    Folder(u32),
    File(PathBuf),
    Change(PathBuf),
}

#[derive(Clone)]
pub struct Row {
    pub name: String,
    target: RowTarget,
    pub size: u64,
    pub delta: Option<i128>,
}

impl Row {
    pub fn is_folder(&self) -> bool {
        !matches!(self.target, RowTarget::File(_))
    }

    pub fn action(&self, tree: &Tree) -> Action {
        match &self.target {
            RowTarget::Folder(id) => Action::Enter(tree.path(*id)),
            RowTarget::File(path) => Action::Open(path.clone()),
            RowTarget::Change(path) => Action::Enter(path.clone()),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Panel {
    Files,
    Folders,
    Search,
    Changes,
}

#[derive(PartialEq, Eq)]
enum Location {
    Summary,
    Folder(PathBuf),
}

pub struct App {
    pub hwnd: HWND,
    gfx: Option<Graphics>,
    dpi: u32,
    pub width: f32,
    pub height: f32,
    pub ru: bool,
    pub light: bool,
    pub by_type: bool,
    pub drives: Vec<Drive>,
    pub drive_scroll: usize,
    pub excluded: HashSet<PathBuf>,
    pub tree: Option<Arc<Tree>>,
    // Only inactive, completed snapshots live here. Move the Arc on navigation.
    cached: HashMap<PathBuf, Arc<Tree>>,
    preview: Option<Tree>,
    rebuilding_chart: bool,
    pub focus: u32,
    local_files: Vec<File>,
    back: Vec<Location>,
    forward: Vec<Location>,
    hidden: HashSet<PathBuf>,
    pub camera: Camera,
    pub chart: Rect,
    pub sectors: Vec<Sector>,
    pub shapes: Vec<Option<ID2D1PathGeometry>>,
    pub labels: Vec<view::Label>,
    pub hover_sector: Option<usize>,
    pub mouse: (f32, f32),
    pub hits: Vec<Hit>,
    pub tooltip: Option<Rect>,
    pub menu: Option<Menu>,
    pub panel: Option<Panel>,
    pub rows: Vec<Row>,
    pub list_page: usize,
    pub query: Vec<u16>,
    pub search: bool,
    pub status_override: String,
    update_release: Option<update::Release>,
    update_status: update::Status,
    update_etag: Option<String>,
    update_checking: bool,
    update_startup: Option<(PathBuf, bool)>,
    pub pending: Option<PathBuf>,
    pub progress: Progress,
    programs: Vec<programs::Program>,
    changes: Vec<Row>,
    previous: HashMap<PathBuf, u64>,
    comparison_root: Option<PathBuf>,
    pub control: Arc<Control>,
    request: mpsc::Sender<Job>,
    event_sender: mpsc::Sender<Event>,
    events: mpsc::Receiver<Event>,
    shared_progress: Arc<Mutex<Option<ScanProgress>>>,
    start: Option<PathBuf>,
    resume_summary: bool,
    details: u64,
    press: Option<(f32, f32)>,
    dragged: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ScanMode {
    Open,
    Resume,
    Compare,
    Refresh,
    Full,
}

enum ScanSource {
    Fresh,
    Update { current: Arc<Tree>, resume: bool },
    Branch(Arc<Tree>, u32),
}

enum Job {
    Scan {
        id: u64,
        path: PathBuf,
        drive: Option<Drive>,
        preview: bool,
        source: ScanSource,
    },
    Details(u64, u64, PathBuf),
    Drives,
    Programs,
}

struct ScanProgress {
    id: u64,
    progress: Progress,
    preview: Option<Tree>,
}
enum Event {
    Drives(Vec<Drive>),
    Programs(Vec<programs::Program>),
    Scanned(u64, Arc<Tree>, Option<Drive>),
    Details(u64, u64, Vec<File>),
    Uninstalled(PathBuf),
    Dialog(DialogAction, dialog::Choice),
    Properties(std::result::Result<String, String>),
    FileAction(std::result::Result<Option<PathBuf>, String>),
    UpdateCheck(std::result::Result<update::Check, String>),
    UpdateProgress(u8),
    UpdateStaged(std::result::Result<update::Staged, String>),
    UpdateRestart(std::result::Result<(), String>),
}

enum DialogAction {
    Pick,
    Export(PathBuf),
    Delete(PathBuf, bool),
    Uninstall(Box<programs::Program>),
    EmptyBin,
}

fn wake(hwnd: isize) {
    unsafe {
        let _ = PostMessageW(Some(HWND(hwnd as *mut _)), WORK_READY, WPARAM(0), LPARAM(0));
    }
}

fn worker(
    hwnd: isize,
    request: mpsc::Receiver<Job>,
    events: mpsc::Sender<Event>,
    progress: Arc<Mutex<Option<ScanProgress>>>,
    control: Arc<Control>,
) {
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
    while let Ok(job) = request.recv() {
        let event = match job {
            Job::Drives => Event::Drives(disk::drives()),
            Job::Programs => Event::Programs(programs::load()),
            Job::Scan {
                id,
                path,
                mut drive,
                preview,
                source,
            } => {
                if control.generation.load(Relaxed) != id {
                    continue;
                }
                let scan = |path| {
                    disk::scan(path, &control, id, preview, |current, preview| {
                        let mut progress = progress.lock().unwrap();
                        let should_wake = progress.is_none();
                        *progress = Some(ScanProgress {
                            id,
                            progress: current,
                            preview,
                        });
                        drop(progress);
                        if should_wake {
                            wake(hwnd);
                        }
                    })
                };
                let tree = match source {
                    ScanSource::Fresh => scan(path).map(Arc::new),
                    ScanSource::Update { current, resume } => {
                        // The journal checkpoint covers the whole tree even when
                        // the comparison and the visible chart target a subfolder.
                        disk::update(&current, &control, id, resume)
                            .or_else(|| scan(current.root.clone()).map(Arc::new))
                    }
                    ScanSource::Branch(mut current, target) => {
                        let Some(branch) = scan(path) else { continue };
                        if branch.folder(0).state == State::Unreadable {
                            Some(Arc::new(branch))
                        } else {
                            Arc::make_mut(&mut current)
                                .replace_branch(target, branch, &control, id)
                                .then_some(current)
                        }
                    }
                };
                let Some(tree) = tree else { continue };
                if let Some(drive) = &mut drive {
                    disk::refresh_drive(drive);
                }
                Event::Scanned(id, tree, drive)
            }
            Job::Details(generation, id, path) => {
                if control.generation.load(Relaxed) != generation {
                    continue;
                }
                Event::Details(
                    generation,
                    id,
                    disk::folder_files(&path, &control, generation),
                )
            }
        };
        if events.send(event).is_err() {
            break;
        }
        wake(hwnd);
    }
}

thread_local! {
    static APP: std::cell::RefCell<Option<App>> = const { std::cell::RefCell::new(None) };
    static DEFERRED_READY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub fn run(startup: update::Startup) -> Result<()> {
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        let instance = GetModuleHandleW(None)?;
        let class = w!("ScannerRS.Main");
        let icon_name = w!("SCANNER_ICON");
        let icon = LoadIconW(Some(instance.into()), icon_name)
            .or_else(|_| LoadIconW(None, IDI_APPLICATION))?;
        let small_icon = LoadImageW(
            Some(instance.into()),
            icon_name,
            IMAGE_ICON,
            GetSystemMetrics(SM_CXSMICON),
            GetSystemMetrics(SM_CYSMICON),
            LR_SHARED,
        )
        .map_or(icon, |handle| HICON(handle.0));
        if RegisterClassExW(&WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            hInstance: instance.into(),
            lpszClassName: class,
            hIcon: icon,
            hIconSm: small_icon,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpfnWndProc: Some(procedure),
            ..Default::default()
        }) == 0
        {
            return Err(windows::core::Error::from_win32());
        }
        let dpi = GetDpiForSystem().max(96);
        let mut work = RECT::default();
        let _ = SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some((&mut work as *mut RECT).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        );
        let win_width = (1248 * dpi as i32 / 96).min((work.right - work.left - 32).max(620));
        let win_height = (835 * dpi as i32 / 96).min((work.bottom - work.top - 32).max(440));
        let hwnd = CreateWindowExW(
            WS_EX_APPWINDOW,
            class,
            w!("Scanner RS"),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            work.left + (work.right - work.left - win_width) / 2,
            work.top + (work.bottom - work.top - win_height) / 2,
            win_width,
            win_height,
            None,
            None,
            Some(instance.into()),
            None,
        )?;
        configure_window_frame(hwnd);
        APP.with_borrow_mut(|app| {
            let mut state = App::new(hwnd, startup.path);
            if let Some(folder) = startup.validation {
                state.resume_summary = state.start.is_none();
                state.update_startup = Some((folder, startup.recovered));
                if startup.recovered {
                    state.update_status = update::Status::Failed;
                }
            }
            *app = Some(state);
        });
        APP.with_borrow_mut(|app| app.as_mut().unwrap().resize());
        let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
        PostMessageW(Some(hwnd), BEGIN, WPARAM(0), LPARAM(0))?;
        let mut message = MSG::default();
        while GetMessageW(&mut message, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
            if DEFERRED_READY.replace(false) {
                APP.with_borrow_mut(|app| {
                    if let Some(app) = app {
                        app.ready();
                    }
                });
            }
        }
        APP.with_borrow_mut(|app| {
            app.take();
        });
        CoUninitialize();
        Ok(())
    }
}

impl App {
    fn new(hwnd: HWND, start: Option<PathBuf>) -> Self {
        let (sender, jobs) = mpsc::channel();
        let (events, receiver) = mpsc::channel();
        let event_sender = events.clone();
        let control = Arc::new(Control {
            generation: AtomicU64::new(0),
            paused: AtomicBool::new(false),
        });
        let shared_progress = Arc::new(Mutex::new(None));
        let worker_control = control.clone();
        let progress = shared_progress.clone();
        let address = hwnd.0 as isize;
        std::thread::Builder::new()
            .name("disk-scan".into())
            .spawn(move || {
                worker(address, jobs, events, progress, worker_control);
            })
            .expect("disk worker");
        Self {
            hwnd,
            gfx: None,
            dpi: 96,
            width: 0.0,
            height: 0.0,
            ru: unsafe { GetUserDefaultUILanguage() } & 0x3ff == 0x19,
            light: view::saved_theme(),
            by_type: false,
            drives: Vec::new(),
            drive_scroll: 0,
            excluded: HashSet::new(),
            tree: None,
            cached: HashMap::new(),
            focus: 0,
            local_files: Vec::new(),
            preview: None,
            rebuilding_chart: false,
            back: Vec::new(),
            forward: Vec::new(),
            hidden: HashSet::new(),
            camera: Camera::default(),
            chart: Rect::default(),
            sectors: Vec::new(),
            shapes: Vec::new(),
            labels: Vec::new(),
            hover_sector: None,
            mouse: (-1.0, -1.0),
            hits: Vec::new(),
            tooltip: None,
            menu: None,
            panel: None,
            rows: Vec::new(),
            list_page: 0,
            query: Vec::new(),
            search: false,
            status_override: String::new(),
            update_release: None,
            update_status: update::Status::Idle,
            update_etag: None,
            update_checking: false,
            update_startup: None,
            pending: None,
            progress: Progress::default(),
            programs: Vec::new(),
            changes: Vec::new(),
            previous: HashMap::new(),
            comparison_root: None,
            control,
            request: sender,
            event_sender,
            events: receiver,
            shared_progress,
            start,
            resume_summary: false,
            details: 0,
            press: None,
            dragged: false,
        }
    }

    pub fn t<'a>(&self, ru: &'a str, en: &'a str) -> &'a str {
        if self.ru { ru } else { en }
    }

    fn dialogs(&self) -> dialog::Parent {
        dialog::Parent {
            hwnd: self.hwnd,
            ru: self.ru,
            light: self.light,
        }
    }

    fn reply(&self, action: DialogAction) -> Box<dyn FnOnce(dialog::Choice)> {
        let send = self.event_sender.clone();
        let hwnd = self.hwnd.0 as isize;
        Box::new(move |choice| {
            let _ = send.send(Event::Dialog(action, choice));
            wake(hwnd);
        })
    }

    pub fn update_label(&self) -> Option<(String, bool)> {
        use update::Status::*;
        let available = self.update_release.as_ref();
        Some(match &self.update_status {
            Idle => (
                format!(
                    "{} {}",
                    self.t("Обновить до", "Update to"),
                    available?.version
                ),
                true,
            ),
            Downloading(percent) => (
                format!("{} {percent}%", self.t("Загрузка", "Downloading")),
                false,
            ),
            Applying => (self.t("Перезапуск…", "Restarting…").into(), false),
            Failed if available.is_some() => (
                self.t("Ошибка · Повторить", "Update failed · Retry").into(),
                true,
            ),
            Failed => (self.t("Не удалось обновить", "Update failed").into(), false),
        })
    }

    fn check_updates(&mut self) {
        if self.update_checking
            || !update::enabled()
            || matches!(
                self.update_status,
                update::Status::Downloading(_) | update::Status::Applying
            )
        {
            return;
        }
        self.update_checking = true;
        let etag = self.update_etag.clone();
        let send = self.event_sender.clone();
        let hwnd = self.hwnd.0 as isize;
        std::thread::spawn(move || {
            let result = update::check(etag).map_err(|error| error.to_string());
            let _ = send.send(Event::UpdateCheck(result));
            wake(hwnd);
        });
    }

    fn download_update(&mut self) {
        let Some(release) = self.update_release.clone() else {
            return;
        };
        if matches!(
            self.update_status,
            update::Status::Downloading(_) | update::Status::Applying
        ) {
            return;
        }
        self.update_status = update::Status::Downloading(0);
        let send = self.event_sender.clone();
        let hwnd = self.hwnd.0 as isize;
        std::thread::spawn(move || {
            let result = update::download(&release, |percent| {
                if send.send(Event::UpdateProgress(percent)).is_err() {
                    return false;
                }
                wake(hwnd);
                true
            })
            .map_err(|error| error.to_string());
            let _ = send.send(Event::UpdateStaged(result));
            wake(hwnd);
        });
    }

    fn stage_update(&mut self, staged: update::Staged) {
        self.update_status = update::Status::Applying;
        let path = self.pending.clone().or_else(|| self.path());
        let send = self.event_sender.clone();
        let hwnd = self.hwnd.0 as isize;
        std::thread::spawn(move || {
            let result = staged
                .handoff(path.as_deref())
                .map_err(|error| error.to_string());
            let _ = send.send(Event::UpdateRestart(result));
            wake(hwnd);
        });
    }

    fn invalidate(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    pub fn hovered_tooltip(&self) -> Option<(Rect, &str)> {
        if self.press.is_some() {
            return None;
        }
        let (x, y) = self.mouse;
        if let Some(menu) = &self.menu {
            let index = view::menu_hit(menu, self.width, self.height, x, y)?;
            let item = &menu.items[index];
            let row = view::menu_row(view::menu_rect(menu, self.width, self.height), index);
            return Some((row, self.menu_tooltip(item)));
        }
        self.hits
            .iter()
            .rev()
            .find(|hit| hit.rect.contains(x, y))
            .and_then(|hit| hit.tooltip.map(|text| (hit.rect, text)))
    }

    fn ready(&mut self) {
        let progress = self.shared_progress.lock().unwrap().take();
        if let Some(update) = progress
            && self.pending.is_some()
            && self.control.generation.load(Relaxed) == update.id
        {
            self.progress = update.progress;
            if self.rebuilding_chart
                && let Some(preview) = update.preview
            {
                self.preview = Some(preview);
                self.rebuild();
            }
        }
        while let Ok(event) = self.events.try_recv() {
            match event {
                Event::Drives(drives) => {
                    self.drives = drives;
                    if std::mem::take(&mut self.resume_summary) {
                        continue;
                    }
                    let path = self.start.take().or_else(|| {
                        let system = std::env::var("SystemDrive").ok();
                        self.drives
                            .iter()
                            .find(|drive| system.as_deref() == Some(drive.letter().as_str()))
                            .or_else(|| self.drives.iter().find(|drive| drive.kind == 3))
                            .map(|d| d.root.clone())
                    });
                    if let Some(path) = path {
                        self.open_root(path);
                    }
                }
                Event::Programs(programs) => self.programs = programs,
                Event::Dialog(action, choice) => self.dialog_result(action, choice),
                Event::Properties(Ok(body)) => {
                    let result = self.dialogs().properties(body);
                    self.error(result);
                }
                Event::Properties(Err(error)) | Event::FileAction(Err(error)) => {
                    self.status_override = error
                }
                Event::FileAction(Ok(Some(path))) => {
                    if self
                        .path()
                        .is_some_and(|current| current.starts_with(&path))
                        || self
                            .tree
                            .as_ref()
                            .is_some_and(|tree| tree.locate(&path).is_some())
                    {
                        self.begin_scan(path, ScanMode::Compare);
                    }
                }
                Event::FileAction(Ok(None)) => {}
                Event::UpdateCheck(result) => {
                    self.update_checking = false;
                    match result {
                        Ok(update::Check::Releases(etag, release)) => {
                            self.update_etag = etag;
                            self.update_release = release;
                            dialog::update_about(self.hwnd, self.update_release.as_ref());
                        }
                        Ok(update::Check::Unchanged) => {}
                        Err(error) => update::log_error("update check", &error),
                    }
                }
                Event::UpdateProgress(percent) => {
                    self.update_status = update::Status::Downloading(percent)
                }
                Event::UpdateStaged(Ok(staged)) => self.stage_update(staged),
                Event::UpdateStaged(Err(error)) | Event::UpdateRestart(Err(error)) => {
                    update::log_error("update", &error);
                    self.update_status = update::Status::Failed;
                }
                Event::UpdateRestart(Ok(())) => unsafe {
                    let _ = PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                },
                Event::Scanned(id, tree, drive) if id == self.control.generation.load(Relaxed) => {
                    self.pending = None;
                    self.preview = None;
                    self.rebuilding_chart = false;
                    if let Some(drive) = drive
                        && let Some(current) =
                            self.drives.iter_mut().find(|item| item.root == drive.root)
                    {
                        *current = drive;
                    }
                    let old_focus = self.path();
                    if tree.folder(0).state == State::Unreadable && self.tree.is_some() {
                        self.status_override = self
                            .t("Не удалось прочитать папку", "Unable to read folder")
                            .into();
                    } else {
                        // A later drive scan can subsume standalone folder scans.
                        self.cached.retain(|root, _| tree.locate(root).is_none());
                        self.tree = Some(tree);
                    }
                    self.focus = old_focus
                        .as_ref()
                        .and_then(|p| p.ancestors().find_map(|p| self.tree.as_ref()?.locate(p)))
                        .unwrap_or(0);
                    self.collect_changes();
                    self.local_files.clear();
                    self.request_details();
                    self.rebuild();
                    self.refresh_rows();
                }
                Event::Details(generation, id, files)
                    if generation == self.control.generation.load(Relaxed)
                        && id == self.details =>
                {
                    self.local_files = files;
                    self.rebuild();
                    if matches!(self.panel, Some(Panel::Folders | Panel::Search)) {
                        self.refresh_rows();
                    }
                }
                Event::Uninstalled(path) => {
                    let _ = self.request.send(Job::Programs);
                    if let Some(tree) = &self.tree
                        && path.starts_with(&tree.root)
                    {
                        let parent = path
                            .ancestors()
                            .skip(1)
                            .find(|p| p.starts_with(&tree.root) && p.is_dir())
                            .unwrap_or(&tree.root)
                            .to_owned();
                        self.begin_scan(parent, ScanMode::Compare);
                    }
                }
                _ => {}
            }
        }
        self.invalidate();
    }

    fn collect_changes(&mut self) {
        self.changes.clear();
        let Some(tree) = &self.tree else {
            return;
        };
        let mut record = |path: PathBuf, old: u64, now: u64| {
            let delta = i128::from(now) - i128::from(old);
            if delta != 0 {
                let name = path
                    .file_name()
                    .unwrap_or(path.as_os_str())
                    .to_string_lossy()
                    .into_owned();
                self.changes.push(Row {
                    name,
                    target: RowTarget::Change(path),
                    size: now,
                    delta: Some(delta),
                });
            }
        };
        // Consume the old sizes in one pass. Remaining paths have disappeared.
        if let Some(path) = self.comparison_root.take()
            && let Some(id) = tree.locate(&path)
        {
            for child in std::iter::once(id).chain(tree.children(id)) {
                let path = tree.path(child);
                let old = self.previous.remove(&path).unwrap_or_default();
                record(path, old, tree.folder(child).size);
            }
        }
        for (path, old) in self.previous.drain() {
            record(path, old, 0);
        }
        self.changes.sort_unstable_by_key(|row| {
            std::cmp::Reverse(row.delta.unwrap_or_default().unsigned_abs())
        });
    }

    pub fn drive(&self) -> Option<&Drive> {
        let root = &self.tree.as_ref()?.root;
        self.drives.iter().find(|drive| &drive.root == root)
    }

    fn request_details(&mut self) {
        self.details += 1;
        if let Some(path) = self.path() {
            let _ = self.request.send(Job::Details(
                self.control.generation.load(Relaxed),
                self.details,
                path,
            ));
        }
    }

    pub fn path(&self) -> Option<PathBuf> {
        Some(self.tree.as_ref()?.path(self.focus))
    }

    fn open_root(&mut self, input: PathBuf) {
        let input = std::path::absolute(&input).unwrap_or(input);
        let path = if input.is_file() {
            input.parent().unwrap_or(&input).to_owned()
        } else {
            input
        };
        let target = Location::Folder(path.clone());
        if self.location() == target {
            if self.pending.is_none() {
                self.begin_scan(path, ScanMode::Compare);
            }
        } else {
            self.visit(target);
        }
    }

    fn location(&self) -> Location {
        self.path()
            .or_else(|| self.pending.clone())
            .map_or(Location::Summary, Location::Folder)
    }

    fn visit(&mut self, target: Location) {
        let current = self.location();
        if current == target {
            return;
        }
        if let Location::Folder(path) = &target
            && let Some(tree) = &self.tree
            && let Some(id) = tree.locate(path)
            && tree.folder(id).state == State::Link
        {
            self.status_override = self
                .t(
                    "Ссылки на каталоги пропускаются",
                    "Directory links are skipped",
                )
                .into();
            return;
        }
        self.back.push(current);
        self.forward.clear();
        self.show_location(target);
    }

    fn show_location(&mut self, target: Location) {
        match target {
            Location::Folder(path) => self.navigate(path),
            Location::Summary => {
                self.cancel();
                self.status_override.clear();
                self.menu = None;
                self.park_tree();
                self.focus = 0;
                self.local_files.clear();
                self.panel = None;
                self.camera = Camera::default();
                self.rebuild();
                self.refresh_rows();
            }
        }
    }

    fn park_tree(&mut self) {
        if let Some(tree) = self.tree.take()
            && tree.folder(0).state == State::Normal
        {
            self.cached.insert(tree.root.clone(), tree);
        }
        self.changes.clear();
    }

    fn navigate(&mut self, path: PathBuf) {
        self.menu = None;
        self.local_files.clear();
        self.camera = Camera::default();
        self.status_override.clear();
        if let Some(id) = self.tree.as_ref().and_then(|tree| tree.locate(&path)) {
            if self.pending.as_ref() != Some(&path) {
                self.rebuilding_chart = false;
                self.preview = None;
            }
            self.focus = id;
            if self.pending.is_none() {
                self.request_details();
            }
            self.rebuild();
        } else if let Some((root, id)) = path.ancestors().find_map(|root| {
            let tree = self.cached.get(root)?;
            let id = tree.locate(&path)?;
            (tree.folder(id).state != State::Link).then_some((root, id))
        }) {
            self.park_tree();
            self.tree = self.cached.remove(root);
            self.focus = id;
            self.begin_scan(path, ScanMode::Resume);
        } else {
            self.park_tree();
            self.focus = 0;
            self.begin_scan(path, ScanMode::Open);
        }
        self.refresh_rows();
    }

    fn begin_scan(&mut self, path: PathBuf, mode: ScanMode) {
        self.control.paused.store(false, Relaxed);
        let generation = self.control.generation.fetch_add(1, Relaxed) + 1;
        self.status_override.clear();
        self.progress = Progress::default();
        self.preview = None;
        let compare = mode != ScanMode::Open;
        self.previous.clear();
        self.comparison_root = None;
        let mut source = ScanSource::Fresh;
        if !compare {
            self.changes.clear();
        }
        if compare
            && let Some(tree) = &self.tree
            && let Some(id) = tree.locate(&path)
        {
            self.comparison_root = Some(path.clone());
            if mode == ScanMode::Resume || (mode != ScanMode::Full && tree.indexed()) {
                source = ScanSource::Update {
                    current: Arc::clone(tree),
                    resume: mode == ScanMode::Resume,
                };
            } else if id != 0 {
                source = ScanSource::Branch(Arc::clone(tree), id);
            }
            for id in std::iter::once(id).chain(tree.children(id)) {
                self.previous.insert(tree.path(id), tree.folder(id).size);
            }
        }
        self.rebuilding_chart = self.tree.is_none()
            || mode == ScanMode::Full
            || (mode == ScanMode::Refresh && !matches!(source, ScanSource::Update { .. }));
        self.pending = Some(path.clone());
        let drive = self
            .drives
            .iter()
            .find(|drive| path.starts_with(&drive.root))
            .cloned();
        let _ = self.request.send(Job::Scan {
            id: generation,
            path,
            drive,
            preview: self.rebuilding_chart,
            source,
        });
        self.rebuild();
        self.invalidate();
    }

    fn cancel(&mut self) {
        self.control.generation.fetch_add(1, Relaxed);
        self.control.paused.store(false, Relaxed);
        self.pending = None;
        self.preview = None;
        if std::mem::take(&mut self.rebuilding_chart) {
            self.rebuild();
        }
        self.previous.clear();
        self.comparison_root = None;
        self.status_override = self.t("Сканирование отменено", "Scan cancelled").into();
    }

    fn rebuild(&mut self) {
        self.chart = Rail::new(self.width, self.height).chart;
        self.shapes.clear();
        self.labels.clear();
        self.hover_sector = None;
        self.sectors = self
            .chart_tree()
            .map(|tree| {
                let (_, _, radius) = self.camera.geometry(self.chart);
                let files = if self.rebuilding_chart {
                    &[]
                } else {
                    self.local_files.as_slice()
                };
                chart::build(tree, self.chart_focus(), files, &self.hidden, radius)
            })
            .unwrap_or_default();
    }

    pub fn chart_tree(&self) -> Option<&Tree> {
        if self.rebuilding_chart {
            self.preview.as_ref()
        } else {
            self.tree.as_deref()
        }
    }

    pub fn chart_focus(&self) -> u32 {
        if self.rebuilding_chart { 0 } else { self.focus }
    }

    pub fn is_rebuilding_chart(&self) -> bool {
        self.rebuilding_chart
    }

    pub fn scan_fraction(&self) -> Option<f32> {
        let path = self.pending.as_ref()?;
        let total = self
            .drives
            .iter()
            .find(|drive| &drive.root == path)
            .map(|drive| drive.total.saturating_sub(drive.free))
            .or_else(|| self.previous.get(path).copied())?;
        (total > 0).then(|| (self.progress.bytes as f64 / total as f64).min(0.99) as f32)
    }

    pub fn entry_path(&self, entry: Entry) -> Option<PathBuf> {
        let tree = self.chart_tree()?;
        Some(match entry {
            Entry::Folder(id) => tree.path(id),
            Entry::TopFile(index) => tree.file_path(tree.files.get(index)?),
            Entry::LocalFile(index) => tree
                .path(self.focus)
                .join(&self.local_files.get(index)?.name),
            Entry::Other => return None,
        })
    }

    pub fn entry_info(&self, entry: Entry) -> (String, u64) {
        let Some(tree) = self.chart_tree() else {
            return (String::new(), 0);
        };
        match entry {
            Entry::Folder(id) => (tree.name(id), tree.folder(id).size),
            Entry::TopFile(i) => (
                tree.files[i].name.to_string_lossy().into_owned(),
                tree.files[i].size,
            ),
            Entry::LocalFile(i) => (
                self.local_files[i].name.to_string_lossy().into_owned(),
                self.local_files[i].size,
            ),
            Entry::Other => (self.t("Другие файлы", "Other files").into(), 0),
        }
    }

    fn refresh_rows(&mut self) {
        self.list_page = 0;
        self.rows.clear();
        let (Some(panel), Some(tree)) = (self.panel, &self.tree) else {
            return;
        };
        if panel == Panel::Changes {
            self.rows = self.changes.clone();
            return;
        }
        let needle = String::from_utf16_lossy(&self.query).to_lowercase();
        let search = panel == Panel::Search;
        if search && needle.trim().is_empty() {
            return;
        }
        let mut rows = Vec::new();
        if panel == Panel::Folders || search {
            let ids: Box<dyn Iterator<Item = u32>> = if search {
                Box::new(tree.reachable(self.focus).skip(1))
            } else {
                Box::new(tree.children(self.focus))
            };
            for id in ids {
                let name = tree.name(id);
                if search && !name.to_lowercase().contains(&needle) {
                    continue;
                }
                // Resolve paths only for visible rows, even for broad searches.
                rows.push(Row {
                    target: RowTarget::Folder(id),
                    name,
                    size: tree.folder(id).size,
                    delta: None,
                });
            }
        }
        let focused_path = tree.path(self.focus);
        let mut listed = HashSet::new();
        if panel != Panel::Folders {
            for file in &tree.files {
                let name = file.name.to_string_lossy();
                if search && !name.to_lowercase().contains(&needle) {
                    continue;
                }
                let path = tree.file_path(file);
                if path.starts_with(&focused_path) {
                    if search && file.parent == self.focus {
                        listed.insert(&file.name);
                    }
                    rows.push(Row {
                        name: name.into_owned(),
                        target: RowTarget::File(path),
                        size: file.size,
                        delta: None,
                    });
                }
            }
        }
        if panel == Panel::Folders || search {
            for file in &self.local_files {
                let name = file.name.to_string_lossy();
                if search && !name.to_lowercase().contains(&needle) {
                    continue;
                }
                if search && listed.contains(&file.name) {
                    continue;
                }
                rows.push(Row {
                    name: name.into_owned(),
                    target: RowTarget::File(focused_path.join(&file.name)),
                    size: file.size,
                    delta: None,
                });
            }
        }
        rows.sort_unstable_by(|a, b| b.size.cmp(&a.size).then_with(|| a.name.cmp(&b.name)));
        self.rows = rows;
    }

    fn show_menu(&mut self, x: f32, y: f32, items: Vec<(String, Action, bool)>) {
        self.tooltip = None;
        self.menu = Some(Menu {
            x,
            y,
            items: items
                .into_iter()
                .map(|(text, action, danger)| MenuItem {
                    text,
                    action,
                    danger,
                })
                .collect(),
            hover: None,
            popup: MenuPopup::new(self.hwnd).ok(),
        });
    }

    fn menu_tooltip<'a>(&self, item: &'a MenuItem) -> &'a str {
        use Action::*;
        match &item.action {
            Theme => self.t(
                "Переключить оформление окна",
                "Switch the window appearance",
            ),
            Color => self.t(
                "Изменить раскраску секторов диаграммы",
                "Change how chart sectors are colored",
            ),
            Folders => self.t(
                "Открыть список папок и файлов",
                "Open the list of folders and files",
            ),
            Changes => self.t(
                "Показать изменения размеров после сканирования",
                "Show size changes after scanning",
            ),
            Export => self.t(
                "Сохранить результаты сканирования в CSV",
                "Save scan results to a CSV file",
            ),
            ExplorerIntegration => self.t(
                "Включить или отключить команду Scanner RS в Проводнике",
                "Add or remove the Scanner RS command in Explorer",
            ),
            Pause => self.t(
                "Приостановить или продолжить текущий обход",
                "Pause or resume the current scan",
            ),
            Cancel => self.t("Остановить текущее сканирование", "Stop the current scan"),
            Enter(_) => self.t(
                "Показать содержимое папки на диаграмме",
                "Show this folder’s contents in the chart",
            ),
            ToggleHidden(_) => self.t(
                "Изменить видимость содержимого папки на диаграмме",
                "Toggle this folder’s contents in the chart",
            ),
            Rescan(_) => self.t(
                "Просканировать папку и сравнить размеры",
                "Rescan this folder and compare sizes",
            ),
            Open(_) => self.t("Открыть объект в Windows", "Open this item in Windows"),
            Reveal(_) => self.t(
                "Открыть расположение объекта в Проводнике",
                "Open this item’s location in Explorer",
            ),
            Copy(_) => self.t(
                "Скопировать полный путь в буфер обмена",
                "Copy the full path to the clipboard",
            ),
            Properties(_) => self.t(
                "Открыть окно свойств Windows для объекта",
                "Open Windows properties for this item",
            ),
            Uninstall(_) => self.t(
                "Запустить удаление выбранной программы",
                "Start uninstalling the selected program",
            ),
            Recycle(_) => self.t(
                "Отправить объект в корзину после подтверждения",
                "Send this item to the Recycle Bin after confirmation",
            ),
            Delete(_) => self.t(
                "Безвозвратно удалить объект после подтверждения",
                "Permanently delete this item after confirmation",
            ),
            ToggleSummary(_) => self.t(
                "Изменить видимость диска в общем обзоре",
                "Toggle this drive’s visibility in the overview",
            ),
            Drive(_) => self.t(
                "Показать результаты диска или начать сканирование",
                "Show drive results or start a scan",
            ),
            Bin => self.t(
                "Показать содержимое корзины в Проводнике",
                "Show the Recycle Bin contents in Explorer",
            ),
            EmptyBin => self.t(
                "Безвозвратно удалить содержимое корзины после подтверждения",
                "Permanently delete the Recycle Bin contents after confirmation",
            ),
            _ => &item.text,
        }
    }

    fn close_menu(&mut self) {
        if self.menu.take().is_some() {
            self.tooltip = None;
            self.invalidate();
        }
    }

    fn close_popup_panel(&mut self) -> bool {
        if !matches!(
            self.panel,
            Some(Panel::Files | Panel::Folders | Panel::Changes)
        ) {
            return false;
        }
        self.panel = None;
        self.refresh_rows();
        self.tooltip = None;
        self.invalidate();
        true
    }

    fn click_outside_popup(&mut self, x: f32, y: f32) -> bool {
        let had_menu = self.menu.is_some();
        if let Some(menu) = &self.menu {
            if view::menu_rect(menu, self.width, self.height).contains(x, y) {
                return false;
            }
            self.close_menu();
        }
        let closed_panel =
            !view::panel_rect(self.width, self.height).contains(x, y) && self.close_popup_panel();
        had_menu || closed_panel
    }

    pub fn drive_excluded(&self, index: usize) -> bool {
        self.drives
            .get(index)
            .is_some_and(|drive| self.excluded.contains(&drive.root))
    }

    pub fn contents_hidden(&self, path: &Path) -> bool {
        self.hidden.contains(path)
    }

    fn context(&mut self, path: PathBuf, x: f32, y: f32) {
        use Action::*;
        let folder = self
            .tree
            .as_ref()
            .and_then(|t| t.locate(&path).map(|id| t.folder(id)));
        let regular = folder.is_some_and(|item| item.state != State::Link);
        let mut items = Vec::new();
        if regular {
            let toggle = if self.contents_hidden(&path) {
                self.t("Показать содержимое", "Show contents")
            } else {
                self.t("Скрыть содержимое", "Hide contents")
            };
            items.extend([
                (
                    self.t("Открыть на диаграмме", "Open in chart").into(),
                    Enter(path.clone()),
                    false,
                ),
                (toggle.into(), ToggleHidden(path.clone()), false),
                (
                    self.t("Пересканировать", "Rescan").into(),
                    Rescan(path.clone()),
                    false,
                ),
            ]);
        }
        items.extend([
            (self.t("Открыть", "Open").into(), Open(path.clone()), false),
            (
                self.t("Показать в Проводнике", "Show in Explorer").into(),
                Reveal(path.clone()),
                false,
            ),
            (
                self.t("Копировать путь", "Copy path").into(),
                Copy(path.clone()),
                false,
            ),
            (
                self.t("Свойства", "Properties").into(),
                Properties(path.clone()),
                false,
            ),
        ]);
        if regular || folder.is_none() {
            let selected = if regular {
                &path
            } else {
                path.parent().unwrap_or(&path)
            };
            for id in programs::matches(&self.programs, selected)
                .into_iter()
                .take(6)
            {
                items.push((
                    format!(
                        "{} {}",
                        self.t("Деинсталлировать", "Uninstall"),
                        self.programs[id].name
                    ),
                    Uninstall(Box::new(self.programs[id].clone())),
                    true,
                ));
            }
        }
        if self.can_delete(&path) {
            items.push((
                self.t("Переместить в корзину", "Move to Recycle Bin")
                    .into(),
                Recycle(path.clone()),
                true,
            ));
            items.push((
                self.t("Удалить навсегда", "Delete permanently").into(),
                Delete(path),
                true,
            ));
        }
        self.show_menu(x, y, items);
    }

    fn settings(&mut self) {
        use Action::*;
        let theme = if self.light {
            self.t("Тёмная тема", "Dark theme")
        } else {
            self.t("Светлая тема", "Light theme")
        };
        let palette = if self.by_type {
            self.t("Цвет по папкам", "Color by folder")
        } else {
            self.t("Цвет по типам файлов", "Color by file type")
        };
        let mut options = vec![
            (theme.into(), Theme, false),
            (palette.into(), Color, false),
            (
                self.t("Папки и файлы", "Folders and files").into(),
                Folders,
                false,
            ),
            (self.t("Что выросло?", "What grew?").into(), Changes, false),
            (self.t("Экспорт CSV…", "Export CSV…").into(), Export, false),
            (
                self.t("Меню Проводника", "Explorer context menu").into(),
                ExplorerIntegration,
                false,
            ),
        ];
        if self.pending.is_some() {
            let label = if self.control.paused.load(Relaxed) {
                self.t("Продолжить обход", "Resume scan")
            } else {
                self.t("Пауза обхода", "Pause scan")
            };
            options.push((label.into(), Pause, false));
            options.push((
                self.t("Отменить сканирование", "Cancel scan").into(),
                Cancel,
                false,
            ));
        }
        self.show_menu(self.width - 300.0, 42.0, options);
    }

    fn zoom(&mut self, factor: f32, anchor: (f32, f32)) {
        self.camera.scale_at(factor, anchor.0, anchor.1, self.chart);
        self.rebuild();
    }

    fn set_panel(&mut self, panel: Panel) {
        self.panel = (self.panel != Some(panel)).then_some(panel);
        self.refresh_rows();
    }

    fn error<T>(&mut self, result: Result<T>) {
        if let Err(error) = result {
            self.status_override = error.to_string();
            self.invalidate();
        }
    }

    fn can_delete(&self, path: &Path) -> bool {
        path.parent().is_some()
            && self
                .tree
                .as_ref()
                .is_some_and(|tree| path != tree.root && path.starts_with(&tree.root))
    }

    fn ask_delete(&mut self, path: PathBuf, recycle: bool) {
        if !self.can_delete(&path) {
            return;
        }
        let title = if recycle {
            self.t("Переместить в корзину?", "Move to Recycle Bin?")
        } else {
            self.t("Удалить безвозвратно?", "Delete permanently?")
        };
        let body = path.display().to_string();
        let verb = if recycle {
            self.t("В корзину", "Move to bin")
        } else {
            self.t("Удалить", "Delete")
        };
        let result = self.dialogs().confirm(
            title,
            body,
            verb,
            true,
            self.reply(DialogAction::Delete(path, recycle)),
        );
        self.error(result);
    }

    fn ask_uninstall(&mut self, program: Box<programs::Program>) {
        let question = format!(
            "{}\n{}\n{}\n\n\"{}\" {}",
            program.name,
            program.publisher,
            program.location.display(),
            program.command.exe.display(),
            program.command.arguments
        );
        let result = self.dialogs().confirm(
            self.t("Запустить деинсталлятор?", "Start uninstaller?"),
            question,
            self.t("Запустить", "Start"),
            true,
            self.reply(DialogAction::Uninstall(program)),
        );
        self.error(result);
    }

    fn uninstall(&mut self, program: &programs::Program) {
        match shell::uninstall(self.hwnd, &program.command) {
            Ok(Some(process)) => {
                let address = self.hwnd.0 as isize;
                let handle = process.0 as isize;
                let location = program.location.clone();
                let send = self.event_sender.clone();
                std::thread::spawn(move || {
                    let process = HANDLE(handle as *mut _);
                    unsafe {
                        WaitForSingleObject(process, INFINITE);
                        let _ = CloseHandle(process);
                    }
                    let _ = send.send(Event::Uninstalled(location));
                    wake(address);
                });
            }
            Ok(None) => {
                self.status_override = self
                    .t(
                        "Деинсталлятор запущен. Обновите папку после завершения.",
                        "Uninstaller started. Refresh the folder when it finishes.",
                    )
                    .into()
            }
            Err(error) => self.error::<()>(Err(error)),
        }
    }

    fn browse(&mut self, save: bool) {
        let path = self.path();
        let action = if save {
            let Some(path) = path.clone() else { return };
            DialogAction::Export(path)
        } else {
            DialogAction::Pick
        };
        let result = self.dialogs().browse(
            path.or_else(|| self.pending.clone())
                .or_else(|| std::env::var_os("USERPROFILE").map(PathBuf::from))
                .or_else(|| self.drives.first().map(|drive| drive.root.clone()))
                .unwrap_or_else(|| PathBuf::from(r"C:\")),
            self.drives.iter().map(|drive| drive.root.clone()).collect(),
            save,
            self.reply(action),
        );
        self.error(result);
    }

    fn export(&mut self, source: PathBuf, destination: PathBuf, overwrite: bool) {
        let Some(tree) = &self.tree else {
            return;
        };
        let Some(focus) = tree.locate(&source) else {
            self.status_override = self
                .t(
                    "Результат сканирования изменился. Откройте экспорт заново.",
                    "The scan result changed. Open export again.",
                )
                .into();
            return;
        };
        let result = (|| -> std::io::Result<()> {
            use std::io::Write;
            let parent = destination
                .parent()
                .ok_or_else(|| std::io::Error::other("Missing directory"))?;
            let mut file = tempfile::NamedTempFile::new_in(parent)?;
            let mut writer = std::io::BufWriter::new(file.as_file_mut());
            writer.write_all(&[0xef, 0xbb, 0xbf])?;
            writeln!(writer, "Path,Bytes,Files")?;
            for id in tree.reachable(focus) {
                let path = tree.path(id).to_string_lossy().replace('"', "\"\"");
                let node = tree.folder(id);
                writeln!(writer, "\"{path}\",{},{}", node.size, node.files)?;
            }
            writer.flush()?;
            drop(writer);
            if overwrite {
                file.persist(destination)?;
            } else {
                file.persist_noclobber(destination)?;
            }
            Ok(())
        })();
        if let Err(error) = result {
            self.status_override = error.to_string();
        } else {
            self.status_override = self.t("CSV сохранён", "CSV saved").into();
        }
    }

    fn dialog_result(&mut self, action: DialogAction, choice: dialog::Choice) {
        use dialog::Choice;
        match (action, choice) {
            (DialogAction::Pick, Choice::Folder(path)) => self.open_root(path),
            (DialogAction::Export(source), Choice::Save(path, overwrite)) => {
                self.export(source, path, overwrite)
            }
            (DialogAction::Delete(path, recycle), Choice::Confirmed) if self.can_delete(&path) => {
                let failed = self.t("Не удалось удалить объект", "Unable to delete the item");
                self.file_action(move || {
                    if shell::delete(&path, recycle).map_err(|error| error.to_string())? {
                        Ok(path.parent().map(Path::to_owned))
                    } else {
                        Err(failed.into())
                    }
                });
            }
            (DialogAction::EmptyBin, Choice::Confirmed) => {
                let root = self.tree.as_ref().map(|tree| tree.root.clone());
                self.file_action(move || {
                    shell::empty_bin()
                        .map(|()| root)
                        .map_err(|error| error.to_string())
                });
            }
            (DialogAction::Uninstall(program), Choice::Confirmed) => self.uninstall(&program),
            _ => {}
        }
    }

    fn file_action(
        &self,
        action: impl FnOnce() -> std::result::Result<Option<PathBuf>, String> + Send + 'static,
    ) {
        let send = self.event_sender.clone();
        let hwnd = self.hwnd.0 as isize;
        std::thread::spawn(move || {
            let result = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok() };
            let result = match result {
                Ok(()) => {
                    let result = action();
                    unsafe {
                        CoUninitialize();
                    }
                    result
                }
                Err(error) => Err(error.to_string()),
            };
            let _ = send.send(Event::FileAction(result));
            wake(hwnd);
        });
    }

    fn properties(&self, path: PathBuf) {
        let send = self.event_sender.clone();
        let hwnd = self.hwnd.0 as isize;
        let ru = self.ru;
        let scanned_size = self
            .tree
            .as_ref()
            .and_then(|tree| tree.locate(&path).map(|id| tree.folder(id).size));
        std::thread::spawn(move || {
            let result =
                shell::properties(&path, scanned_size, ru).map_err(|error| error.to_string());
            let _ = send.send(Event::Properties(result));
            wake(hwnd);
        });
    }

    fn act(&mut self, action: Action) {
        use Action::*;
        match action {
            Back => {
                if let Some(target) = self.back.pop() {
                    self.forward.push(self.location());
                    self.show_location(target);
                }
            }
            Forward => {
                if let Some(target) = self.forward.pop() {
                    self.back.push(self.location());
                    self.show_location(target);
                }
            }
            Up => {
                if let Some(path) = self.path().and_then(|p| p.parent().map(Path::to_owned)) {
                    self.visit(Location::Folder(path));
                }
            }
            Refresh => {
                if let Some(path) = self.path().or_else(|| self.pending.clone()) {
                    self.camera = Camera::default();
                    self.begin_scan(path, ScanMode::Refresh);
                }
            }
            Pick => self.browse(false),
            Search => {
                self.search = true;
                self.panel = Some(Panel::Search);
                self.refresh_rows();
            }
            Summary => self.visit(Location::Summary),
            Drive(index) => {
                if let Some(drive) = self.drives.get(index) {
                    self.open_root(drive.root.clone());
                }
            }
            Programs => self.error(shell::launch(
                self.hwnd,
                "open",
                Path::new("control.exe"),
                "/name Microsoft.ProgramsAndFeatures",
                false,
            )),
            Bin => self.error(shell::launch(
                self.hwnd,
                "open",
                Path::new("explorer.exe"),
                "shell:RecycleBinFolder",
                false,
            )),
            EmptyBin => {
                let result = self.dialogs().confirm(
                    self.t("Очистить корзину?", "Empty Recycle Bin?"),
                    self.t(
                        "Все объекты в корзине будут удалены безвозвратно.",
                        "All items in the Recycle Bin will be permanently deleted.",
                    )
                    .into(),
                    self.t("Очистить", "Empty"),
                    true,
                    self.reply(DialogAction::EmptyBin),
                );
                self.error(result);
            }
            Settings => self.settings(),
            About => {
                let result = self.dialogs().about(self.update_release.as_ref());
                self.error(result);
            }
            Update => self.download_update(),
            Min => unsafe {
                let _ = ShowWindow(self.hwnd, SW_MINIMIZE);
            },
            Max => unsafe {
                let _ = ShowWindow(
                    self.hwnd,
                    if IsZoomed(self.hwnd).as_bool() {
                        SW_RESTORE
                    } else {
                        SW_MAXIMIZE
                    },
                );
                self.resize();
            },
            Close => unsafe {
                let _ = PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            },
            Minus | Plus => {
                let (x, y, _) = self.camera.geometry(self.chart);
                self.zoom(if matches!(action, Plus) { 1.25 } else { 0.8 }, (x, y));
            }
            Fit => {
                self.camera = Camera::default();
                self.rebuild();
            }
            TogglePanel => self.set_panel(Panel::Files),
            Folders => self.set_panel(Panel::Folders),
            Page(delta) => {
                let last = self.rows.len().saturating_sub(1) / view::page_size(self.height);
                self.list_page = self
                    .list_page
                    .saturating_add_signed(delta as isize)
                    .min(last);
            }
            Enter(path) => self.visit(Location::Folder(path)),
            ToggleHidden(path) => {
                if !self.hidden.remove(&path) {
                    self.hidden.insert(path);
                }
                self.rebuild();
            }
            Rescan(path) => self.begin_scan(path, ScanMode::Compare),
            Open(path) => self.error(shell::launch(self.hwnd, "open", &path, "", false)),
            Reveal(path) => self.error(shell::reveal(self.hwnd, &path)),
            Copy(path) => match shell::copy(self.hwnd, &path) {
                Ok(()) => self.status_override = self.t("Путь скопирован", "Path copied").into(),
                Err(err) => self.error::<()>(Err(err)),
            },
            Properties(path) => self.properties(path),
            Recycle(path) => self.ask_delete(path, true),
            Delete(path) => self.ask_delete(path, false),
            Uninstall(program) => self.ask_uninstall(program),
            ToggleSummary(index) => {
                if let Some(drive) = self.drives.get(index)
                    && !self.excluded.remove(&drive.root)
                {
                    self.excluded.insert(drive.root.clone());
                }
            }
            Pause if self.pending.is_some() => {
                self.control.paused.fetch_xor(true, Relaxed);
            }
            Cancel if self.pending.is_some() => self.cancel(),
            Theme => {
                self.light = !self.light;
                view::save_theme(self.light);
                dialog::theme_changed(self.hwnd, self.light);
            }
            Color => {
                self.by_type = !self.by_type;
                self.rebuild();
            }
            Export => self.browse(true),
            Changes => self.set_panel(Panel::Changes),
            ExplorerIntegration => match shell::toggle_explorer() {
                Ok(enabled) => {
                    self.status_override = if enabled {
                        self.t(
                            "Scanner RS добавлен в меню Проводника",
                            "Scanner RS added to Explorer",
                        )
                    } else {
                        self.t("Команда удалена из Проводника", "Explorer command removed")
                    }
                    .into()
                }
                Err(err) => self.error::<()>(Err(err)),
            },
            _ => {}
        }
        self.invalidate();
    }

    fn point(&self, value: LPARAM) -> (f32, f32) {
        let scale = 96.0 / self.dpi as f32;
        (
            (value.0 as i16) as f32 * scale,
            ((value.0 >> 16) as i16) as f32 * scale,
        )
    }

    fn left(&mut self, x: f32, y: f32) {
        if let Some(menu) = &self.menu {
            if let Some(index) = view::menu_hit(menu, self.width, self.height, x, y) {
                let action = menu.items[index].action.clone();
                self.close_menu();
                self.act(action);
            } else {
                self.click_outside_popup(x, y);
            }
            return;
        }
        if let Some(hit) = self.hits.iter().rev().find(|hit| hit.rect.contains(x, y)) {
            let action = hit.action.clone();
            if !matches!(action, Action::Search) {
                self.search = false;
            }
            self.act(action);
            return;
        }
        self.search = false;
        if self.rebuilding_chart {
            self.invalidate();
            return;
        }
        if let Some(index) = self.camera.locate(&self.sectors, self.chart, x, y) {
            let entry = self.sectors[index].entry;
            if let Some(path) = self.entry_path(entry) {
                if matches!(entry, Entry::Folder(_)) {
                    self.act(Action::Enter(path));
                } else {
                    self.context(path, x, y);
                }
            } else {
                self.set_panel(Panel::Folders);
            }
        } else if self.chart.contains(x, y) {
            let (cx, cy, radius) = self.camera.geometry(self.chart);
            if (cx - x).hypot(cy - y) < radius * chart::CENTER && self.focus != 0 {
                self.act(Action::Up);
            }
        }
        self.invalidate();
    }

    fn right(&mut self, x: f32, y: f32) {
        use Action::*;
        self.mouse = (x, y);
        if self.click_outside_popup(x, y) || self.menu.is_some() {
            self.invalidate();
            return;
        }
        if let Some(hit) = self.hits.iter().rev().find(|hit| hit.rect.contains(x, y)) {
            match &hit.action {
                Drive(index) => {
                    let label = if self.drive_excluded(*index) {
                        self.t("Включить в обзор", "Include in overview")
                    } else {
                        self.t("Исключить из обзора", "Exclude from overview")
                    };
                    self.show_menu(
                        x,
                        y,
                        vec![
                            (label.into(), ToggleSummary(*index), false),
                            (
                                self.t("Открыть или обновить диск", "Open or refresh drive")
                                    .into(),
                                Drive(*index),
                                false,
                            ),
                        ],
                    );
                }
                Open(path) | Enter(path) => self.context(path.clone(), x, y),
                Bin => self.show_menu(
                    x,
                    y,
                    vec![
                        (
                            self.t("Открыть корзину", "Open Recycle Bin").into(),
                            Bin,
                            false,
                        ),
                        (
                            self.t("Очистить корзину…", "Empty Recycle Bin…").into(),
                            EmptyBin,
                            true,
                        ),
                    ],
                ),
                _ => {}
            }
        } else if self.rebuilding_chart {
            return;
        } else if let Some(index) = self.camera.locate(&self.sectors, self.chart, x, y) {
            if let Some(path) = self.entry_path(self.sectors[index].entry) {
                self.context(path, x, y);
            }
        } else if self.chart.contains(x, y)
            && let Some(path) = self.path()
        {
            self.context(path, x, y);
        }
        self.invalidate();
    }

    fn key(&mut self, key: u16) -> bool {
        let ctrl = unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0;
        let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;
        if ctrl && key == VK_F5.0 {
            if let Some(path) = self.path().or_else(|| self.pending.clone()) {
                self.camera = Camera::default();
                self.begin_scan(path, ScanMode::Full);
            }
            return true;
        }
        if key == VK_F1.0 {
            self.act(Action::About);
            return true;
        }
        if ctrl && key == b'F' as u16 {
            self.act(Action::Search);
            return true;
        }
        if ctrl && key == b'O' as u16 {
            self.act(Action::Pick);
            return true;
        }
        if let Some(menu) = &mut self.menu {
            self.tooltip = None;
            if key == VK_ESCAPE.0 {
                self.menu = None;
            } else if key == VK_DOWN.0 {
                menu.hover = Some(menu.hover.map_or(0, |i| (i + 1) % menu.items.len()));
            } else if key == VK_UP.0 {
                menu.hover = Some(menu.hover.map_or(menu.items.len() - 1, |i| {
                    (i + menu.items.len() - 1) % menu.items.len()
                }));
            } else if key == VK_RETURN.0
                && let Some(i) = menu.hover
            {
                let action = menu.items[i].action.clone();
                self.menu = None;
                self.act(action);
            }
            self.invalidate();
            return true;
        }
        if self.search && key == VK_BACK.0 {
            if self
                .query
                .pop()
                .is_some_and(|unit| (0xdc00..=0xdfff).contains(&unit))
                && self
                    .query
                    .last()
                    .is_some_and(|unit| (0xd800..=0xdbff).contains(unit))
            {
                self.query.pop();
            }
            self.delay_search();
            return true;
        }
        if self.search && ctrl && key == b'A' as u16 {
            self.query.clear();
            self.delay_search();
            return true;
        }
        if self.search && key == VK_RETURN.0 {
            self.refresh_rows();
            if let Some(row) = self.rows.first()
                && let Some(tree) = &self.tree
            {
                let action = row.action(tree);
                self.search = false;
                self.act(action);
            }
            return true;
        }
        let action = match key {
            k if k == VK_F5.0 => Action::Refresh,
            k if k == VK_ESCAPE.0 => {
                if self.search || self.panel.is_some() {
                    self.search = false;
                    self.panel = None;
                    self.invalidate();
                    return true;
                }
                Action::Cancel
            }
            _ if self.search => return false,
            k if k == VK_BACK.0 => Action::Up,
            k if k == VK_OEM_PLUS.0 || k == VK_ADD.0 => Action::Plus,
            k if k == VK_OEM_MINUS.0 || k == VK_SUBTRACT.0 => Action::Minus,
            k if k == b'0' as u16 => Action::Fit,
            k if k == VK_DELETE.0 => {
                let Some(path) = self
                    .hover_sector
                    .and_then(|id| self.entry_path(self.sectors[id].entry))
                else {
                    return true;
                };
                if shift {
                    Action::Delete(path)
                } else {
                    Action::Recycle(path)
                }
            }
            _ => return false,
        };
        self.act(action);
        true
    }

    fn delay_search(&self) {
        unsafe {
            SetTimer(Some(self.hwnd), SEARCH_DELAY, 140, None);
        }
        self.invalidate();
    }

    fn resize(&mut self) {
        unsafe {
            let mut client = RECT::default();
            let _ = GetClientRect(self.hwnd, &mut client);
            self.dpi = GetDpiForWindow(self.hwnd).max(96);
            let inverse = 96.0 / self.dpi as f32;
            self.width = client.right as f32 * inverse;
            self.height = client.bottom as f32 * inverse;
            if let Some(gfx) = &self.gfx
                && gfx
                    .resize(
                        client.right.max(1) as u32,
                        client.bottom.max(1) as u32,
                        self.dpi,
                    )
                    .is_err()
            {
                self.gfx = None;
            }
        }
        self.camera.clamp(self.chart);
        self.rebuild();
        self.invalidate();
    }

    fn paint(&mut self) {
        let mut ps = PAINTSTRUCT::default();
        unsafe {
            BeginPaint(self.hwnd, &mut ps);
        }
        let scale = self.dpi as f32 / 96.0;
        if self.gfx.is_none() {
            self.gfx = Graphics::new(
                self.hwnd,
                (self.width * scale) as u32,
                (self.height * scale) as u32,
                self.dpi,
            )
            .ok();
        }
        if let Some(mut gfx) = self.gfx.take() {
            if view::paint(self, &mut gfx).is_ok() {
                self.gfx = Some(gfx);
                if let Some((folder, recovered)) = self.update_startup.take() {
                    update::window_open(folder, recovered);
                }
            } else {
                self.shapes.clear();
                self.labels.clear();
            }
        }
        unsafe {
            let _ = EndPaint(self.hwnd, &ps);
        }
        if let Some(menu) = &self.menu
            && let Some(popup) = &menu.popup
        {
            popup.update(self, menu);
        }
    }

    fn nonclient(&self, l: LPARAM) -> LRESULT {
        let scale = self.dpi as f32 / 96.0;
        let mut point = POINT {
            x: l.0 as i16 as i32,
            y: (l.0 >> 16) as i16 as i32,
        };
        unsafe {
            let _ = ScreenToClient(self.hwnd, &mut point);
        }
        let (x, y) = (point.x as f32 / scale, point.y as f32 / scale);
        if self
            .menu
            .as_ref()
            .is_some_and(|menu| view::menu_rect(menu, self.width, self.height).contains(x, y))
        {
            return LRESULT(HTCLIENT as isize);
        }
        if !unsafe { IsZoomed(self.hwnd) }.as_bool() {
            let (left, right, top, bottom) = (
                x < 6.0,
                x > self.width - 6.0,
                y < 5.0,
                y > self.height - 6.0,
            );
            let edge = match (left, right, top, bottom) {
                (true, _, true, _) => HTTOPLEFT,
                (_, true, true, _) => HTTOPRIGHT,
                (true, _, _, true) => HTBOTTOMLEFT,
                (_, true, _, true) => HTBOTTOMRIGHT,
                (true, _, _, _) => HTLEFT,
                (_, true, _, _) => HTRIGHT,
                (_, _, true, _) => HTTOP,
                (_, _, _, true) => HTBOTTOM,
                _ => HTCLIENT,
            };
            if edge != HTCLIENT {
                return LRESULT(edge as isize);
            }
        }
        LRESULT(if y < 41.0 && x < view::title_controls_start(self) {
            HTCAPTION
        } else {
            HTCLIENT
        } as isize)
    }
}

impl Drop for App {
    fn drop(&mut self) {
        self.control.generation.fetch_add(1, Relaxed);
        self.control.paused.store(false, Relaxed);
    }
}

pub struct Rail {
    pub width: f32,
    pub chart: Rect,
}

impl Rail {
    pub fn new(width: f32, height: f32) -> Self {
        let left = (width * 0.182).clamp(154.0, 230.0);
        Self {
            width: left,
            chart: Rect::new(left + 8.0, 92.0, width - left - 16.0, height - 146.0),
        }
    }
}

pub(crate) fn configure_window_frame(hwnd: HWND) {
    let corners = DWMWCP_DONOTROUND;
    let border = DWMWA_COLOR_NONE;
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&corners as *const DWM_WINDOW_CORNER_PREFERENCE).cast(),
            size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            (&border as *const u32).cast(),
            size_of::<u32>() as u32,
        );
    }
    extend_window_frame(hwnd);
}

pub(crate) fn extend_window_frame(hwnd: HWND) {
    // Keep a DWM frame for the shadow when WM_NCCALCSIZE removes the standard frame.
    let margins = MARGINS {
        cyBottomHeight: 1,
        ..Default::default()
    };
    unsafe {
        let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);
    }
}

unsafe extern "system" fn menu_procedure(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_NCCALCSIZE => LRESULT(0),
        WM_ERASEBKGND => LRESULT(1),
        // Keep mouse tracking and clicks in the owner, which also handles keyboard input.
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_DWMCOMPOSITIONCHANGED => {
            extend_window_frame(hwnd);
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            unsafe { BeginPaint(hwnd, &mut ps) };
            APP.with(|app| {
                if let Ok(state) = app.try_borrow()
                    && let Some(app) = state.as_ref()
                    && let Some(menu) = &app.menu
                    && let Some(popup) = &menu.popup
                    && popup.hwnd == hwnd
                {
                    popup.paint(app, menu);
                }
            });
            unsafe {
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, w, l) },
    }
}

unsafe extern "system" fn procedure(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if msg == WM_NCCALCSIZE {
        if w.0 != 0 && unsafe { IsZoomed(hwnd) }.as_bool() {
            unsafe {
                let args = &mut *(l.0 as *mut NCCALCSIZE_PARAMS);
                let mut mi = MONITORINFO {
                    cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                if GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut mi)
                    .as_bool()
                {
                    args.rgrc[0] = mi.rcWork;
                }
            }
        }
        return LRESULT(0);
    }
    if msg == WM_DWMCOMPOSITIONCHANGED {
        extend_window_frame(hwnd);
    }
    if msg == WM_NCACTIVATE && !unsafe { IsIconic(hwnd) }.as_bool() {
        // Keep default activation handling without repainting the custom frame.
        return unsafe { DefWindowProcW(hwnd, msg, w, LPARAM(-1)) };
    }
    if msg == WM_ERASEBKGND {
        return LRESULT(1);
    }
    if msg == WM_DESTROY {
        unsafe {
            PostQuitMessage(0);
        }
        return LRESULT(0);
    }
    let handled = APP.with(|app| {
        let Ok(mut state) = app.try_borrow_mut() else {
            if msg == WORK_READY {
                DEFERRED_READY.set(true);
            }
            return None;
        };
        let app = state.as_mut()?;
        Some(match msg {
            BEGIN => {
                let _ = app.request.send(Job::Drives);
                let _ = app.request.send(Job::Programs);
                if update::enabled() {
                    unsafe {
                        SetTimer(Some(hwnd), UPDATE_TIMER, update::HOURLY_MS, None);
                    }
                    app.check_updates();
                }
                LRESULT(0)
            }
            WORK_READY => {
                app.ready();
                LRESULT(0)
            }
            WM_NCHITTEST => app.nonclient(l),
            WM_MOVE if app.menu.is_some() => {
                app.invalidate();
                return None;
            }
            WM_SIZE => {
                if w.0 != SIZE_MINIMIZED as usize {
                    app.resize();
                }
                LRESULT(0)
            }
            WM_DPICHANGED => {
                let suggested = unsafe { *(l.0 as *const RECT) };
                unsafe {
                    let _ = SetWindowPos(
                        hwnd,
                        None,
                        suggested.left,
                        suggested.top,
                        suggested.right - suggested.left,
                        suggested.bottom - suggested.top,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
                app.resize();
                LRESULT(0)
            }
            WM_GETMINMAXINFO => {
                let dimensions = unsafe { &mut *(l.0 as *mut MINMAXINFO) };
                dimensions.ptMinTrackSize = POINT {
                    x: 620 * app.dpi as i32 / 96,
                    y: 440 * app.dpi as i32 / 96,
                };
                LRESULT(0)
            }
            WM_PAINT => {
                app.paint();
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                if app.tooltip.take().is_some() {
                    app.invalidate();
                }
                let (x, y) = app.point(l);
                app.mouse = (x, y);
                if app.click_outside_popup(x, y) {
                    return Some(LRESULT(0));
                }
                app.press = Some((x, y));
                app.dragged = false;
                unsafe {
                    SetCapture(hwnd);
                }
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                if app.press.take().is_some() {
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                    if !app.dragged {
                        let (x, y) = app.point(l);
                        app.left(x, y);
                    }
                }
                LRESULT(0)
            }
            WM_CAPTURECHANGED => {
                app.press = None;
                LRESULT(0)
            }
            WM_RBUTTONUP => {
                app.tooltip = None;
                let (x, y) = app.point(l);
                app.right(x, y);
                LRESULT(0)
            }
            WM_MBUTTONDOWN => {
                let (x, y) = app.point(l);
                app.click_outside_popup(x, y);
                return None;
            }
            WM_NCLBUTTONDOWN | WM_NCRBUTTONDOWN | WM_NCMBUTTONDOWN => {
                app.close_menu();
                app.close_popup_panel();
                return None;
            }
            WM_ACTIVATE if (w.0 & 0xffff) == WA_INACTIVE as usize => {
                app.close_menu();
                app.close_popup_panel();
                return None;
            }
            WM_XBUTTONUP | WM_NCXBUTTONUP => {
                if msg == WM_NCXBUTTONUP {
                    let closed_panel = app.close_popup_panel();
                    if closed_panel || app.menu.is_some() {
                        app.close_menu();
                        return Some(LRESULT(1));
                    }
                }
                if msg == WM_XBUTTONUP {
                    let (x, y) = app.point(l);
                    if app.click_outside_popup(x, y) {
                        return Some(LRESULT(1));
                    }
                }
                let action = match (w.0 >> 16) as u16 {
                    XBUTTON1 => Action::Back,
                    XBUTTON2 => Action::Forward,
                    _ => return None,
                };
                app.act(action);
                LRESULT(1)
            }
            WM_MOUSEMOVE => {
                let (x, y) = app.point(l);
                if let Some((px, py)) = app.press {
                    let on_control = app.hits.iter().any(|hit| hit.rect.contains(px, py));
                    if app.menu.is_none()
                        && !on_control
                        && app.camera.zoom > 1.0
                        && app.chart.contains(px, py)
                        && (app.dragged || (x - px).hypot(y - py) > 4.0)
                    {
                        app.dragged = true;
                        app.camera.pan.0 += x - app.mouse.0;
                        app.camera.pan.1 += y - app.mouse.1;
                        app.camera.clamp(app.chart);
                        app.shapes.clear();
                        app.labels.clear();
                    }
                }
                if let Some(menu) = &mut app.menu {
                    menu.hover = view::menu_hit(menu, app.width, app.height, x, y);
                }
                app.hover_sector = if !app.rebuilding_chart
                    && app.menu.is_none()
                    && !app.hits.iter().any(|hit| hit.rect.contains(x, y))
                {
                    app.camera.locate(&app.sectors, app.chart, x, y)
                } else {
                    None
                };
                if app.mouse != (x, y) {
                    app.mouse = (x, y);
                    app.invalidate();
                }
                let target = app.hovered_tooltip().map(|(rect, _)| rect);
                if app.tooltip != target {
                    app.tooltip = None;
                }
                unsafe {
                    let _ = TrackMouseEvent(&mut TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: if target.is_some() && app.tooltip.is_none() {
                            TME_LEAVE | TME_HOVER
                        } else {
                            TME_LEAVE
                        },
                        hwndTrack: hwnd,
                        dwHoverTime: 500,
                    });
                }
                LRESULT(0)
            }
            WM_MOUSEHOVER => {
                app.mouse = app.point(l);
                app.tooltip = app.hovered_tooltip().map(|(rect, _)| rect);
                app.invalidate();
                LRESULT(0)
            }
            WM_MOUSELEAVE => {
                app.mouse = (-1.0, -1.0);
                app.tooltip = None;
                app.hover_sector = None;
                if let Some(menu) = &mut app.menu {
                    menu.hover = None;
                }
                app.invalidate();
                LRESULT(0)
            }
            WM_MOUSEWHEEL => {
                let mut p = POINT {
                    x: l.0 as i16 as i32,
                    y: (l.0 >> 16) as i16 as i32,
                };
                unsafe {
                    let _ = ScreenToClient(hwnd, &mut p);
                }
                let factor = 96.0 / app.dpi as f32;
                let (x, y) = (p.x as f32 * factor, p.y as f32 * factor);
                let delta = (w.0 >> 16) as i16;
                if app.panel.is_some() && view::panel_rect(app.width, app.height).contains(x, y) {
                    app.act(Action::Page(if delta < 0 { 1 } else { -1 }));
                } else if x < Rail::new(app.width, app.height).width {
                    let slots = view::drive_slots(app.height);
                    app.drive_scroll = app
                        .drive_scroll
                        .saturating_add_signed(if delta < 0 { 1 } else { -1 })
                        .min(app.drives.len().saturating_sub(slots));
                    app.invalidate();
                } else if app.chart.contains(x, y) {
                    app.zoom(1.25f32.powf(f32::from(delta) / 120.0), (x, y));
                    app.invalidate();
                }
                LRESULT(0)
            }
            WM_KEYDOWN if app.key(w.0 as u16) => LRESULT(0),
            WM_SYSKEYDOWN if w.0 as u16 == VK_LEFT.0 => {
                app.act(Action::Back);
                LRESULT(0)
            }
            WM_SYSKEYDOWN if w.0 as u16 == VK_RIGHT.0 => {
                app.act(Action::Forward);
                LRESULT(0)
            }
            WM_CHAR if app.search && w.0 >= 32 && w.0 <= 0xffff => {
                if app.query.len() < 256 {
                    app.query.push(w.0 as u16);
                    app.delay_search();
                }
                LRESULT(0)
            }
            WM_TIMER if w.0 == UPDATE_TIMER => {
                app.check_updates();
                LRESULT(0)
            }
            WM_TIMER if w.0 == SEARCH_DELAY => {
                unsafe {
                    let _ = KillTimer(Some(hwnd), SEARCH_DELAY);
                }
                app.refresh_rows();
                app.invalidate();
                LRESULT(0)
            }
            _ => return None,
        })
    });
    handled.unwrap_or_else(|| unsafe { DefWindowProcW(hwnd, msg, w, l) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn list_panels_close_on_an_outside_click() {
        assert_panel_closes_on_an_outside_click(Action::TogglePanel, Panel::Files);
        assert_panel_closes_on_an_outside_click(Action::Folders, Panel::Folders);
        assert_panel_closes_on_an_outside_click(Action::Changes, Panel::Changes);
    }

    fn assert_panel_closes_on_an_outside_click(action: Action, panel: Panel) {
        let hwnd = HWND(-2isize as *mut _);
        let mut app = App::new(hwnd, None);
        app.width = 800.0;
        app.height = 600.0;
        if matches!(action, Action::TogglePanel) {
            app.act(action);
        } else {
            app.act(Action::Settings);
            let menu = app.menu.as_ref().unwrap();
            let choice = std::mem::discriminant(&action);
            let index = menu
                .items
                .iter()
                .position(|item| std::mem::discriminant(&item.action) == choice)
                .unwrap();
            let bounds = view::menu_rect(menu, app.width, app.height);
            let (x, y) = view::menu_row(bounds, index).center();
            app.left(x, y);
        }
        let (x, y) = view::panel_rect(app.width, app.height).center();
        assert!(!app.click_outside_popup(x, y));
        assert!(app.panel == Some(panel));

        app.hits.push(Hit {
            rect: Rect::new(0.0, 0.0, 40.0, 40.0),
            action: Action::TogglePanel,
            tooltip: None,
        });
        APP.with(|state| *state.borrow_mut() = Some(app));
        let outside = LPARAM((20 << 16) | 20);
        unsafe {
            procedure(hwnd, WM_LBUTTONDOWN, WPARAM(0), outside);
        }
        APP.with(|state| assert!(state.borrow().as_ref().unwrap().panel.is_none()));
        unsafe {
            procedure(hwnd, WM_LBUTTONUP, WPARAM(0), outside);
        }
        let app = APP.with(|state| state.borrow_mut().take()).unwrap();
        assert!(app.panel.is_none());
    }

    #[test]
    fn menu_tooltip_targets_the_row_and_an_outside_click_is_consumed() {
        let hwnd = HWND(-2isize as *mut _);
        let mut app = App::new(hwnd, None);
        app.width = 800.0;
        app.height = 600.0;
        app.settings();
        let menu = app.menu.as_ref().unwrap();
        let bounds = view::menu_rect(menu, app.width, app.height);
        let row = view::menu_row(bounds, 0);
        app.mouse = row.center();
        assert_eq!(
            app.hovered_tooltip(),
            Some((
                row,
                app.t(
                    "Переключить оформление окна",
                    "Switch the window appearance"
                )
            ))
        );
        app.mouse = (bounds.x + 2.0, bounds.y + 2.0);
        assert!(app.hovered_tooltip().is_none());
        assert!(!app.click_outside_popup(app.mouse.0, app.mouse.1));

        app.tooltip = Some(row);
        app.hits.push(Hit {
            rect: Rect::new(0.0, 0.0, 40.0, 40.0),
            action: Action::Search,
            tooltip: None,
        });
        APP.with(|state| *state.borrow_mut() = Some(app));
        let outside = LPARAM((20 << 16) | 20);
        unsafe {
            procedure(hwnd, WM_LBUTTONDOWN, WPARAM(0), outside);
        }
        APP.with(|state| assert!(state.borrow().as_ref().unwrap().menu.is_none()));
        unsafe {
            procedure(hwnd, WM_LBUTTONUP, WPARAM(0), outside);
        }
        let app = APP.with(|state| state.borrow_mut().take()).unwrap();
        assert!(app.menu.is_none());
        assert!(app.tooltip.is_none());
        assert!(!app.search);
    }

    fn scanned(path: &Path) -> App {
        let mut app = App::new(HWND(-2isize as *mut _), None);
        let tree = disk::scan(path.to_owned(), &app.control, 0, false, |_, _| {}).unwrap();
        app.tree = Some(Arc::new(tree));
        app
    }

    fn wait_for_scan(app: &mut App) {
        let start = std::time::Instant::now();
        while app.pending.is_some() {
            assert!(start.elapsed().as_secs() < 10);
            std::thread::sleep(std::time::Duration::from_millis(5));
            app.ready();
        }
    }

    #[test]
    fn refresh_after_subtree_scan_keeps_the_whole_drive_index() {
        let tmp = tempfile::tempdir().unwrap();
        let branch = tmp.path().join("branch");
        fs::create_dir(&branch).unwrap();
        let mut app = scanned(tmp.path());
        let indexed = app.tree.as_ref().unwrap().indexed();
        fs::create_dir_all(branch.join("new/child")).unwrap();
        app.begin_scan(branch, ScanMode::Full);
        wait_for_scan(&mut app);
        let before = app.tree.as_deref().unwrap();
        assert_eq!(before.indexed(), indexed);
        fs::write(tmp.path().join("new.bin"), [1; 8192]).unwrap();
        app.act(Action::Refresh);
        wait_for_scan(&mut app);
        let tree = app.tree.as_deref().unwrap();
        assert_eq!(tree.folder(0).files, 1);
        assert_eq!(tree.files[0].name, "new.bin");
        assert_eq!(app.changes.len(), 1);
        fs::remove_file(tmp.path().join("new.bin")).unwrap();
        app.begin_scan(tmp.path().to_owned(), ScanMode::Full);
        wait_for_scan(&mut app);
        assert_eq!(app.tree.as_ref().unwrap().folder(0).files, 0);
    }

    #[test]
    fn switching_roots_and_summary_restores_each_snapshot_before_the_worker_finishes() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let branch = a.path().join("nested");
        fs::create_dir(&branch).unwrap();
        let mut app = scanned(a.path());
        let first = Arc::clone(app.tree.as_ref().unwrap());
        app.act(Action::Enter(branch.clone()));
        assert!(app.pending.is_none());
        app.open_root(b.path().to_owned());
        wait_for_scan(&mut app);
        let second = Arc::clone(app.tree.as_ref().unwrap());
        app.act(Action::Summary);
        assert!(app.tree.is_none());
        assert_eq!(app.cached.len(), 2);
        app.act(Action::Back);
        assert!(Arc::ptr_eq(app.tree.as_ref().unwrap(), &second));
        app.act(Action::Back);
        assert!(Arc::ptr_eq(app.tree.as_ref().unwrap(), &first));
        assert_eq!(app.path(), Some(branch.clone()));
        assert!(!app.is_rebuilding_chart());
        wait_for_scan(&mut app);
        assert_eq!(app.path(), Some(branch));
        app.act(Action::Forward);
        assert!(Arc::ptr_eq(app.tree.as_ref().unwrap(), &second));
        app.act(Action::Cancel);
        assert_eq!(app.cached.len(), 1);
        app.ready();
        assert!(Arc::ptr_eq(app.tree.as_ref().unwrap(), &second));
    }

    #[test]
    #[ignore = "requires NTFS with a readable USN journal in TEMP"]
    fn live_ntfs_navigation_replays_changes_in_inactive_and_sibling_folders() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let branch = a.path().join("nested");
        fs::create_dir_all(branch.join("old/sub")).unwrap();
        fs::write(branch.join("old/sub/file"), [1; 8192]).unwrap();
        let mut app = scanned(a.path());
        assert!(app.tree.as_ref().unwrap().indexed());
        app.act(Action::Enter(branch.clone()));
        app.open_root(b.path().to_owned());
        wait_for_scan(&mut app);
        fs::write(branch.join("new"), [2; 8192]).unwrap();
        app.act(Action::Back);
        assert_eq!(app.tree.as_ref().unwrap().folder(0).files, 1);
        wait_for_scan(&mut app);
        assert_eq!(app.path(), Some(branch.clone()));
        assert_eq!(app.tree.as_ref().unwrap().folder(0).files, 2);
        fs::write(a.path().join("outside"), [3; 4096]).unwrap();
        fs::write(branch.join("inside"), [4; 8192]).unwrap();
        app.act(Action::Refresh);
        assert!(!app.is_rebuilding_chart());
        wait_for_scan(&mut app);
        let tree = app.tree.as_ref().unwrap();
        assert!(tree.indexed());
        assert_eq!(tree.folder(0).files, 4);
        assert_eq!(tree.folder(app.focus).files, 3);
        assert_eq!(app.changes.len(), 1);
        fs::write(a.path().join("outside2"), [5; 8192]).unwrap();
        fs::remove_dir_all(branch.join("old")).unwrap();
        app.begin_scan(branch.clone(), ScanMode::Full);
        wait_for_scan(&mut app);
        assert!(app.tree.as_ref().unwrap().indexed());
        assert_eq!(app.tree.as_ref().unwrap().folder(0).files, 3);
        app.act(Action::Up);
        app.act(Action::Refresh);
        wait_for_scan(&mut app);
        let tree = app.tree.as_ref().unwrap();
        assert!(tree.indexed());
        assert_eq!(tree.folder(0).files, 4);
        assert_eq!(tree.folder(tree.locate(&branch).unwrap()).files, 2);
        app.act(Action::Enter(branch.clone()));
        app.act(Action::Summary);
        fs::remove_dir_all(&branch).unwrap();
        app.act(Action::Back);
        assert_eq!(app.path().as_ref(), Some(&branch));
        wait_for_scan(&mut app);
        assert_eq!(app.path().as_deref(), Some(a.path()));
        assert_eq!(app.tree.as_ref().unwrap().folder(0).files, 2);
        assert!(app.tree.as_ref().unwrap().locate(&branch).is_none());
    }

    #[test]
    fn panels_sort_all_folders_and_resolve_last_page_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        for i in 0..2049 {
            fs::create_dir(root.join(format!("dir{i:04}"))).unwrap();
        }
        let mut app = scanned(root);
        app.query = "DIR".encode_utf16().collect();
        for panel in [Panel::Folders, Panel::Search] {
            let tree = Arc::make_mut(app.tree.as_mut().unwrap());
            let last = if panel == Panel::Folders {
                tree.children(0).last()
            } else {
                tree.reachable(0).last()
            }
            .unwrap();
            tree.folders[last as usize].size = 1_048_576;
            let largest = tree.path(last);
            app.panel = Some(panel);
            app.refresh_rows();
            assert_eq!(app.rows.len(), 2049);
            let tree = app.tree.as_deref().unwrap();
            assert!(matches!(app.rows[0].action(tree), Action::Enter(p) if p == largest));
            let end = &app.rows[2048];
            assert!(matches!(end.action(tree), Action::Enter(p) if p == root.join(&end.name)));
            Arc::make_mut(app.tree.as_mut().unwrap()).folders[last as usize].size = 0;
        }
    }

    #[test]
    fn worker_merges_a_branch_and_compares_added_removed_and_changed_folders() {
        let tmp = tempfile::tempdir().unwrap();
        let branch = tmp.path().join("branch");
        let removed = branch.join("removed");
        let changed = branch.join("changed");
        let added = branch.join("added");
        fs::create_dir_all(&removed).unwrap();
        fs::create_dir(&changed).unwrap();
        fs::write(removed.join("one"), [1; 8192]).unwrap();
        fs::write(changed.join("two"), [1; 4096]).unwrap();
        let mut app = scanned(tmp.path());
        let old = app.tree.as_ref().unwrap().clone();
        app.focus = old.locate(&changed).unwrap();
        fs::remove_dir_all(&removed).unwrap();
        fs::create_dir(&added).unwrap();
        fs::write(added.join("three"), [1; 16384]).unwrap();
        fs::write(changed.join("two"), [1; 32768]).unwrap();
        app.begin_scan(branch.clone(), ScanMode::Compare);
        wait_for_scan(&mut app);
        assert_eq!(app.path().unwrap(), changed);
        let tree = app.tree.as_deref().unwrap();
        assert_eq!(tree.root, tmp.path());
        assert_eq!(app.changes.len(), 4);
        for path in [branch, added, removed, changed] {
            let size = |t: &Tree| t.locate(&path).map_or(0, |id| t.folder(id).size);
            let row = app
                .changes
                .iter()
                .find(|r| matches!(r.action(tree), Action::Enter(p) if p == path))
                .unwrap();
            assert_eq!(row.size, size(tree));
            assert_eq!(
                row.delta,
                Some(i128::from(size(tree)) - i128::from(size(&old)))
            );
        }
        assert!(app.previous.is_empty());
    }

    #[test]
    fn missing_comparison_root_reports_removals() {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = scanned(tmp.path());
        let path = tmp.path().join("removed");
        app.comparison_root = Some(path.clone());
        app.previous.insert(path.clone(), 42);
        app.previous.insert(path.join("child"), 31);
        app.collect_changes();
        assert_eq!(app.changes.len(), 2);
        assert_eq!(app.changes[0].delta, Some(-42));
        assert_eq!(app.changes[1].delta, Some(-31));
    }

    #[test]
    fn zoom_buttons_allow_reducing_below_actual_size() {
        let mut app = App::new(HWND(-1isize as *mut _), None);

        app.act(Action::Minus);
        assert_eq!(app.camera.zoom, 0.8);
        app.act(Action::Plus);
        assert_eq!(app.camera.zoom, 1.0);

        for _ in 0..5 {
            app.act(Action::Minus);
        }
        assert_eq!(app.camera.zoom, 0.5);
        app.act(Action::Fit);
        assert_eq!(app.camera.zoom, 1.0);
    }

    #[test]
    fn mouse_buttons_move_through_history_and_new_navigation_discards_forward() {
        let hwnd = HWND(-1isize as *mut _);
        APP.with(|app| app.replace(Some(App::new(hwnd, None))));
        let path = |name| std::env::temp_dir().join(name);
        let visit = |name| {
            APP.with_borrow_mut(|app| app.as_mut().unwrap().act(Action::Enter(path(name))));
        };
        let pending = || APP.with_borrow(|app| app.as_ref().unwrap().pending.clone());
        let click = |button| {
            let result = unsafe {
                procedure(
                    hwnd,
                    WM_XBUTTONUP,
                    WPARAM(usize::from(button) << 16),
                    LPARAM(0),
                )
            };
            assert_eq!(result.0, 1);
        };

        visit("scanner-history-first");
        visit("scanner-history-second");
        click(XBUTTON1);
        assert_eq!(pending(), Some(path("scanner-history-first")));
        click(XBUTTON2);
        assert_eq!(pending(), Some(path("scanner-history-second")));
        click(XBUTTON1);
        click(XBUTTON1);
        assert_eq!(pending(), None);
        visit("scanner-history-third");
        click(XBUTTON2);
        assert_eq!(pending(), Some(path("scanner-history-third")));
        APP.with(|app| app.replace(None));
    }
}
