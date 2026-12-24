//! State and geometry of an image tab: zoom, pan, animation.
//!
//! The picture is positioned by two numbers: the zoom (screen pixels per
//! picture pixel, or "fit") and the picture point shown at the middle of the
//! view. Everything else — where it lands on screen, how far it may be
//! dragged — is derived from those in `layout`, which both the renderer and
//! the input handlers call, so drawing and hit-testing can't disagree.

use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::imgdecode::{Decoded, Frame, Svg};

/// Smallest and largest zoom the viewer allows.
pub const MIN_ZOOM: f32 = 0.02;
pub const MAX_ZOOM: f32 = 64.0;
/// From this many screen pixels per picture pixel the picture is drawn with
/// hard pixel edges instead of being smoothed.
pub const PIXELATE_FROM: f32 = 3.0;
/// Space kept between a fitted picture and the edge of the view.
pub const FIT_MARGIN: f32 = 24.0;

/// Zoom levels the buttons and keys step through.
pub const ZOOM_STEPS: &[f32] = &[0.05, 0.1, 0.15, 0.25, 0.33, 0.5, 0.67, 0.75, 1.0, 1.25, 1.5, 2.0, 3.0, 4.0, 6.0, 8.0, 12.0, 16.0, 24.0, 32.0, 48.0, 64.0];

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Zoom {
    /// Whole picture visible, never enlarged past 100 %.
    Fit,
    /// Screen pixels per picture pixel.
    Scale(f32),
}

/// Where the picture is in its life.
pub enum Load {
    /// Being decoded on a worker thread.
    Loading,
    Ready,
    Failed(String),
}

/// The area of the window an image view occupies.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ViewRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl ViewRect {
    pub fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && px < self.x + self.w && py >= self.y && py < self.y + self.h
    }
}

/// Where the picture lands on screen for a given view.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Layout {
    /// Screen pixels per picture pixel.
    pub scale: f32,
    /// Top-left of the whole picture (may be outside the view).
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

pub struct ImageView {
    /// Texture key in the image pipeline.
    pub key: u64,
    pub load: Load,
    /// Size of the picture itself (what zoom and the status bar go by).
    pub w: u32,
    pub h: u32,
    /// Size of the texture (smaller than the picture when it was scaled
    /// down to fit in memory).
    pub tex_w: u32,
    pub tex_h: u32,
    pub has_alpha: bool,
    pub format: String,
    pub file_bytes: u64,
    pub zoom: Zoom,
    /// Picture point at the centre of the view, in picture pixels.
    pub center: (f32, f32),
    /// Frames of an animation (empty for a still: its pixels live only on
    /// the GPU).
    pub frames: Vec<Frame>,
    pub frame: usize,
    /// When the next animation frame is due.
    pub next_frame_at: Option<Instant>,
    pub playing: bool,
    /// The texture must be (re)uploaded from `frames[frame]`.
    pub frame_dirty: bool,
    /// Vector source, and the scale its texture was rasterized at.
    pub svg: Option<Arc<Svg>>,
    pub svg_scale: f32,
    /// A sharper SVG raster is being made.
    pub svg_pending: bool,
    /// When the zoom last changed (an SVG re-rasterizes once it settles).
    pub zoom_changed: Option<Instant>,
    /// File modification time when it was decoded (to reload on change).
    pub mtime: Option<std::time::SystemTime>,
    /// A preview of a file that is also open as text (SVG).
    pub preview: bool,
    /// Decoding has been started for this view.
    pub requested: bool,
}

impl ImageView {
    pub fn loading(key: u64, preview: bool) -> Self {
        Self {
            key,
            load: Load::Loading,
            w: 0,
            h: 0,
            tex_w: 0,
            tex_h: 0,
            has_alpha: false,
            format: String::new(),
            file_bytes: 0,
            zoom: Zoom::Fit,
            center: (0.0, 0.0),
            frames: Vec::new(),
            frame: 0,
            next_frame_at: None,
            playing: true,
            frame_dirty: false,
            svg: None,
            svg_scale: 1.0,
            svg_pending: false,
            zoom_changed: None,
            mtime: None,
            preview,
            requested: false,
        }
    }

    pub fn is_ready(&self) -> bool {
        matches!(self.load, Load::Ready)
    }

    pub fn is_animated(&self) -> bool {
        self.frames.len() > 1
    }

