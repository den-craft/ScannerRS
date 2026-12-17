use crate::chart::Rect;
use crate::graphics::{Graphics, Text};
use crate::update::{self, Notes, Release};
use crate::view::{self, Theme};
use crate::wide;
use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::OsString;
use std::io;
use std::os::windows::ffi::OsStringExt;
use std::path::{Component, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{EM_SETLIMITTEXT, EM_SETMARGINS};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, Result, w};

const HEADER: f32 = 42.0;
const FOOTER: f32 = 59.0;
const ROW: f32 = 31.0;
const BROWSE_TIMER: usize = 1;
const DIALOG_KEY: u32 = WM_APP + 1;
const CLASS: PCWSTR = w!("ScannerRS.Dialog");

thread_local! {
    static WINDOWS: RefCell<HashMap<isize, Window>> = RefCell::new(HashMap::new());
}

pub enum Choice {
    Confirmed,
    Folder(PathBuf),
    Save(PathBuf, bool),
}

type Reply = Box<dyn FnOnce(Choice)>;

enum Content {
    About(Vec<Notes>),
    Properties(String),
    Confirm {
        body: String,
        verb: &'static str,
        danger: bool,
    },
    Browse(Box<Browser>),
}

struct Browser {
    directory: PathBuf,
    drives: Vec<PathBuf>,
    folders: Vec<PathBuf>,
    selection: Option<usize>,
    save: bool,
    loading: Option<Receiver<io::Result<Directory>>>,
    error: String,
    overwrite: Option<PathBuf>,
}

struct Directory {
    path: PathBuf,
    folders: Vec<PathBuf>,
    commit: bool,
}

impl Browser {
    fn load(&mut self, path: PathBuf, commit: bool) {
        let (send, receive) = mpsc::channel();
        self.loading = Some(receive);
        self.error.clear();
        std::thread::spawn(move || {
            let result = (|| {
                let mut folders = Vec::new();
                for entry in std::fs::read_dir(&path)? {
                    let Ok(entry) = entry else { continue };
                    let directory = entry.file_type().is_ok_and(|kind| {
                        kind.is_dir() || (kind.is_symlink() && entry.path().is_dir())
                    });
                    if directory {
                        folders.push(entry.path());
                    }
                }
                folders.sort_by_cached_key(|path| {
                    path.file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .to_lowercase()
                });
                Ok(Directory {
                    path,
                    folders,
                    commit,
                })
            })();
            let _ = send.send(result);
        });
    }

    fn items(&self) -> impl Iterator<Item = &PathBuf> {
        self.drives.iter().chain(self.folders.iter())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Target {
    Close,
    Primary,
    Up,
    Go,
    Row(usize),
}

struct Window {
    hwnd: HWND,
    owner: HWND,
    title: &'static str,
    content: Content,
    reply: Option<Reply>,
    ru: bool,
    light: bool,
    gfx: Option<Graphics>,
    size: (u32, u32),
    dpi: u32,
    path_edit: HWND,
    name_edit: HWND,
    font: HFONT,
    brush: HBRUSH,
    pressed: Option<Target>,
    keys: Target,
    mouse: (f32, f32),
    scroll: f32,
    scroll_max: f32,
}

impl Drop for Window {
    fn drop(&mut self) {
        unsafe {
            if !self.font.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(self.font.0));
            }
            if !self.brush.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(self.brush.0));
            }
        }
    }
}

pub struct Parent {
    pub hwnd: HWND,
    pub ru: bool,
    pub light: bool,
}

impl Parent {
    fn t<'a>(&self, ru: &'a str, en: &'a str) -> &'a str {
        if self.ru { ru } else { en }
    }

    pub fn about(self, release: Option<&Release>) -> Result<()> {
        let title = self.t("О программе", "About Scanner RS");
        self.show(title, Content::About(update::history(release)), None)
    }

    pub fn properties(self, body: String) -> Result<()> {
        let title = self.t("Свойства", "Properties");
        self.show(title, Content::Properties(body), None)
    }

    pub fn confirm(
        self,
        title: &'static str,
        body: String,
        verb: &'static str,
        danger: bool,
        reply: Reply,
    ) -> Result<()> {
        self.show(title, Content::Confirm { body, verb, danger }, Some(reply))
    }

    pub fn browse(
        self,
        directory: PathBuf,
        drives: Vec<PathBuf>,
        save: bool,
        reply: Reply,
    ) -> Result<()> {
        let title = if save {
            self.t("Экспорт CSV", "Export CSV")
        } else {
            self.t("Выбрать папку", "Choose folder")
        };
        let mut browser = Browser {
            directory: directory.clone(),
            drives,
            folders: Vec::new(),
            selection: None,
            save,
            loading: None,
            error: String::new(),
            overwrite: None,
        };
        browser.load(directory, false);
        self.show(title, Content::Browse(Box::new(browser)), Some(reply))
    }

