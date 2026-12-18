use crate::chart::{self, CENTER, Entry, Rect, Sector};
use crate::disk::{self, State};
use crate::graphics::{Color, Graphics, Text, mix};
use crate::window::{Action, App, Hit, Menu, Panel, Rail};
use std::path::PathBuf;
use std::sync::atomic::Ordering::Relaxed;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::DirectWrite::IDWriteTextLayout;
use windows::Win32::Graphics::Dwm::*;
use windows::core::Result;

const TITLE: f32 = 41.0;
const TOP: f32 = 86.0;
const STATUS: f32 = 39.0;
const DRIVE_STEP: f32 = 72.0;
const MENU_ROW: f32 = 27.0;

const PALETTE: [Color; 8] = [
    0x008f78, 0x286dd2, 0x884bcf, 0xd45d49, 0xc98d05, 0xbe5188, 0x2186a6, 0x568b41,
];
const LOGO: [Color; 7] = [
    0x3cd7c2, 0x4abde0, 0x5987eb, 0x8370ef, 0xa579e8, 0x6d56c1, 0x3271c1,
];

#[derive(Clone, Copy)]
pub(crate) struct Theme {
    pub(crate) background: Color,
    pub(crate) title: Color,
    toolbar: Color,
    rail: Color,
    pub(crate) panel: Color,
    pub(crate) raised: Color,
    pub(crate) border: Color,
    pub(crate) text: Color,
    pub(crate) muted: Color,
    pub(crate) accent: Color,
    used_space: Color,
    pub(crate) selected: Color,
    pub(crate) danger: Color,
}

impl Theme {
    pub(crate) fn new(light: bool) -> Self {
        if light {
            Self {
                background: 0xf5f7fb,
                title: 0xe7edf5,
                toolbar: 0xf0f3f8,
                rail: 0xeef2f8,
                panel: 0xffffff,
                raised: 0xe0e7f2,
                border: 0xc3cfdd,
                text: 0x1c2838,
                muted: 0x485c71,
                accent: 0x007e6f,
                used_space: 0x007e6f,
                selected: 0xccebe7,
                danger: 0xa42b32,
            }
        } else {
            Self {
                background: 0x12161b,
                title: 0x22272e,
                toolbar: 0x191e24,
                rail: 0x1c2127,
                panel: 0x20262e,
                raised: 0x2b333d,
                border: 0x3c4651,
                text: 0xf1f4f8,
                muted: 0xa9b4c1,
                accent: 0x51e4cc,
                used_space: 0x25d7bc,
                selected: 0x1a4543,
                danger: 0xffaaa6,
            }
        }
    }
}

pub struct Label {
    index: usize,
    rect: Rect,
    font: u16,
    text: LabelText,
}

enum LabelText {
    Single {
        caption: String,
        size: Option<String>,
        fade_width: Option<f32>,
    },
    Wrapped(IDWriteTextLayout),
}

fn config_path() -> Option<PathBuf> {
    Some(
        PathBuf::from(std::env::var_os("LOCALAPPDATA")?)
            .join("ScannerRS")
            .join("theme"),
    )
}

pub fn saved_theme() -> bool {
    config_path()
        .and_then(|path| std::fs::read_to_string(path).ok())
        .is_some_and(|text| text.trim() == "light")
}

pub fn save_theme(light: bool) {
    if let Some(path) = config_path() {
        let _ = std::fs::create_dir_all(path.parent().unwrap());
        let _ = std::fs::write(path, if light { "light" } else { "dark" });
    }
}

pub fn native_rounding(hwnd: HWND) -> bool {
    let preference = DWM_WINDOW_CORNER_PREFERENCE(2);
    unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&preference as *const DWM_WINDOW_CORNER_PREFERENCE).cast(),
            4,
        )
        .is_ok()
    }
}

pub fn paint(app: &mut App, g: &mut Graphics) -> Result<()> {
    let theme = Theme::new(app.light);
    app.hits.clear();
    g.begin(theme.background);
    titlebar(app, g, theme);
    toolbar(app, g, theme);
    sidebar(app, g, theme);
    if app.chart_tree().is_some() {
        draw_chart(app, g, theme);
    } else if app.pending.is_some() {
        scan_screen(app, g, theme);
    } else {
        overview(app, g, theme);
    }
    chart_controls(app, g, theme);
    if let Some(panel) = app.panel {
        draw_panel(app, g, theme, panel);
    }
    status(app, g, theme);
    if let Some(menu) = &app.menu {
        draw_menu(app, g, theme, menu);
    }
    draw_tooltip(app, g, theme);
    g.outline(
        Rect::new(0.5, 0.5, app.width - 1.0, app.height - 1.0),
        11.0,
        theme.border,
    );
    g.end()
}

fn add_hit(app: &mut App, rect: Rect, action: Action) {
    let tooltip = match action {
        Action::Back => app.t("Назад", "Go back"),
        Action::Up => app.t("На уровень выше", "Go up one level"),
        Action::Refresh => app.t("Пересканировать (F5)", "Rescan (F5)"),
        Action::Summary => app.t("Открыть обзор дисков", "Open drive overview"),
        Action::Drive(_) => app.t("Сканировать диск", "Scan drive"),
        Action::Pick => app.t("Выбрать папку для сканирования", "Choose a folder to scan"),
        Action::Programs => app.t("Открыть список программ", "Open installed programs"),
        Action::Bin => app.t("Открыть корзину", "Open Recycle Bin"),
        Action::Settings => app.t("Настройки", "Settings"),
        Action::About => app.t("О программе", "About Scanner RS"),
        Action::Min => app.t("Свернуть окно", "Minimize window"),
        Action::Max => app.t(
            "Развернуть или восстановить окно",
            "Maximize or restore window",
        ),
        Action::Close => app.t("Закрыть окно", "Close window"),
        Action::Minus => app.t("Уменьшить масштаб", "Zoom out"),
        Action::Plus => app.t("Увеличить масштаб", "Zoom in"),
        Action::Fit => app.t("Сбросить масштаб до 100%", "Reset zoom to 100%"),
        Action::TogglePanel => app.t(
            "Показать или скрыть крупные файлы",
            "Show or hide largest files",
        ),
        Action::Page(step) if step < 0 => app.t("Предыдущая страница", "Previous page"),
        Action::Page(_) => app.t("Следующая страница", "Next page"),
        _ => {
            app.hits.push(Hit {
                rect,
                action,
                tooltip: None,
            });
            return;
        }
    };
    app.hits.push(Hit {
        rect,
        action,
        tooltip: Some(tooltip),
    });
}