    /// Take over a decoded picture's description. The caller uploads the
    /// pixels; an animation's frames are kept here. `keep_view` leaves zoom
    /// and position alone (a reload of the same file).
    pub fn set_decoded(&mut self, d: &mut Decoded, keep_view: bool) {
        let same_size = self.w == d.orig_w && self.h == d.orig_h;
        self.w = d.orig_w;
        self.h = d.orig_h;
        self.tex_w = d.w;
        self.tex_h = d.h;
        self.has_alpha = d.has_alpha;
        self.format = std::mem::take(&mut d.format);
        self.svg = d.svg.take();
        self.frames = if d.frames.len() > 1 { std::mem::take(&mut d.frames) } else { Vec::new() };
        self.frame = 0;
        self.next_frame_at = None;
        self.frame_dirty = false;
        self.load = Load::Ready;
        if !(keep_view && same_size) {
            self.zoom = Zoom::Fit;
            self.center = (self.w as f32 * 0.5, self.h as f32 * 0.5);
        }
    }

    /// The scale that shows the whole picture in `view` (100 % at most).
    pub fn fit_scale(&self, view: ViewRect) -> f32 {
        if self.w == 0 || self.h == 0 {
            return 1.0;
        }
        let aw = (view.w - FIT_MARGIN * 2.0).max(16.0);
        let ah = (view.h - FIT_MARGIN * 2.0).max(16.0);
        (aw / self.w as f32).min(ah / self.h as f32).min(1.0).max(MIN_ZOOM * 0.25)
    }

    pub fn scale(&self, view: ViewRect) -> f32 {
        match self.zoom {
            Zoom::Fit => self.fit_scale(view),
            Zoom::Scale(s) => s,
        }
    }

    /// The centre point after keeping the picture from leaving the view:
    /// an axis that fits is centred, one that overflows may scroll only
    /// until its edge meets the view's edge.
    fn clamped_center(&self, view: ViewRect, scale: f32) -> (f32, f32) {
        let axis = |c: f32, size: f32, avail: f32| -> f32 {
            let half = avail * 0.5 / scale;
            if size * scale <= avail { size * 0.5 } else { c.clamp(half, size - half) }
        };
        (axis(self.center.0, self.w as f32, view.w), axis(self.center.1, self.h as f32, view.h))
    }

    pub fn layout(&self, view: ViewRect) -> Layout {
        let scale = self.scale(view);
        let (cx, cy) = self.clamped_center(view, scale);
        let (w, h) = (self.w as f32 * scale, self.h as f32 * scale);
        // Whole pixels, so a 100 % picture maps texel to pixel exactly.
        let x = (view.x + view.w * 0.5 - cx * scale).round();
        let y = (view.y + view.h * 0.5 - cy * scale).round();
        Layout { scale, x, y, w, h }
    }

    /// Picture pixel under a window point, if the point is on the picture.
    pub fn pixel_at(&self, view: ViewRect, px: f32, py: f32) -> Option<(u32, u32)> {
        let l = self.layout(view);
        let (ix, iy) = ((px - l.x) / l.scale, (py - l.y) / l.scale);
        (ix >= 0.0 && iy >= 0.0 && ix < self.w as f32 && iy < self.h as f32).then_some((ix as u32, iy as u32))
    }

    /// Set the zoom to `scale`, keeping the picture point under `anchor`
    /// (a window position; the view's centre when `None`) where it is.
    pub fn zoom_to(&mut self, view: ViewRect, scale: f32, anchor: Option<(f32, f32)>) {
        if self.w == 0 || self.h == 0 {
            return;
        }
        let min = MIN_ZOOM.min(self.fit_scale(view));
        let new = scale.clamp(min, MAX_ZOOM);
        let old = self.scale(view);
        let (cx, cy) = self.clamped_center(view, old);
        let (ax, ay) = anchor.unwrap_or((view.x + view.w * 0.5, view.y + view.h * 0.5));
        let (dx, dy) = (ax - (view.x + view.w * 0.5), ay - (view.y + view.h * 0.5));
        // Picture point under the anchor now…
        let (px, py) = (cx + dx / old, cy + dy / old);
        // …stays under it at the new scale.
        self.center = (px - dx / new, py - dy / new);
        self.zoom = Zoom::Scale(new);
        self.center = self.clamped_center(view, new);
        self.zoom_changed = Some(Instant::now());
    }

    /// Multiply the zoom (wheel, pinch).
    pub fn zoom_by(&mut self, view: ViewRect, factor: f32, anchor: Option<(f32, f32)>) {
        let s = self.scale(view);
        self.zoom_to(view, s * factor, anchor);
    }

    /// Step to the next (`dir > 0`) or previous preset level.
    pub fn zoom_step(&mut self, view: ViewRect, dir: i32, anchor: Option<(f32, f32)>) {
        let s = self.scale(view);
        let next = if dir > 0 {
            ZOOM_STEPS.iter().copied().find(|&z| z > s * 1.001).unwrap_or(MAX_ZOOM)
        } else {
            ZOOM_STEPS.iter().rev().copied().find(|&z| z < s * 0.999).unwrap_or(MIN_ZOOM)
        };
        self.zoom_to(view, next, anchor);
    }

