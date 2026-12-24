//! Code Canvas geometry: how a project becomes a map, and the camera that
//! looks at it. Pure functions and plain data — no app state, no GPU — so
//! the layout's stability and the hit-testing are unit-tested here.
//!
//! World units: one code line is `LINE_H` tall and code is drawn at
//! `CODE_PX` at zoom 1. Folders are regions packed with their files (tiles of
//! a fixed width whose height grows with the file's length, sub-linearly
//! and within bounds) and their sub-folders (biggest first by size class,
//! then by name), by a bottom-left skyline packer. The result depends only on the set of relative paths and
//! their line counts: the same project always gives the same map, and a new
//! file only moves what comes after it inside its own folder (and, if that
//! folder grows, the folders packed after it).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// World units per line of code.
pub const LINE_H: f32 = 16.0;
/// Code font size at zoom 1.
pub const CODE_PX: f32 = 12.0;
/// Every tile is this wide: about 105 columns of code.
pub const TILE_W: f32 = 800.0;
/// The file-name bar at the top of a tile.
pub const TILE_HEAD: f32 = 40.0;
/// Inset of the code inside a tile (left, right, bottom).
pub const TILE_PAD: f32 = 14.0;
/// Air between neighbouring tiles / regions.
pub const GAP: f32 = 72.0;
/// Inset of a folder's contents from its edges.
pub const REGION_PAD: f32 = 64.0;
/// Band at the top of a folder that holds its name.
pub const REGION_HEAD: f32 = 120.0;
/// Bounds on how many lines a tile shows before it scrolls.
pub const MIN_BODY_LINES: u32 = 6;
pub const MAX_BODY_LINES: u32 = 180;
/// Width ÷ height the packer aims for in every folder.
const ASPECT: f32 = 1.6;

#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }
    pub fn right(&self) -> f32 {
        self.x + self.w
    }
    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }
    pub fn center(&self) -> (f32, f32) {
        (self.x + self.w * 0.5, self.y + self.h * 0.5)
    }
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }
    pub fn intersects(&self, o: &Rect) -> bool {
        self.x < o.right() && o.x < self.right() && self.y < o.bottom() && o.y < self.bottom()
    }
    pub fn inflate(&self, d: f32) -> Rect {
        Rect::new(self.x - d, self.y - d, self.w + d * 2.0, self.h + d * 2.0)
    }
}

/// One file going into the layout: its path relative to the project root
/// and its length in lines.
#[derive(Clone, Debug)]
pub struct InFile {
    pub rel: PathBuf,
    pub lines: u32,
}

#[derive(Clone, Debug)]
pub struct Tile {
    pub rel: PathBuf,
    /// File name (the last component).
    pub name: String,
    pub rect: Rect,
    pub lines: u32,
    /// Lines the tile shows at once; longer files scroll inside it.
    pub body_lines: u32,
    /// Index of the innermost region holding it.
    pub region: usize,
    /// Index of the `InFile` it came from.
    pub src: usize,
}

impl Tile {
    /// Where the code goes.
    pub fn body(&self) -> Rect {
        Rect::new(self.rect.x + TILE_PAD, self.rect.y + TILE_HEAD, self.rect.w - TILE_PAD * 2.0, self.body_lines as f32 * LINE_H)
    }
}

#[derive(Clone, Debug)]
pub struct Region {
    /// Folder path relative to the root ("" for the root itself).
    #[allow(dead_code)]
    pub rel: PathBuf,
    /// Shown name: the folder's name, or `a / b` for a chain of folders
    /// that hold nothing but the next one.
    pub label: String,
    pub rect: Rect,
    /// 0 for the root.
    pub depth: u32,
    pub parent: Option<usize>,
    /// Files anywhere beneath it.
    pub files: u32,
}

#[derive(Clone, Debug, Default)]
pub struct Layout {
    pub tiles: Vec<Tile>,
    /// Parents before their children (draw order).
    pub regions: Vec<Region>,
    pub bounds: Rect,
}

/// Lines a tile of a `lines`-long file shows: all of a short file, then
/// growing with the logarithm of the length so that a 16 000-line file is
/// a tall tile rather than a tower.
pub fn body_lines(lines: u32) -> u32 {
    let l = lines.max(1) as f32;
    let n = if l <= 40.0 { l } else { 40.0 + 26.0 * (l / 40.0).log2() };
    (n.round() as u32).clamp(MIN_BODY_LINES, MAX_BODY_LINES)
}

