//! Drawing for zen mode and the centred layout (`zen.rs` holds the state):
//! the editor span narrowed to a centred column, the margins beside it,
//! and the bands drawn over the chrome zen mode hides (tab strip,
//! breadcrumbs, status bar), which also swallow clicks. A child module of
//! `renderer`.

use super::*;
use crate::zen::ZenView;

/// Never narrower margins than this on each side, or there is no point.
const MIN_MARGIN: f32 = 24.0;

impl Renderer {
    /// Zen mode / centred layout changed.
    pub fn set_zen(&mut self, v: ZenView) {
        let was_hidden = self.zen.chrome_hidden;
        self.zen = ZenView { center_px: self.zen.center_px, ..v };
        self.zen_measure();
        if was_hidden && !v.chrome_hidden && self.hidden_sidebar_w.is_some() {
            // Back to the normal hidden side bar: the activity bar shows.
            self.sidebar_w = ACTIVITY_W;
        }
    }

    /// The column's width from the editor font: gutter, text, minimap and
    /// scrollbar.
    pub(super) fn zen_measure(&mut self) {
        if self.zen.center_cols == 0 {
            self.zen.center_px = 0.0;
            return;
        }
        let char_w = self.text.monospace_char_width(self.font_size);
        let minimap = if self.minimap_enabled { MINIMAP_W } else { 0.0 };
        self.zen.center_px = (GUTTER_W + CONTENT_LEFT_PAD + self.zen.center_cols as f32 * char_w + minimap + SCROLLBAR_W + CONTENT_LEFT_PAD).round();
    }

    /// `(x0, x1)` of the editor area narrowed to the centred column (zen
    /// mode with nothing beside it centres on the window).
    pub(super) fn zen_center(&self, x0: f32, x1: f32) -> (f32, f32) {
        // Panes side by side each get the column's width (else two panes
        // share one 100-column column, about 38 columns each), so in
        // practice the full width — VS Code's centredLayoutAutoResize.
        let cols = if self.pane_zoom.is_some() { 1.0 } else { (self.pane_tree.min_extent(crate::panes::Axis::Row) / crate::panes::MIN_W).round().max(1.0) };
        let cw = self.zen.center_px * cols;
        if cw <= 0.0 || x1 - x0 < cw + 2.0 * MIN_MARGIN {
            return (x0, x1);
        }
        let mid = (x0 + x1) * 0.5;
        ((mid - cw * 0.5).round(), (mid + cw * 0.5).round())
    }

    /// The side bar's width while hidden: the activity bar's, or nothing in
    /// zen mode.
    pub(super) fn hidden_sidebar_width(&self) -> f32 {
        if self.zen.chrome_hidden { 0.0 } else { ACTIVITY_W }
    }

    /// Line numbers drawn in the gutter.
    pub(super) fn zen_numbers(&self) -> bool {
        !self.zen.hide_numbers
    }

    /// Over everything drawn so far, below the floating layers: the margins
    /// beside a centred column and, in zen mode, the tab strip / breadcrumb
    /// band and the status bar. Clicks on them do nothing.
    pub(super) fn draw_zen_layer(&mut self, w: f32, h: f32) {
        if !self.zen.chrome_hidden && self.zen.center_px <= 0.0 {
            return;
        }
        let right = if self.right_chat_on || self.right_browser_on { self.chat_panel_w } else { 0.0 };
        let (span0, span1) = (self.sidebar_w, (w - right).max(self.sidebar_w + 1.0));
        let (col0, col1) = self.editor_span();
        let bg = self.theme.bg_editor;
        self.begin_layer();
        let bottom = self.editor_area_bottom();
        // From the title bar down: beside the column there is no tab strip.
        let top = MENU_BAR_H;
        if col0 > span0 {
            self.quads.push_rect(span0, top, col0 - span0, bottom - top, bg);
            self.push_zone(span0, top, col0 - span0, bottom - top, OverlayHit::ModalBackdrop);
        }
        if col1 < span1 {
            self.quads.push_rect(col1, top, span1 - col1, bottom - top, bg);
            self.push_zone(col1, top, span1 - col1, bottom - top, OverlayHit::ModalBackdrop);
        }
        if self.zen.chrome_hidden {
            // Above the panes, then each pane's tab strip and breadcrumbs.
            let area = self.editor_area();
            if area.1 > MENU_BAR_H {
                self.quads.push_rect(span0, MENU_BAR_H, span1 - span0, area.1 - MENU_BAR_H, bg);
                self.push_zone(span0, MENU_BAR_H, span1 - span0, area.1 - MENU_BAR_H, OverlayHit::ModalBackdrop);
            }
            let panes: Vec<usize> = (0..self.group_count.max(1)).filter(|&g| self.pane_visible(g)).collect();
            for g in panes {
                let r = self.pane_rect(g);
                let band = TAB_H + BREADCRUMB_H;
                self.quads.push_rect(r.0, r.1, r.2 - r.0, band, bg);
                self.push_zone(r.0, r.1, r.2 - r.0, band, OverlayHit::ModalBackdrop);
            }
            // Status bar.
            self.quads.push_rect(0.0, h - STATUS_BAR_H, w, STATUS_BAR_H, bg);
            self.push_zone(0.0, h - STATUS_BAR_H, w, STATUS_BAR_H, OverlayHit::ModalBackdrop);
            // A hairline under the title bar keeps it from floating.
            self.quads.push_rect(0.0, MENU_BAR_H - 1.0, w, 1.0, self.theme.border);
        }
    }
}