    pub fn zoom_fit(&mut self) {
        self.zoom = Zoom::Fit;
        self.center = (self.w as f32 * 0.5, self.h as f32 * 0.5);
        self.zoom_changed = Some(Instant::now());
    }

    /// Fit ⇄ 100 % (double-click, or the toolbar's toggle).
    pub fn toggle_fit(&mut self, view: ViewRect, anchor: Option<(f32, f32)>) {
        let fit = self.fit_scale(view);
        let at_fit = matches!(self.zoom, Zoom::Fit) || (self.scale(view) - fit).abs() < 0.0005;
        if at_fit && (fit - 1.0).abs() > 0.0005 {
            self.zoom_to(view, 1.0, anchor);
        } else {
            self.zoom_fit();
        }
    }

    /// Move the picture by a distance in window pixels.
    pub fn pan_by(&mut self, view: ViewRect, dx: f32, dy: f32) {
        let s = self.scale(view);
        let (cx, cy) = self.clamped_center(view, s);
        self.center = (cx - dx / s, cy - dy / s);
        self.center = self.clamped_center(view, s);
        // A fitted picture has nowhere to go; otherwise stop following the
        // view's size.
        if matches!(self.zoom, Zoom::Fit) && (self.w as f32 * s > view.w || self.h as f32 * s > view.h) {
            self.zoom = Zoom::Scale(s);
        }
    }

    /// Whether the picture overflows the view (so dragging moves it).
    pub fn can_pan(&self, view: ViewRect) -> bool {
        let s = self.scale(view);
        self.w as f32 * s > view.w + 0.5 || self.h as f32 * s > view.h + 0.5
    }

    /// "100%", "33%", "1600%".
    pub fn zoom_label(&self, view: ViewRect) -> String {
        let pct = self.scale(view) * 100.0;
        if pct < 10.0 { format!("{pct:.1}%") } else { format!("{}%", pct.round() as u32) }
    }

    /// Advance the animation to `now`. Returns true when the shown frame
    /// changed (the texture must be re-uploaded).
    pub fn tick(&mut self, now: Instant) -> bool {
        if !self.playing || self.frames.len() < 2 {
            return false;
        }
        let Some(mut due) = self.next_frame_at else {
            self.next_frame_at = Some(now + self.frames[self.frame].delay);
            return false;
        };
        let mut changed = false;
        // Catch up if several frames went by, but never spin: a stalled
        // window resumes from "now".
        let mut guard = 0;
        while due <= now && guard < self.frames.len() {
            self.frame = (self.frame + 1) % self.frames.len();
            due += self.frames[self.frame].delay.max(Duration::from_millis(10));
            changed = true;
            guard += 1;
        }
        if due <= now {
            due = now + self.frames[self.frame].delay;
        }
        self.next_frame_at = Some(due);
        if changed {
            self.frame_dirty = true;
        }
        changed
    }

    /// The scale an SVG should be rasterized at for the current zoom, when
    /// that differs enough from the texture's to be worth redoing.
    pub fn svg_wanted_scale(&self, view: ViewRect, device_scale: f32) -> Option<f32> {
        self.svg.as_ref()?;
        let want = (self.scale(view) * device_scale).clamp(0.05, 64.0);
        let ratio = want / self.svg_scale.max(0.0001);
        (!(0.95..=1.05).contains(&ratio)).then_some(want)
    }
}