/// A tile's full height in world units.
pub fn tile_h(lines: u32) -> f32 {
    TILE_HEAD + body_lines(lines) as f32 * LINE_H + TILE_PAD
}

/// Name order everywhere: case-insensitive, then exact (deterministic).
fn sort_key(name: &str) -> (String, String) {
    (name.to_lowercase(), name.to_string())
}

#[derive(Default)]
struct Dir {
    name: String,
    dirs: BTreeMap<(String, String), Dir>,
    /// Indices into the input, sorted by name later.
    files: Vec<usize>,
}

impl Dir {
    fn count(&self) -> u32 {
        self.files.len() as u32 + self.dirs.values().map(Dir::count).sum::<u32>()
    }
}

/// A folder laid out on its own, at the origin.
struct Packed {
    w: f32,
    h: f32,
    label: String,
    rel: PathBuf,
    files_total: u32,
    /// (input index, x, y) relative to the folder's top-left.
    files: Vec<(usize, f32, f32)>,
    dirs: Vec<(Packed, f32, f32)>,
}

/// Bottom-left skyline packing of boxes, in the order given, into a strip
/// `width` wide, `GAP` apart. Returns each box's position and the height
/// used.
fn skyline(boxes: &[(f32, f32)], width: f32) -> (Vec<(f32, f32)>, f32) {
    // Every box claims GAP of air to its right (and below): the strip is as
    // much wider so the last column needs none.
    let width = width + GAP;
    // Segments (x0, x1, top) covering [0, width).
    let mut sky: Vec<(f32, f32, f32)> = vec![(0.0, width, 0.0)];
    let mut out = Vec::with_capacity(boxes.len());
    let mut used = 0.0f32;
    const EPS: f32 = 0.01;
    for &(bw, bh) in boxes {
        let (bw, bh) = (bw + GAP, bh);
        let mut best: Option<(f32, f32)> = None;
        for &(x0, _, _) in &sky {
            if x0 + bw > width + EPS {
                break;
            }
            let top = sky.iter().filter(|s| s.1 > x0 + EPS && s.0 < x0 + bw - EPS).map(|s| s.2).fold(0.0f32, f32::max);
            if best.is_none_or(|(by, bx)| top < by - EPS || ((top - by).abs() <= EPS && x0 < bx)) {
                best = Some((top, x0));
            }
        }
        // Wider than the strip (the caller makes sure it isn't): at the left.
        let (y, x) = best.unwrap_or_else(|| (sky.iter().map(|s| s.2).fold(0.0, f32::max), 0.0));
        out.push((x, y));
        used = used.max(y + bh);
        // Raise [x, x + bw) to y + bh + GAP.
        let (a, b, top) = (x, x + bw, y + bh + GAP);
        let mut next: Vec<(f32, f32, f32)> = Vec::with_capacity(sky.len() + 2);
        for &(s0, s1, st) in &sky {
            if s1 <= a + EPS || s0 >= b - EPS {
                next.push((s0, s1, st));
                continue;
            }
            if s0 < a - EPS {
                next.push((s0, a, st));
            }
            if s1 > b + EPS {
                next.push((b, s1, st));
            }
        }
        next.push((a, b, top));
        next.sort_by(|p, q| p.0.total_cmp(&q.0));
        // Merge neighbours at the same height.
        let mut merged: Vec<(f32, f32, f32)> = Vec::with_capacity(next.len());
        for s in next {
            match merged.last_mut() {
                Some(m) if (m.2 - s.2).abs() <= EPS && (m.1 - s.0).abs() <= EPS => m.1 = s.1,
                _ => merged.push(s),
            }
        }
        sky = merged;
    }
    (out, used)
}

