//! Smooth scrolling (setting `smooth_scrolling`): keyboard and programmatic
//! scrolls glide instead of jumping — Page Up / Down, vim's ⌃D / ⌃U, go to
//! line, find next, a definition in the same file, the reveal when the caret
//! leaves the screen, mouse-wheel notches. Trackpad scrolling already moves
//! by pixels and is left alone, as are scrollbar / minimap drags, drag
//! selection and edits (typing at the bottom must not lag).
//!
//! How: nothing at the call sites changes. Every editor keeps its *logical*
//! viewport where the code put it (so the caret, clicks and every feature
//! see the target at once); each frame compares where an editor was drawn
//! last with where it is now, and when it moved by itself an ease-out runs
//! from the old place to the new. For that frame only the editor's viewport
//! is set to the animated position (whole rows, plus a pixel offset for the
//! focused editor) and put back after drawing, so the caret, selections,
//! sticky header, minimap, gutter and popups all follow the text.
//!
//! Long jumps (more than one and a half screens) glide only over the last
//! half screen. Off under `IDE2_SCRIPT` unless a script asks
//! (`cmd polish:smooth:on`), and off while macOS "Reduce motion" is on.
//! While a glide runs the window draws at the display's rate; afterwards it
//! goes back to drawing nothing.

use std::time::{Duration, Instant};

use crate::renderer::line_height;
use crate::App;

/// Length of a glide.
pub const DURATION: Duration = Duration::from_millis(120);

/// The glide's length; `IDE2_SMOOTH_MS` stretches it for a test that wants
/// a screenshot mid-glide.
pub(crate) fn duration() -> Duration {
    static D: std::sync::OnceLock<Duration> = std::sync::OnceLock::new();
    *D.get_or_init(|| std::env::var("IDE2_SMOOTH_MS").ok().and_then(|v| v.parse().ok()).map(Duration::from_millis).unwrap_or(DURATION))
}

/// Per editor (per `OpenFile`, i.e. per pane showing it).
#[derive(Default, Clone, Debug)]
pub struct FileScroll {
    /// Where the editor was drawn in the last frame it was drawn in.
    shown: Option<Shown>,
    anim: Option<Anim>,
    /// The next change of position is the user's own direct scrolling
    /// (trackpad, scrollbar, minimap drag, drag selection): no glide.
    pub direct: bool,
    /// Mid-glide pixel offset of an editor in a pane without the focus
    /// (the focused one uses the app's `scroll_sub_px`); 0 otherwise.
    draw_sub: f32,
}

impl FileScroll {
    /// Pixel offset to draw an unfocused pane's text with this frame.
    pub fn draw_sub_px(&self) -> f32 {
        self.draw_sub
    }
}

#[derive(Clone, Copy, Debug)]
struct Shown {
    /// Scroll position in display rows (fractional: pixel offset / line height).
    pos: f64,
    /// Buffer version and row count: when either changes (an edit, folding,
    /// wrapping) row numbers mean something else and nothing glides.
    key: (u64, u32),
    frame: u64,
}

#[derive(Clone, Copy, Debug)]
struct Anim {
    from: f64,
    to: f64,
    start: Instant,
}

/// App-wide state.
#[derive(Debug)]
pub struct Smooth {
    frame: u64,
    /// A script switched it on or off (`polish:smooth:on|off`); scripted
    /// runs are otherwise without it, so tests stay deterministic.
    pub forced: Option<bool>,
    /// macOS "Reduce motion", looked up at most once a second.
    reduce_motion: Option<(Instant, bool)>,
    /// `IDE2_SCROLL_TRACE=1`: one line per animated frame on stderr.
    trace: bool,
    /// Frames drawn with a glide in progress, and glides started (for `dump`).
    pub frames: u64,
    pub started: u64,
    was_animating: bool,
}

impl Default for Smooth {
    fn default() -> Self {
        Self {
            frame: 0,
            forced: None,
            reduce_motion: None,
            trace: std::env::var_os("IDE2_SCROLL_TRACE").is_some(),
            frames: 0,
            started: 0,
            was_animating: false,
        }
    }
}

