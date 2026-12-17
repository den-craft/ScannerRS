use crate::disk::Tree;
use std::collections::{HashMap, HashSet};
use std::f32::consts::{FRAC_PI_2, TAU};
use std::path::PathBuf;

#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }
    pub fn right(self) -> f32 {
        self.x + self.w
    }
    pub fn bottom(self) -> f32 {
        self.y + self.h
    }
    pub fn contains(self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.right() && y >= self.y && y < self.bottom()
    }
    pub fn inset(self, pixels: f32) -> Self {
        Self::new(
            self.x + pixels,
            self.y + pixels,
            self.w - 2.0 * pixels,
            self.h - 2.0 * pixels,
        )
    }
    pub fn center(self) -> (f32, f32) {
        (self.x + self.w * 0.5, self.y + self.h * 0.5)
    }
}

pub const START: f32 = -FRAC_PI_2 + 0.12;
pub const CENTER: f32 = 0.305;
const RADII: [f32; 7] = [CENTER, 0.565, 0.73, 0.855, 0.938, 1.0, 1.04];
const LIMIT: usize = 4200;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Entry {
    Folder(u32),
    TopFile(usize),
    LocalFile(usize),
    Other,
}
pub struct Sector {
    pub entry: Entry,
    pub a: f32,
    pub b: f32,
    pub inner: f32,
    pub outer: f32,
    pub hue: usize,
    pub depth: usize,
}

#[derive(Clone, Copy)]
pub struct Camera {
    pub zoom: f32,
    pub pan: (f32, f32),
}

impl Default for Camera {
    fn default() -> Self {
        Self {
            zoom: 1.0,
            pan: (0.0, 0.0),
        }
    }
}

impl Camera {
    fn origin(view: Rect) -> (f32, f32) {
        let (x, y) = view.center();
        (x - (view.w - view.h).clamp(0.0, 310.0) * 0.14, y)
    }

    pub fn geometry(self, view: Rect) -> (f32, f32, f32) {
        let (x, y) = Self::origin(view);
        (
            x + self.pan.0,
            y + self.pan.1,
            ((view.w.min(view.h) - 24.0) / 2.08).max(1.0) * self.zoom,
        )
    }

    pub fn scale_at(&mut self, step: f32, x: f32, y: f32, view: Rect) {
        let (cx, cy, _) = self.geometry(view);
        let (origin_x, origin_y) = Self::origin(view);
        let zoom = (self.zoom * step).clamp(0.5, 8.0);
        let ratio = zoom / self.zoom;
        self.pan = (
            x - (x - cx) * ratio - origin_x,
            y - (y - cy) * ratio - origin_y,
        );
        self.zoom = zoom;
        self.clamp(view);
    }

    pub fn clamp(&mut self, view: Rect) {
        if (self.zoom - 1.0).abs() <= 0.001 {
            self.zoom = 1.0;
        }
        if self.zoom <= 1.0 {
            self.pan = (0.0, 0.0);
            return;
        }
        let max = view.w.min(view.h) * self.zoom * 0.42;
        self.pan = (self.pan.0.clamp(-max, max), self.pan.1.clamp(-max, max));
    }

    pub fn locate(self, sectors: &[Sector], view: Rect, x: f32, y: f32) -> Option<usize> {
        if !view.contains(x, y) {
            return None;
        }
        let (cx, cy, radius) = self.geometry(view);
        let (dx, dy) = (x - cx, y - cy);
        let r = dx.hypot(dy) / radius;
        let angle = (dy.atan2(dx) - START).rem_euclid(TAU) + START;
        sectors
            .iter()
            .position(|seg| r >= seg.inner && r < seg.outer && angle >= seg.a && angle <= seg.b)
    }
}

pub fn polar(r: f32, angle: f32) -> (f32, f32) {
    (r * angle.cos(), r * angle.sin())
}