fn pack(dir: &Dir, rel: PathBuf, label: String, files: &[InFile], root: bool) -> Packed {
    // A folder holding nothing but one folder shows as `a / b` (the
    // project folder too: `proj / crates`).
    if dir.files.is_empty() && dir.dirs.len() == 1 {
        let child = dir.dirs.values().next().expect("one child");
        return pack(child, rel.join(&child.name), format!("{label} / {}", child.name), files, root);
    }
    let mut names: Vec<usize> = dir.files.clone();
    names.sort_by_key(|&i| sort_key(&files[i].rel.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()));
    let mut kids: Vec<Packed> = dir.dirs.values().map(|d| pack(d, rel.join(&d.name), d.name.clone(), files, false)).collect();
    // Bigger folders first, which packs far tighter; by size class (a
    // folder changes place only when it doubles or halves), then by name.
    let class = |k: &Packed| -> i32 { (k.w * k.h).max(1.0).log2().floor() as i32 };
    kids.sort_by(|a, b| class(b).cmp(&class(a)).then_with(|| sort_key(&a.label).cmp(&sort_key(&b.label))));

    let mut boxes: Vec<(f32, f32)> = names.iter().map(|&i| (TILE_W, tile_h(files[i].lines))).collect();
    boxes.extend(kids.iter().map(|k| (k.w, k.h)));
    let area: f32 = boxes.iter().map(|(w, h)| (w + GAP) * (h + GAP)).sum();
    let widest = boxes.iter().map(|b| b.0).fold(0.0f32, f32::max);
    // Width in whole tile columns (so a file more or less rarely changes
    // it, and with it the arrangement): around the one that gives the
    // aimed-for shape, the one that packs tightest.
    let col = TILE_W + GAP;
    let c0 = ((area * ASPECT).sqrt() / col).round().max(1.0);
    let mut best: Option<(f32, Vec<(f32, f32)>, f32, f32)> = None;
    if !boxes.is_empty() {
        for dc in if root { -2i32..=6 } else { -2i32..=3 } {
            let cols = c0 + dc as f32;
            if cols < 1.0 {
                continue;
            }
            let width = (cols * col - GAP).max(widest);
            let (pos, used) = skyline(&boxes, width);
            let w = pos.iter().zip(&boxes).map(|(p, b)| p.0 + b.0).fold(0.0f32, f32::max);
            let shape = ((w / used.max(1.0)) / ASPECT).ln().abs();
            // The whole map is what fills the screen: its shape matters most.
            let mut score = w * used * (1.0 + if root { 3.0 } else { 0.6 } * shape);
            // The plain choice wins unless another is clearly tighter: a
            // file more or less then seldom flips the choice.
            if dc != 0 {
                score /= 0.85;
            }
            if best.as_ref().is_none_or(|b| score < b.0) {
                best = Some((score, pos, used, w));
            }
        }
    }
    let (pos, used, inner_w) = match best {
        Some((_, pos, used, w)) => (pos, used, w),
        None => (Vec::new(), 0.0, TILE_W),
    };
    let mut files_out = Vec::with_capacity(names.len());
    let mut dirs_out = Vec::with_capacity(kids.len());
    let mut it = pos.into_iter();
    for &i in &names {
        let (x, y) = it.next().expect("a position per box");
        files_out.push((i, x, y));
    }
    for k in kids {
        let (x, y) = it.next().expect("a position per box");
        dirs_out.push((k, x, y));
    }
    Packed {
        w: inner_w + REGION_PAD * 2.0,
        h: REGION_HEAD + used.max(TILE_HEAD) + REGION_PAD,
        label,
        rel,
        files_total: dir.count(),
        files: files_out,
        dirs: dirs_out,
    }
}

fn place(p: &Packed, x: f32, y: f32, depth: u32, parent: Option<usize>, files: &[InFile], out: &mut Layout) {
    let me = out.regions.len();
    out.regions.push(Region { rel: p.rel.clone(), label: p.label.clone(), rect: Rect::new(x, y, p.w, p.h), depth, parent, files: p.files_total });
    let (ox, oy) = (x + REGION_PAD, y + REGION_HEAD);
    for &(i, fx, fy) in &p.files {
        let f = &files[i];
        out.tiles.push(Tile {
            rel: f.rel.clone(),
            name: f.rel.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            rect: Rect::new(ox + fx, oy + fy, TILE_W, tile_h(f.lines)),
            lines: f.lines,
            body_lines: body_lines(f.lines),
            region: me,
            src: i,
        });
    }
    for (k, kx, ky) in &p.dirs {
        place(k, ox + kx, oy + ky, depth + 1, Some(me), files, out);
    }
}