/// What a frame changed in an editor's viewport, to put back after drawing.
pub struct Saved {
    idx: usize,
    top_line: u32,
    top_seg: u32,
    top_seg_line: u32,
    sub: Option<(f32, (usize, u32))>,
}

/// Ease-out cubic.
fn ease(t: f64) -> f64 {
    let u = 1.0 - t.clamp(0.0, 1.0);
    1.0 - u * u * u
}

/// Where a glide from `from` to `to` starts: long jumps (over one and a
/// half screens of `rows`) only glide over the last half screen.
pub fn glide_start(from: f64, to: f64, rows: f64) -> f64 {
    let d = to - from;
    let rows = rows.max(1.0);
    if d.abs() > rows * 1.5 {
        to - d.signum() * (rows * 0.5).max(1.0)
    } else {
        from
    }
}

/// Position of a glide at `t` (0..1 of its duration).
pub fn glide_at(from: f64, to: f64, t: f64) -> f64 {
    from + (to - from) * ease(t)
}

#[cfg(target_os = "macos")]
fn system_reduce_motion() -> bool {
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    unsafe {
        let ws: *mut AnyObject = msg_send![class!(NSWorkspace), sharedWorkspace];
        if ws.is_null() {
            return false;
        }
        msg_send![&*ws, accessibilityDisplayShouldReduceMotion]
    }
}

#[cfg(not(target_os = "macos"))]
fn system_reduce_motion() -> bool {
    false
}

impl App {
    /// Smooth scrolling applies now: the setting, not a scripted run (unless
    /// the script asked), not "Reduce motion".
    pub(crate) fn smooth_scroll_enabled(&mut self) -> bool {
        if !self.smooth_scroll_wanted() {
            return false;
        }
        let now = Instant::now();
        let reduce = match self.smooth.reduce_motion {
            Some((at, v)) if now.duration_since(at) < Duration::from_secs(1) => v,
            _ => {
                let v = std::env::var_os("IDE2_REDUCE_MOTION").is_some() || system_reduce_motion();
                self.smooth.reduce_motion = Some((now, v));
                v
            }
        };
        !reduce
    }

    /// The setting, or what a script asked for (scripted runs default to off).
    fn smooth_scroll_wanted(&self) -> bool {
        match self.smooth.forced {
            Some(v) => v,
            None => self.user_settings.smooth_scrolling && std::env::var_os("IDE2_SCRIPT").is_none(),
        }
    }

    /// Editors on screen (file indices): the focused one and each other
    /// group's shown tab.
    pub(crate) fn visible_editor_idxs(&self) -> Vec<usize> {
        let mut out = vec![self.active_idx.min(self.files.len().saturating_sub(1))];
        for g in 0..self.group_count {
            if let Some(i) = self.group_active_idx(g) {
                if !out.contains(&i) {
                    out.push(i);
                }
            }
        }
        out.retain(|&i| i < self.files.len());
        out
    }

    /// The one entry point for code that wants an editor scrolled to a row
    /// (e.g. a second view kept in step): puts display row `row` of editor
    /// `idx` at the top; it glides there when smooth scrolling is on and
    /// `animate` is set, else it jumps.
    pub(crate) fn animate_scroll_to(&mut self, idx: usize, row: u32, animate: bool) {
        let Some(f) = self.files.get_mut(idx) else { return };
        let e = &mut f.editor;
        let row = row.min(e.total_rows().saturating_sub(1));
        if e.soft_wrap() || !e.folds.is_empty() {
            e.set_top_row(row);
        } else {
            e.viewport.top_line = row;
        }
        if !animate {
            f.scroll.direct = true;
        }
        self.request_redraw();
    }

    /// Where editor `idx` is drawn right now, in display rows (fractional
    /// mid-glide): for a second view that must follow the first one.
    pub(crate) fn shown_scroll_row(&self, idx: usize) -> Option<f64> {
        let f = self.files.get(idx)?;
        Some(f.scroll.shown.map(|s| s.pos).unwrap_or(f.editor.top_row() as f64))
    }

