//! Drawing for the terminal's extras: find matches and the ⌘-hovered link
//! over the character grid, and the find bar floating at the terminal's
//! top right (it looks like the editor's). A child module of `renderer`.

use super::*;
use crate::term_ui::{TermFind, TermFindHit};
use crate::terminal::{MarkKind, Snapshot};

const BAR_H: f32 = 34.0;
const TOGGLE_W: f32 = 24.0;

impl Renderer {
    /// The grid cell under a pixel, `None` outside the grid (unlike
    /// `terminal_cell_at`, which clamps for drags).
    pub fn terminal_cell_strict(&self, x: f32, y: f32) -> Option<(u16, u16)> {
        let (gx, gy, cw, ch, rows, cols) = self.terminal_grid?;
        if x < gx || y < gy {
            return None;
        }
        let (col, row) = (((x - gx) / cw).floor(), ((y - gy) / ch).floor());
        (col < cols as f32 && row < rows as f32).then_some((row as u16, col as u16))
    }

    /// The middle of grid cell `(row, col)` in window pixels.
    pub fn terminal_cell_center(&self, row: u16, col: u16) -> Option<(f32, f32)> {
        let (gx, gy, cw, ch, rows, cols) = self.terminal_grid?;
        (row < rows && col < cols).then(|| (gx + (col as f32 + 0.5) * cw, gy + (row as f32 + 0.5) * ch))
    }

    /// Find-match backgrounds and the link underline. Drawn after the cell
    /// backgrounds; the text goes over them.
    pub(super) fn draw_term_marks(&mut self, snap: &Snapshot, gx: f32, gy: f32, cw: f32, line_h: f32, link_color: [f32; 4]) {
        let th = self.theme;
        for m in &snap.marks {
            let x = gx + m.c0 as f32 * cw;
            let y = gy + m.row as f32 * line_h;
            let w = (m.c1 - m.c0) as f32 * cw;
            match m.kind {
                MarkKind::Match => self.quads.push_rrect(x, y, w, line_h, quad::all(2.0), th.match_bg),
                MarkKind::Current => {
                    self.quads.push_rrect_border(x, y, w, line_h, quad::all(2.0), th.match_current_bg, th.accent, 1.0);
                }
                MarkKind::Link => self.quads.push_rect(x, y + line_h - 2.0, w, 1.0, link_color),
            }
        }
    }

    /// The find bar over the terminal body (`x`, `y`, `w`: the body).
    pub(super) fn draw_term_find(&mut self, x: f32, y: f32, w: f32, f: &TermFind, mouse: Option<(f32, f32)>) {
        self.begin_layer();
        let th = self.theme;
        let bar_w = (w - space::XL * 2.0).clamp(260.0, 420.0);
        let bx = x + w - bar_w - space::XL;
        let by = y + space::SM;
        let hot = |x0: f32, y0: f32, w0: f32, h0: f32| mouse.is_some_and(|(mx, my)| mx >= x0 && mx < x0 + w0 && my >= y0 && my < y0 + h0);
        self.surface(bx, by, bar_w, BAR_H, radius::MD, elevation::MED);
        self.push_zone(bx, by, bar_w, BAR_H, OverlayHit::Consume);

        // Close button at the right end.
        let close_x = bx + bar_w - 28.0;
        let row_y = by + 6.0;
        if hot(close_x, row_y, 22.0, 22.0) {
            self.quads.push_rrect(close_x, row_y, 22.0, 22.0, quad::all(radius::SM), th.bg_active);
        }
        self.draw_icon(icons::X, close_x + 11.0, row_y + 11.0, 12.0, th.fg_muted);
        self.push_zone(close_x, row_y, 22.0, 22.0, OverlayHit::TermFind(TermFindHit::Close));

        // Prev / next arrows before it, the count before them.
        let arrows_x = close_x - 2.0 * 22.0 - space::XS;
        for (i, (icon, hit)) in [(icons::CHEVRON_UP, TermFindHit::Prev), (icons::CHEVRON_DOWN, TermFindHit::Next)].into_iter().enumerate() {
            let ax = arrows_x + i as f32 * 22.0;
            if hot(ax, row_y, 20.0, 22.0) {
                self.quads.push_rrect(ax, row_y, 20.0, 22.0, quad::all(radius::SM), th.bg_hover);
            }
            self.draw_icon(icon, ax + 10.0, row_y + 11.0, 12.0, th.fg_muted);
            self.push_zone(ax, row_y, 20.0, 22.0, OverlayHit::TermFind(hit));
        }
        let label = f.count_label();
        let count_w = 72.0;
        let lw = self.text.measure_width(&label, font_size::SM, FontKind::Ui);
        let warn = !f.query.is_empty() && f.matches.is_empty();
        self.text.draw_text_kind(&self.queue, &label, arrows_x - space::SM - lw, row_y + 3.0, font_size::SM, if warn { th.warning } else { th.fg_muted }, FontKind::Ui);

        // Field, then the Aa / ab / .* toggles.
        let field_x = bx + space::SM;
        let toggles_w = 3.0 * TOGGLE_W;
        let field_w = (arrows_x - space::SM - count_w - toggles_w - space::SM - field_x).max(80.0);
        self.quads.push_rrect_border(field_x, row_y, field_w, 22.0, quad::all(radius::SM), th.bg_input, if f.focused { th.border_focus } else { th.border }, 1.0);
        if f.query.is_empty() {
            self.text.draw_text_kind(&self.queue, "Find in terminal", field_x + space::SM, row_y + 4.0, font_size::SM, th.fg_faint, FontKind::Ui);
        }
        if !f.query.is_empty() || f.focused {
            self.draw_field_line(field_x + space::SM, row_y + 4.0, field_w - space::SM * 2.0, 15.0, &f.query, f.field, 12.0, FontKind::Mono, th.fg_text, f.focused);
        }
        self.push_zone(field_x, row_y, field_w, 22.0, OverlayHit::TermFind(TermFindHit::Field));
        let tx0 = field_x + field_w + space::XS;
        let toggles = [("Aa", f.case_sensitive, TermFindHit::Case), ("ab", f.whole_word, TermFindHit::Word), (".*", f.regex, TermFindHit::Regex)];
        for (i, (label, on, hit)) in toggles.into_iter().enumerate() {
            let tx = tx0 + i as f32 * TOGGLE_W;
            if on || hot(tx, row_y, TOGGLE_W, 22.0) {
                self.quads.push_rrect(tx, row_y, TOGGLE_W - 2.0, 22.0, quad::all(radius::SM), if on { th.accent_soft } else { th.bg_hover });
            }
            let lw = self.text.measure_width(label, font_size::SM, FontKind::Ui);
            self.text.draw_text_kind(&self.queue, label, tx + (TOGGLE_W - 2.0 - lw) * 0.5, row_y + 4.0, font_size::SM, if on { th.fg_text } else { th.fg_muted }, FontKind::Ui);
            self.push_zone(tx, row_y, TOGGLE_W, 22.0, OverlayHit::TermFind(hit));
        }
        if f.regex && f.regex_error {
            self.quads.push_rect(tx0 + 2.0 * TOGGLE_W + 3.0, row_y + 20.0, TOGGLE_W - 8.0, 2.0, th.error);
        }
    }
}
