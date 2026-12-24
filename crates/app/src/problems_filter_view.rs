//! The Problems panel's filter row (`problems_filter.rs`): severity toggles
//! with their counts, "current file only", and the text box with "N of M".

use super::*;

/// Height of the row.
pub(super) const FILTER_H: f32 = 30.0;

impl Renderer {
    /// Draw the row at the top of the Problems tab (`h`: the tab's whole
    /// height); returns the row's height.
    pub(super) fn draw_problems_filter(&mut self, x: f32, y: f32, w: f32, h: f32, f: &crate::problems_filter::FilterView, mouse: Option<(f32, f32)>) -> f32 {
        let th = self.theme;
        // A click anywhere in the tab but on a row or a button gives the
        // box the keyboard: typing in the panel filters it.
        self.push_zone(x, y, w, h, OverlayHit::ProblemsFilterField);
        let hot = |bx: f32, bw: f32| mouse.is_some_and(|(mx, my)| mx >= bx && mx < bx + bw && my >= y + 4.0 && my < y + FILTER_H - 4.0);
        let (by, bh) = (y + 4.0, FILTER_H - 8.0);
        let mut bx = x + space::MD;
        // Severity toggles: icon and count, pressed while shown.
        let toggles = [
            (icons::ALERT_CIRCLE, th.error, f.s.errors, f.counts.0, "Errors"),
            (icons::ALERT_TRIANGLE, th.warning, f.s.warnings, f.counts.1, "Warnings"),
            (icons::INFO, th.info, f.s.infos, f.counts.2, "Infos and hints"),
        ];
        for (k, (icon, tint, on, n, _tip)) in toggles.into_iter().enumerate() {
            let label = n.to_string();
            let tw = self.text.measure_width(&label, font_size::SM, FontKind::Ui);
            let bw = (16.0 + space::XS + tw + space::MD * 2.0).ceil();
            let h = hot(bx, bw);
            if on {
                self.quads.push_rrect_border(bx, by, bw, bh, quad::all(radius::SM), if h { th.bg_active } else { th.bg_selected }, th.border, 1.0);
            } else if h {
                self.quads.push_rrect(bx, by, bw, bh, quad::all(radius::SM), th.bg_hover);
            }
            let c = if on { tint } else { th.fg_faint };
            self.draw_icon(icon, bx + space::MD + 7.0, by + bh * 0.5, 13.0, c);
            self.text.draw_text_kind(&self.queue, &label, bx + space::MD + 16.0 + space::XS, by + 3.0, font_size::SM, if on { th.fg_text } else { th.fg_faint }, FontKind::Ui);
            self.push_zone(bx, by, bw, bh, OverlayHit::ProblemsFilter(k as u8));
            bx += bw + space::XS;
        }
        // Current file only.
        {
            let label = "Current file";
            let tw = self.text.measure_width(label, font_size::SM, FontKind::Ui);
            let bw = (16.0 + space::XS + tw + space::MD * 2.0).ceil();
            let on = f.s.current_only;
            let h = hot(bx + space::SM, bw);
            bx += space::SM;
            if on {
                self.quads.push_rrect_border(bx, by, bw, bh, quad::all(radius::SM), if h { th.bg_active } else { th.bg_selected }, th.border, 1.0);
            } else if h {
                self.quads.push_rrect(bx, by, bw, bh, quad::all(radius::SM), th.bg_hover);
            }
            self.draw_icon(icons::FILE, bx + space::MD + 7.0, by + bh * 0.5, 13.0, if on { th.accent } else { th.fg_faint });
            self.text.draw_text_kind(&self.queue, label, bx + space::MD + 16.0 + space::XS, by + 3.0, font_size::SM, if on { th.fg_text } else { th.fg_muted }, FontKind::Ui);
            self.push_zone(bx, by, bw, bh, OverlayHit::ProblemsFilter(3));
            bx += bw + space::MD;
        }
        // The text box, to the right edge.
        let fw = (x + w - space::LG - bx).clamp(120.0, 420.0);
        let fx = (x + w - space::LG - fw).max(bx);
        let border = if f.focused { th.border_focus } else { th.border };
        self.quads.push_rrect_border(fx, by, fw, bh, quad::all(radius::SM), th.bg_input, border, 1.0);
        self.draw_icon(icons::SEARCH, fx + 12.0, by + bh * 0.5, 12.0, th.fg_faint);
        let count = if f.shown == f.total { String::new() } else { format!("{} of {}", f.shown, f.total) };
        let cw = if count.is_empty() { 0.0 } else { self.text.measure_width(&count, font_size::XS, FontKind::Ui) + space::MD };
        let tx = fx + 24.0;
        if f.s.text.is_empty() && !f.focused {
            self.text.draw_text_kind(&self.queue, "Filter (message, file, source, code)", tx, by + 3.0, font_size::SM, th.fg_faint, FontKind::Ui);
        }
        self.draw_field_line(tx, by + 3.0, (fw - 32.0 - cw).max(20.0), 16.0, &f.s.text, f.field, font_size::SM, FontKind::Ui, th.fg_text, f.focused);
        if !count.is_empty() {
            self.text.draw_text_kind(&self.queue, &count, fx + fw - cw, by + 4.0, font_size::XS, th.fg_muted, FontKind::Ui);
        }
        self.push_zone(fx, by, fw, bh, OverlayHit::ProblemsFilterField);
        self.quads.push_rect(x, y + FILTER_H - 1.0, w, 1.0, th.border);
        FILTER_H
    }
}