/// Lay out `files` (paths relative to the project root, which is called
/// `root_name`).
pub fn build(root_name: &str, files: &[InFile]) -> Layout {
    let mut root = Dir { name: root_name.to_string(), ..Default::default() };
    for (i, f) in files.iter().enumerate() {
        let mut d = &mut root;
        let comps: Vec<String> = f.rel.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
        let Some((_, parents)) = comps.split_last() else { continue };
        for c in parents {
            d = d.dirs.entry(sort_key(c)).or_insert_with(|| Dir { name: c.clone(), ..Default::default() });
        }
        d.files.push(i);
    }
    let packed = pack(&root, PathBuf::new(), root_name.to_string(), files, true);
    let mut out = Layout::default();
    place(&packed, 0.0, 0.0, 0, None, files, &mut out);
    out.bounds = out.regions.first().map(|r| r.rect).unwrap_or_default();
    out
}

impl Layout {
    /// The tile under world point (`x`, `y`).
    pub fn tile_at(&self, x: f32, y: f32) -> Option<usize> {
        self.tiles.iter().position(|t| t.rect.contains(x, y))
    }

    /// The innermost region under world point (`x`, `y`).
    #[allow(dead_code)]
    pub fn region_at(&self, x: f32, y: f32) -> Option<usize> {
        // Children come after their parents: the last hit is the deepest.
        self.regions.iter().rposition(|r| r.rect.contains(x, y))
    }

    /// Tile of the file at `rel`.
    pub fn tile_of(&self, rel: &Path) -> Option<usize> {
        self.tiles.iter().position(|t| t.rel == rel)
    }

    /// The nearest tile from `from` in direction (`dx`, `dy`) (one of the
    /// four arrows): the closest one ahead, preferring those in line.
    pub fn neighbor(&self, from: usize, dx: i32, dy: i32) -> Option<usize> {
        let a = self.tiles.get(from)?.rect;
        let (ax, ay) = a.center();
        let mut best: Option<(f32, usize)> = None;
        for (i, t) in self.tiles.iter().enumerate() {
            if i == from {
                continue;
            }
            let b = t.rect;
            let (bx, by) = b.center();
            // Distance ahead (edge to edge) and off to the side.
            let (ahead, side, overlap) = match (dx, dy) {
                (1, _) => (b.x - a.right(), (by - ay).abs(), b.y < a.bottom() && a.y < b.bottom()),
                (-1, _) => (a.x - b.right(), (by - ay).abs(), b.y < a.bottom() && a.y < b.bottom()),
                (_, 1) => (b.y - a.bottom(), (bx - ax).abs(), b.x < a.right() && a.x < b.right()),
                _ => (a.y - b.bottom(), (bx - ax).abs(), b.x < a.right() && a.x < b.right()),
            };
            if ahead < -1.0 {
                continue;
            }
            let score = ahead.max(0.0) + if overlap { 0.0 } else { side * 2.0 + 2000.0 };
            if best.is_none_or(|(s, _)| score < s) {
                best = Some((score, i));
            }
        }
        best.map(|(_, i)| i)
    }

    /// Tiles in reading order (top to bottom, left to right within a
    /// folder), for Tab.
    pub fn reading_order(&self) -> Vec<usize> {
        let mut v: Vec<usize> = (0..self.tiles.len()).collect();
        v.sort_by(|&a, &b| {
            let (ta, tb) = (&self.tiles[a], &self.tiles[b]);
            ta.region.cmp(&tb.region).then(ta.rect.y.total_cmp(&tb.rect.y)).then(ta.rect.x.total_cmp(&tb.rect.x))
        });
        v
    }
}

// ------------------------------------------------------------- camera

/// What the canvas looks at: the world point at the centre of the view and
/// the zoom (screen pixels per world unit).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Camera {
    pub cx: f32,
    pub cy: f32,
    pub z: f32,
}

pub const ZOOM_MIN: f32 = 0.004;
/// Code at 20 px: the largest size text is rasterized at.
pub const ZOOM_MAX: f32 = 20.0 / CODE_PX;