fn draw_tooltip(app: &App, g: &mut Graphics, theme: Theme) {
    let Some((anchor, text)) = app
        .hovered_tooltip()
        .filter(|(rect, _)| Some(*rect) == app.tooltip)
    else {
        return;
    };
    let style = Text::normal(13);
    let width = (g.measure(text, style) + 20.0).min(app.width - 12.0);
    let height = 28.0;
    let right_limit = (app.width - width - 6.0).max(6.0);
    let bottom_limit = (app.height - height - 6.0).max(6.0);
    let centered = (anchor.center().0 - width * 0.5).clamp(6.0, right_limit);
    let below = anchor.bottom() + 6.0;
    let above = anchor.y - height - 6.0;
    let y = if below <= bottom_limit { below } else { above };
    let (x, y) = if let Some(menu) = &app.menu {
        let menu = menu_rect(menu, app.width, app.height);
        let right = menu.x + menu.w + 8.0;
        let left = menu.x - width - 8.0;
        let aligned = (anchor.center().1 - height * 0.5).clamp(6.0, bottom_limit);
        if right <= right_limit {
            (right, aligned)
        } else if left >= 6.0 {
            (left, aligned)
        } else if menu.bottom() + 6.0 <= bottom_limit {
            (centered, menu.bottom() + 6.0)
        } else if menu.y - height - 6.0 >= 6.0 {
            (centered, menu.y - height - 6.0)
        } else {
            (centered, y)
        }
    } else {
        (centered, y)
    };
    let rect = Rect::new(x, y.clamp(6.0, bottom_limit), width, height);
    g.round(rect, 6.0, theme.panel);
    g.outline(rect, 6.0, theme.border);
    g.text(text, rect.inset(6.0), style.center(), theme.text);
}

fn button(app: &mut App, g: &mut Graphics, theme: Theme, rect: Rect, icon: &str, action: Action) {
    draw_button_hover(app, g, theme, rect, &action);
    let (x, y) = rect.center();
    g.icon(icon, x, y, theme.text);
    add_hit(app, rect, action);
}

fn draw_button_hover(app: &App, g: &mut Graphics, theme: Theme, rect: Rect, action: &Action) {
    let hovered = rect.contains(app.mouse.0, app.mouse.1) && app.menu.is_none();
    if hovered {
        g.round(
            rect.inset(2.0),
            6.0,
            if matches!(action, Action::Close) {
                0xb43840
            } else {
                theme.raised
            },
        );
    }
}

fn text_button(
    app: &mut App,
    g: &mut Graphics,
    theme: Theme,
    rect: Rect,
    icon: &str,
    text: &str,
    action: Action,
) {
    let hovered = rect.contains(app.mouse.0, app.mouse.1) && app.menu.is_none();
    if hovered {
        g.round(rect, 7.0, theme.raised);
    }
    g.icon(icon, rect.x + 17.0, rect.y + rect.h * 0.5, theme.text);
    g.text(
        text,
        Rect::new(rect.x + 35.0, rect.y, rect.w - 39.0, rect.h),
        Text::normal(15),
        theme.text,
    );
    add_hit(app, rect, action);
}

pub(crate) fn logo(g: &mut Graphics, center: (f32, f32), scale: f32) {
    let sweep = std::f32::consts::TAU / LOGO.len() as f32;
    for (i, color) in LOGO.iter().enumerate() {
        let a = chart::START + sweep * i as f32;
        if let Ok(logo) = g.wedge(
            center,
            (5.5 * scale, 13.4 * scale),
            (a + 0.037, a + sweep - 0.037),
        ) {
            g.shape(&logo, *color);
        }
    }
}

const TITLE_CONTROLS: f32 = 214.0;
const UPDATE_WIDTH: f32 = 225.0;

pub fn title_controls_start(app: &App) -> f32 {
    app.width
        - TITLE_CONTROLS
        - if app.update_label().is_some() {
            UPDATE_WIDTH
        } else {
            0.0
        }
}

fn titlebar(app: &mut App, g: &mut Graphics, t: Theme) {
    g.fill(Rect::new(0.0, 0.0, app.width, TITLE), t.title);
    g.fill(Rect::new(0.0, TITLE, app.width, 1.0), t.border);
    logo(g, (29.0, 21.0), 1.0);
    g.text(
        "Scanner RS",
        Rect::new(51.0, 1.0, title_controls_start(app) - 62.0, TITLE - 1.0),
        Text::strong(19),
        t.text,
    );
    if let Some((label, interactive)) = app.update_label() {
        let style = Text::strong(13);
        let width = (g.measure(&label, style) + 24.0).min(UPDATE_WIDTH - 12.0);
        let area = Rect::new(app.width - TITLE_CONTROLS - width - 8.0, 7.0, width, 27.0);
        let hover = interactive && area.contains(app.mouse.0, app.mouse.1) && app.menu.is_none();
        g.round(
            area,
            7.0,
            if hover {
                mix(t.selected, t.accent, 0.16)
            } else {
                t.selected
            },
        );
        g.outline(area, 7.0, mix(t.selected, t.accent, 0.45));
        g.text(&label, area.inset(6.0), style.center(), t.accent);
        if interactive {
            add_hit(app, area, Action::Update);
        }
    }
    for (i, (icon, action)) in [
        ("settings", Action::Settings),
        ("info", Action::About),
        ("min", Action::Min),
        ("max", Action::Max),
        ("close", Action::Close),
    ]
    .into_iter()
    .enumerate()
    {
        button(
            app,
            g,
            t,
            Rect::new(
                app.width - TITLE_CONTROLS + i as f32 * 42.0,
                5.0,
                41.0,
                34.0,
            ),
            icon,
            action,
        );
    }
}

