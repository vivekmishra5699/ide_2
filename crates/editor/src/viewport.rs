//! The Viewport tracks what part of a buffer is currently scrolled into view.
//!
//! Replaces the old DisplayMap, which encoded soft-wrap / folds / inlay-hint
//! geometry for Monaco's coordinate system. The native renderer (Phase 2) will
//! compute display rows on the fly from shaped-line cache + fold state held
//! elsewhere; the Viewport just stores scroll position + dimensions.

/// The visible region of a buffer, in *buffer* line/column coordinates.
/// Pixel-level scroll (fractional, gutters, etc.) belongs to the renderer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Viewport {
    /// 0-based index of the first visible buffer line.
    pub top_line: u32,
    /// With soft wrap: which of `top_line`'s rows is at the top. Only
    /// meaningful while `top_seg_line == top_line` (code that sets
    /// `top_line` directly thereby resets it to the line's first row).
    pub top_seg: u32,
    pub top_seg_line: u32,
    /// 0-based column offset (horizontal scroll, in chars). Ignored if soft
    /// wrap is on.
    pub left_column: u32,
    /// Visible width in character cells.
    pub width_cols: u32,
    /// Visible height in lines.
    pub height_rows: u32,
}

impl Viewport {
    pub fn new(width_cols: u32, height_rows: u32) -> Self {
        Self {
            top_line: 0,
            top_seg: 0,
            top_seg_line: 0,
            left_column: 0,
            width_cols,
            height_rows,
        }
    }

    /// First and (exclusive) last visible buffer line, clamped to `line_count`.
    pub fn visible_line_range(&self, line_count: u32) -> std::ops::Range<u32> {
        let start = self.top_line.min(line_count);
        let end = self.top_line.saturating_add(self.height_rows).min(line_count);
        start..end
    }

    /// Scroll so that `line` is visible. If the line is above the current
    /// top, scroll up. If below the bottom, scroll down so `line` is the
    /// last visible row.
    pub fn reveal_line(&mut self, line: u32) {
        if line < self.top_line {
            self.top_line = line;
        } else if line >= self.top_line + self.height_rows {
            self.top_line = line.saturating_sub(self.height_rows.saturating_sub(1));
        }
    }

    /// Row of `top_line` at the top of the view (see `top_seg`).
    pub fn seg(&self) -> u32 {
        if self.top_seg_line == self.top_line { self.top_seg } else { 0 }
    }

    /// Put row `seg` of `line` at the top.
    pub fn set_top(&mut self, line: u32, seg: u32) {
        self.top_line = line;
        self.top_seg = seg;
        self.top_seg_line = line;
    }

    pub fn resize(&mut self, width_cols: u32, height_rows: u32) {
        self.width_cols = width_cols;
        self.height_rows = height_rows;
    }
}

impl Default for Viewport {
    fn default() -> Self {
        Self::new(80, 40)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visible_range_clamps_to_line_count() {
        let mut v = Viewport::new(80, 10);
        v.top_line = 95;
        assert_eq!(v.visible_line_range(100), 95..100);
    }

    #[test]
    fn visible_range_empty_when_past_end() {
        let mut v = Viewport::new(80, 10);
        v.top_line = 200;
        assert_eq!(v.visible_line_range(100), 100..100);
    }

    #[test]
    fn reveal_line_above_scrolls_up() {
        let mut v = Viewport::new(80, 10);
        v.top_line = 50;
        v.reveal_line(20);
        assert_eq!(v.top_line, 20);
    }

    #[test]
    fn reveal_line_below_scrolls_down_so_line_is_last() {
        let mut v = Viewport::new(80, 10);
        v.top_line = 0;
        v.reveal_line(15); // height_rows=10 → line 15 should be bottom row
        assert_eq!(v.top_line, 6);
    }

    #[test]
    fn reveal_line_already_visible_does_nothing() {
        let mut v = Viewport::new(80, 10);
        v.top_line = 5;
        v.reveal_line(10);
        assert_eq!(v.top_line, 5);
    }
}