/// "1.2 MB", "340 KB", "512 B".
pub fn human_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    let b = bytes as f64;
    if b < KB {
        format!("{bytes} B")
    } else if b < KB * KB {
        format!("{:.0} KB", b / KB)
    } else if b < KB * KB * KB {
        format!("{:.1} MB", b / (KB * KB))
    } else {
        format!("{:.2} GB", b / (KB * KB * KB))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(w: u32, h: u32) -> ImageView {
        let mut v = ImageView::loading(1, false);
        v.w = w;
        v.h = h;
        v.tex_w = w;
        v.tex_h = h;
        v.load = Load::Ready;
        v.center = (w as f32 * 0.5, h as f32 * 0.5);
        v
    }

    const VIEW: ViewRect = ViewRect { x: 100.0, y: 50.0, w: 800.0, h: 600.0 };

    #[test]
    fn small_picture_fits_at_full_size_centred() {
        let v = view(200, 100);
        let l = v.layout(VIEW);
        assert_eq!(l.scale, 1.0);
        assert_eq!((l.x, l.y), (100.0 + 300.0, 50.0 + 250.0));
        assert_eq!(v.zoom_label(VIEW), "100%");
    }

    #[test]
    fn large_picture_is_scaled_down_to_fit() {
        let v = view(4000, 3000);
        let l = v.layout(VIEW);
        assert!(l.w <= VIEW.w - FIT_MARGIN * 2.0 + 0.5 && l.h <= VIEW.h - FIT_MARGIN * 2.0 + 0.5);
        // Height is the tighter side here: (600 − 48) / 3000.
        assert!((l.scale - 552.0 / 3000.0).abs() < 1e-4);
    }

    #[test]
    fn zoom_keeps_the_point_under_the_cursor() {
        let mut v = view(4000, 3000);
        let anchor = (300.0, 200.0);
        let before = v.layout(VIEW);
        let img_pt = ((anchor.0 - before.x) / before.scale, (anchor.1 - before.y) / before.scale);
        v.zoom_to(VIEW, 2.0, Some(anchor));
        let after = v.layout(VIEW);
        assert_eq!(after.scale, 2.0);
        let screen = (after.x + img_pt.0 * 2.0, after.y + img_pt.1 * 2.0);
        assert!((screen.0 - anchor.0).abs() <= 1.0 && (screen.1 - anchor.1).abs() <= 1.0, "{screen:?}");
    }

    #[test]
    fn steps_walk_the_ladder_and_stop_at_the_limits() {
        let mut v = view(100, 100);
        v.zoom_step(VIEW, 1, None);
        assert_eq!(v.zoom, Zoom::Scale(1.25));
        v.zoom_step(VIEW, -1, None);
        assert_eq!(v.zoom, Zoom::Scale(1.0));
        for _ in 0..100 {
            v.zoom_step(VIEW, 1, None);
        }
        assert_eq!(v.zoom, Zoom::Scale(MAX_ZOOM));
        for _ in 0..100 {
            v.zoom_step(VIEW, -1, None);
        }
        assert_eq!(v.zoom, Zoom::Scale(MIN_ZOOM));
    }

    #[test]
    fn panning_stops_at_the_picture_edges() {
        let mut v = view(1000, 1000);
        v.zoom_to(VIEW, 4.0, None);
        assert!(v.can_pan(VIEW));
        v.pan_by(VIEW, 1e6, 1e6);
        let l = v.layout(VIEW);
        // Dragged as far right/down as it goes: the picture's top-left
        // corner sits at the view's.
        assert_eq!((l.x, l.y), (VIEW.x, VIEW.y));
        v.pan_by(VIEW, -1e6, -1e6);
        let l = v.layout(VIEW);
        assert_eq!((l.x + l.w, l.y + l.h), (VIEW.x + VIEW.w, VIEW.y + VIEW.h));
    }

    #[test]
    fn a_fitting_picture_cannot_be_dragged_away() {
        let mut v = view(200, 100);
        assert!(!v.can_pan(VIEW));
        let before = v.layout(VIEW);
        v.pan_by(VIEW, 500.0, -300.0);
        assert_eq!(v.layout(VIEW), before);
        assert_eq!(v.zoom, Zoom::Fit);
    }

    #[test]
    fn double_click_toggles_between_fit_and_full_size() {
        let mut v = view(4000, 3000);
        v.toggle_fit(VIEW, None);
        assert_eq!(v.zoom, Zoom::Scale(1.0));
        v.toggle_fit(VIEW, None);
        assert_eq!(v.zoom, Zoom::Fit);
        // A picture that already fits at 100 % has nothing to toggle to.
        let mut small = view(10, 10);
        small.toggle_fit(VIEW, None);
        assert_eq!(small.zoom, Zoom::Fit);
    }

    #[test]
    fn pixel_under_the_pointer() {
        let v = view(200, 100);
        // Centred at 100 %: top-left at (400, 300).
        assert_eq!(v.pixel_at(VIEW, 400.0, 300.0), Some((0, 0)));
        assert_eq!(v.pixel_at(VIEW, 599.0, 399.0), Some((199, 99)));
        assert_eq!(v.pixel_at(VIEW, 399.0, 300.0), None);
    }

    #[test]
    fn animation_advances_and_wraps() {
        let mut v = view(4, 4);
        let ms = Duration::from_millis;
        v.frames = (0..3).map(|_| Frame { rgba: vec![0; 64], delay: ms(100) }).collect();
        let t0 = Instant::now();
        assert!(!v.tick(t0));
        assert!(!v.tick(t0 + ms(50)));
        assert!(v.tick(t0 + ms(100)));
        assert_eq!(v.frame, 1);
        assert!(v.frame_dirty);
        assert!(v.tick(t0 + ms(310)));
        assert_eq!(v.frame, 0);
        v.playing = false;
        assert!(!v.tick(t0 + ms(1000)));
    }

    #[test]
    fn sizes_read_naturally() {
        assert_eq!(human_size(512), "512 B");
        assert_eq!(human_size(340 * 1024), "340 KB");
        assert_eq!(human_size(1024 * 1024 * 3 / 2), "1.5 MB");
    }
}