    fn show(self, title: &'static str, content: Content, reply: Option<Reply>) -> Result<()> {
        let about = matches!(content, Content::About(_));
        if let Some(hwnd) = WINDOWS.with_borrow(|windows| {
            windows
                .values()
                .find(|window| {
                    window.owner == self.hwnd
                        && (matches!(window.content, Content::About(_)) == about)
                })
                .map(|window| window.hwnd)
        }) {
            unsafe {
                let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
                let _ = SetForegroundWindow(hwnd);
            }
            return Ok(());
        }
        let (width, height) = match content {
            Content::About(_) => (492, 554),
            Content::Browse(_) => (570, 506),
            Content::Properties(_) => (510, 360),
            Content::Confirm { .. } => (510, 281),
        };
        unsafe {
            let instance = GetModuleHandleW(None)?;
            // Register once. Further calls can reuse this window class.
            if GetClassInfoW(Some(instance.into()), CLASS, &mut WNDCLASSW::default()).is_err()
                && RegisterClassW(&WNDCLASSW {
                    lpfnWndProc: Some(procedure),
                    hInstance: instance.into(),
                    lpszClassName: CLASS,
                    hCursor: LoadCursorW(None, IDC_ARROW)?,
                    ..Default::default()
                }) == 0
            {
                return Err(windows::core::Error::from_win32());
            }
            let dpi = GetDpiForWindow(self.hwnd).max(96);
            let mut owner_rect = RECT::default();
            GetWindowRect(self.hwnd, &mut owner_rect)?;
            let mut monitor = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if !GetMonitorInfoW(
                MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST),
                &mut monitor,
            )
            .as_bool()
            {
                monitor.rcWork = owner_rect;
            }
            let area = monitor.rcWork;
            let width = (width * dpi as i32 / 96).min((area.right - area.left).max(1));
            let height = (height * dpi as i32 / 96).min((area.bottom - area.top).max(1));
            let x = (owner_rect.left + (owner_rect.right - owner_rect.left - width) / 2)
                .clamp(area.left, (area.right - width).max(area.left));
            let y = (owner_rect.top + (owner_rect.bottom - owner_rect.top - height) / 2)
                .clamp(area.top, (area.bottom - height).max(area.top));
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW,
                CLASS,
                PCWSTR(wide(title).as_ptr()),
                WS_POPUP | WS_CLIPCHILDREN,
                x,
                y,
                width,
                height,
                Some(self.hwnd),
                None,
                Some(instance.into()),
                None,
            )?;
            let mut window = Window {
                hwnd,
                owner: self.hwnd,
                title,
                content,
                reply,
                ru: self.ru,
                light: self.light,
                gfx: None,
                size: (width as u32, height as u32),
                dpi,
                path_edit: HWND::default(),
                name_edit: HWND::default(),
                font: HFONT::default(),
                brush: HBRUSH::default(),
                pressed: None,
                keys: Target::Close,
                mouse: (-1.0, -1.0),
                scroll: 0.0,
                scroll_max: 0.0,
            };
            if let Err(error) = window.init() {
                let _ = DestroyWindow(hwnd);
                return Err(error);
            }
            let focus = if window.path_edit.is_invalid() {
                hwnd
            } else {
                window.path_edit
            };
            WINDOWS.with_borrow_mut(|windows| windows.insert(hwnd.0 as isize, window));
            let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
            let _ = SetFocus(Some(focus));
        }
        Ok(())
    }
}

pub fn update_about(owner: HWND, release: Option<&Release>) {
    WINDOWS.with_borrow_mut(|windows| {
        for window in windows.values_mut().filter(|window| window.owner == owner) {
            if let Content::About(notes) = &mut window.content {
                *notes = update::history(release);
                window.invalidate();
            }
        }
    });
}

pub fn theme_changed(owner: HWND, light: bool) {
    WINDOWS.with_borrow_mut(|windows| {
        for window in windows.values_mut().filter(|window| window.owner == owner) {
            window.light = light;
            window.edit_brush();
            window.invalidate();
        }
    });
}

fn edit(parent: HWND, text: impl AsRef<std::ffi::OsStr>) -> Result<HWND> {
    unsafe {
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("EDIT"),
            PCWSTR(wide(text).as_ptr()),
            WS_CHILD | WS_VISIBLE | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
            0,
            0,
            0,
            0,
            Some(parent),
            None,
            None,
            None,
        )?;
        SendMessageW(hwnd, EM_SETLIMITTEXT, Some(WPARAM(32767)), None);
        SetWindowSubclass(hwnd, Some(edit_keys), 1, parent.0 as usize).ok()?;
        Ok(hwnd)
    }
}

unsafe extern "system" fn edit_keys(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _: usize,
    parent: usize,
) -> LRESULT {
    if matches!(message, WM_KEYDOWN | WM_CHAR) && matches!(wparam.0 as u16, 9 | 13 | 27) {
        if message == WM_KEYDOWN {
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(parent as *mut _)),
                    DIALOG_KEY,
                    wparam,
                    LPARAM(hwnd.0 as isize),
                );
            }
        }
        return LRESULT(0);
    }
    unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
}