impl Default for Camera {
    fn default() -> Self {
        Self { cx: 0.0, cy: 0.0, z: 0.05 }
    }
}

impl Camera {
    pub fn to_screen(&self, view: Rect, wx: f32, wy: f32) -> (f32, f32) {
        let (vx, vy) = view.center();
        (vx + (wx - self.cx) * self.z, vy + (wy - self.cy) * self.z)
    }

    pub fn to_world(&self, view: Rect, sx: f32, sy: f32) -> (f32, f32) {
        let (vx, vy) = view.center();
        (self.cx + (sx - vx) / self.z, self.cy + (sy - vy) / self.z)
    }

    pub fn rect_to_screen(&self, view: Rect, r: Rect) -> Rect {
        let (x, y) = self.to_screen(view, r.x, r.y);
        Rect::new(x, y, r.w * self.z, r.h * self.z)
    }

    /// The part of the world in view.
    pub fn visible(&self, view: Rect) -> Rect {
        let (x0, y0) = self.to_world(view, view.x, view.y);
        Rect::new(x0, y0, view.w / self.z, view.h / self.z)
    }

    /// The camera that shows all of `r` with `margin` screen pixels around.
    pub fn framing(r: Rect, view: Rect, margin: f32) -> Camera {
        let (cx, cy) = r.center();
        let zx = (view.w - margin * 2.0).max(1.0) / r.w.max(1.0);
        let zy = (view.h - margin * 2.0).max(1.0) / r.h.max(1.0);
        Camera { cx, cy, z: zx.min(zy).clamp(ZOOM_MIN, ZOOM_MAX) }
    }

    /// Multiply the zoom by `factor`, keeping the world point under screen
    /// (`sx`, `sy`) where it is.
    pub fn zoom_at(&mut self, view: Rect, sx: f32, sy: f32, factor: f32) {
        let (wx, wy) = self.to_world(view, sx, sy);
        self.z = (self.z * factor).clamp(ZOOM_MIN, ZOOM_MAX);
        let (vx, vy) = view.center();
        self.cx = wx - (sx - vx) / self.z;
        self.cy = wy - (sy - vy) / self.z;
    }

    /// Move the view by screen pixels.
    pub fn pan_px(&mut self, dx: f32, dy: f32) {
        self.cx -= dx / self.z;
        self.cy -= dy / self.z;
    }

    /// Keep some of `bounds` on screen (no flinging the map away).
    pub fn clamp_to(&mut self, bounds: Rect, view: Rect) {
        let half_w = view.w * 0.5 / self.z;
        let half_h = view.h * 0.5 / self.z;
        let (lo_x, hi_x) = (bounds.x - half_w * 0.8, bounds.right() + half_w * 0.8);
        let (lo_y, hi_y) = (bounds.y - half_h * 0.8, bounds.bottom() + half_h * 0.8);
        self.cx = self.cx.clamp(lo_x.min(hi_x), hi_x.max(lo_x));
        self.cy = self.cy.clamp(lo_y.min(hi_y), hi_y.max(lo_y));
    }
}

/// Ease in-out (cubic).
pub fn ease(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    if t < 0.5 { 4.0 * t * t * t } else { 1.0 - (-2.0 * t + 2.0).powi(3) * 0.5 }
}

/// The camera `t` (eased, 0..1) of the way from `a` to `b`. Zoom moves
/// geometrically; when both views share a point that stays put on screen
/// (a zoom into or out of something in view), it is pinned there, so the
/// motion reads as one smooth zoom rather than a pan plus a zoom.
pub fn lerp_camera(a: Camera, b: Camera, t: f32, view: Rect) -> Camera {
    let t = t.clamp(0.0, 1.0);
    let z = (a.z.ln() + (b.z.ln() - a.z.ln()) * t).exp();
    let r = a.z / b.z;
    if (1.0 - r).abs() > 0.02 {
        // Pivot P with to_screen_a(P) == to_screen_b(P).
        let px = (b.cx - a.cx * r) / (1.0 - r);
        let py = (b.cy - a.cy * r) / (1.0 - r);
        let (sx, sy) = a.to_screen(view, px, py);
        if view.inflate(view.w.min(view.h) * 0.25).contains(sx, sy) {
            let k = a.z / z;
            return Camera { cx: px + (a.cx - px) * k, cy: py + (a.cy - py) * k, z };
        }
    }
    // Otherwise the centre travels in step with the zoom.
    let w = if (b.z - a.z).abs() < 1e-6 { t } else { (1.0 / a.z - 1.0 / z) / (1.0 / a.z - 1.0 / b.z) };
    Camera { cx: a.cx + (b.cx - a.cx) * w, cy: a.cy + (b.cy - a.cy) * w, z }
}