fn toolbar(app: &mut App, g: &mut Graphics, t: Theme) {
    g.fill(
        Rect::new(0.0, TITLE + 1.0, app.width, TOP - TITLE),
        t.toolbar,
    );
    g.fill(Rect::new(0.0, TOP, app.width, 1.0), t.border);
    for (i, (icon, action)) in [
        ("back", Action::Back),
        ("up", Action::Up),
        ("refresh", Action::Refresh),
    ]
    .into_iter()
    .enumerate()
    {
        button(
            app,
            g,
            t,
            Rect::new(11.0 + i as f32 * 44.0, 46.0, 40.0, 36.0),
            icon,
            action,
        );
    }
    g.line((148.0, 53.0), (148.0, 75.0), 1.0, t.border);
    let field_width = (app.width * 0.23).clamp(149.0, 300.0);
    let field = Rect::new(app.width - field_width - 15.0, 49.0, field_width, 29.0);
    g.clip(Rect::new(157.0, 43.0, field.x - 164.0, 42.0));
    g.icon("folder", 171.0, 63.5, t.text);
    let main = app.t("Этот компьютер", "This PC");
    let main_width = g.measure(main, Text::normal(15)) + 6.0;
    let home = Rect::new(184.0, 47.0, main_width, 34.0);
    if home.contains(app.mouse.0, app.mouse.1) {
        g.round(home, 5.0, t.raised);
    }
    g.text(main, home, Text::normal(15), t.text);
    add_hit(app, home, Action::Summary);
    let mut x = home.right() + 8.0;
    let current = app.path().or_else(|| app.pending.clone());
    if let Some(path) = current {
        let mut crumbs: Vec<_> = path.ancestors().take(6).map(PathBuf::from).collect();
        crumbs.reverse();
        for crumb in crumbs {
            if x + 24.0 > field.x {
                break;
            }
            g.text(
                "›",
                Rect::new(x, 48.0, 14.0, 32.0),
                Text::normal(19),
                t.muted,
            );
            x += 16.0;
            let name = crumb.file_name().map_or_else(
                || {
                    format!(
                        "{} ({})",
                        app.t("Диск", "Drive"),
                        crumb.display().to_string().trim_end_matches('\\')
                    )
                },
                |name| name.to_string_lossy().into_owned(),
            );
            let width = (g.measure(&name, Text::normal(15)) + 8.0).min(field.x - x - 8.0);
            let area = Rect::new(x, 48.0, width, 32.0);
            if area.contains(app.mouse.0, app.mouse.1) {
                g.round(area, 5.0, t.raised);
            }
            g.text(&name, area, Text::normal(15), t.text);
            add_hit(app, area, Action::Enter(crumb));
            x += width;
        }
    }
    g.unclip();
    g.round(field, 7.0, t.title);
    g.outline(field, 7.0, if app.search { t.accent } else { t.border });
    g.icon("search", field.x + 19.0, field.y + field.h * 0.5, t.muted);
    let query = String::from_utf16_lossy(&app.query);
    let content = Rect::new(field.x + 34.0, field.y, field.w - 89.0, field.h);
    if query.is_empty() {
        g.text(app.t("Поиск", "Search"), content, Text::normal(15), t.muted);
    } else {
        g.text(&query, content, Text::normal(15), t.text);
    }
    if app.search {
        let cursor = (content.x + g.measure(&query, Text::normal(15))).min(content.right() - 2.0);
        g.line(
            (cursor + 1.0, field.y + 7.0),
            (cursor + 1.0, field.bottom() - 7.0),
            1.0,
            t.accent,
        );
    }
    let hint = Rect::new(field.right() - 52.0, field.y + 5.0, 44.0, 19.0);
    g.round(hint, 4.0, t.raised);
    g.text("Ctrl F", hint, Text::normal(11).center(), t.muted);
    add_hit(app, field, Action::Search);
}

pub fn drive_slots(height: f32) -> usize {
    ((height - 291.0) / DRIVE_STEP).floor().max(1.0) as usize
}

fn sidebar(app: &mut App, g: &mut Graphics, t: Theme) {
    let width = Rail::new(app.width, app.height).width;
    let bottom = app.height - STATUS;
    g.fill(Rect::new(0.0, TOP + 1.0, width, bottom - TOP), t.rail);
    g.line((width, TOP), (width, bottom), 1.0, t.border);
    g.text(
        app.t("Диски", "Drives"),
        Rect::new(16.0, 97.0, 115.0, 35.0),
        Text::strong(16),
        t.text,
    );
    let start = app.drive_scroll.min(app.drives.len().saturating_sub(1));
    let end = (start + drive_slots(app.height)).min(app.drives.len());
    for (row, index) in (start..end).enumerate() {
        let d = &app.drives[index];
        let r = Rect::new(
            10.0,
            138.0 + row as f32 * DRIVE_STEP,
            width - 20.0,
            DRIVE_STEP - 6.0,
        );
        let selected = app.drive().is_some_and(|drive| drive.root == d.root)
            || app.pending.as_ref().is_some_and(|path| path == &d.root);
        if selected || r.contains(app.mouse.0, app.mouse.1) {
            g.round(r, 8.0, if selected { t.selected } else { t.raised });
        }
        let label = if d.name.is_empty() {
            format!("{} ({})", app.t("Диск", "Drive"), d.letter())
        } else {
            format!("{} ({})", d.name, d.letter())
        };
        g.icon("drive", r.x + 25.0, r.y + r.h * 0.5, t.text);
        let text_x = r.x + 50.0;
        g.text(
            &label,
            Rect::new(text_x, r.y + 4.0, r.w - 54.0, 24.0),
            Text::strong(15),
            t.text,
        );
        let ratio = if d.total > 0 {
            d.total.saturating_sub(d.free) as f32 / d.total as f32
        } else {
            0.0
        };
        let meter = Rect::new(text_x + 2.0, r.y + 31.0, r.w - 60.0, 7.0);
        g.round(meter, 3.5, mix(t.muted, t.rail, 0.5));
        if ratio > 0.0 {
            g.round(
                Rect::new(meter.x, meter.y, meter.w * ratio, meter.h),
                3.5,
                t.used_space,
            );
        }
        let line = if d.total > 0 {
            format!(
                "{} {} {}",
                disk::size(d.total.saturating_sub(d.free), app.ru),
                app.t("из", "of"),
                disk::size(d.total, app.ru)
            )
        } else {
            app.t("Выбрать диск", "Select drive").into()
        };
        g.text(
            &line,
            Rect::new(text_x, r.y + 41.0, r.w - 55.0, 19.0),
            Text::normal(13),
            t.text,
        );
        add_hit(app, r, Action::Drive(index));
    }
    let line = 138.0 + (end - start) as f32 * DRIVE_STEP + 8.0;
    g.line((15.0, line), (width - 15.0, line), 1.0, t.border);
    text_button(
        app,
        g,
        t,
        Rect::new(14.0, line + 8.0, width - 28.0, 34.0),
        "folder",
        app.t("Выбрать папку", "Choose folder"),
        Action::Pick,
    );
    g.line(
        (15.0, bottom - 82.0),
        (width - 15.0, bottom - 82.0),
        1.0,
        t.border,
    );
    text_button(
        app,
        g,
        t,
        Rect::new(14.0, bottom - 75.0, width - 28.0, 33.0),
        "apps",
        app.t("Программы", "Programs"),
        Action::Programs,
    );
    text_button(
        app,
        g,
        t,
        Rect::new(14.0, bottom - 39.0, width - 28.0, 33.0),
        "trash",
        app.t("Корзина", "Recycle Bin"),
        Action::Bin,
    );
}

