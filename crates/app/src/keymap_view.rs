//! Drawing for the Keyboard Shortcuts editor (`keymap_editor.rs`): a
//! modal table of commands, keys (as key caps), `when` and source, with the
//! search / record-keys field, the conflicts filter, row buttons, the
//! capture box for new keys and the footer's hints. (A child module of
//! `renderer`.)

use super::*;
use crate::keymap::Source;
use crate::keymap_editor::{KmHit, Mode};

const HEADER_H: f32 = 60.0;
const COLS_H: f32 = 28.0;
const FOOTER_H: f32 = 52.0;
const ROW_H: f32 = 30.0;
const BTN: f32 = 22.0;
/// Codicons: edit (pencil), record-keys, discard (reset).
const ICON_EDIT: icons::Icon = icons::Icon(icons::BRACES.0, '\u{ea73}');
const ICON_RECORD: icons::Icon = icons::Icon(icons::BRACES.0, '\u{ea65}');

fn panel_rect(screen_w: f32, screen_h: f32) -> (f32, f32, f32, f32) {
    let pw = 1080.0f32.min(screen_w - 48.0).max(520.0);
    let ph = 720.0f32.min(screen_h - 48.0).max(300.0);
    (((screen_w - pw) / 2.0).round(), ((screen_h - ph) / 2.0).max(24.0).round(), pw, ph)
}

/// Rows the table shows in a window `screen_h` tall.
pub fn keymap_editor_rows_fit(screen_h: f32) -> usize {
    let ph = 720.0f32.min(screen_h - 48.0).max(300.0);
    ((ph - HEADER_H - COLS_H - FOOTER_H - 8.0) / ROW_H).floor().max(1.0) as usize
}

fn inside(mouse: Option<(f32, f32)>, x: f32, y: f32, w: f32, h: f32) -> bool {
    mouse.is_some_and(|(mx, my)| mx >= x && mx < x + w && my >= y && my < y + h)
}

impl Renderer {
    /// Key caps for `⌘K ⌘S`: one rounded box per stroke. Returns the width.
    fn km_caps(&mut self, x: f32, cy: f32, text: &str, strong: bool) -> f32 {
        let th = self.theme;
        let mut cx = x;
        for part in text.split(' ').filter(|p| !p.is_empty()) {
            let w = self.text.measure_width(part, font_size::SM, FontKind::UiMedium) + 12.0;
            let h = 20.0;
            self.quads.push_rrect_border(cx, cy - h * 0.5, w, h, quad::all(radius::SM), if strong { th.bg_active } else { th.bg_hover }, th.border, 1.0);
            self.text.draw_text_kind(&self.queue, part, cx + 6.0, cy - 8.0, font_size::SM, th.fg_text, FontKind::UiMedium);
            cx += w + 4.0;
        }
        cx - x
    }

    fn km_toggle(&mut self, x: f32, y: f32, label: &str, icon: Option<icons::Icon>, on: bool, hit: KmHit, mouse: Option<(f32, f32)>) -> f32 {
        let th = self.theme;
        let tw = self.text.measure_width(label, font_size::SM, FontKind::Ui);
        let w = tw + space::LG * 2.0 + if icon.is_some() { 18.0 } else { 0.0 };
        let h = 28.0;
        let hot = inside(mouse, x, y, w, h);
        let fill = if on { th.accent } else if hot { th.bg_active } else { th.bg_hover };
        self.quads.push_rrect(x, y, w, h, quad::all(radius::MD), fill);
        let fg = if on { [1.0, 1.0, 1.0, 1.0] } else { th.fg_text };
        let mut tx = x + space::LG;
        if let Some(ic) = icon {
            self.draw_icon(ic, tx + 6.0, y + h * 0.5, 13.0, fg);
            tx += 18.0;
        }
        self.text.draw_text_kind(&self.queue, label, tx, y + 7.0, font_size::SM, fg, FontKind::Ui);
        self.push_zone(x, y, w, h, OverlayHit::Keymap(hit));
        w
    }