fn read_edit(hwnd: HWND) -> OsString {
    unsafe {
        let size = GetWindowTextLengthW(hwnd);
        let mut units = vec![0; size as usize + 1];
        let count = GetWindowTextW(hwnd, &mut units) as usize;
        OsString::from_wide(&units[..count])
    }
}

impl Window {
    fn t<'a>(&self, ru: &'a str, en: &'a str) -> &'a str {
        if self.ru { ru } else { en }
    }

    fn init(&mut self) -> Result<()> {
        if let Content::Browse(browser) = &self.content {
            self.path_edit = edit(self.hwnd, &browser.directory)?;
            if browser.save {
                self.name_edit = edit(self.hwnd, "ScannerRS.csv")?;
            }
            self.edit_brush();
            unsafe {
                SetTimer(Some(self.hwnd), BROWSE_TIMER, 80, None);
            }
        }
        self.resize();
        Ok(())
    }

    fn edit_brush(&mut self) {
        if !self.path_edit.is_invalid() {
            unsafe {
                if !self.brush.is_invalid() {
                    let _ = DeleteObject(HGDIOBJ(self.brush.0));
                }
                self.brush = CreateSolidBrush(colorref(Theme::new(self.light).panel));
                let _ = InvalidateRect(Some(self.path_edit), None, true);
                if !self.name_edit.is_invalid() {
                    let _ = InvalidateRect(Some(self.name_edit), None, true);
                }
            }
        }
    }

    fn resize(&mut self) {
        unsafe {
            let mut bounds = RECT::default();
            let _ = GetClientRect(self.hwnd, &mut bounds);
            let dpi = GetDpiForWindow(self.hwnd).max(96);
            let size = (bounds.right.max(1) as u32, bounds.bottom.max(1) as u32);
            if self
                .gfx
                .as_ref()
                .is_some_and(|g| g.resize(size.0, size.1, dpi).is_err())
            {
                self.gfx = None;
            }
            let new_font = self.font.is_invalid() || self.dpi != dpi;
            self.size = size;
            self.dpi = dpi;
            if !view::native_rounding(self.hwnd) {
                let radius = (23.0 * self.scale()) as i32;
                let region =
                    CreateRoundRectRgn(0, 0, bounds.right + 1, bounds.bottom + 1, radius, radius);
                if SetWindowRgn(self.hwnd, Some(region), true) == 0 {
                    let _ = DeleteObject(HGDIOBJ(region.0));
                }
            }
            if new_font && !self.path_edit.is_invalid() {
                let mut font = LOGFONTW {
                    lfHeight: -(15.0 * self.scale()).round() as i32,
                    ..Default::default()
                };
                let name = wide("Segoe UI");
                font.lfFaceName[..name.len()].copy_from_slice(&name);
                let old = std::mem::replace(&mut self.font, CreateFontIndirectW(&font));
                for edit in [self.path_edit, self.name_edit]
                    .into_iter()
                    .filter(|edit| !edit.is_invalid())
                {
                    SendMessageW(
                        edit,
                        WM_SETFONT,
                        Some(WPARAM(self.font.0 as usize)),
                        Some(LPARAM(1)),
                    );
                    let margin = (7.0 * self.scale()) as isize;
                    SendMessageW(
                        edit,
                        EM_SETMARGINS,
                        Some(WPARAM((EC_LEFTMARGIN | EC_RIGHTMARGIN) as usize)),
                        Some(LPARAM(margin | (margin << 16))),
                    );
                }
                if !old.is_invalid() {
                    let _ = DeleteObject(HGDIOBJ(old.0));
                }
            }
            self.position_edits();
        }
        self.invalidate();
    }

    fn position_edits(&self) {
        let (width, height) = self.logical_size();
        let mut fields = [
            (self.path_edit, Rect::new(54.0, 66.0, width - 146.0, 23.0)),
            (
                self.name_edit,
                Rect::new(104.0, height - FOOTER - 39.0, width - 125.0, 23.0),
            ),
        ];
        if matches!(&self.content, Content::Browse(browser) if browser.overwrite.is_some()) {
            for (edit, _) in fields {
                if !edit.is_invalid() {
                    unsafe {
                        let _ = ShowWindow(edit, SW_HIDE);
                    }
                }
            }
            return;
        }
        for (edit, rect) in &mut fields {
            if !edit.is_invalid() {
                let scale = self.scale();
                unsafe {
                    let _ = SetWindowPos(
                        *edit,
                        None,
                        (rect.x * scale) as i32,
                        (rect.y * scale) as i32,
                        (rect.w.max(1.0) * scale) as i32,
                        (rect.h * scale) as i32,
                        SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW,
                    );
                }
            }
        }
    }

    fn scale(&self) -> f32 {
        self.dpi as f32 / 96.0
    }

    fn logical_size(&self) -> (f32, f32) {
        (
            self.size.0 as f32 / self.scale(),
            self.size.1 as f32 / self.scale(),
        )
    }