fn sector_color(app: &App, sector: &Sector, theme: Theme) -> Color {
    if sector.entry == Entry::Other {
        return mix(
            PALETTE[sector.hue % PALETTE.len()],
            theme.rail,
            if sector.depth == 0 { 0.53 } else { 0.42 },
        );
    }
    let hue = if app.by_type {
        if matches!(sector.entry, Entry::Folder(_)) {
            sector.hue
        } else {
            let (name, _) = app.entry_info(sector.entry);
            match name
                .rsplit('.')
                .next()
                .unwrap_or("")
                .to_ascii_lowercase()
                .as_str()
            {
                "mp4" | "mkv" | "mov" | "avi" => 2,
                "jpg" | "png" | "webp" | "jpeg" | "heic" => 3,
                "zip" | "7z" | "rar" | "tar" => 4,
                "exe" | "dll" | "msi" => 1,
                "docx" | "pdf" | "txt" | "xlsx" => 0,
                _ => 6,
            }
        }
    } else {
        sector.hue
    };
    let brightness = if sector.depth == 0 {
        0.0
    } else {
        0.13 + (sector.depth as f32 * 0.067) + ((sector.a * 151.7).sin() + 1.0) * 0.039
    };
    mix(PALETTE[hue % PALETTE.len()], 0xcdf9ff, brightness)
}

fn draw_chart(app: &mut App, g: &mut Graphics, t: Theme) {
    let (cx, cy, radius) = app.camera.geometry(app.chart);
    let scanning = app.is_rebuilding_chart();
    g.clip(app.chart);
    if app.shapes.len() != app.sectors.len() {
        app.shapes = app
            .sectors
            .iter()
            .map(|s| {
                let r0 = s.inner * radius + 0.63;
                let r1 = s.outer * radius - 0.63;
                let pad = (0.78 / ((r0 + r1) * 0.5).max(1.0)).min((s.b - s.a) * 0.29);
                g.wedge((cx, cy), (r0, r1), (s.a + pad, s.b - pad)).ok()
            })
            .collect();
        app.labels = labels(app, g, cx, cy, radius);
    }
    let hovered = app.hover_sector.and_then(|id| app.sectors.get(id));
    let chain = hovered.and_then(|s| app.entry_path(s.entry));
    let search = (app.panel == Some(Panel::Search))
        .then(|| String::from_utf16_lossy(&app.query).to_lowercase())
        .filter(|s| !s.is_empty());
    let mut colors = Vec::with_capacity(app.sectors.len());
    for (i, sector) in app.sectors.iter().enumerate() {
        let color = sector_color(app, sector, t);
        let highlight = app.hover_sector == Some(i)
            || chain.as_ref().is_some_and(|path| {
                matches!(sector.entry, Entry::Folder(_))
                    && app
                        .entry_path(sector.entry)
                        .is_some_and(|item| path.starts_with(item))
            });
        let color = if highlight {
            mix(color, 0xffffff, 0.19)
        } else if search.as_ref().is_some_and(|needle| {
            !app.entry_info(sector.entry)
                .0
                .to_lowercase()
                .contains(needle)
        }) {
            mix(color, t.background, 0.66)
        } else {
            color
        };
        let color = if scanning {
            let r = (color >> 16) & 255;
            let g = (color >> 8) & 255;
            let b = color & 255;
            ((2126 * r + 7152 * g + 722 * b + 5000) / 10000) * 0x010101
        } else {
            color
        };
        if let Some(shape) = &app.shapes[i] {
            g.shape(shape, color);
        }
        colors.push(color);
    }
    for label in &app.labels {
        let fg = readable(colors[label.index]);
        let style = Text::strong(label.font).center();
        match &label.text {
            LabelText::Single {
                caption,
                size,
                fade_width,
            } => {
                let mut row = label.rect;
                if size.is_some() {
                    row.h *= 0.5;
                }
                if let Some(full_width) = fade_width {
                    let visible = Rect::new(row.x + 4.0, row.y, row.w - 8.0, row.h);
                    g.faded_text(caption, visible, *full_width, Text::strong(label.font), fg);
                } else {
                    g.text(caption, row, style, fg);
                }
                if let Some(size) = size {
                    row.y += row.h;
                    g.text(
                        size,
                        row,
                        Text::strong(label.font.saturating_sub(1)).center(),
                        fg,
                    );
                }
            }
            LabelText::Wrapped(layout) => {
                g.draw_text_layout(layout, wrapped_text_rect(label.rect), fg);
            }
        }
    }
    let center = radius * CENTER;
    if scanning {
        draw_scan_center(app, g, t, (cx, cy), center);
        g.unclip();
        return;
    }
    let tree = app.chart_tree().unwrap();
    let focus = app.chart_focus();
    let node = tree.folder(focus);
    let primary = if focus == 0 {
        app.drive().filter(|d| d.root == tree.root && d.total > 0)
    } else {
        None
    };
    g.circle(cx, cy, center - 0.5, t.background);
    if app.sectors.is_empty() {
        g.outline(
            Rect::new(cx - center, cy - center, center * 2.0, center * 2.0),
            center,
            t.border,
        );
    }
    let width = center * 1.83;
    let digits = (center * 0.44).clamp(20.0, 47.0) as u16;
    g.icon(
        if primary.is_some() { "drive" } else { "folder" },
        cx,
        cy - center * 0.54,
        t.text,
    );
    g.text(
        &disk::size(
            primary.map_or(node.size, |d| d.total.saturating_sub(d.free)),
            app.ru,
        ),
        Rect::new(cx - width * 0.5, cy - center * 0.38, width, center * 0.67),
        Text::strong(digits).center(),
        t.text,
    );
    let fraction = if let Some(d) = primary {
        format!(
            "{} {}",
            app.t("занято из", "used of"),
            disk::size(d.total, app.ru)
        )
    } else {
        tree.name(focus)
    };
    g.text(
        &fraction,
        Rect::new(cx - width * 0.5, cy + center * 0.22, width, center * 0.34),
        Text::normal(14).center(),
        t.muted,
    );
    let extra = if let Some(d) = primary {
        format!(
            "{:.0}%",
            d.total.saturating_sub(d.free) as f64 * 100.0 / d.total as f64
        )
    } else if node.state == State::Unreadable {
        app.t("Нет доступа", "Access denied").into()
    } else {
        format!("{} {}", disk::number(node.files), app.t("файлов", "files"))
    };
    g.text(
        &extra,
        Rect::new(cx - width * 0.5, cy + center * 0.56, width, center * 0.26),
        Text::strong(15).center(),
        t.accent,
    );
    g.unclip();

    if let Some((sector, path)) = hovered.zip(chain.as_ref()) {
        let (name, bytes) = app.entry_info(sector.entry);
        let w = (app.width - app.chart.x - 26.0).clamp(180.0, 345.0);
        let x = (app.mouse.0 + 14.0).clamp(app.chart.x + 7.0, app.width - w - 10.0);
        let y = if app.mouse.1 + 70.0 < app.height - STATUS {
            app.mouse.1 + 15.0
        } else {
            app.mouse.1 - 64.0
        };
        let tooltip = Rect::new(x, y, w, 52.0);
        g.round(tooltip, 8.0, t.panel);
        g.outline(tooltip, 8.0, t.border);
        g.text(
            &format!("{name}  ·  {}", disk::size(bytes, app.ru)),
            Rect::new(x + 12.0, y + 3.0, w - 24.0, 24.0),
            Text::strong(14),
            t.text,
        );
        g.text(
            &path.display().to_string(),
            Rect::new(x + 12.0, y + 25.0, w - 24.0, 22.0),
            Text::normal(12),
            t.muted,
        );
    }
}

