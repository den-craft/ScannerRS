use crate::chart::{Rect, polar};
use std::collections::HashMap;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::core::{Result, w};

pub type Color = u32;

pub fn mix(a: Color, b: Color, ratio: f32) -> Color {
    let component = |shift| {
        let a = ((a >> shift) & 255u32) as f32;
        let b = ((b >> shift) & 255u32) as f32;
        (a + (b - a) * ratio).round() as u32
    };
    (component(16) << 16) | (component(8) << 8) | component(0)
}

fn color(value: Color) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: ((value >> 16) & 255) as f32 / 255.0,
        g: ((value >> 8) & 255) as f32 / 255.0,
        b: (value & 255) as f32 / 255.0,
        a: 1.0,
    }
}

fn rect(r: Rect) -> D2D_RECT_F {
    D2D_RECT_F {
        left: r.x,
        top: r.y,
        right: r.right(),
        bottom: r.bottom(),
    }
}

fn point(x: f32, y: f32) -> windows_numerics::Vector2 {
    windows_numerics::Vector2 { X: x, Y: y }
}

#[derive(Clone, Copy, Default)]
pub enum Align {
    #[default]
    Left,
    Center,
    Right,
}

#[derive(Clone, Copy)]
pub struct Text {
    pub size: u16,
    pub bold: bool,
    pub align: Align,
}

impl Text {
    pub fn normal(size: u16) -> Self {
        Self {
            size,
            bold: false,
            align: Align::Left,
        }
    }
    pub fn strong(size: u16) -> Self {
        Self {
            bold: true,
            ..Self::normal(size)
        }
    }
    pub fn center(self) -> Self {
        Self {
            align: Align::Center,
            ..self
        }
    }
    pub fn right(self) -> Self {
        Self {
            align: Align::Right,
            ..self
        }
    }
}

pub struct Graphics {
    factory: ID2D1Factory,
    target: ID2D1HwndRenderTarget,
    brush: ID2D1SolidColorBrush,
    writer: IDWriteFactory,
    formats: HashMap<(u16, bool, u8), IDWriteTextFormat>,
}

impl Graphics {
    pub fn new(hwnd: HWND, width: u32, height: u32, dpi: u32) -> Result<Self> {
        unsafe {
            let factory: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let target = factory.CreateHwndRenderTarget(
                &D2D1_RENDER_TARGET_PROPERTIES {
                    r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
                    dpiX: dpi as f32,
                    dpiY: dpi as f32,
                    ..Default::default()
                },
                &D2D1_HWND_RENDER_TARGET_PROPERTIES {
                    hwnd,
                    pixelSize: D2D_SIZE_U {
                        width: width.max(1),
                        height: height.max(1),
                    },
                    presentOptions: D2D1_PRESENT_OPTIONS_IMMEDIATELY,
                },
            )?;
            let brush = target.CreateSolidColorBrush(&color(0xffffff), None)?;
            let writer: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            Ok(Self {
                factory,
                target,
                brush,
                writer,
                formats: HashMap::new(),
            })
        }
    }

    pub fn resize(&self, width: u32, height: u32, dpi: u32) -> Result<()> {
        unsafe {
            self.target.SetDpi(dpi as f32, dpi as f32);
            self.target.Resize(&D2D_SIZE_U {
                width: width.max(1),
                height: height.max(1),
            })
        }
    }

    fn set(&self, value: Color) {
        unsafe {
            self.brush.SetColor(&color(value));
        }
    }
    pub fn begin(&self, background: Color) {
        unsafe {
            self.target.BeginDraw();
            self.target.Clear(Some(&color(background)));
        }
    }
    pub fn end(&self) -> Result<()> {
        unsafe { self.target.EndDraw(None, None) }
    }
    pub fn clip(&self, r: Rect) {
        unsafe {
            self.target
                .PushAxisAlignedClip(&rect(r), D2D1_ANTIALIAS_MODE_ALIASED);
        }
    }
    pub fn unclip(&self) {
        unsafe {
            self.target.PopAxisAlignedClip();
        }
    }

    pub fn fill(&self, r: Rect, value: Color) {
        self.set(value);
        unsafe {
            self.target.FillRectangle(&rect(r), &self.brush);
        }
    }