    fn invalidate(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    fn point(&self, packed: LPARAM) -> (f32, f32) {
        (
            (packed.0 as i16) as f32 / self.scale(),
            ((packed.0 >> 16) as i16) as f32 / self.scale(),
        )
    }

    fn footer(&self, primary: bool) -> Rect {
        let (width, height) = self.logical_size();
        let x = width - 16.0 - 126.0;
        Rect::new(
            if primary {
                x
            } else if self.primary_label().is_some() {
                x - 134.0
            } else {
                x
            },
            height - 43.0,
            126.0,
            32.0,
        )
    }

    fn primary_label(&self) -> Option<&'static str> {
        match &self.content {
            Content::Confirm { verb, .. } => Some(verb),
            Content::Browse(browser) => Some(if browser.overwrite.is_some() {
                self.t("Заменить", "Replace")
            } else if browser.save {
                self.t("Сохранить", "Save")
            } else {
                self.t("Выбрать", "Select")
            }),
            _ => None,
        }
    }

    fn browsing(&self) -> bool {
        matches!(&self.content, Content::Browse(browser) if browser.overwrite.is_none())
    }

    fn list(&self) -> Rect {
        let (w, h) = self.logical_size();
        let bottom = if self.name_edit.is_invalid() {
            45.0
        } else {
            77.0
        };
        Rect::new(
            16.0,
            101.0,
            w - 32.0,
            (h - FOOTER - bottom - 101.0).max(1.0),
        )
    }

    fn go(&self) -> Rect {
        Rect::new(self.logical_size().0 - 87.0, 59.0, 71.0, 33.0)
    }

    fn hit(&self, point: (f32, f32)) -> Option<Target> {
        let (width, _) = self.logical_size();
        let (x, y) = point;
        if (y < HEADER && x >= width - 42.0) || self.footer(false).contains(x, y) {
            Some(Target::Close)
        } else if self.primary_label().is_some() && self.footer(true).contains(x, y) {
            Some(Target::Primary)
        } else if self.browsing() {
            let list = self.list();
            if Rect::new(16.0, 59.0, 32.0, 33.0).contains(x, y) {
                Some(Target::Up)
            } else if self.go().contains(x, y) {
                Some(Target::Go)
            } else if list.contains(x, y) {
                Some(Target::Row(((y - list.y + self.scroll) / ROW) as usize))
            } else {
                None
            }
        } else {
            None
        }
    }

    fn change_scroll(&mut self, delta: f32) {
        self.scroll = (self.scroll + delta).clamp(0.0, self.scroll_max);
        self.invalidate();
    }

    fn paint(&mut self) {
        let mut paint = PAINTSTRUCT::default();
        unsafe {
            BeginPaint(self.hwnd, &mut paint);
        }
        let graphics = self
            .gfx
            .take()
            .or_else(|| Graphics::new(self.hwnd, self.size.0, self.size.1, self.dpi).ok());
        if let Some(mut g) = graphics {
            self.draw(&mut g);
            if g.end().is_ok() {
                self.gfx = Some(g);
            }
        }
        unsafe {
            let _ = EndPaint(self.hwnd, &paint);
        }
    }

    fn draw(&mut self, g: &mut Graphics) {
        let t = Theme::new(self.light);
        let (w, h) = self.logical_size();
        g.begin(t.background);
        g.fill(Rect::new(0.0, 0.0, w, HEADER), t.title);
        g.line((0.0, HEADER), (w, HEADER), 1.0, t.border);
        view::logo(g, (27.0, 20.0), 0.72);
        g.text(
            self.title,
            Rect::new(45.0, 0.0, w - 91.0, HEADER),
            Text::strong(15),
            t.text,
        );
        let close = Rect::new(w - 39.0, 5.0, 34.0, 32.0);
        if close.contains(self.mouse.0, self.mouse.1) {
            g.round(close, 6.0, 0xb43840);
        }
        g.icon("close", w - 22.0, 21.0, t.text);
        let area = Rect::new(
            16.0,
            HEADER + 14.0,
            w - 32.0,
            (h - FOOTER - HEADER - 24.0).max(1.0),
        );
        self.scroll_max = match &self.content {
            Content::About(notes) => self.draw_about(g, t, area, notes),
            Content::Properties(body) | Content::Confirm { body, .. } => {
                scroll_text(g, t, area, body, self.scroll)
            }
            Content::Browse(browser) => self.draw_browser(g, t, area, browser),
        };
        self.scroll = self.scroll.min(self.scroll_max);
        g.fill(Rect::new(0.0, h - FOOTER, w, FOOTER), t.title);
        g.line((0.0, h - FOOTER), (w, h - FOOTER), 1.0, t.border);
        let has_primary = self.primary_label().is_some();
        let cancel = if has_primary {
            self.t("Отмена", "Cancel")
        } else {
            self.t("Закрыть", "Close")
        };
        self.button(g, t, self.footer(false), cancel, Target::Close, false);
        if let Some(verb) = self.primary_label() {
            let danger = matches!(&self.content, Content::Confirm { danger: true, .. });
            self.button(g, t, self.footer(true), verb, Target::Primary, danger);
        }
        g.outline(Rect::new(0.5, 0.5, w - 1.0, h - 1.0), 11.0, t.border);
    }