fn readable(color: Color) -> Color {
    let linear = |shift| {
        let ch = ((color >> shift) & 255u32) as f32 / 255.0;
        if ch <= 0.04045 {
            ch / 12.92
        } else {
            ((ch + 0.055) / 1.055).powf(2.4)
        }
    };
    let luminance = 0.2126 * linear(16) + 0.7152 * linear(8) + 0.0722 * linear(0);
    if luminance > 0.22 { 0x101a24 } else { 0xffffff }
}

fn labels(app: &App, g: &mut Graphics, cx: f32, cy: f32, radius: f32) -> Vec<Label> {
    const MIN_LABEL_WIDTH: f32 = 26.0;
    const MAX_LABEL_WIDTH: f32 = 210.0;
    let mut order: Vec<_> = app
        .sectors
        .iter()
        .enumerate()
        .filter(|(_, s)| {
            matches!(s.entry, Entry::Folder(_)) && (s.b - s.a) * s.outer * radius >= MIN_LABEL_WIDTH
        })
        .map(|(i, s)| (i, s.depth, s.b - s.a))
        .collect();
    order.sort_unstable_by(|a, b| a.1.cmp(&b.1).then_with(|| b.2.total_cmp(&a.2)));
    let mut labels: Vec<Label> = Vec::new();
    for (index, depth, _) in order {
        if labels.len() >= 65 {
            break;
        }
        let sector = &app.sectors[index];
        let (caption, bytes) = app.entry_info(sector.entry);
        let font = if depth == 0 {
            (radius * 0.065).clamp(13.0, 23.0) as u16
        } else {
            (radius * 0.045).clamp(11.0, 16.0) as u16
        };
        let style = Text::strong(font).center();
        let (caption_width, caption_height) = g.text_size(&caption, style);
        let line = (f32::from(font) + 3.0).max(caption_height.ceil() + 1.0);
        let width = (caption_width + 9.0).max(MIN_LABEL_WIDTH);
        let angle = (sector.a + sector.b) * 0.5;
        let centers = [0.50, 0.56, 0.62, 0.68, 0.44, 0.38].map(|position| {
            let (dx, dy) = chart::polar(
                (sector.inner + (sector.outer - sector.inner) * position) * radius,
                angle,
            );
            (cx + dx, cy + dy)
        });
        let fits = |(x, y): (f32, f32), w, h| {
            let rect = Rect::new(x - w * 0.5, y - h * 0.5, w, h);
            (corners_fit(rect, app.chart, sector, (cx, cy), radius)
                && !labels.iter().any(|label| overlap(rect, label.rect)))
            .then_some(rect)
        };
        let place = |w, h| {
            if w > MAX_LABEL_WIDTH {
                return None;
            }
            centers.iter().find_map(|&center| fits(center, w, h))
        };
        let widest = |height, min_width: f32, max_width: f32| {
            if max_width < min_width {
                return None;
            }
            if let Some(rect) = place(max_width, height) {
                return Some(rect);
            }
            let mut best = None;
            let mut min_width = min_width;
            for center in centers {
                let Some(rect) = fits(center, min_width, height) else {
                    continue;
                };
                best = Some(rect);
                let mut high = max_width;
                while high - min_width > 0.5 {
                    let width = (min_width + high) * 0.5;
                    if let Some(rect) = fits(center, width, height) {
                        min_width = width;
                        best = Some(rect);
                    } else {
                        high = width;
                    }
                }
            }
            best
        };
        let size = (depth == 0).then(|| disk::size(bytes, app.ru));
        let size_width = size
            .as_ref()
            .map_or(0.0, |size| g.measure(size, style) + 6.0);
        let full = size
            .as_ref()
            .and_then(|_| place(width.max(size_width), line * 2.0))
            .map(|rect| (rect, true))
            .or_else(|| place(width, line).map(|rect| (rect, false)));
        let wrapped = if full.is_none() {
            widest(
                f32::from(font) * 2.7,
                MIN_LABEL_WIDTH.max(width * 0.5),
                (width - 2.0).min(MAX_LABEL_WIDTH),
            )
            .and_then(|rect| {
                g.two_line_layout(&caption, wrapped_text_rect(rect), style)
                    .map(|layout| (rect, LabelText::Wrapped(layout)))
            })
        } else {
            None
        };
        let placed = wrapped.or_else(|| {
            let (rect, show_size) = full.or_else(|| {
                let rect = widest(line, MIN_LABEL_WIDTH, width.min(MAX_LABEL_WIDTH))?;
                let with_size = size
                    .as_ref()
                    .and_then(|_| place(rect.w.max(size_width), line * 2.0));
                Some(with_size.map_or((rect, false), |rect| (rect, true)))
            })?;
            Some((
                rect,
                LabelText::Single {
                    caption,
                    size: if show_size { size } else { None },
                    fade_width: (caption_width > rect.w - 8.0).then_some(caption_width + 9.0),
                },
            ))
        });
        if let Some((rect, text)) = placed {
            labels.push(Label {
                index,
                rect,
                font,
                text,
            });
        }
    }
    labels
}