    pub fn round(&self, r: Rect, radius: f32, value: Color) {
        self.set(value);
        unsafe {
            self.target.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: rect(r),
                    radiusX: radius,
                    radiusY: radius,
                },
                &self.brush,
            );
        }
    }

    pub fn outline(&self, r: Rect, radius: f32, value: Color) {
        self.set(value);
        unsafe {
            self.target.DrawRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: rect(r),
                    radiusX: radius,
                    radiusY: radius,
                },
                &self.brush,
                1.0,
                None,
            );
        }
    }

    pub fn circle(&self, x: f32, y: f32, radius: f32, value: Color) {
        self.set(value);
        unsafe {
            self.target.FillEllipse(
                &D2D1_ELLIPSE {
                    point: point(x, y),
                    radiusX: radius,
                    radiusY: radius,
                },
                &self.brush,
            );
        }
    }

    pub fn line(&self, a: (f32, f32), b: (f32, f32), width: f32, value: Color) {
        self.set(value);
        unsafe {
            self.target
                .DrawLine(point(a.0, a.1), point(b.0, b.1), &self.brush, width, None);
        }
    }

    fn format(&mut self, text: Text) -> Result<&IDWriteTextFormat> {
        let key = (text.size, text.bold, text.align as u8);
        if let std::collections::hash_map::Entry::Vacant(slot) = self.formats.entry(key) {
            unsafe {
                let format = self.writer.CreateTextFormat(
                    w!("Segoe UI"),
                    None,
                    if text.bold {
                        DWRITE_FONT_WEIGHT_SEMI_BOLD
                    } else {
                        DWRITE_FONT_WEIGHT_NORMAL
                    },
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    f32::from(text.size),
                    w!(""),
                )?;
                format.SetTextAlignment(match text.align {
                    Align::Left => DWRITE_TEXT_ALIGNMENT_LEADING,
                    Align::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
                    Align::Right => DWRITE_TEXT_ALIGNMENT_TRAILING,
                })?;
                format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
                let ellipse = self.writer.CreateEllipsisTrimmingSign(&format)?;
                format.SetTrimming(
                    &DWRITE_TRIMMING {
                        granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                        ..Default::default()
                    },
                    &ellipse,
                )?;
                slot.insert(format);
            }
        }
        Ok(&self.formats[&key])
    }

    pub fn text(&mut self, s: &str, r: Rect, style: Text, value: Color) {
        if s.is_empty() || r.w <= 0.0 || r.h <= 0.0 {
            return;
        }
        let Ok(format) = self.format(style).cloned() else {
            return;
        };
        let units: Vec<_> = s.encode_utf16().collect();
        self.set(value);
        unsafe {
            self.target.DrawText(
                &units,
                &format,
                &rect(r),
                &self.brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
    }

    pub fn faded_text(&mut self, s: &str, r: Rect, full_width: f32, style: Text, value: Color) {
        let Ok(format) = self.format(style).cloned() else {
            return;
        };
        let units: Vec<_> = s.encode_utf16().collect();
        let ink = color(value);
        let stops = [
            D2D1_GRADIENT_STOP {
                position: 0.0,
                color: ink,
            },
            D2D1_GRADIENT_STOP {
                position: 1.0,
                color: D2D1_COLOR_F { a: 0.0, ..ink },
            },
        ];
        let gradient = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
            startPoint: point(r.right() - (r.w * 0.38).min(24.0), r.y),
            endPoint: point(r.right(), r.y),
        };
        unsafe {
            let Ok(brush) = self
                .target
                .CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)
                .and_then(|stops| {
                    self.target
                        .CreateLinearGradientBrush(&gradient, None, &stops)
                })
            else {
                return;
            };
            self.clip(r);
            self.target.DrawText(
                &units,
                &format,
                &rect(Rect::new(r.x, r.y, full_width, r.h)),
                &brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );
            self.unclip();
        }
    }

    pub fn measure(&mut self, s: &str, style: Text) -> f32 {
        self.text_size(s, style).0
    }

    pub fn text_size(&mut self, s: &str, style: Text) -> (f32, f32) {
        let fallback_height = f32::from(style.size) + 3.0;
        let Ok(format) = self.format(style).cloned() else {
            return (s.chars().count() as f32 * 8.0, fallback_height);
        };
        let units: Vec<_> = s.encode_utf16().collect();
        unsafe {
            let Ok(layout) = self.writer.CreateTextLayout(&units, &format, 8192.0, 100.0) else {
                return (0.0, fallback_height);
            };
            let mut metric = DWRITE_TEXT_METRICS::default();
            if layout.GetMetrics(&mut metric).is_err() {
                return (0.0, fallback_height);
            }
            (metric.widthIncludingTrailingWhitespace, metric.height)
        }
    }

    pub fn two_line_layout(&mut self, s: &str, r: Rect, style: Text) -> Option<IDWriteTextLayout> {
        let format = self.format(style).ok()?.clone();
        let units: Vec<_> = s.encode_utf16().collect();
        unsafe {
            let layout = self
                .writer
                .CreateTextLayout(&units, &format, r.w, r.h)
                .ok()?;
            layout
                .SetWordWrapping(DWRITE_WORD_WRAPPING_WHOLE_WORD)
                .ok()?;
            layout.SetTrimming(&DWRITE_TRIMMING::default(), None).ok()?;
            let mut metrics = DWRITE_TEXT_METRICS::default();
            layout.GetMetrics(&mut metrics).ok()?;
            (metrics.lineCount == 2 && metrics.height <= r.h && metrics.width <= r.w)
                .then_some(layout)
        }
    }

    pub fn wrapped_layout(
        &mut self,
        s: &str,
        width: f32,
        style: Text,
    ) -> Option<(IDWriteTextLayout, f32)> {
        let format = self.format(style).ok()?.clone();
        let units: Vec<_> = s.encode_utf16().collect();
        unsafe {
            let layout = self
                .writer
                .CreateTextLayout(&units, &format, width, 8192.0)
                .ok()?;
            layout.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP).ok()?;
            layout
                .SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR)
                .ok()?;
            layout.SetTrimming(&DWRITE_TRIMMING::default(), None).ok()?;
            let mut metrics = DWRITE_TEXT_METRICS::default();
            layout.GetMetrics(&mut metrics).ok()?;
            Some((layout, metrics.height))
        }
    }

    pub fn draw_text_layout(&self, layout: &IDWriteTextLayout, r: Rect, value: Color) {
        self.set(value);
        unsafe {
            self.target.DrawTextLayout(
                point(r.x, r.y),
                layout,
                &self.brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
            );
        }
    }

    pub fn wedge(
        &self,
        center: (f32, f32),
        radii: (f32, f32),
        angles: (f32, f32),
    ) -> Result<ID2D1PathGeometry> {
        let (cx, cy) = center;
        let (r0, r1) = radii;
        let (a, b) = angles;
        let at = |r, angle| {
            let (x, y) = polar(r, angle);
            point(x + cx, y + cy)
        };
        let arc = |r, angle, direction, span: f32| D2D1_ARC_SEGMENT {
            point: at(r, angle),
            size: D2D_SIZE_F {
                width: r,
                height: r,
            },
            rotationAngle: 0.0,
            sweepDirection: direction,
            arcSize: if span > std::f32::consts::PI {
                D2D1_ARC_SIZE_LARGE
            } else {
                D2D1_ARC_SIZE_SMALL
            },
        };
        unsafe {
            let geom = self.factory.CreatePathGeometry()?;
            let sink = geom.Open()?;
            sink.BeginFigure(at(r1, a), D2D1_FIGURE_BEGIN_FILLED);
            sink.AddArc(&arc(r1, b, D2D1_SWEEP_DIRECTION_CLOCKWISE, b - a));
            if r0 > 0.01 {
                sink.AddLine(at(r0, b));
                sink.AddArc(&arc(r0, a, D2D1_SWEEP_DIRECTION_COUNTER_CLOCKWISE, b - a));
            } else {
                sink.AddLine(point(cx, cy));
            }
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            sink.Close()?;
            Ok(geom)
        }
    }

    pub fn shape(&self, shape: &ID2D1PathGeometry, color: Color) {
        self.set(color);
        unsafe {
            self.target.FillGeometry(shape, &self.brush, None);
        }
    }

    pub fn icon(&self, name: &str, x: f32, y: f32, value: Color) {
        let path = |points: &[(f32, f32)]| {
            for pair in points.windows(2) {
                self.line(
                    (x + pair[0].0, y + pair[0].1),
                    (x + pair[1].0, y + pair[1].1),
                    1.5,
                    value,
                );
            }
        };
        match name {
            "back" => {
                path(&[(7., 0.), (-7., 0.), (-1., -6.)]);
                path(&[(-7., 0.), (-1., 6.)]);
            }
            "next" => {
                path(&[(-7., 0.), (7., 0.), (1., -6.)]);
                path(&[(7., 0.), (1., 6.)]);
            }
            "up" => {
                path(&[(0., 7.), (0., -7.), (-6., -1.)]);
                path(&[(0., -7.), (6., -1.)]);
            }
            "refresh" => {
                let points: Vec<_> = (0..=14)
                    .map(|i| polar(6.6, 0.7 + i as f32 * 0.36))
                    .collect();
                path(&points);
                path(&[(7., -7.), (7., -2.), (2., -2.)]);
            }
            "folder" => path(&[
                (-8., 6.),
                (-8., -6.),
                (-1., -6.),
                (1., -3.),
                (8., -3.),
                (8., 6.),
                (-8., 6.),
            ]),
            "drive" => {
                self.outline(Rect::new(x - 9., y - 2., 18., 8.), 2., value);
                path(&[(-8.5, -2.), (-6., -7.), (6., -7.), (8.5, -2.)]);
                self.circle(x + 5.2, y + 2.1, 0.95, value);
            }
            "search" => {
                let points: Vec<_> = (0..=25)
                    .map(|i| {
                        let (x, y) = polar(5.1, i as f32 * std::f32::consts::TAU / 25.0);
                        (x - 1.9, y - 1.9)
                    })
                    .collect();
                path(&points);
                path(&[(2., 2.), (7., 7.)]);
            }
            "trash" | "trash-delete" => {
                path(&[(-8., -5.), (8., -5.)]);
                path(&[(-3., -5.), (-3., -8.), (3., -8.), (3., -5.)]);
                path(&[(-6., -5.), (-5., 8.), (5., 8.), (6., -5.)]);
                if name == "trash-delete" {
                    path(&[(-2.5, -1.), (2.5, 4.)]);
                    path(&[(-2.5, 4.), (2.5, -1.)]);
                } else {
                    for i in [-2., 2.] {
                        path(&[(i, -2.), (i, 5.)]);
                    }
                }
            }
            "pie-chart" => {
                self.outline(Rect::new(x - 7., y - 7., 14., 14.), 7., value);
                path(&[(0., -7.), (0., 0.), (7., 0.)]);
            }
            "eye" | "eye-off" => {
                path(&[
                    (-8., 0.),
                    (-5., -3.),
                    (-2., -4.5),
                    (2., -4.5),
                    (5., -3.),
                    (8., 0.),
                    (5., 3.),
                    (2., 4.5),
                    (-2., 4.5),
                    (-5., 3.),
                    (-8., 0.),
                ]);
                self.circle(x, y, 1.7, value);
                if name == "eye-off" {
                    path(&[(-7., 7.), (7., -7.)]);
                }
            }
            "external-link" => {
                path(&[(-1., -6.), (-7., -6.), (-7., 7.), (6., 7.), (6., 1.)]);
                path(&[(0., 0.), (7., -7.)]);
                path(&[(2., -7.), (7., -7.), (7., -2.)]);
            }
            "copy" => {
                self.outline(Rect::new(x - 2.5, y - 3.5, 9.5, 11.), 1.4, value);
                path(&[(-5., 3.5), (-7., 3.5), (-7., -7.5), (2.5, -7.5), (2.5, -6.)]);
            }
            "app-remove" => {
                self.outline(Rect::new(x - 7., y - 6.5, 14., 13.), 1.8, value);
                path(&[(-7., -2.5), (7., -2.5)]);
                path(&[(-3., 2.), (3., 2.)]);
            }
            "apps" => {
                for i in [-7., 1.] {
                    for j in [-7., 1.] {
                        self.outline(Rect::new(x + i, y + j, 6., 6.), 1.4, value);
                    }
                }
            }
            "list" => {
                for off in [-5., 0., 5.] {
                    self.circle(x - 6., y + off, 1.05, value);
                    path(&[(-2., off), (7., off)]);
                }
            }
            "sun" => {
                self.outline(Rect::new(x - 3.5, y - 3.5, 7., 7.), 3.5, value);
                for i in 0..8 {
                    let angle = i as f32 * std::f32::consts::FRAC_PI_4;
                    path(&[polar(5.8, angle), polar(8., angle)]);
                }
            }
            "moon" => path(&[
                (0., -7.5),
                (-4., -6.5),
                (-6.5, -4.),
                (-7.5, 0.),
                (-6.5, 4.),
                (-4., 6.5),
                (0., 7.5),
                (4., 6.5),
                (6.5, 4.),
                (7.5, 0.),
                (4., 1.5),
                (0.5, 0.),
                (-1., -3.5),
                (0., -7.5),
            ]),
            "palette" => {
                path(&[
                    (0., -7.),
                    (4.5, -6.),
                    (7., -3.),
                    (7.5, 0.),
                    (6., 2.),
                    (2., 2.),
                    (1., 3.5),
                    (2., 5.5),
                    (0., 7.),
                    (-4.5, 6.),
                    (-7., 3.),
                    (-7.5, 0.),
                    (-6., -4.),
                    (-3., -6.5),
                    (0., -7.),
                ]);
                for (dx, dy) in [(-4., 0.), (-2.5, -3.5), (1., -4.), (4., -2.)] {
                    self.circle(x + dx, y + dy, 0.9, value);
                }
            }
            "trend-up" => {
                path(&[(-7., -6.), (-7., 7.), (7., 7.)]);
                path(&[(-4., 3.), (-0.5, -1.), (2., 1.), (7., -5.)]);
                path(&[(3., -5.), (7., -5.), (7., -1.)]);
            }
            "export" => {
                path(&[(2., -7.), (-7., -7.), (-7., 7.), (2., 7.), (2., 4.)]);
                path(&[(-3., 0.), (8., 0.)]);
                path(&[(4., -4.), (8., 0.), (4., 4.)]);
            }
            "explorer" => {
                self.outline(Rect::new(x - 8., y - 6.5, 16., 13.), 1.8, value);
                path(&[(-8., -2.5), (8., -2.5)]);
                path(&[(-3., -2.5), (-3., 6.5)]);
                path(&[(0., 1.), (5., 1.)]);
                path(&[(0., 3.5), (5., 3.5)]);
            }
            "play" => path(&[(-4., -6.), (6., 0.), (-4., 6.), (-4., -6.)]),
            "pause" => {
                path(&[(-3., -6.), (-3., 6.)]);
                path(&[(3., -6.), (3., 6.)]);
            }
            "stop" => self.outline(Rect::new(x - 5.5, y - 5.5, 11., 11.), 1., value),
            "check" => path(&[(-4., 0.), (-1., 3.), (5., -4.)]),
            "info" => {
                self.outline(Rect::new(x - 7., y - 7., 14., 14.), 7., value);
                self.circle(x, y - 3.2, 0.9, value);
                path(&[(0., -0.5), (0., 3.5)]);
            }
            "close" => {
                path(&[(-5., -5.), (5., 5.)]);
                path(&[(-5., 5.), (5., -5.)]);
            }
            "min" | "minus" => path(&[(-5.5, 0.), (5.5, 0.)]),
            "max" => self.outline(Rect::new(x - 5., y - 5., 10., 10.), 0.8, value),
            "plus" => {
                path(&[(-5.5, 0.), (5.5, 0.)]);
                path(&[(0., -5.5), (0., 5.5)]);
            }
            "settings" => {
                let points: Vec<_> = (0..=32)
                    .map(|i| {
                        polar(
                            if i % 4 < 2 { 7. } else { 5.7 },
                            i as f32 * std::f32::consts::TAU / 32.0,
                        )
                    })
                    .collect();
                path(&points);
                let center: Vec<_> = (0..=16)
                    .map(|i| polar(2.4, i as f32 * std::f32::consts::TAU / 16.0))
                    .collect();
                path(&center);
            }
            _ => {}
        }
    }
}