/// Semantic zoom levels (what the HUD names).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Far,
    Mid,
    Near,
}

impl Level {
    pub fn of(z: f32) -> Level {
        if CODE_PX * z >= TEXT_MIN_PX {
            Level::Near
        } else if TILE_W * z >= 150.0 {
            Level::Mid
        } else {
            Level::Far
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Level::Far => "far",
            Level::Mid => "mid",
            Level::Near => "near",
        }
    }
}

/// Code is drawn as text from this pixel size up (below it glyphs blur
/// into each other, so lines are drawn as bars instead).
pub const TEXT_MIN_PX: f32 = 8.0;
/// Text is fully opaque (and bars gone) from here. The band is narrow:
/// half-faded text over bars reads as neither.
pub const TEXT_FULL_PX: f32 = 8.75;

/// How opaque code text is at zoom `z` (bars get the rest).
pub fn text_alpha(z: f32) -> f32 {
    let px = CODE_PX * z;
    let t = ((px - (TEXT_MIN_PX - 0.25)) / (TEXT_FULL_PX - (TEXT_MIN_PX - 0.25))).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// The font size code is rasterized at for zoom `z`: whole pixels only, so
/// the glyph atlas holds a dozen sizes rather than one per frame of a zoom.
pub fn code_font_px(z: f32) -> f32 {
    (CODE_PX * z).round().clamp(TEXT_MIN_PX, 20.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(rel: &str, lines: u32) -> InFile {
        InFile { rel: PathBuf::from(rel), lines }
    }

    fn project() -> Vec<InFile> {
        let mut v = vec![f("Cargo.toml", 20), f("README.md", 80)];
        for (i, n) in [120, 4000, 16000, 300, 45, 900, 60, 10].iter().enumerate() {
            v.push(f(&format!("crates/app/src/m{i}.rs"), *n));
        }
        v.push(f("crates/app/Cargo.toml", 30));
        for (i, n) in [200, 700, 50].iter().enumerate() {
            v.push(f(&format!("crates/editor/src/e{i}.rs"), *n));
        }
        v.push(f("crates/editor/Cargo.toml", 18));
        v.push(f("crates/app/src/ext/a.rs", 400));
        v.push(f("crates/app/src/ext/b.rs", 90));
        v.push(f("scripts/x.sh", 25));
        v
    }

    fn tile<'a>(l: &'a Layout, rel: &str) -> &'a Tile {
        &l.tiles[l.tile_of(Path::new(rel)).unwrap_or_else(|| panic!("no tile {rel}"))]
    }

    #[test]
    fn every_file_gets_one_tile_inside_its_folder() {
        let files = project();
        let l = build("proj", &files);
        assert_eq!(l.tiles.len(), files.len());
        for t in &l.tiles {
            let r = &l.regions[t.region];
            assert!(r.rect.contains(t.rect.x, t.rect.y) && r.rect.contains(t.rect.right() - 0.1, t.rect.bottom() - 0.1), "{:?} outside {:?}", t.rel, r.rel);
            assert_eq!(t.rel.parent().unwrap_or(Path::new("")), r.rel.as_path(), "tile in its own folder");
        }
        // Folders nest inside their parents.
        for r in &l.regions {
            if let Some(p) = r.parent {
                let pr = l.regions[p].rect;
                assert!(pr.contains(r.rect.x, r.rect.y) && r.rect.right() <= pr.right() + 0.01 && r.rect.bottom() <= pr.bottom() + 0.01);
            }
        }
        // `scripts` and `crates/editor` exist; `crates/editor/src` is its own region.
        assert!(l.regions.iter().any(|r| r.label == "scripts"));
        assert!(l.regions.iter().any(|r| r.rel == Path::new("crates/editor/src")));
    }

    #[test]
    fn no_two_tiles_or_sibling_regions_overlap() {
        let l = build("proj", &project());
        for (i, a) in l.tiles.iter().enumerate() {
            for b in &l.tiles[i + 1..] {
                assert!(!a.rect.intersects(&b.rect), "{:?} overlaps {:?}", a.rel, b.rel);
            }
        }
        for (i, a) in l.regions.iter().enumerate() {
            for b in &l.regions[i + 1..] {
                if a.parent == b.parent {
                    assert!(!a.rect.intersects(&b.rect), "{:?} overlaps {:?}", a.rel, b.rel);
                }
            }
        }
    }

    #[test]
    fn layout_is_deterministic_whatever_the_input_order() {
        let files = project();
        let a = build("proj", &files);
        let mut rev = files.clone();
        rev.reverse();
        let b = build("proj", &rev);
        for t in &a.tiles {
            assert_eq!(t.rect, tile(&b, t.rel.to_str().unwrap()).rect, "{:?}", t.rel);
        }
        assert_eq!(a.bounds, b.bounds);
    }

    #[test]
    fn a_new_file_moves_only_its_own_folder_and_what_follows() {
        let files = project();
        let before = build("proj", &files);
        let mut more = files.clone();
        more.push(f("crates/editor/src/zz_new.rs", 120));
        let after = build("proj", &more);
        // Within every other folder, tiles keep their places relative to
        // their folder.
        for t in &before.tiles {
            if t.rel.starts_with("crates/editor/src") {
                continue;
            }
            let u = tile(&after, t.rel.to_str().unwrap());
            let (ra, rb) = (before.regions[t.region].rect, after.regions[u.region].rect);
            assert_eq!((t.rect.x - ra.x, t.rect.y - ra.y), (u.rect.x - rb.x, u.rect.y - rb.y), "{:?} moved inside its folder", t.rel);
        }
        // Folders packed before `crates/editor` (in name order) do not move at all.
        for rel in ["Cargo.toml", "README.md", "crates/app/src/m1.rs", "crates/app/src/ext/a.rs"] {
            assert_eq!(tile(&before, rel).rect, tile(&after, rel).rect, "{rel} moved");
        }
        // And the new file lands in its folder.
        let n = tile(&after, "crates/editor/src/zz_new.rs");
        assert_eq!(after.regions[n.region].rel, Path::new("crates/editor/src"));
    }

    #[test]
    fn tile_size_follows_length_within_bounds() {
        assert_eq!(body_lines(1), MIN_BODY_LINES);
        assert_eq!(body_lines(30), 30);
        assert!(body_lines(300) > body_lines(100) && body_lines(100) > body_lines(40));
        assert_eq!(body_lines(1_000_000), MAX_BODY_LINES);
        let l = build("proj", &project());
        assert!(tile(&l, "crates/app/src/m2.rs").rect.h > tile(&l, "crates/app/src/m6.rs").rect.h * 2.0);
    }

    #[test]
    fn single_child_folders_merge_into_one_label() {
        let l = build("proj", &[f("a/b/c/x.rs", 10), f("a/b/c/y.rs", 10), f("top.rs", 3)]);
        let labels: Vec<&str> = l.regions.iter().map(|r| r.label.as_str()).collect();
        assert_eq!(labels, vec!["proj", "a / b / c"]);
        assert_eq!(l.regions[1].rel, Path::new("a/b/c"));
        // The project folder holding just one folder merges with it too.
        let l = build("proj", &[f("crates/a/x.rs", 10), f("crates/b/y.rs", 10)]);
        assert_eq!(l.regions[0].label, "proj / crates");
        assert_eq!(l.regions[0].rel, Path::new("crates"));
    }

    #[test]
    fn hit_testing_finds_tiles_and_the_deepest_region() {
        let l = build("proj", &project());
        let t = tile(&l, "crates/app/src/ext/b.rs");
        let (cx, cy) = t.rect.center();
        assert_eq!(l.tile_at(cx, cy).map(|i| &l.tiles[i].rel), Some(&t.rel));
        let r = l.region_at(cx, cy).unwrap();
        assert_eq!(l.regions[r].rel, Path::new("crates/app/src/ext"));
        // The gap left of a tile is no tile, but still its folder.
        assert_eq!(l.tile_at(t.rect.x - 2.0, cy), None);
        assert!(l.tile_at(-10.0, -10.0).is_none() && l.region_at(-10.0, -10.0).is_none());
    }

    #[test]
    fn arrows_move_to_the_adjacent_tile() {
        let files: Vec<InFile> = (0..9).map(|i| f(&format!("{}.rs", (b'a' + i) as char), 10)).collect();
        let l = build("proj", &files);
        // 9 equal tiles fill a grid of several columns.
        let a = l.tile_of(Path::new("a.rs")).unwrap();
        let right = l.neighbor(a, 1, 0).unwrap();
        assert!(l.tiles[right].rect.x > l.tiles[a].rect.x && (l.tiles[right].rect.y - l.tiles[a].rect.y).abs() < 1.0);
        let down = l.neighbor(a, 0, 1).unwrap();
        assert!(l.tiles[down].rect.y > l.tiles[a].rect.y && (l.tiles[down].rect.x - l.tiles[a].rect.x).abs() < 1.0);
        assert_eq!(l.neighbor(a, -1, 0), None);
        assert_eq!(l.neighbor(a, 0, -1), None);
    }

    #[test]
    fn camera_round_trips_and_zooms_about_the_pointer() {
        let view = Rect::new(300.0, 60.0, 1000.0, 700.0);
        let mut c = Camera { cx: 500.0, cy: 200.0, z: 0.25 };
        let (sx, sy) = c.to_screen(view, 1234.0, -56.0);
        let (wx, wy) = c.to_world(view, sx, sy);
        assert!((wx - 1234.0).abs() < 0.01 && (wy + 56.0).abs() < 0.01);
        let before = c.to_world(view, 420.0, 333.0);
        c.zoom_at(view, 420.0, 333.0, 3.0);
        let after = c.to_world(view, 420.0, 333.0);
        assert!((before.0 - after.0).abs() < 0.01 && (before.1 - after.1).abs() < 0.01);
        assert!((c.z - 0.75).abs() < 1e-6);
        // Framing a rect puts all of it on screen.
        let r = Rect::new(-100.0, 0.0, 5000.0, 3000.0);
        let f = Camera::framing(r, view, 20.0);
        let s = f.rect_to_screen(view, r);
        assert!(s.x >= view.x + 19.0 && s.right() <= view.right() - 19.0 && s.y >= view.y + 19.0 && s.bottom() <= view.bottom() - 19.0);
    }

    #[test]
    fn camera_animation_ends_where_it_should_and_keeps_the_pivot() {
        let view = Rect::new(0.0, 0.0, 1000.0, 800.0);
        let a = Camera { cx: 0.0, cy: 0.0, z: 0.05 };
        let mut b = a;
        b.zoom_at(view, 700.0, 300.0, 20.0);
        let end = lerp_camera(a, b, 1.0, view);
        assert!((end.cx - b.cx).abs() < 0.5 && (end.cy - b.cy).abs() < 0.5 && (end.z - b.z).abs() < 1e-5);
        let s0 = lerp_camera(a, b, 0.0, view);
        assert!((s0.cx - a.cx).abs() < 0.01 && (s0.cy - a.cy).abs() < 0.01 && (s0.z - a.z).abs() < 1e-6);
        // Midway, the zoom's anchor is still at the same screen point.
        let mid = lerp_camera(a, b, 0.5, view);
        let p = a.to_world(view, 700.0, 300.0);
        let s = mid.to_screen(view, p.0, p.1);
        assert!((s.0 - 700.0).abs() < 0.5 && (s.1 - 300.0).abs() < 0.5, "{s:?}");
    }

    #[test]
    fn text_appears_only_where_glyphs_are_legible() {
        assert_eq!(text_alpha(0.3), 0.0);
        assert_eq!(text_alpha(1.0), 1.0);
        assert_eq!(Level::of(0.02), Level::Far);
        assert_eq!(Level::of(0.3), Level::Mid);
        assert_eq!(Level::of(1.0), Level::Near);
        assert_eq!(code_font_px(1.0), 12.0);
        assert_eq!(code_font_px(0.1), TEXT_MIN_PX);
        assert_eq!(code_font_px(9.0), 20.0);
    }
}