    /// The user scrolls editor `idx` by hand (trackpad, scrollbar, minimap,
    /// drag selection): a glide in progress stops where it is shown (the
    /// view does not jump), and the change is not animated.
    pub(crate) fn scroll_direct(&mut self, idx: usize) {
        self.smooth_scroll_settle(Some(idx));
        if let Some(f) = self.files.get_mut(idx) {
            f.scroll.direct = true;
        }
    }

    /// Stop every glide (or only `only`'s) where it is shown: the viewport
    /// takes the shown position. Before a click, so it lands on the text
    /// under the pointer.
    pub(crate) fn smooth_scroll_settle(&mut self, only: Option<usize>) {
        let lh = line_height().max(1.0) as f64;
        for idx in 0..self.files.len() {
            if only.is_some_and(|o| o != idx) {
                continue;
            }
            let active = idx == self.active_idx;
            let f = &mut self.files[idx];
            let (Some(_), Some(sh)) = (f.scroll.anim.take(), f.scroll.shown) else { continue };
            let pos = sh.pos.max(0.0);
            let row = if active { pos.floor() } else { pos.round() } as u32;
            let e = &mut f.editor;
            if e.soft_wrap() || !e.folds.is_empty() {
                e.set_top_row(row);
            } else {
                e.viewport.top_line = row;
            }
            let top = e.top_row();
            f.scroll.direct = true;
            if active {
                self.scroll_sub_px = ((pos - row as f64) * lh) as f32;
                self.scroll_sub_anchor = (idx, top);
            }
            self.request_redraw();
        }
    }

    /// Called once per frame before drawing: start, advance or end each
    /// visible editor's glide and move its viewport to where the glide is
    /// for this frame. Returns what to put back after drawing
    /// (`smooth_scroll_restore`).
    pub(crate) fn smooth_scroll_frame(&mut self) -> Vec<Saved> {
        self.smooth.frame += 1;
        let frame = self.smooth.frame;
        let enabled = self.smooth_scroll_enabled();
        let lh = line_height().max(1.0) as f64;
        let now = Instant::now();
        let mut saved = Vec::new();
        let mut animating = false;
        for idx in self.visible_editor_idxs() {
            let active = idx == self.active_idx;
            let (sub_px, anchor) = (self.scroll_sub_px, self.scroll_sub_anchor);
            // A diff tab draws its own rows from its own scroll (`diff_tab.rs`);
            // its editor viewport only follows them for syntax colours, so a
            // glide of it would draw frames that show no motion.
            let own_rows = self.diff_tab_drawn(idx);
            let f = &mut self.files[idx];
            if f.image.is_some() || f.webview.is_some() || f.pdf.is_some() || own_rows {
                f.scroll = FileScroll::default();
                continue;
            }
            let top = f.editor.top_row();
            let sub = if active && anchor == (idx, top) { sub_px as f64 / lh } else { 0.0 };
            let target = top as f64 + sub;
            let key = (f.editor.buffer.version(), f.editor.total_rows());
            let rows = f.editor.viewport.height_rows as f64;
            let s = &mut f.scroll;
            s.draw_sub = 0.0;
            let continuing = s.shown.is_some_and(|sh| sh.frame + 1 == frame && sh.key == key);
            if !enabled || !continuing || s.direct {
                s.anim = None;
            } else if let Some(sh) = s.shown {
                let moved = match &s.anim {
                    Some(a) => (a.to - target).abs() > 1e-6,
                    None => (sh.pos - target).abs() > 1e-6,
                };
                if moved {
                    s.anim = Some(Anim { from: glide_start(sh.pos, target, rows), to: target, start: now });
                    self.smooth.started += 1;
                }
            }
            s.direct = false;
            let mut pos = target;
            if let Some(a) = s.anim {
                let t = now.duration_since(a.start).as_secs_f64() / duration().as_secs_f64();
                if t >= 1.0 {
                    s.anim = None;
                } else {
                    pos = glide_at(a.from, a.to, t);
                    animating = true;
                }
            }
            s.shown = Some(Shown { pos, key, frame });
            if (pos - target).abs() < 1e-6 {
                continue;
            }
            // Draw this frame at `pos`: whole rows in the viewport, the rest
            // as a pixel offset (the focused pane's through `scroll_sub_px`).
            let pos = pos.max(0.0);
            let row = pos.floor() as u32;
            if !active {
                f.scroll.draw_sub = ((pos - row as f64) * lh) as f32;
            }
            let e = &mut f.editor;
            let mut sv = Saved { idx, top_line: e.viewport.top_line, top_seg: e.viewport.top_seg, top_seg_line: e.viewport.top_seg_line, sub: None };
            if e.soft_wrap() || !e.folds.is_empty() {
                e.set_top_row(row);
            } else {
                e.viewport.top_line = row;
            }
            if active {
                sv.sub = Some((sub_px, anchor));
                let shown_top = e.top_row();
                self.scroll_sub_px = ((pos - row as f64) * lh) as f32;
                self.scroll_sub_anchor = (idx, shown_top);
            }
            if self.smooth.trace {
                eprintln!("SCROLLANIM frame={frame} file={idx} pos={pos:.3} target={target:.3}");
            }
            saved.push(sv);
        }
        if animating {
            self.smooth.frames += 1;
            // The next frame at the display's rate.
            self.request_redraw();
        } else if std::mem::take(&mut self.smooth.was_animating) && self.smooth.trace {
            eprintln!("SCROLLANIM end frame={frame}");
        }
        self.smooth.was_animating |= animating;
        saved
    }