    fn km_icon_btn(&mut self, x: f32, cy: f32, icon: icons::Icon, hit: KmHit, mouse: Option<(f32, f32)>, tint: [f32; 4]) {
        let th = self.theme;
        let y = cy - BTN * 0.5;
        let hot = inside(mouse, x, y, BTN, BTN);
        if hot {
            self.quads.push_rrect(x, y, BTN, BTN, quad::all(radius::SM), th.bg_active);
        }
        self.draw_icon(icon, x + BTN * 0.5, cy, 13.0, if hot { th.fg_text } else { tint });
        self.push_zone(x, y, BTN, BTN, OverlayHit::Keymap(hit));
    }

    /// The editor, over everything but the palette (`self.keymap_editor`).
    pub(super) fn draw_keymap_editor(&mut self, screen_w: f32, screen_h: f32, mouse: Option<(f32, f32)>) {
        let Some(v) = self.keymap_editor.take() else { return };
        let th = self.theme;
        let scrim = if th.is_light { srgb(0x1b, 0x1f, 0x26, 0x3d) } else { srgb(0x00, 0x00, 0x00, 0x8c) };
        let (px, py, pw, ph) = panel_rect(screen_w, screen_h);
        self.quads.push_rect(0.0, 0.0, screen_w, screen_h, scrim);
        self.push_zone(0.0, 0.0, screen_w, screen_h, OverlayHit::Keymap(KmHit::Backdrop));
        self.surface(px, py, pw, ph, radius::LG, elevation::HIGH);
        self.push_zone(px, py, pw, ph, OverlayHit::Keymap(KmHit::Consume));

        // ---- Header: title, search (or recorded keys), toggles, close ----
        self.text.draw_text_kind(&self.queue, "Keyboard Shortcuts", px + space::XXL, py + 19.0, font_size::LG + 3.0, th.fg_text, FontKind::UiBold);
        let title_w = self.text.measure_width("Keyboard Shortcuts", font_size::LG + 3.0, FontKind::UiBold);
        let conflicts_label = format!("Conflicts ({})", v.conflict_count);
        let cl_w = self.text.measure_width(&conflicts_label, font_size::SM, FontKind::Ui) + space::LG * 2.0 + 18.0;
        let rec_w = self.text.measure_width("Record Keys", font_size::SM, FontKind::Ui) + space::LG * 2.0 + 18.0;
        let here_label = format!("Here ({})", v.here);
        let here_w = self.text.measure_width(&here_label, font_size::SM, FontKind::Ui) + space::LG * 2.0 + 18.0;
        let right = px + pw - 52.0;
        let sx = px + space::XXL + title_w + space::XXL;
        let sw = (right - cl_w - rec_w - here_w - space::MD * 4.0 - sx).max(160.0);
        let (sy, sh) = (py + 14.0, 32.0);
        let browsing = v.mode == Mode::Browse;
        self.quads.push_rrect_border(sx, sy, sw, sh, quad::all(radius::MD), th.bg_input, if browsing { th.border_focus } else { th.border }, 1.0);
        self.draw_icon(if v.recording { ICON_RECORD } else { icons::SEARCH }, sx + 16.0, sy + sh * 0.5, 13.0, if v.recording { th.accent } else { th.fg_muted });
        let qx = sx + 32.0;
        if v.recording {
            if v.recorded.is_empty() {
                self.text.draw_text_kind(&self.queue, "Press keys to find their bindings (Esc stops)", qx, sy + 8.0, font_size::MD, th.fg_faint, FontKind::Ui);
            } else {
                self.km_caps(qx, sy + sh * 0.5, &v.recorded.clone(), true);
            }
        } else {
            if v.query.is_empty() {
                self.text.draw_text_kind(&self.queue, "Search by command, id, key (cmd+k) or when", qx, sy + 8.0, font_size::MD, th.fg_faint, FontKind::Ui);
            }
            self.draw_field_line(qx, sy + 8.0, sw - 44.0, 17.0, &v.query, v.field, font_size::MD, FontKind::Ui, th.fg_text, browsing);
        }
        self.push_zone(sx, sy, sw, sh, OverlayHit::Keymap(KmHit::Search));
        let mut bx = sx + sw + space::MD;
        bx += self.km_toggle(bx, sy + 2.0, "Record Keys", Some(ICON_RECORD), v.recording, KmHit::Record, mouse) + space::MD;
        bx += self.km_toggle(bx, sy + 2.0, &conflicts_label, Some(icons::ALERT_TRIANGLE), v.conflicts_only, KmHit::Conflicts, mouse) + space::MD;
        // Only what the keys do where the editor was opened from.
        self.km_toggle(bx, sy + 2.0, &here_label, Some(icons::FILTER), v.here_only, KmHit::Here, mouse);
        self.overlay_close_button(px, py + 6.0, pw, OverlayHit::Keymap(KmHit::Close), mouse);
        self.quads.push_rect(px + 1.0, py + HEADER_H, pw - 2.0, 1.0, th.border);

        // ---- Columns ----
        let lx = px + space::XL;
        let inner = pw - space::XL * 2.0;
        let c_keys = lx + (inner * 0.34).round();
        let c_when = lx + (inner * 0.58).round();
        let c_src = lx + (inner * 0.89).round();
        let cy0 = py + HEADER_H + 1.0;
        self.quads.push_rect(px + 1.0, cy0, pw - 2.0, COLS_H, th.bg_title);
        for (x, name) in [(lx, "COMMAND"), (c_keys, "KEYBINDING"), (c_when, "WHEN"), (c_src, "SOURCE")] {
            self.section_label(x + space::SM, cy0 + 9.0, name);
        }
        let count = format!("{} of {}", v.shown_len, v.total);
        let cw = self.text.measure_width(&count, font_size::XS, FontKind::Ui);
        self.text.draw_text_kind(&self.queue, &count, px + pw - space::XL - cw, cy0 + 9.0, font_size::XS, th.fg_faint, FontKind::Ui);
        self.quads.push_rect(px + 1.0, cy0 + COLS_H, pw - 2.0, 1.0, th.border);

        // ---- Rows ----
        let top = cy0 + COLS_H + 1.0;
        let fit = keymap_editor_rows_fit(screen_h);
        if v.rows.is_empty() {
            let msg = if v.recording { "No binding starts with these keys." } else { "No command matches." };
            self.text.draw_text_kind(&self.queue, msg, lx + space::SM, top + 12.0, font_size::MD, th.fg_faint, FontKind::Ui);
        }
        let mut capture_at = None;
        for (k, r) in v.rows.iter().enumerate().take(fit) {
            let idx = v.first + k;
            let ry = top + k as f32 * ROW_H;
            let cy = ry + ROW_H * 0.5;
            let sel = idx == v.selected;
            let hot = inside(mouse, px + 1.0, ry, pw - 2.0, ROW_H);
            if sel {
                self.quads.push_rect(px + 1.0, ry, pw - 2.0, ROW_H, th.bg_selected);
                self.quads.push_rect(px + 1.0, ry, 2.0, ROW_H, th.accent);
            } else if hot {
                self.quads.push_rect(px + 1.0, ry, pw - 2.0, ROW_H, th.bg_hover);
            } else if k % 2 == 1 {
                self.quads.push_rect(px + 1.0, ry, pw - 2.0, ROW_H, th.bg_hover.map(|c| c * 0.45));
            }
            self.push_zone(px + 1.0, ry, pw - 2.0, ROW_H, OverlayHit::Keymap(KmHit::Row(idx)));
            // Command (and its id, faint, when there is room).
            let label_w = c_keys - lx - space::LG;
            let label = self.fit_ui(&r.label, font_size::MD, label_w);
            self.text.draw_text_kind(&self.queue, &label, lx + space::SM, cy - 9.0, font_size::MD, th.fg_text, if r.modified { FontKind::UiMedium } else { FontKind::Ui });
            let lw = self.text.measure_width(&label, font_size::MD, FontKind::Ui);
            if lw + 60.0 < label_w {
                let id = self.fit_ui(&r.id, font_size::XS, label_w - lw - space::LG);
                self.text.draw_text_kind(&self.queue, &id, lx + space::SM + lw + space::MD, cy - 6.0, font_size::XS, th.fg_faint, FontKind::Ui);
            }
            // Keys as caps; the row's buttons after them when selected or hovered.
            let keys_w = if r.keys_text.is_empty() { 0.0 } else { self.km_caps(c_keys + space::SM, cy, &r.keys_text, sel) };
            if sel && matches!(v.mode, Mode::Keys { .. }) {
                capture_at = Some((c_keys, ry));
            }
            if sel || hot {
                let mut bx = c_keys + space::SM + keys_w + space::SM;
                let max_bx = c_when - BTN - space::XS;
                let buttons: Vec<(icons::Icon, KmHit, [f32; 4])> = {
                    let mut b = vec![(ICON_EDIT, KmHit::Change(idx), th.fg_muted), (icons::PLUS, KmHit::Add(idx), th.fg_muted)];
                    if r.keys.is_some() {
                        b.push((icons::TRASH, KmHit::Remove(idx), th.fg_muted));
                    }
                    if r.modified {
                        b.push((icons::DISCARD, KmHit::Reset(idx), th.warning));
                    }
                    b
                };
                for (ic, hit, tint) in buttons {
                    if bx > max_bx {
                        break;
                    }
                    self.km_icon_btn(bx, cy, ic, hit, mouse, tint);
                    bx += BTN + 2.0;
                }
            }
            // When (click to edit), then conflicts in the warning colour.
            let when_w = c_src - c_when - space::LG;
            let editing = sel && matches!(v.mode, Mode::When { .. });
            if let (true, Mode::When { text, field, error }) = (editing, &v.mode) {
                let (fx, fy, fw, fh) = (c_when, cy - 12.0, when_w, 24.0);
                self.quads.push_rrect_border(fx, fy, fw, fh, quad::all(radius::SM), th.bg_input, if error.is_some() { th.error } else { th.border_focus }, 1.0);
                self.draw_field_line(fx + space::SM, cy - 8.0, fw - space::LG, 16.0, text, *field, font_size::SM, FontKind::Mono, th.fg_text, true);
            } else {
                let mut wx = c_when + space::SM;
                if !r.when.is_empty() {
                    let w = self.fit_ui(&r.when, font_size::SM, when_w - space::SM);
                    // An implied `when` (the terminal's allow-list) is fainter
                    // than one the binding has itself.
                    let tint = if r.own_when.is_some() { th.fg_muted } else { th.fg_faint };
                    self.text.draw_text_kind(&self.queue, &w, wx, cy - 8.0, font_size::SM, tint, FontKind::Mono);
                    wx += self.text.measure_width(&w, font_size::SM, FontKind::Mono) + space::MD;
                }
                if !r.conflicts.is_empty() {
                    let note = format!("also bound to {}", r.conflicts.join(", "));
                    let room = c_src - wx - space::LG;
                    if room > 60.0 {
                        let note = self.fit_ui(&note, font_size::XS, room - 16.0);
                        self.draw_icon(icons::ALERT_TRIANGLE, wx + 6.0, cy, 11.0, th.warning);
                        self.text.draw_text_kind(&self.queue, &note, wx + 15.0, cy - 7.0, font_size::XS, th.warning, FontKind::Ui);
                    } else {
                        self.draw_icon(icons::ALERT_TRIANGLE, c_src - space::LG, cy, 11.0, th.warning);
                    }
                }
                if r.keys.is_some() {
                    self.push_zone(c_when, ry, c_src - c_when, ROW_H, OverlayHit::Keymap(KmHit::When(idx)));
                }
            }
            // Source.
            if r.keys.is_some() {
                let (label, tint) = match r.source {
                    Source::User => ("User", th.accent),
                    Source::Extension => ("Extension", th.fg_muted),
                    Source::Default => ("Default", th.fg_faint),
                };
                self.text.draw_text_kind(&self.queue, label, c_src + space::SM, cy - 8.0, font_size::SM, tint, if r.source == Source::User { FontKind::UiMedium } else { FontKind::Ui });
            }
        }
        // Scroll position.
        if v.shown_len > fit {
            let track_h = fit as f32 * ROW_H;
            let thumb_h = (track_h * fit as f32 / v.shown_len as f32).max(24.0);
            let t = v.first as f32 / (v.shown_len - fit).max(1) as f32;
            self.quads.push_rrect(px + pw - 7.0, top + t * (track_h - thumb_h), 4.0, thumb_h, quad::all(radius::FULL), th.fg_faint.map(|c| c * 0.6));
        }

        // ---- The box that takes the new keys ----
        if let (Some((x, ry)), Mode::Keys { add, strokes }) = (capture_at, &v.mode) {
            let bw = (c_src - x).max(360.0);
            let bh = if v.capture_conflicts.is_empty() { 74.0 } else { 96.0 };
            let by = if ry + ROW_H + bh + 8.0 < py + ph - FOOTER_H { ry + ROW_H + 4.0 } else { ry - bh - 4.0 };
            self.surface(x, by, bw, bh, radius::MD, elevation::HIGH);
            self.push_zone(x, by, bw, bh, OverlayHit::Keymap(KmHit::Consume));
            let head = if *add { "Press the keys to add, then Enter" } else { "Press the new keys, then Enter" };
            self.text.draw_text_kind(&self.queue, head, x + space::LG, by + 10.0, font_size::SM, th.fg_muted, FontKind::Ui);
            let hint = "Esc cancels · a second stroke makes a chord";
            let hw = self.text.measure_width(hint, font_size::XS, FontKind::Ui);
            self.text.draw_text_kind(&self.queue, hint, x + bw - hw - space::LG, by + 11.0, font_size::XS, th.fg_faint, FontKind::Ui);
            let fy = by + 30.0;
            self.quads.push_rrect_border(x + space::LG, fy, bw - space::LG * 2.0, 30.0, quad::all(radius::MD), th.bg_input, th.border_focus, 1.0);
            if strokes.is_empty() {
                self.text.draw_text_kind(&self.queue, "…", x + space::LG + space::MD, fy + 7.0, font_size::MD, th.fg_faint, FontKind::Ui);
            } else {
                let text: Vec<String> = strokes.iter().map(|c| crate::keymap::keys_display((*c, None))).collect();
                self.km_caps(x + space::LG + space::MD, fy + 15.0, &text.join(" "), true);
            }
            if !v.capture_conflicts.is_empty() {
                let note = self.fit_ui(&format!("Also bound to {}", v.capture_conflicts.join(", ")), font_size::SM, bw - space::LG * 2.0 - 18.0);
                self.draw_icon(icons::ALERT_TRIANGLE, x + space::LG + 6.0, by + 77.0, 12.0, th.warning);
                self.text.draw_text_kind(&self.queue, &note, x + space::LG + 18.0, by + 69.0, font_size::SM, th.warning, FontKind::Ui);
            }
        }

        // ---- Footer: the note (or the hints), the file ----
        let fy = py + ph - FOOTER_H;
        self.quads.push_rect(px + 1.0, fy, pw - 2.0, 1.0, th.border);
        let (line, tint) = match (&v.mode, &v.note) {
            (Mode::When { error: Some(e), .. }, _) => (format!("when: {e}"), th.error),
            (Mode::When { .. }, _) => ("Enter saves the when clause · Esc cancels · e.g. editorTextFocus && editorLangId == python".to_string(), th.fg_muted),
            (_, Some((n, err))) => (n.clone(), if *err { th.error } else { th.git_added }),
            _ => ("↩ change keys · ⌘↩ add keys · ⌘⌫ remove · ⌘E edit when · ⌥⌘R reset · ⌥⌘K record keys · Esc close".to_string(), th.fg_faint),
        };
        let line = self.fit_ui(&line, font_size::SM, pw - space::XL * 2.0);
        self.text.draw_text_kind(&self.queue, &line, px + space::XL, fy + 9.0, font_size::SM, tint, FontKind::Ui);
        let label = "Open keybindings.json";
        let lw = self.text.measure_width(label, font_size::SM, FontKind::Ui) + space::XL * 2.0;
        let (obx, oby) = (px + pw - lw - space::LG, fy + 22.0);
        let path = self.fit_ui(&v.path, font_size::XS, pw - lw - space::XL * 3.0);
        self.text.draw_text_kind(&self.queue, &path, px + space::XL, fy + 31.0, font_size::XS, th.fg_faint, FontKind::Ui);
        self.quads.push_rrect(obx, oby, lw, 24.0, quad::all(radius::MD), if inside(mouse, obx, oby, lw, 24.0) { th.bg_active } else { th.bg_hover });
        self.text.draw_text_kind(&self.queue, label, obx + space::XL, oby + 5.0, font_size::SM, th.fg_text, FontKind::Ui);
        self.push_zone(obx, oby, lw, 24.0, OverlayHit::Keymap(KmHit::OpenJson));
        self.keymap_editor = Some(v);
    }
}