    fn button(
        &self,
        g: &mut Graphics,
        t: Theme,
        area: Rect,
        text: &str,
        target: Target,
        danger: bool,
    ) {
        let hover = area.contains(self.mouse.0, self.mouse.1);
        let keyboard = unsafe { GetFocus() } == self.hwnd && self.keys == target;
        let accent = if danger { t.danger } else { t.accent };
        let background = if target == Target::Primary {
            t.selected
        } else {
            t.panel
        };
        g.round(area, 7.0, if hover { t.raised } else { background });
        g.outline(
            area,
            7.0,
            if keyboard || target == Target::Primary {
                accent
            } else {
                t.border
            },
        );
        g.text(
            text,
            area.inset(3.0),
            Text::strong(13).center(),
            if target == Target::Primary {
                accent
            } else {
                t.text
            },
        );
    }

    fn draw_about(&self, g: &mut Graphics, t: Theme, area: Rect, notes: &[Notes]) -> f32 {
        g.round(Rect::new(area.x, area.y, 47.0, 47.0), 10.0, t.panel);
        view::logo(g, (area.x + 23.5, area.y + 23.5), 1.25);
        g.text(
            "Scanner RS",
            Rect::new(76.0, area.y, area.w - 60.0, 25.0),
            Text::strong(20),
            t.text,
        );
        g.text(
            &format!("{} {}", self.t("Версия", "Version"), update::VERSION),
            Rect::new(76.0, area.y + 25.0, area.w - 60.0, 21.0),
            Text::normal(13),
            t.muted,
        );
        g.text(
            self.t("История изменений", "Change history"),
            Rect::new(area.x, area.y + 60.0, area.w, 24.0),
            Text::strong(15),
            t.text,
        );
        let list = Rect::new(area.x, area.y + 88.0, area.w, (area.h - 88.0).max(1.0));
        let mut y = list.y - self.scroll;
        g.clip(list);
        for note in notes {
            g.line(
                (list.x, y + 0.5),
                (list.right() - 9.0, y + 0.5),
                1.0,
                t.border,
            );
            let date = if self.ru
                && let Some((year, rest)) = note.date.split_once('-')
                && let Some((month, day)) = rest.split_once('-')
            {
                format!("{day}.{month}.{year}")
            } else {
                note.date.clone()
            };
            let version = format!("{}  {date}", note.version);
            g.text(
                &version,
                Rect::new(list.x, y + 7.0, list.w - 100.0, 23.0),
                Text::strong(13),
                t.text,
            );
            if note.available {
                g.text(
                    self.t("Доступна", "Available"),
                    Rect::new(list.right() - 90.0, y + 7.0, 79.0, 23.0),
                    Text::strong(12).right(),
                    t.accent,
                );
            }
            y += 33.0;
            for line in &note.points {
                if let Some((layout, height)) =
                    g.wrapped_layout(line, (list.w - 30.0).max(1.0), Text::normal(14))
                {
                    if y + height > list.y && y < list.bottom() {
                        g.circle(list.x + 4.0, y + 8.0, 1.7, t.muted);
                        g.draw_text_layout(
                            &layout,
                            Rect::new(list.x + 15.0, y, list.w - 30.0, height),
                            t.muted,
                        );
                    }
                    y += height + 5.0;
                }
            }
            y += 9.0;
        }
        g.unclip();
        scrollbar(g, t, list, y - list.y + self.scroll, self.scroll)
    }

