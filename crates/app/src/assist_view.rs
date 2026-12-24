//! Drawing for the inline assistant (`inline_assist.rs`): its prompt field
//! inside an editor block (two virtual rows above the region it rewrites),
//! and the floating field over a terminal. (A child module of `renderer`.)

use super::*;
use crate::hunks::BlockField;
use crate::inline_assist::AssistHit;

impl Renderer {
    /// The field rows of an inline block, from `y` (`hunk_view.rs` calls
    /// it before the block's button row).
    pub(super) fn draw_block_field(&mut self, f: &BlockField, y: f32, (gutter_x, ed_right): (f32, f32), (x0, x1): (f32, f32)) {
        let th = self.theme;
        let lh = line_height();
        let h = lh * BlockField::ROWS as f32;
        // The assistant's band between the lines, an accent bar in the
        // gutter like a change marker.
        self.quads.push_rect(gutter_x, y, ed_right - gutter_x, h, mix(th.bg_editor, th.accent, 0.06));
        self.quads.push_rect(gutter_x, y, ed_right - gutter_x, 1.0, with_alpha(th.accent, 0.35));
        self.quads.push_rect(gutter_x + self.gutter_w() - 3.0, y, 3.0, h, with_alpha(th.accent, 0.9));
        self.draw_icon(icons::SPARKLE, gutter_x + self.gutter_w() - 18.0, y + lh * 0.5 + 2.0, 14.0, th.accent);
        // The field.
        let fx = x0 + space::SM;
        let fw = (x1 - space::LG - fx).clamp(120.0, 820.0);
        let fh = (lh + 2.0).min(h - 14.0).max(18.0);
        let fy = y + 3.0;
        self.quads.push_shadow(fx, fy + 1.0, fw, fh, quad::all(radius::SM), 6.0, -1.0, th.shadow);
        self.quads.push_rrect_border(fx, fy, fw, fh, quad::all(radius::SM), th.bg_input, if f.focused { th.border_focus } else { th.border }, 1.0);
        let ty = fy + (fh - 15.0) * 0.5;
        let prev_clip = self.text.clip_x;
        self.text.clip_x = Some((fx + 4.0, fx + fw - 4.0));
        if f.text.is_empty() {
            let hint = self.fit_ui(&f.placeholder, font_size::SM, fw - space::LG);
            self.text.draw_text_kind(&self.queue, &hint, fx + space::SM, ty, font_size::SM, th.fg_faint, FontKind::Ui);
        }
        if !f.text.is_empty() || f.focused {
            self.draw_field_line(fx + space::SM, ty, fw - space::LG, 15.0, &f.text, f.state, font_size::SM, FontKind::Ui, th.fg_text, f.focused);
        }
        self.text.clip_x = prev_clip;
        if let Some(hit) = f.hit {
            self.push_zone(fx, fy, fw, fh, hit);
        }
        // What is going on, under it.
        let sy = fy + fh + 1.0;
        if !f.status.is_empty() && sy + 12.0 <= y + h + 2.0 {
            let color = if f.error { th.error } else if f.busy { th.accent } else { th.fg_muted };
            let mut sx = fx + space::XS;
            if f.busy {
                self.quads.push_circle(sx + 3.0, sy + 6.5, 3.0, th.accent);
                sx += space::MD;
            }
            let s = self.fit_ui(&f.status, font_size::XS, fw - (sx - fx));
            self.text.draw_text_kind(&self.queue, &s, sx, sy, font_size::XS, color, FontKind::Ui);
        }
    }

    /// The inline assistant's field floating over the terminal body
    /// (`x`, `y`, `w`: the body).
    pub(super) fn draw_term_assist(&mut self, x: f32, y: f32, w: f32, f: &BlockField, mouse: Option<(f32, f32)>) {
        self.begin_layer();
        let th = self.theme;
        let bw = (w - space::XL * 2.0).clamp(280.0, 640.0);
        let bx = x + (w - bw) * 0.5;
        let by = y + space::SM;
        let bh = 56.0;
        self.surface(bx, by, bw, bh, radius::MD, elevation::MED);
        self.push_zone(bx, by, bw, bh, OverlayHit::Consume);
        self.draw_icon(icons::SPARKLE, bx + space::LG, by + 18.0, 14.0, th.accent);
        let close_x = bx + bw - 28.0;
        let hot = mouse.is_some_and(|(mx, my)| mx >= close_x && mx < close_x + 22.0 && my >= by + 7.0 && my < by + 29.0);
        if hot {
            self.quads.push_rrect(close_x, by + 7.0, 22.0, 22.0, quad::all(radius::SM), th.bg_active);
        }
        self.draw_icon(icons::X, close_x + 11.0, by + 18.0, 12.0, th.fg_muted);
        self.push_zone(close_x, by + 7.0, 22.0, 22.0, OverlayHit::Assist(AssistHit::TermClose));
        let fx = bx + space::LG + 14.0;
        let fw = close_x - space::SM - fx;
        self.quads.push_rrect_border(fx, by + 7.0, fw, 22.0, quad::all(radius::SM), th.bg_input, th.border_focus, 1.0);
        if f.text.is_empty() {
            let hint = self.fit_ui(&f.placeholder, font_size::SM, fw - space::LG);
            self.text.draw_text_kind(&self.queue, &hint, fx + space::SM, by + 11.0, font_size::SM, th.fg_faint, FontKind::Ui);
        }
        self.draw_field_line(fx + space::SM, by + 11.0, fw - space::LG, 15.0, &f.text, f.state, font_size::SM, FontKind::Mono, th.fg_text, f.focused);
        if let Some(hit) = f.hit {
            self.push_zone(fx, by + 7.0, fw, 22.0, hit);
        }
        let color = if f.error { th.error } else if f.busy { th.accent } else { th.fg_muted };
        let s = self.fit_ui(&f.status, font_size::XS, bw - space::LG * 2.0);
        self.text.draw_text_kind(&self.queue, &s, fx, by + 35.0, font_size::XS, color, FontKind::Ui);
    }
}