fn wrapped_text_rect(rect: Rect) -> Rect {
    Rect::new(rect.x + 4.0, rect.y, rect.w - 8.0, rect.h)
}

fn corners_fit(rect: Rect, view: Rect, sector: &Sector, center: (f32, f32), radius: f32) -> bool {
    let nearest_x = center.0.clamp(rect.x, rect.right()) - center.0;
    let nearest_y = center.1.clamp(rect.y, rect.bottom()) - center.1;
    if nearest_x.hypot(nearest_y) < sector.inner * radius + 1.0 {
        return false;
    }
    for x in [rect.x, rect.right()] {
        for y in [rect.y, rect.bottom()] {
            if !view.contains(x, y) {
                return false;
            }
            let (dx, dy) = (x - center.0, y - center.1);
            let r = dx.hypot(dy);
            let a = (dy.atan2(dx) - chart::START).rem_euclid(std::f32::consts::TAU) + chart::START;
            if r > sector.outer * radius - 1.0 || a <= sector.a || a >= sector.b {
                return false;
            }
        }
    }
    true
}

fn overlap(a: Rect, b: Rect) -> bool {
    a.x < b.right() && a.right() > b.x && a.y < b.bottom() && a.bottom() > b.y
}

fn draw_scan_center(app: &App, g: &mut Graphics, t: Theme, center: (f32, f32), radius: f32) {
    let (cx, cy) = center;
    let outer = radius * 0.9;
    let inner = outer - (radius * 0.08).clamp(2.0, 6.0).min(outer * 0.3);
    let start = -std::f32::consts::FRAC_PI_2;
    let span = std::f32::consts::TAU - 0.006;
    let fraction = app.scan_fraction();
    g.circle(cx, cy, radius, t.background);
    if let Ok(track) = g.wedge(center, (inner, outer), (start, start + span)) {
        g.shape(&track, t.border);
    }
    if let Some(fraction) = fraction
        && fraction > 0.0
        && let Ok(arc) = g.wedge(center, (inner, outer), (start, start + span * fraction))
    {
        g.shape(&arc, t.used_space);
    }

    // Both text rows fit inside a square inscribed in the ring, with padding.
    let side = inner * 1.26;
    let x = cx - side * 0.5;
    let headline = fraction.map_or_else(
        || disk::size(app.progress.bytes, app.ru),
        |fraction| format!("{:.0}%", fraction * 100.0),
    );
    let title = if app.control.paused.load(Relaxed) {
        app.t("Пауза", "Paused")
    } else {
        app.t("Сканирование", "Scanning")
    };
    let title_style = Text::normal((side * 0.16).clamp(9.0, 15.0) as u16).center();
    let show_title = g.measure(title, title_style) + 2.0 <= side;
    let headline_row = if show_title {
        Rect::new(x, cy - side * 0.5, side, side * 0.62)
    } else {
        Rect::new(x, cy - side * 0.5, side, side)
    };
    let mut digits = (side * 0.38).clamp(12.0, 44.0) as u16;
    while digits > 9 && g.measure(&headline, Text::strong(digits)) + 2.0 > side {
        digits -= 1;
    }
    if side >= 14.0 {
        g.text(
            &headline,
            headline_row,
            Text::strong(digits).center(),
            t.text,
        );
    }
    if show_title {
        g.text(
            title,
            Rect::new(x, cy + side * 0.12, side, side * 0.32),
            title_style,
            t.muted,
        );
    }
}

fn scan_screen(app: &App, g: &mut Graphics, t: Theme) {
    let (cx, cy, radius) = app.camera.geometry(app.chart);
    let center = radius * CENTER;
    let width = app.chart.w.min(440.0);
    g.clip(app.chart);
    draw_scan_center(app, g, t, (cx, cy), center);
    g.text(
        &format!(
            "{} {}",
            disk::number(app.progress.files),
            app.t("файлов", "files")
        ),
        Rect::new(cx - width / 2.0, cy + center + 10.0, width, 25.0),
        Text::normal(15).center(),
        t.muted,
    );
    let path = if app.progress.path.as_os_str().is_empty() {
        app.pending.as_ref().unwrap()
    } else {
        &app.progress.path
    };
    g.text(
        &path.display().to_string(),
        Rect::new(cx - width / 2.0, cy + center + 35.0, width, 23.0),
        Text::normal(13).center(),
        t.muted,
    );
    g.unclip();
}

fn overview(app: &mut App, g: &mut Graphics, t: Theme) {
    let (cx, cy) = app.chart.center();
    let width = app.chart.w.min(440.0);
    let drives: Vec<_> = app
        .drives
        .iter()
        .enumerate()
        .filter(|(_, d)| !app.excluded.contains(&d.root))
        .collect();
    let total = drives.iter().map(|(_, d)| d.total).sum::<u64>();
    let free = drives.iter().map(|(_, d)| d.free).sum::<u64>();
    g.text(
        app.t("Обзор дисков", "Drive overview"),
        Rect::new(cx - width / 2.0, cy - 94.0, width, 43.0),
        Text::strong(27).center(),
        t.text,
    );
    let overview = if total > 0 {
        format!(
            "{} {}   ·   {} {}",
            disk::size(total.saturating_sub(free), app.ru),
            app.t("занято", "used"),
            disk::size(free, app.ru),
            app.t("свободно", "free")
        )
    } else {
        app.t("Выберите диск или папку", "Select a drive or folder")
            .into()
    };
    g.text(
        &overview,
        Rect::new(cx - width / 2.0, cy - 48.0, width, 28.0),
        Text::normal(16).center(),
        t.muted,
    );
    let items = drives
        .into_iter()
        .take(6)
        .map(|(i, drive)| (i, drive.letter()))
        .collect::<Vec<_>>();
    for (row, (i, letter)) in items.into_iter().enumerate() {
        let r = Rect::new(cx - 125.0, cy - 9.0 + row as f32 * 31.0, 250.0, 30.0);
        if r.bottom() > app.chart.bottom() - 10.0 {
            break;
        }
        text_button(app, g, t, r, "drive", &letter, Action::Drive(i));
    }
}