    fn draw_browser(&self, g: &mut Graphics, t: Theme, area: Rect, browser: &Browser) -> f32 {
        if let Some(path) = &browser.overwrite {
            return scroll_text(
                g,
                t,
                area,
                &format!(
                    "{}\n\n{}",
                    self.t("Заменить существующий файл?", "Replace the existing file?"),
                    path.display()
                ),
                self.scroll,
            );
        }
        let (w, h) = self.logical_size();
        self.button(
            g,
            t,
            Rect::new(16.0, 59.0, 32.0, 33.0),
            "↑",
            Target::Up,
            false,
        );
        self.button(g, t, self.go(), self.t("Перейти", "Go"), Target::Go, false);
        for field in [Rect::new(52.0, 59.0, w - 139.0, 33.0)].into_iter().chain(
            browser
                .save
                .then_some(Rect::new(102.0, h - FOOTER - 45.0, w - 118.0, 33.0)),
        ) {
            g.round(field, 6.0, t.panel);
            g.outline(field, 6.0, t.border);
        }
        if browser.save {
            g.text(
                self.t("Имя файла", "File name"),
                Rect::new(16.0, h - FOOTER - 45.0, 86.0, 33.0),
                Text::normal(13),
                t.text,
            );
        }
        let list = self.list();
        g.round(list, 8.0, t.panel);
        g.outline(list, 8.0, t.border);
        g.clip(list.inset(1.0));
        let first = (self.scroll / ROW) as usize;
        let count = (list.h / ROW).ceil() as usize + 2;
        for (i, path) in browser.items().enumerate().skip(first).take(count) {
            let row = Rect::new(
                list.x + 2.0,
                list.y + i as f32 * ROW - self.scroll,
                list.w - 11.0,
                ROW,
            );
            if browser.selection == Some(i) || row.contains(self.mouse.0, self.mouse.1) {
                g.round(
                    row.inset(1.0),
                    5.0,
                    if browser.selection == Some(i) {
                        t.selected
                    } else {
                        t.raised
                    },
                );
            }
            g.icon(
                if i < browser.drives.len() {
                    "drive"
                } else {
                    "folder"
                },
                row.x + 17.0,
                row.y + ROW / 2.0,
                t.muted,
            );
            let name = path
                .file_name()
                .unwrap_or(path.as_os_str())
                .to_string_lossy();
            g.text(
                &name,
                Rect::new(row.x + 33.0, row.y, row.w - 40.0, ROW),
                Text::normal(14),
                t.text,
            );
        }
        g.unclip();
        let status = if browser.loading.is_some() {
            self.t("Чтение папки…", "Reading folder…")
        } else {
            &browser.error
        };
        g.text(
            status,
            Rect::new(16.0, list.bottom() + 4.0, w - 32.0, 25.0),
            Text::normal(13),
            if browser.error.is_empty() {
                t.muted
            } else {
                t.danger
            },
        );
        scrollbar(
            g,
            t,
            list,
            browser.items().count() as f32 * ROW,
            self.scroll,
        )
    }

    fn activate(&mut self, target: Target) -> Effect {
        match target {
            Target::Close => {
                if let Content::Browse(browser) = &mut self.content
                    && browser.overwrite.take().is_some()
                {
                    self.position_edits();
                    return Effect::Focus(self.name_edit);
                }
                Effect::Close(None)
            }
            Target::Primary => match &mut self.content {
                Content::Confirm { .. } => Effect::Close(Some(Choice::Confirmed)),
                Content::Browse(browser) => {
                    if let Some(path) = browser.overwrite.take() {
                        return Effect::Close(Some(Choice::Save(path, true)));
                    }
                    let directory = PathBuf::from(read_edit(self.path_edit));
                    if !browser.save {
                        self.navigate(directory, true);
                    } else {
                        self.save_at(directory);
                    }
                    Effect::None
                }
                _ => Effect::Close(None),
            },
            Target::Go => {
                self.navigate(PathBuf::from(read_edit(self.path_edit)), false);
                Effect::None
            }
            Target::Up => {
                if let Content::Browse(browser) = &self.content
                    && let Some(parent) = browser.directory.parent()
                {
                    self.navigate(parent.to_owned(), false);
                }
                Effect::None
            }
            Target::Row(index) => {
                if let Content::Browse(browser) = &mut self.content {
                    let Some(path) = browser.items().nth(index).cloned() else {
                        return Effect::None;
                    };
                    browser.selection = Some(index);
                    self.navigate(path, false);
                }
                Effect::Focus(self.hwnd)
            }
        }
    }

    fn navigate(&mut self, path: PathBuf, commit: bool) {
        let bad_path = self.t(
            "Введите полный путь к папке.",
            "Enter an absolute folder path.",
        );
        if let Content::Browse(browser) = &mut self.content {
            if path.is_absolute() {
                browser.load(path, commit);
            } else {
                browser.error = bad_path.into();
            }
        }
        self.invalidate();
    }