pub fn build(
    tree: &Tree,
    root: u32,
    local: &[crate::disk::File],
    hidden: &HashSet<PathBuf>,
    radius: f32,
) -> Vec<Sector> {
    let mut entries = HashMap::<u32, Vec<usize>>::new();
    for (index, file) in tree.files.iter().enumerate() {
        entries.entry(file.parent).or_default().push(index);
    }
    let mut builder = Builder {
        tree,
        hidden,
        root,
        local,
        entries,
        radius,
        segments: Vec::new(),
    };
    builder.ring(root, START, START + TAU, 0, 0);
    builder.segments
}

struct Builder<'a> {
    tree: &'a Tree,
    hidden: &'a HashSet<PathBuf>,
    root: u32,
    local: &'a [crate::disk::File],
    entries: HashMap<u32, Vec<usize>>,
    radius: f32,
    segments: Vec<Sector>,
}

impl Builder<'_> {
    fn ring(&mut self, folder: u32, a: f32, b: f32, depth: usize, hue: usize) {
        if depth + 1 >= RADII.len() || self.segments.len() == LIMIT {
            return;
        }
        let data = self.tree.folder(folder);
        if data.size == 0 {
            return;
        }
        let min_angle = 2.2 / (self.radius * RADII[depth + 1]).max(1.0);
        let min_size = (data.size as f64 * f64::from(min_angle / (b - a))) as u64;
        let mut children: Vec<_> = self
            .tree
            .children(folder)
            .filter_map(|id| {
                let size = self.tree.folder(id).size;
                (size > min_size).then_some((Entry::Folder(id), size))
            })
            .collect();
        if self.root == folder && !self.local.is_empty() {
            children.extend(
                self.local
                    .iter()
                    .enumerate()
                    .filter(|(_, file)| file.size > min_size)
                    .map(|(i, file)| (Entry::LocalFile(i), file.size)),
            );
        } else if let Some(files) = self.entries.get(&folder) {
            children.extend(
                files
                    .iter()
                    .filter(|id| self.tree.files[**id].size > min_size)
                    .map(|id| (Entry::TopFile(*id), self.tree.files[*id].size)),
            );
        }
        children.sort_unstable_by(|a, b| {
            b.1.cmp(&a.1)
                .then_with(|| entry_order(a.0).cmp(&entry_order(b.0)))
        });
        children.truncate(720);
        let visible = children
            .iter()
            .fold(0u64, |sum, (_, bytes)| sum.saturating_add(*bytes));
        let remainder = data.size.saturating_sub(visible);
        if remainder > 0 {
            children.push((Entry::Other, remainder));
        }
        let total = (b - a) / data.size.max(visible) as f32;
        let mut angle = a;
        for (i, (entry, bytes)) in children.into_iter().enumerate() {
            let end = (angle + bytes as f32 * total).min(b);
            let hue = if depth == 0 { i } else { hue };
            if self.segments.len() == LIMIT {
                return;
            }
            if end - angle >= min_angle * 0.55 {
                self.segments.push(Sector {
                    entry,
                    a: angle,
                    b: end,
                    inner: RADII[depth],
                    outer: RADII[depth + 1],
                    depth,
                    hue,
                });
                if let Entry::Folder(id) = entry
                    && (self.hidden.is_empty() || !self.hidden.contains(&self.tree.path(id)))
                {
                    self.ring(id, angle, end, depth + 1, hue);
                }
            }
            angle = end;
        }
    }
}

fn entry_order(entry: Entry) -> (u8, usize) {
    match entry {
        Entry::Folder(id) => (0, id as usize),
        Entry::TopFile(id) | Entry::LocalFile(id) => (1, id),
        Entry::Other => (2, 0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cursor_anchor_stays_fixed_under_zoom() {
        let view = Rect::new(0.0, 0.0, 800.0, 600.0);
        let mut camera = Camera::default();
        let (x, y, r) = camera.geometry(view);
        let point = (x + 50.0, y - 60.0);
        camera.scale_at(2.0, point.0, point.1, view);
        let (x2, y2, r2) = camera.geometry(view);
        assert!(((point.0 - x2) / r2 - 50.0 / r).abs() < 0.0001);
        assert!(((point.1 - y2) / r2 + 60.0 / r).abs() < 0.0001);
    }
}
