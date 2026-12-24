//! Drawing for the explorer's extras: problem counts and folder dots on
//! rows, the drop target while dragging, the dragged entries' label at the
//! pointer, and a toast's button. (A child module of `renderer`, so it can
//! use the renderer's pipelines and helpers directly.)

use super::*;
use crate::explorer::ExplorerView;
use crate::tree::TreeRow;

fn alpha(mut c: [f32; 4], a: f32) -> [f32; 4] {
    c[3] = a;
    c
}

impl Renderer {
    /// A row's problem marks, right-aligned at `right`: the error (else
    /// warning) count of a file, a dot on a folder holding problems.
    /// Returns the width used and the colour for a file's label.
    pub(super) fn draw_explorer_marks(&mut self, ev: &ExplorerView, row: &TreeRow, row_y: f32, right: f32) -> (f32, Option<[f32; 4]>) {
        if row.placeholder {
            return (0.0, None);
        }
        let th = self.theme;
        if row.is_dir {
            let Some(&sev) = ev.marks.dirs.get(&row.path) else { return (0.0, None) };
            let c = if sev == 1 { th.error } else { th.warning };
            const D: f32 = 6.0;
            self.quads.push_rrect(right - D - 2.0, row_y + (TREE_ROW_H - D) * 0.5, D, D, quad::all(radius::FULL), alpha(c, 0.9));
            return (D + 6.0, None);
        }
        let Some(&(e, w)) = ev.marks.files.get(&row.path) else { return (0.0, None) };
        let (n, c) = if e > 0 { (e, th.error) } else { (w, th.warning) };
        let text = if n > 99 { "99+".to_string() } else { n.to_string() };
        let tw = self.text.measure_width(&text, font_size::XS, FontKind::Ui);
        self.text.draw_text_kind(&self.queue, &text, right - tw - 2.0, row_y + 5.0, font_size::XS, c, FontKind::UiMedium);
        (tw + 8.0, Some(c))
    }

    /// The folder a drag would drop into: its row and everything shown
    /// inside it (the whole tree for the root), tinted and outlined.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_explorer_drop(&mut self, ev: &ExplorerView, tree: &WorkspaceTree, tree_top: f32, tree_bottom: f32, scroll: f32, x: f32, w: f32) {
        let Some(dir) = ev.drop.as_ref() else { return };
        let th = self.theme;
        let (y0, y1) = if *dir == tree.root {
            (tree_top, (tree_top + tree.rows.len() as f32 * TREE_ROW_H - scroll).max(tree_bottom - 2.0))
        } else {
            let Some(first) = tree.rows.iter().position(|r| &r.path == dir) else { return };
            let last = (first + 1..tree.rows.len()).take_while(|&j| tree.rows[j].path.starts_with(dir)).last().unwrap_or(first);
            (tree_top + first as f32 * TREE_ROW_H - scroll, tree_top + (last + 1) as f32 * TREE_ROW_H - scroll)
        };
        let y0 = y0.max(tree_top);
        let y1 = y1.min(tree_bottom);
        if y1 <= y0 {
            return;
        }
        self.quads.push_rrect_border(x, y0, w, y1 - y0, quad::all(radius::SM), alpha(th.accent, 0.13), alpha(th.accent, 0.75), 1.0);
    }

    /// Type-to-filter, in place of the folder name in the explorer's
    /// header: the text typed and how many entries match. Returns whether
    /// it drew (no filter: the caller draws the folder name).
    pub(super) fn draw_explorer_filter(&mut self, ev: &ExplorerView, x: f32, y: f32, right: f32) -> bool {
        let Some((text, n)) = ev.filter.as_ref() else { return false };
        let th = self.theme;
        let (h, w) = (22.0, (right - x).max(60.0));
        let border = if *n == 0 { th.error } else { th.border_focus };
        self.quads.push_rrect_border(x, y, w, h, quad::all(radius::SM), th.bg_input, border, 1.0);
        self.draw_icon(icons::SEARCH, x + 11.0, y + h * 0.5, 13.0, th.fg_muted);
        let count = if *n == 1 { "1 match".to_string() } else { format!("{n} matches") };
        let cw = self.text.measure_width(&count, font_size::XS, FontKind::Ui);
        let shown = self.fit_ui(text, font_size::MD, w - 30.0 - cw - 10.0);
        self.text.draw_text_kind(&self.queue, &shown, x + 22.0, y + 3.0, font_size::MD, th.fg_text, FontKind::Ui);
        self.text.draw_text_kind(&self.queue, &count, x + w - cw - 7.0, y + 5.0, font_size::XS, if *n == 0 { th.error } else { th.fg_faint }, FontKind::Ui);
        true
    }

    /// What is being dragged, beside the pointer (a `+` when ⌥ copies).
    pub(super) fn draw_explorer_ghost(&mut self, ev: &ExplorerView) {
        let Some((label, x, y, copy)) = ev.ghost.as_ref() else { return };
        let th = self.theme;
        let lw = self.text.measure_width(label, font_size::MD, FontKind::Ui);
        let badge = if *copy { 18.0 } else { 0.0 };
        let (gx, gy, gw, gh) = (x + 14.0, y + 10.0, lw + space::LG * 2.0 + badge, 24.0);
        self.surface(gx, gy, gw, gh, radius::MD, elevation::MED);
        self.quads.push_rrect_border(gx, gy, gw, gh, quad::all(radius::MD), [0.0; 4], alpha(th.accent, 0.6), 1.0);
        let mut tx = gx + space::LG;
        if *copy {
            self.quads.push_rrect(tx - 2.0, gy + 5.0, 14.0, 14.0, quad::all(radius::FULL), th.git_added);
            self.text.draw_text_kind(&self.queue, "+", tx + 1.5, gy + 4.0, font_size::MD, th.bg_editor, FontKind::UiMedium);
            tx += badge;
        }
        self.text.draw_text_kind(&self.queue, label, tx, gy + 5.0, font_size::MD, th.fg_text, FontKind::Ui);
    }

    /// A toast's button ("Undo") at the toast's right end.
    pub(super) fn draw_toast_button(&mut self, toast_right: f32, y: f32, h: f32, label: &str, id: u64) {
        let th = self.theme;
        let lw = self.text.measure_width(label, font_size::MD, FontKind::UiMedium);
        let (bw, bh) = (lw + space::LG * 2.0, 24.0);
        let bx = toast_right - space::LG - bw;
        let by = y + (h - bh) * 0.5;
        self.quads.push_rrect_border(bx, by, bw, bh, quad::all(radius::MD), alpha(th.accent, 0.16), alpha(th.accent, 0.55), 1.0);
        self.text.draw_text_kind(&self.queue, label, bx + space::LG, by + 5.0, font_size::MD, th.accent, FontKind::UiMedium);
        self.push_zone(bx, by, bw, bh, OverlayHit::ToastButton(id));
    }
}