    fn save_at(&mut self, directory: PathBuf) {
        let bad_name = self.t("Введите имя CSV-файла.", "Enter a CSV file name.");
        let bad_path = self.t(
            "Введите полный путь к папке.",
            "Enter an absolute folder path.",
        );
        let Content::Browse(browser) = &mut self.content else {
            return;
        };
        let name = PathBuf::from(read_edit(self.name_edit));
        if !directory.is_absolute() {
            browser.error = bad_path.into();
            return;
        }
        let mut parts = name.components();
        if !matches!(parts.next(), Some(Component::Normal(_)))
            || parts.next().is_some()
            || name
                .as_os_str()
                .to_string_lossy()
                .contains([':', '*', '?', '"', '<', '>', '|', '/', '\\'])
        {
            browser.error = bad_name.into();
            return;
        }
        // Inspect the destination on the same worker path used for UNC folder navigation.
        let name = if name.extension().is_none() {
            name.with_extension("csv")
        } else {
            name
        };
        let target = directory.join(name);
        let (send, receive) = mpsc::channel();
        browser.loading = Some(receive);
        browser.error.clear();
        std::thread::spawn(move || {
            let result = match target.symlink_metadata() {
                Ok(meta) if meta.is_file() && !meta.file_type().is_symlink() => {
                    Ok(vec![target.clone()])
                }
                Ok(_) => Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "Destination is not a regular file",
                )),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
                Err(error) => Err(error),
            }
            .map(|folders| Directory {
                path: target,
                folders,
                commit: true,
            });
            let _ = send.send(result);
        });
    }

    fn poll_browse(&mut self) -> Effect {
        let unavailable = self.t("Путь недоступен", "Path unavailable");
        let Content::Browse(browser) = &mut self.content else {
            return Effect::None;
        };
        let Some(receive) = &browser.loading else {
            return Effect::None;
        };
        let result = match receive.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return Effect::None,
            Err(TryRecvError::Disconnected) => Err(io::Error::other("Directory reader stopped")),
        };
        browser.loading = None;
        match result {
            Ok(loaded) if loaded.commit && browser.save => {
                if loaded.folders.is_empty() {
                    return Effect::Close(Some(Choice::Save(loaded.path, false)));
                }
                browser.overwrite = Some(loaded.path);
                self.keys = Target::Close;
                self.position_edits();
                self.scroll = 0.0;
                self.invalidate();
                return Effect::Focus(self.hwnd);
            }
            Ok(loaded) if loaded.commit => return Effect::Close(Some(Choice::Folder(loaded.path))),
            Ok(loaded) => {
                unsafe {
                    let _ = SetWindowTextW(self.path_edit, PCWSTR(wide(&loaded.path).as_ptr()));
                }
                browser.directory = loaded.path;
                browser.folders = loaded.folders;
                browser.selection = None;
                self.scroll = 0.0;
            }
            Err(error) => browser.error = format!("{unavailable}: {error}"),
        }
        self.invalidate();
        Effect::None
    }

    fn key(&mut self, key: u16, source: HWND) -> Effect {
        match VIRTUAL_KEY(key) {
            VK_ESCAPE => self.activate(Target::Close),
            VK_RETURN if source == self.path_edit && self.browsing() => self.activate(Target::Go),
            VK_RETURN if source == self.name_edit && self.browsing() => {
                self.activate(Target::Primary)
            }
            VK_RETURN | VK_SPACE if source == self.hwnd => {
                if self.keys == Target::Row(0)
                    && let Content::Browse(browser) = &self.content
                    && let Some(row) = browser.selection
                {
                    return self.activate(Target::Row(row));
                }
                self.activate(self.keys)
            }
            VK_TAB => {
                let mut order = vec![(self.hwnd, Target::Close)];
                if self.browsing() {
                    order.extend([
                        (self.path_edit, Target::Go),
                        (self.hwnd, Target::Go),
                        (self.hwnd, Target::Row(0)),
                    ]);
                    if !self.name_edit.is_invalid() {
                        order.push((self.name_edit, Target::Primary));
                    }
                }
                if self.primary_label().is_some() {
                    order.push((self.hwnd, Target::Primary));
                }
                let at = order
                    .iter()
                    .position(|&(hwnd, target)| {
                        hwnd == source && (hwnd != self.hwnd || target == self.keys)
                    })
                    .unwrap_or(0);
                let back = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;
                let (focus, target) =
                    order[(at + if back { order.len() - 1 } else { 1 }) % order.len()];
                self.keys = target;
                self.invalidate();
                Effect::Focus(focus)
            }
            VK_UP | VK_DOWN if self.keys == Target::Row(0) && self.browsing() => {
                if let Content::Browse(browser) = &mut self.content {
                    let end = browser.items().count().saturating_sub(1);
                    let selected = browser.selection.map_or(0, |item| {
                        if key == VK_UP.0 {
                            item.saturating_sub(1)
                        } else {
                            (item + 1).min(end)
                        }
                    });
                    browser.selection = Some(selected);
                    let row = selected as f32 * ROW;
                    let height = self.list().h;
                    self.scroll = self.scroll.max(row + ROW - height).min(row).max(0.0);
                    self.invalidate();
                }
                Effect::None
            }
            VK_UP | VK_DOWN | VK_PRIOR | VK_NEXT | VK_HOME | VK_END => {
                let delta = match VIRTUAL_KEY(key) {
                    VK_UP => -ROW,
                    VK_DOWN => ROW,
                    VK_PRIOR => -200.0,
                    VK_NEXT => 200.0,
                    VK_HOME => -self.scroll_max,
                    _ => self.scroll_max,
                };
                self.change_scroll(delta);
                Effect::None
            }
            _ => Effect::None,
        }
    }
}

fn colorref(rgb: u32) -> COLORREF {
    COLORREF((rgb & 0x00ff00) | ((rgb & 0xff0000) >> 16) | ((rgb & 0x0000ff) << 16))
}

fn scroll_text(g: &mut Graphics, t: Theme, area: Rect, body: &str, scroll: f32) -> f32 {
    let Some((layout, size)) = g.wrapped_layout(body, (area.w - 14.0).max(1.0), Text::normal(15))
    else {
        return 0.0;
    };
    g.clip(area);
    g.draw_text_layout(
        &layout,
        Rect::new(area.x, area.y - scroll, area.w - 14.0, size),
        t.text,
    );
    g.unclip();
    scrollbar(g, t, area, size, scroll)
}