fn chart_controls(app: &mut App, g: &mut Graphics, t: Theme) {
    let y = app.height - STATUS - 48.0;
    let x = app.width - 146.0;
    let rail = Rail::new(app.width, app.height);
    let files = Rect::new(rail.width + 17.0, y, 167.0, 34.0);
    g.round(
        files,
        8.0,
        if app.panel == Some(Panel::Files) {
            t.selected
        } else {
            t.title
        },
    );
    g.outline(files, 8.0, t.border);
    text_button(
        app,
        g,
        t,
        files,
        "list",
        app.t("Крупные файлы", "Largest files"),
        Action::TogglePanel,
    );
    let zoom = Rect::new(x, y, 132.0, 34.0);
    g.round(zoom, 8.0, t.title);
    g.outline(zoom, 8.0, t.border);
    let zoom_text = Text::normal(14).center();
    let can_reset = app.camera.zoom != 1.0;
    if can_reset {
        let reset = Rect::new(x - 42.0, y, 33.0, 34.0);
        g.round(reset, 8.0, t.title);
        g.outline(reset, 8.0, t.border);
        draw_button_hover(app, g, t, reset, &Action::Fit);
        g.text("1:1", reset, zoom_text, t.text);
        add_hit(app, reset, Action::Fit);
    }
    button(
        app,
        g,
        t,
        Rect::new(x + 2.0, y + 1.0, 35.0, 32.0),
        "minus",
        Action::Minus,
    );
    button(
        app,
        g,
        t,
        Rect::new(x + 95.0, y + 1.0, 35.0, 32.0),
        "plus",
        Action::Plus,
    );
    let middle = Rect::new(x + 37.0, y, 58.0, 34.0);
    g.text(
        &format!("{:.0}%", app.camera.zoom * 100.0),
        middle,
        zoom_text,
        t.text,
    );
    if can_reset {
        add_hit(app, middle, Action::Fit);
    }
}

pub fn panel_rect(width: f32, height: f32) -> Rect {
    let size = (width * 0.37).clamp(255.0, 405.0);
    Rect::new(
        width - size - 15.0,
        TOP + 10.0,
        size,
        height - TOP - STATUS - 68.0,
    )
}

pub fn page_size(height: f32) -> usize {
    ((panel_rect(800.0, height).h - 77.0) / 31.0)
        .floor()
        .max(1.0) as usize
}

fn draw_panel(app: &mut App, g: &mut Graphics, t: Theme, panel: Panel) {
    let r = panel_rect(app.width, app.height);
    g.round(r, 10.0, t.panel);
    g.outline(r, 10.0, t.border);
    let header = match panel {
        Panel::Files => app.t("Крупнейшие файлы", "Largest files"),
        Panel::Folders => app.t("Папки и файлы", "Folders and files"),
        Panel::Search => app.t("Результаты поиска", "Search results"),
        Panel::Changes => app.t("Что выросло?", "What grew?"),
    };
    g.text(
        header,
        Rect::new(r.x + 13.0, r.y + 4.0, r.w - 24.0, 34.0),
        Text::strong(17),
        t.text,
    );
    let page_size = page_size(app.height);
    let start = (app.list_page * page_size).min(app.rows.len());
    let end = (start + page_size).min(app.rows.len());
    if start == end {
        let empty = match panel {
            Panel::Search if app.query.is_empty() => app.t("Введите название", "Enter a name"),
            Panel::Search => app.t("Совпадений нет", "No matches"),
            Panel::Changes => app.t(
                "Изменения появятся после повторного обхода",
                "Changes appear after a rescan",
            ),
            _ => app.t("Нет данных", "No data"),
        };
        g.text(
            empty,
            Rect::new(r.x + 13.0, r.y + 43.0, r.w - 26.0, 31.0),
            Text::normal(13),
            t.muted,
        );
    }
    let Some(tree) = app.tree.as_deref() else {
        return;
    };
    for (i, row) in app.rows[start..end].iter().enumerate() {
        let y = r.y + 39.0 + i as f32 * 31.0;
        let rect = Rect::new(r.x + 6.0, y, r.w - 12.0, 29.0);
        if rect.contains(app.mouse.0, app.mouse.1) {
            g.round(rect, 5.0, t.raised);
        }
        g.icon(
            if row.is_folder() { "folder" } else { "list" },
            rect.x + 14.0,
            y + 14.0,
            t.muted,
        );
        g.text(
            &row.name,
            Rect::new(rect.x + 28.0, y, rect.w - 116.0, 29.0),
            Text::normal(14),
            t.text,
        );
        let size = row.delta.map_or_else(
            || disk::size(row.size, app.ru),
            |delta| {
                format!(
                    "{}{}",
                    if delta < 0 { "−" } else { "+" },
                    disk::size(delta.unsigned_abs() as u64, app.ru)
                )
            },
        );
        let value_color = match row.delta {
            Some(value) if value > 0 => t.danger,
            Some(_) => t.accent,
            _ => t.muted,
        };
        g.text(
            &size,
            Rect::new(rect.right() - 85.0, y, 77.0, 29.0),
            Text::normal(13).right(),
            value_color,
        );
        app.hits.push(Hit {
            rect,
            tooltip: None,
            action: row.action(tree),
        });
    }
    let y = r.bottom() - 33.0;
    let status = if start < end {
        format!("{}–{} / {}", start + 1, end, app.rows.len())
    } else {
        String::new()
    };
    g.text(
        &status,
        Rect::new(r.x + 13.0, y, 140.0, 29.0),
        Text::normal(12),
        t.muted,
    );
    if start > 0 {
        button(
            app,
            g,
            t,
            Rect::new(r.right() - 74.0, y, 30.0, 29.0),
            "back",
            Action::Page(-1),
        );
    }
    if end < app.rows.len() {
        button(
            app,
            g,
            t,
            Rect::new(r.right() - 39.0, y, 30.0, 29.0),
            "next",
            Action::Page(1),
        );
    }
}