    /// Put the viewports back where the code left them (after drawing).
    pub(crate) fn smooth_scroll_restore(&mut self, saved: Vec<Saved>) {
        for sv in saved {
            if let Some(f) = self.files.get_mut(sv.idx) {
                let v = &mut f.editor.viewport;
                v.top_line = sv.top_line;
                v.top_seg = sv.top_seg;
                v.top_seg_line = sv.top_seg_line;
            }
            if let Some((px, anchor)) = sv.sub {
                self.scroll_sub_px = px;
                self.scroll_sub_anchor = anchor;
            }
        }
    }

    /// `STATE smooth: …` for `dump`.
    pub(crate) fn smooth_state_line(&self) -> String {
        let enabled = self.smooth_scroll_wanted() && !self.smooth.reduce_motion.is_some_and(|(_, v)| v);
        let f = self.active_file();
        let shown = self.shown_scroll_row(self.active_idx).unwrap_or(-1.0);
        format!(
            "STATE smooth: enabled={enabled} animating={} started={} frames={} top_row={} shown={shown:.2}",
            f.scroll.anim.is_some(),
            self.smooth.started,
            self.smooth.frames,
            f.editor.top_row()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_jumps_glide_only_at_the_end() {
        // A page (40 rows) glides all the way.
        assert_eq!(glide_start(100.0, 140.0, 40.0), 100.0);
        // 10,000 lines down: the last half screen only.
        assert_eq!(glide_start(10.0, 10_010.0, 40.0), 9_990.0);
        assert_eq!(glide_start(10_010.0, 10.0, 40.0), 30.0);
    }

    #[test]
    fn ease_out_starts_fast_and_lands_exactly() {
        assert_eq!(glide_at(0.0, 40.0, 0.0), 0.0);
        assert_eq!(glide_at(0.0, 40.0, 1.0), 40.0);
        let half = glide_at(0.0, 40.0, 0.5);
        assert!(half > 30.0 && half < 40.0, "{half}");
        // Monotonic.
        let mut last = 0.0;
        for i in 0..=20 {
            let p = glide_at(0.0, 40.0, i as f64 / 20.0);
            assert!(p >= last);
            last = p;
        }
    }
}