fn scrollbar(g: &Graphics, t: Theme, area: Rect, height: f32, scroll: f32) -> f32 {
    let excess = (height - area.h).max(0.0);
    if excess > 0.0 {
        let thumb = (area.h * area.h / height).clamp(area.h.min(20.0), area.h);
        g.round(
            Rect::new(
                area.right() - 6.0,
                area.y + (area.h - thumb) * scroll.clamp(0.0, excess) / excess,
                5.0,
                thumb,
            ),
            2.0,
            t.border,
        );
    }
    excess
}

enum Effect {
    None,
    Focus(HWND),
    Close(Option<Choice>),
}

unsafe extern "system" fn procedure(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_ERASEBKGND {
        return LRESULT(1);
    }
    if message == WM_DPICHANGED {
        let area = unsafe { &*(lparam.0 as *const RECT) };
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                None,
                area.left,
                area.top,
                area.right - area.left,
                area.bottom - area.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
        return LRESULT(0);
    }
    let id = hwnd.0 as isize;
    if message == WM_NCDESTROY {
        WINDOWS.with(|windows| {
            if let Ok(mut windows) = windows.try_borrow_mut() {
                windows.remove(&id);
            }
        });
        return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
    }
    let result = WINDOWS.with(|windows| {
        let mut windows = windows.try_borrow_mut().ok()?;
        let window = windows.get_mut(&id)?;
        let mut effect = Effect::None;
        let value = match message {
            WM_PAINT => {
                window.paint();
                0
            }
            WM_SIZE => {
                window.resize();
                0
            }
            WM_NCHITTEST => {
                let mut point = POINT {
                    x: lparam.0 as i16 as i32,
                    y: (lparam.0 >> 16) as i16 as i32,
                };
                unsafe {
                    let _ = ScreenToClient(hwnd, &mut point);
                }
                if point.y as f32 / window.scale() < HEADER
                    && (point.x as f32 / window.scale()) < window.logical_size().0 - 42.0
                {
                    HTCAPTION as isize
                } else {
                    HTCLIENT as isize
                }
            }
            WM_CTLCOLOREDIT => {
                let dc = HDC(wparam.0 as *mut _);
                let t = Theme::new(window.light);
                unsafe {
                    SetTextColor(dc, colorref(t.text));
                    SetBkColor(dc, colorref(t.panel));
                }
                window.brush.0 as isize
            }
            WM_LBUTTONDOWN => {
                window.pressed = window.hit(window.point(lparam));
                0
            }
            WM_LBUTTONUP => {
                let hit = window.hit(window.point(lparam));
                if let Some(hit) = hit
                    && window.pressed.take() == Some(hit)
                {
                    effect = window.activate(hit);
                }
                window.pressed = None;
                window.invalidate();
                0
            }
            WM_MOUSEMOVE => {
                let outside = window.mouse.0 < 0.0;
                window.mouse = window.point(lparam);
                if outside {
                    unsafe {
                        let _ = TrackMouseEvent(&mut TRACKMOUSEEVENT {
                            cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                            dwFlags: TME_LEAVE,
                            hwndTrack: hwnd,
                            ..Default::default()
                        });
                    }
                }
                window.invalidate();
                0
            }
            windows::Win32::UI::Controls::WM_MOUSELEAVE => {
                window.mouse = (-1.0, -1.0);
                window.invalidate();
                0
            }
            WM_MOUSEWHEEL => {
                window.change_scroll(-((wparam.0 >> 16) as i16) as f32 / 120.0 * ROW * 3.0);
                0
            }
            WM_TIMER if wparam.0 == BROWSE_TIMER => {
                effect = window.poll_browse();
                0
            }
            WM_KEYDOWN | DIALOG_KEY => {
                let focus = if message == WM_KEYDOWN {
                    hwnd
                } else {
                    HWND(lparam.0 as *mut _)
                };
                effect = window.key(wparam.0 as u16, focus);
                0
            }
            WM_SETFOCUS | WM_KILLFOCUS => {
                window.invalidate();
                0
            }
            WM_CLOSE => {
                effect = Effect::Close(None);
                0
            }
            _ => return None,
        };
        Some((LRESULT(value), effect))
    });
    let Some((value, effect)) = result else {
        return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
    };
    match effect {
        Effect::None => {}
        Effect::Focus(focus) => unsafe {
            let _ = SetFocus(Some(focus));
        },
        Effect::Close(choice) => {
            let (owner, reply) = WINDOWS.with_borrow_mut(|windows| {
                let window = windows.get_mut(&id).unwrap();
                (window.owner, window.reply.take())
            });
            unsafe {
                let _ = DestroyWindow(hwnd);
                let _ = SetFocus(Some(owner));
            }
            if let (Some(choice), Some(reply)) = (choice, reply) {
                reply(choice);
            }
        }
    }
    value
}