fn status(app: &App, g: &mut Graphics, t: Theme) {
    let y = app.height - STATUS;
    g.fill(Rect::new(0.0, y, app.width, STATUS), t.title);
    g.line((0.0, y), (app.width, y), 1.0, t.border);
    let (label, done) = if !app.status_override.is_empty() {
        (app.status_override.as_str(), false)
    } else if app.pending.is_some() {
        let label = if app.control.paused.load(Relaxed) {
            app.t("Сканирование приостановлено", "Scan paused")
        } else {
            app.t("Сканирование…", "Scanning…")
        };
        (label, false)
    } else if let Some(tree) = &app.tree {
        if tree.folder(app.focus).state == State::Unreadable {
            (app.t("Нет доступа к папке", "Folder unavailable"), false)
        } else if tree.approximate {
            (
                app.t(
                    "Сканирование завершено · часть размеров логическая",
                    "Scan complete · some sizes are logical",
                ),
                true,
            )
        } else {
            (app.t("Сканирование завершено", "Scan complete"), true)
        }
    } else {
        (app.t("Готово", "Ready"), false)
    };
    if done {
        g.circle(21.0, y + 19.5, 8.5, t.accent);
        g.icon("check", 21.0, y + 19.5, t.background);
    } else {
        g.circle(21.0, y + 19.5, 4.0, t.accent);
    }
    let right = (app.width * 0.43).max(245.0);
    g.text(
        label,
        Rect::new(37.0, y, app.width - right - 45.0, STATUS),
        Text::normal(14),
        t.text,
    );
    let current_count = app
        .tree
        .as_ref()
        .map(|tree| tree.folder(app.focus).files)
        .unwrap_or(app.progress.files);
    let tail = if let Some(drive) = app.drive() {
        let disk_label = format!(
            "{} {}",
            disk::size(drive.free, app.ru),
            app.t("свободно", "free")
        );
        let tree = app.tree.as_ref().unwrap();
        let missing = drive
            .total
            .saturating_sub(drive.free)
            .saturating_sub(tree.folder(0).size);
        if missing >= 1024 * 1024 && app.width > 860.0 {
            format!(
                "  |  {} {}  |  {disk_label}",
                disk::size(missing, app.ru),
                app.t("не учтено", "unaccounted")
            )
        } else {
            format!("  |  {disk_label}")
        }
    } else {
        String::new()
    };
    let label = format!(
        "{} {}{tail}",
        disk::number(current_count),
        app.t("файлов", "files")
    );
    g.text(
        &label,
        Rect::new(app.width - right, y, right - 15.0, STATUS),
        Text::normal(13).right(),
        t.text,
    );
}

pub fn menu_rect(menu: &Menu, width: f32, height: f32) -> Rect {
    let w = if menu.items.iter().any(|item| item.text.chars().count() > 35) {
        370.0
    } else {
        278.0
    };
    let h = menu.items.len() as f32 * MENU_ROW + 12.0;
    Rect::new(
        menu.x.min(width - w - 8.0).max(8.0),
        menu.y.min(height - h - 8.0).max(8.0),
        w,
        h,
    )
}

pub fn menu_row(menu: Rect, index: usize) -> Rect {
    Rect::new(
        menu.x + 5.0,
        menu.y + 5.0 + index as f32 * MENU_ROW,
        menu.w - 10.0,
        MENU_ROW,
    )
}

pub fn menu_hit(menu: &Menu, width: f32, height: f32, x: f32, y: f32) -> Option<usize> {
    let mut r = menu_row(menu_rect(menu, width, height), 0);
    r.h = menu.items.len() as f32 * MENU_ROW;
    if !r.contains(x, y) {
        return None;
    }
    let i = ((y - r.y) / MENU_ROW) as usize;
    (i < menu.items.len()).then_some(i)
}

fn draw_menu(app: &App, g: &mut Graphics, t: Theme, menu: &Menu) {
    let r = menu_rect(menu, app.width, app.height);
    g.round(
        Rect::new(r.x + 3.0, r.y + 4.0, r.w, r.h),
        9.0,
        mix(t.background, 0, 0.31),
    );
    g.round(r, 9.0, t.panel);
    g.outline(r, 9.0, t.border);
    for (index, item) in menu.items.iter().enumerate() {
        let row = menu_row(r, index);
        if menu.hover == Some(index) {
            g.round(row, 5.0, t.raised);
        }
        let color = if item.danger { t.danger } else { t.text };
        let icon = match &item.action {
            Action::Theme if app.light => Some("moon"),
            Action::Theme => Some("sun"),
            Action::Color => Some("palette"),
            Action::Folders => Some("folder"),
            Action::Changes => Some("trend-up"),
            Action::Export => Some("export"),
            Action::ExplorerIntegration => Some("explorer"),
            Action::Pause if app.control.paused.load(Relaxed) => Some("play"),
            Action::Pause => Some("pause"),
            Action::Cancel => Some("stop"),
            Action::Enter(_) => Some("pie-chart"),
            Action::ToggleHidden(path) if app.contents_hidden(path) => Some("eye"),
            Action::ToggleHidden(_) => Some("eye-off"),
            Action::Rescan(_) => Some("refresh"),
            Action::Open(_) => Some("external-link"),
            Action::Reveal(_) => Some("explorer"),
            Action::Copy(_) => Some("copy"),
            Action::Properties(_) => Some("info"),
            Action::Uninstall(_) => Some("app-remove"),
            Action::Recycle(_) => Some("trash"),
            Action::Delete(_) => Some("trash-delete"),
            Action::ToggleSummary(index) if app.drive_excluded(*index) => Some("eye"),
            Action::ToggleSummary(_) => Some("eye-off"),
            Action::Drive(_) => Some("drive"),
            Action::Bin => Some("trash"),
            Action::EmptyBin => Some("trash-delete"),
            _ => None,
        };
        let mut text_x = row.x + 10.0;
        if let Some(icon) = icon {
            g.icon(icon, row.x + 18.0, row.center().1, color);
            text_x = row.x + 35.0;
        }
        g.text(
            &item.text,
            Rect::new(text_x, row.y, row.x + row.w - text_x - 10.0, row.h),
            Text::normal(14),
            color,
        );
    }
}
