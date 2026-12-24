//! Drawing for structural search in the Search sidebar: the pattern,
//! constraint and replacement fields, language and relation chips, errors,
//! the examples of the empty state, and results with a before → after
//! preview. (A child module of `renderer`, so it can use the renderer's
//! pipelines and helpers directly.)

use super::*;
use crate::ssr::{Family, Relation, EXAMPLES};
use crate::ssr_ui::{Item, Shown, SsrFocus, SsrHit, SsrPanel};

const FIELD_LINE: f32 = 16.0;
const FIELD_MIN_H: f32 = 26.0;
/// The `{}` mode button beside the query / pattern field.
pub(super) const MODE_BTN_W: f32 = 26.0;
const CHIP_H: f32 = 20.0;
const HEAD_ROW: f32 = 24.0;
const LINE_ROW: f32 = 18.0;
const CODE_SIZE: f32 = 12.0;
const BTN_W: f32 = 78.0;
/// Codicons: `{}` (symbol-namespace), replace, replace-all, close, discard.
const ICON_STRUCT: icons::Icon = icons::Icon(icons::BRACES.0, '\u{ea8b}');
const ICON_REPLACE: icons::Icon = icons::Icon(icons::CHECK.0, '\u{eb3d}');
const ICON_REPLACE_ALL: icons::Icon = icons::Icon(icons::CHECK.0, '\u{eb3c}');
/// Width of the per-match buttons at a row's right end.
const ROW_BTNS_W: f32 = 46.0;

fn alpha(mut c: [f32; 4], a: f32) -> [f32; 4] {
    c[3] = a;
    c
}

/// White text reads on `fill` (a dark or saturated accent).
fn light_on(fill: [f32; 4]) -> bool {
    crate::ext::vstheme::contrast(fill, [1.0, 1.0, 1.0, 1.0]) >= 2.6
}

fn inside(mouse: Option<(f32, f32)>, x: f32, y: f32, w: f32, h: f32) -> bool {
    mouse.is_some_and(|(mx, my)| mx >= x && mx < x + w && my >= y && my < y + h)
}

/// Height of a multi-line field holding `text`.
fn field_h(text: &str) -> f32 {
    let lines = text.split('\n').count().max(1) as f32;
    (lines * FIELD_LINE + 10.0).max(FIELD_MIN_H)
}

impl Renderer {
    /// The `{}` button that switches the Search view between text and
    /// structural search.
    pub(super) fn draw_ssr_mode_button(&mut self, x: f32, y: f32, h: f32, on: bool, mouse: Option<(f32, f32)>) {
        let th = self.theme;
        let w = MODE_BTN_W;
        let hot = inside(mouse, x, y, w, h);
        if on {
            self.quads.push_rrect_border(x, y, w, h, quad::all(radius::SM), th.accent_soft, th.accent, 1.0);
        } else {
            self.raised(x, y, w, h, quad::all(radius::SM), if hot { th.bg_active } else { th.bg_hover });
        }
        self.draw_icon(ICON_STRUCT, x + w * 0.5, y + h * 0.5, 16.0, if on || hot { th.fg_text } else { th.fg_muted });
        self.push_zone(x, y, w, h, OverlayHit::Ssr(SsrHit::Mode));
    }

    /// A bordered multi-line input; metavariables are drawn in the accent
    /// colour. Returns its height.
    #[allow(clippy::too_many_arguments)]
    fn ssr_field(&mut self, x: f32, y: f32, w: f32, text: &str, field: FieldState, placeholder: &str, focused: bool, hit: SsrHit) -> f32 {
        let th = self.theme;
        let h = field_h(text);
        self.quads.push_rrect_border(x, y, w, h, quad::all(radius::SM), th.bg_input, if focused { th.border_focus } else { th.border }, 1.0);
        self.push_zone(x, y, w, h, OverlayHit::Ssr(hit));
        let tx = x + space::SM;
        let tw = w - space::SM * 2.0;
        if text.is_empty() {
            let shown = self.fit_ui(placeholder, font_size::SM, tw);
            self.text.draw_text_kind(&self.queue, &shown, tx, y + 6.0, font_size::SM, th.fg_faint, FontKind::Ui);
            if focused {
                self.quads.push_rect(tx, y + 5.0, CURSOR_W, 16.0, th.cursor);
                self.ime_caret = Some((tx, y + 5.0, 16.0));
            }
            return h;
        }
        let mut st = field;
        st.clamp(text);
        let cw = self.text.monospace_char_width(CODE_SIZE);
        // Caret line and column, and the sideways scroll that keeps it in view.
        let before = &text[..st.cursor];
        let caret_line = before.matches('\n').count();
        let caret_col = before.rsplit('\n').next().unwrap_or("").chars().count();
        let scroll = (caret_col as f32 * cw - (tw - 6.0)).max(0.0);
        let sel = if focused { st.selection(text) } else { None };
        let prev_clip = self.text.clip_x;
        self.text.clip_x = Some((tx, tx + tw));
        let vars = crate::ssr::scan_metavars(text);
        let mut line_start = 0usize;
        for (i, line) in text.split('\n').enumerate() {
            let ly = y + 6.0 + i as f32 * FIELD_LINE;
            let line_end = line_start + line.len();
            if let Some((a, b)) = sel {
                // The selection's part on this line (its newline drawn as
                // half a cell).
                let (a, b) = (a.max(line_start), b.min(line_end + 1));
                if a < b {
                    let ca = text[line_start..a.min(line_end)].chars().count() as f32;
                    let cb = text[line_start..b.min(line_end)].chars().count() as f32 + if b > line_end { 0.5 } else { 0.0 };
                    let x0 = (tx + ca * cw - scroll).max(tx);
                    let x1 = (tx + cb * cw - scroll).min(tx + tw);
                    if x1 > x0 {
                        self.quads.push_rect(x0, ly - 1.0, x1 - x0, 16.0, th.selection);
                    }
                }
            }
            // Plain text, then metavariables over it in the accent colour.
            self.text.draw_text_kind(&self.queue, line, tx - scroll, ly, CODE_SIZE, th.fg_text, FontKind::Mono);
            for (r, _) in vars.iter().filter(|(r, _)| r.start >= line_start && r.end <= line_end) {
                let col = text[line_start..r.start].chars().count() as f32;
                let seg = &text[r.clone()];
                let vx = tx + col * cw - scroll;
                self.quads.push_rect(vx, ly - 1.0, seg.chars().count() as f32 * cw, 16.0, th.bg_input);
                if let Some((a, b)) = sel {
                    if a < r.end && b > r.start {
                        self.quads.push_rect(vx, ly - 1.0, seg.chars().count() as f32 * cw, 16.0, th.selection);
                    }
                }
                self.text.draw_text_kind(&self.queue, seg, vx, ly, CODE_SIZE, th.accent, FontKind::MonoBold);
            }
            if focused && i == caret_line {
                let cx = (tx + caret_col as f32 * cw - scroll).clamp(tx, tx + tw - CURSOR_W);
                self.quads.push_rect(cx, ly - 1.0, CURSOR_W, 16.0, th.cursor);
                self.ime_caret = Some((cx, ly - 1.0, 16.0));
            }
            line_start = line_end + 1;
        }
        self.text.clip_x = prev_clip;
        h
    }

    /// A pill-shaped toggle chip. Returns its width.
    fn ssr_chip(&mut self, x: f32, y: f32, label: &str, on: bool, dim: bool, mouse: Option<(f32, f32)>, hit: SsrHit) -> f32 {
        let th = self.theme;
        let tw = self.text.measure_width(label, font_size::XS, FontKind::Ui).ceil();
        let w = tw + space::MD * 2.0;
        let hot = inside(mouse, x, y, w, CHIP_H);
        let bg = if on { th.accent_soft } else if hot { th.bg_active } else { th.bg_hover };
        self.quads.push_rrect_border(x, y, w, CHIP_H, quad::all(radius::FULL), bg, if on { th.accent } else { th.border }, 1.0);
        let fg = if on && !dim { th.fg_text } else if on || hot { th.fg_muted } else { th.fg_faint };
        self.text.draw_text_kind(&self.queue, label, x + space::MD, y + 3.0, font_size::XS, fg, if on { FontKind::UiMedium } else { FontKind::Ui });
        self.push_zone(x, y, w, CHIP_H, OverlayHit::Ssr(hit));
        w
    }

    /// A text button; `primary` fills it with the accent.
    #[allow(clippy::too_many_arguments)]
    fn ssr_button(&mut self, x: f32, y: f32, w: f32, label: &str, primary: bool, mouse: Option<(f32, f32)>, hit: SsrHit) {
        let th = self.theme;
        let h = 24.0;
        let hot = inside(mouse, x, y, w, h);
        if primary {
            self.raised(x, y, w, h, quad::all(radius::SM), if hot { mix(th.accent, th.fg_text, 0.14) } else { th.accent });
        } else {
            self.raised(x, y, w, h, quad::all(radius::SM), if hot { th.bg_active } else { th.bg_hover });
        }
        let fg = if primary { if light_on(th.accent) { [1.0, 1.0, 1.0, 1.0] } else { [0.05, 0.05, 0.07, 1.0] } } else { th.fg_text };
        let tw = self.text.measure_width(label, font_size::SM, FontKind::UiMedium);
        self.text.draw_text_kind(&self.queue, label, (x + (w - tw) * 0.5).round(), (y + (h - 15.0) * 0.5).round(), font_size::SM, fg, FontKind::UiMedium);
        self.push_zone(x, y, w, h, OverlayHit::Ssr(hit));
    }

    /// A small square icon button. `strong` draws it at full contrast.
    fn ssr_icon_btn(&mut self, x: f32, y: f32, icon: icons::Icon, strong: bool, mouse: Option<(f32, f32)>, hit: SsrHit) {
        let th = self.theme;
        let (w, h) = (20.0, 18.0);
        let hot = inside(mouse, x, y, w, h);
        if hot {
            self.raised(x, y, w, h, quad::all(radius::SM), th.bg_active);
        }
        self.draw_icon(icon, x + w * 0.5, y + h * 0.5, 16.0, if hot { th.fg_text } else if strong { th.fg_muted } else { th.fg_faint });
        self.push_zone(x, y, w, h, OverlayHit::Ssr(hit));
    }

    /// Wrapped message lines with an icon, in `color`. Returns the height.
    fn ssr_message(&mut self, x: f32, y: f32, w: f32, text: &str, icon: icons::Icon, color: [f32; 4]) -> f32 {
        let lines = self.wrap_ui(text, font_size::SM, w - 22.0);
        self.draw_icon(icon, x + 8.0, y + 9.0, 16.0, color);
        for (i, l) in lines.iter().enumerate() {
            self.text.draw_text_kind(&self.queue, l, x + 22.0, y + 2.0 + i as f32 * 17.0, font_size::SM, color, FontKind::Ui);
        }
        lines.len().max(1) as f32 * 17.0 + 4.0
    }

    /// The Search view in structural mode.
    pub(super) fn draw_ssr_view(&mut self, sx: f32, screen_h: f32, s: &SsrPanel, focused: bool, mouse: Option<(f32, f32)>) {
        let th = self.theme;
        let right = self.sidebar_w - 1.0;
        let pw = right - sx;
        self.section_label(sx + space::LG, SIDEBAR_TOP + 9.0, "STRUCTURAL SEARCH");
        let fx = sx + space::MD;
        let fw = pw - space::XL;
        let mut y = SIDEBAR_TOP + TREE_HEADER_H + space::XS;

        // ---- Pattern + mode button ----
        let pfw = fw - MODE_BTN_W - space::XS;
        let ph = self.ssr_field(fx, y, pfw, &s.pattern, s.pattern_field, "Code to find, e.g. console.log($MSG)", focused && s.focus == SsrFocus::Pattern, SsrHit::Focus(SsrFocus::Pattern));
        self.draw_ssr_mode_button(fx + pfw + space::XS, y, FIELD_MIN_H, true, mouse);
        y += ph + space::SM;
        // Each error under the field it is about.
        let constraint_error = s.error.as_deref().is_some_and(|e| e.starts_with("The constraint"));
        if let Some(e) = s.error.as_deref().filter(|_| !constraint_error) {
            y += self.ssr_message(fx, y, fw, e, icons::ERROR, th.error) + space::XS;
        }

        // ---- Relation chips + constraint ----
        let has_constraint = !s.constraint.trim().is_empty();
        let mut cx = fx;
        for (i, rel) in Relation::ALL.iter().enumerate() {
            let label = rel.label();
            let cw = self.text.measure_width(label, font_size::XS, FontKind::Ui).ceil() + space::MD * 2.0;
            if cx + cw > fx + fw && cx > fx {
                cx = fx;
                y += CHIP_H + space::XS;
            }
            cx += self.ssr_chip(cx, y, label, *rel == s.relation, !has_constraint, mouse, SsrHit::Relation(i as u8)) + space::XS;
        }
        y += CHIP_H + space::XS;
        let ch = self.ssr_field(fx, y, fw, &s.constraint, s.constraint_field, "…this code (optional), e.g. try { $$$ }", focused && s.focus == SsrFocus::Constraint, SsrHit::Focus(SsrFocus::Constraint));
        y += ch + space::SM;
        if let Some(e) = s.error.as_deref().filter(|_| constraint_error) {
            y += self.ssr_message(fx, y, fw, e, icons::ERROR, th.error) + space::XS;
        }

        // ---- Replacement + Replace All ----
        let rfw = (fw - BTN_W - space::SM).max(60.0);
        let rh = self.ssr_field(fx, y, rfw, &s.template, s.template_field, "Replace with…", focused && s.focus == SsrFocus::Replace, SsrHit::Focus(SsrFocus::Replace));
        {
            let bx = fx + rfw + space::SM;
            let enabled = s.can_replace();
            let hot = enabled && inside(mouse, bx, y, BTN_W, FIELD_MIN_H);
            if enabled {
                self.raised(bx, y, BTN_W, FIELD_MIN_H, quad::all(radius::SM), if hot { th.accent } else { th.accent_soft });
            } else {
                self.quads.push_rrect_border(bx, y, BTN_W, FIELD_MIN_H, quad::all(radius::SM), th.bg_hover, th.border, 1.0);
            }
            let label = "Replace All";
            let lw = self.text.measure_width(label, font_size::SM, FontKind::UiMedium);
            self.text.draw_text_kind(&self.queue, label, bx + (BTN_W - lw) * 0.5, y + 6.0, font_size::SM, if enabled { th.fg_text } else { th.fg_faint }, FontKind::UiMedium);
            self.push_zone(bx, y, BTN_W, FIELD_MIN_H, OverlayHit::Ssr(SsrHit::ReplaceAll));
        }
        y += rh + space::SM;
        if let Some(e) = &s.template_error {
            y += self.ssr_message(fx, y, fw, e, icons::WARNING, th.warning) + space::XS;
        }

        // ---- Language chips (when the pattern fits more than one) ----
        if s.candidates.len() > 1 || s.family.is_some() {
            let label = "Language";
            self.text.draw_text_kind(&self.queue, label, fx, y + 3.0, font_size::XS, th.fg_faint, FontKind::Ui);
            let mut cx = fx + self.text.measure_width(label, font_size::XS, FontKind::Ui).ceil() + space::SM;
            let mut chips: Vec<(String, Option<Family>)> = vec![("All".into(), None)];
            let mut fams = s.candidates.clone();
            if let Some(f) = s.family {
                if !fams.contains(&f) {
                    fams.push(f);
                }
            }
            chips.extend(fams.into_iter().map(|f| (f.short().to_string(), Some(f))));
            for (label, f) in chips {
                let cw = self.text.measure_width(&label, font_size::XS, FontKind::Ui).ceil() + space::MD * 2.0;
                if cx + cw > fx + fw && cx > fx {
                    cx = fx;
                    y += CHIP_H + space::XS;
                }
                cx += self.ssr_chip(cx, y, &label, s.family == f, false, mouse, SsrHit::Lang(f)) + space::XS;
            }
            y += CHIP_H + space::SM;
        }

        // ---- Replace All confirmation ----
        if s.confirm {
            let n = s.active_count();
            let files = s.active_files();
            let mut msg = format!("Replace {n} match{} in {files} file{}?", if n == 1 { "" } else { "es" }, if files == 1 { "" } else { "s" });
            // The search stopped early: say these are not all of them.
            if s.stats.as_ref().is_some_and(|t| t.truncated) {
                msg = format!("Replace the first {n} matches in {files} file{}? The search stopped there: Replace All again for the rest.", if files == 1 { "" } else { "s" });
            }
            let lines = self.wrap_ui(&msg, font_size::SM, fw - space::LG * 2.0);
            let bh = lines.len() as f32 * 17.0 + space::MD * 2.0 + 26.0 + space::SM;
            self.surface(fx, y, fw, bh, radius::MD, elevation::LOW);
            for (i, l) in lines.iter().enumerate() {
                self.text.draw_text_kind(&self.queue, l, fx + space::LG, y + space::MD + i as f32 * 17.0, font_size::SM, th.fg_text, FontKind::UiMedium);
            }
            let by = y + space::MD + lines.len() as f32 * 17.0 + space::SM;
            let cancel_w = self.text.measure_width("Cancel", font_size::SM, FontKind::UiMedium).ceil() + space::LG * 2.0;
            let ok_w = self.text.measure_width("Replace", font_size::SM, FontKind::UiMedium).ceil() + space::LG * 2.0;
            let cxb = fx + fw - space::MD - cancel_w;
            self.ssr_button(cxb, by, cancel_w, "Cancel", false, mouse, SsrHit::CancelReplace);
            self.ssr_button(cxb - space::SM - ok_w, by, ok_w, "Replace", true, mouse, SsrHit::ConfirmReplace);
            y += bh + space::SM;
        }

        // ---- Summary ----
        let summary = if s.pattern.trim().is_empty() {
            String::new()
        } else if s.error.is_some() {
            "Not searched: fix the error above".to_string()
        } else if s.searching && s.files.is_empty() {
            "Searching…".to_string()
        } else {
            let n = s.total();
            let mut t = if n == 0 {
                "No matches".to_string()
            } else {
                format!("{n}{} match{} in {} file{}", if s.stats.as_ref().is_some_and(|t| t.truncated) { "+" } else { "" }, if n == 1 { "" } else { "es" }, s.files.len(), if s.files.len() == 1 { "" } else { "s" })
            };
            let k = s.skipped_count();
            if k > 0 {
                t.push_str(&format!(" · {k} skipped"));
            }
            if s.searching {
                t.push_str(" · searching…");
            } else if let Some(st) = &s.stats {
                // One language searched: say which (several show as chips).
                if s.searched.len() == 1 && s.candidates.len() <= 1 {
                    t.push_str(&format!(" · {}", s.searched[0].label()));
                }
                t.push_str(&format!(" · {} ms", st.ms));
            }
            t
        };
        if !summary.is_empty() {
            let shown = self.fit_ui(&summary, font_size::XS, fw);
            self.text.draw_text_kind(&self.queue, &shown, fx + 2.0, y, font_size::XS, th.fg_faint, FontKind::Ui);
            y += 16.0;
            if let Some(note) = &s.notice {
                let shown = self.fit_ui(note, font_size::XS, fw);
                self.text.draw_text_kind(&self.queue, &shown, fx + 2.0, y, font_size::XS, th.git_added, FontKind::Ui);
                y += 16.0;
            }
            // Files of these languages that were not searched, and why.
            let unread = s.stats.as_ref().map(|t| t.unread.as_slice()).unwrap_or(&[]);
            if !unread.is_empty() && s.error.is_none() {
                let n = unread.len();
                let label = format!("{n} file{} not searched", if n == 1 { "" } else { "s" });
                let lw = self.text.measure_width(&label, font_size::XS, FontKind::Ui);
                let (lx, lh) = (fx + 2.0, 16.0);
                let hot = mouse.is_some_and(|(mx, my)| mx >= lx && mx < lx + 14.0 + lw && my >= y - 2.0 && my < y + lh - 2.0);
                let col = if hot { th.fg_text } else { th.warning };
                self.draw_icon(if s.show_unread { icons::CHEVRON_DOWN } else { icons::CHEVRON_RIGHT }, lx + 5.0, y + 6.0, 10.0, col);
                self.text.draw_text_kind(&self.queue, &label, lx + 14.0, y, font_size::XS, col, FontKind::Ui);
                self.push_zone(lx, y - 2.0, 14.0 + lw, lh, OverlayHit::Ssr(SsrHit::Unread));
                y += 16.0;
                if s.show_unread {
                    const MAX: usize = 8;
                    for (rel, why) in unread.iter().take(MAX) {
                        let row = format!("{rel} — {why}");
                        let shown = self.fit_ui(&row, font_size::XS, fw - 14.0);
                        self.text.draw_text_kind(&self.queue, &shown, lx + 14.0, y, font_size::XS, th.fg_muted, FontKind::Ui);
                        y += 16.0;
                    }
                    if n > MAX {
                        self.text.draw_text_kind(&self.queue, &format!("and {} more", n - MAX), lx + 14.0, y, font_size::XS, th.fg_faint, FontKind::Ui);
                        y += 16.0;
                    }
                }
            }
            y += space::XS;
        }

        let bottom = screen_h - STATUS_BAR_H;
        if s.pattern.trim().is_empty() && s.files.is_empty() {
            self.draw_ssr_empty(sx, y, pw, bottom, mouse);
            return;
        }
        if s.error.is_some() {
            return;
        }
        self.quads.push_rect(sx, y - 1.0, pw, 1.0, th.border);
        self.draw_ssr_results(s, sx, y + space::XS, pw, bottom, focused, mouse);
    }

    /// What structural search is, and examples to click.
    fn draw_ssr_empty(&mut self, sx: f32, mut y: f32, pw: f32, bottom: f32, mouse: Option<(f32, f32)>) {
        let th = self.theme;
        let x = sx + space::LG;
        let w = pw - space::LG * 2.0;
        let intro = "Find code by its shape, not its text. Write the code you are looking for: $NAME stands for any one expression, $$$ARGS for any number of them (arguments, statements). Layout and comments don't matter.";
        for l in self.wrap_ui(intro, font_size::SM, w) {
            if y + 17.0 > bottom {
                return;
            }
            self.text.draw_text_kind(&self.queue, &l, x, y, font_size::SM, th.fg_muted, FontKind::Ui);
            y += 17.0;
        }
        y += space::MD;
        self.section_label(x, y, "TRY AN EXAMPLE");
        y += 18.0;
        let cw = self.text.monospace_char_width(11.5);
        for (i, (title, pat, rel, cons, tpl, _)) in EXAMPLES.iter().enumerate() {
            let mut lines: Vec<(String, [f32; 4], bool)> = vec![((*pat).to_string(), th.accent, true)];
            if !cons.is_empty() {
                lines.push((format!("{} {}", rel.label(), cons), th.fg_muted, true));
            }
            if !tpl.is_empty() {
                lines.push((format!("→ {tpl}"), th.git_added, true));
            }
            let h = 22.0 + lines.len() as f32 * 16.0 + space::SM;
            if y + h > bottom {
                break;
            }
            let hot = inside(mouse, x, y, w, h);
            self.raised(x, y, w, h, quad::all(radius::MD), if hot { th.bg_active } else { th.bg_hover });
            let t = self.fit_ui(title, font_size::SM, w - space::MD * 2.0);
            self.text.draw_text_kind(&self.queue, &t, x + space::MD, y + 5.0, font_size::SM, th.fg_text, FontKind::UiMedium);
            let prev = self.text.clip_x;
            self.text.clip_x = Some((x + space::MD, x + w - space::MD));
            for (k, (l, c, mono)) in lines.iter().enumerate() {
                let max = ((w - space::MD * 2.0) / cw).floor() as usize;
                let shown: String = if l.chars().count() > max { l.chars().take(max.saturating_sub(1)).chain(std::iter::once('…')).collect() } else { l.clone() };
                self.text.draw_text_kind(&self.queue, &shown, x + space::MD, y + 23.0 + k as f32 * 16.0, 11.5, *c, if *mono { FontKind::Mono } else { FontKind::Ui });
            }
            self.text.clip_x = prev;
            self.push_zone(x, y, w, h, OverlayHit::Ssr(SsrHit::Example(i as u8)));
            y += h + space::SM;
        }
    }

    /// A horizontal band `[x0, x1)` cut to `clip`.
    fn ssr_band(&mut self, x0: f32, x1: f32, y: f32, h: f32, clip: (f32, f32), color: [f32; 4]) {
        let (a, b) = (x0.max(clip.0), x1.min(clip.1));
        if b > a {
            self.quads.push_rect(a, y, b - a, h, color);
        }
    }

    /// Code lines of one side of a result. `kind`: 0 the match alone, 1
    /// removed (before), 2 added (after). `clip` is the code area's
    /// horizontal extent; `shift` characters are cut from the left of each
    /// line (an ellipsis stands in for them).
    #[allow(clippy::too_many_arguments)]
    fn ssr_code_rows(&mut self, lines: &[Shown], more: usize, x0: f32, y: f32, band: (f32, f32), clip: (f32, f32), shift: usize, kind: u8, dim: bool) -> f32 {
        let th = self.theme;
        let cw = self.text.monospace_char_width(CODE_SIZE);
        let (tint, strong, mark) = match kind {
            1 => (alpha(th.git_deleted, 0.10), alpha(th.git_deleted, 0.32), Some(("-", th.git_deleted))),
            2 => (alpha(th.git_added, 0.10), alpha(th.git_added, 0.32), Some(("+", th.git_added))),
            _ => ([0.0; 4], th.match_bg, None),
        };
        let mut y = y;
        for (i, l) in lines.iter().enumerate() {
            if kind != 0 && !dim {
                self.ssr_band(band.0, band.1, y, LINE_ROW, band, tint);
            }
            // The first line is shifted to bring the match into view; the
            // lines after it give up at most their indentation.
            let shift = if i == 0 { shift } else { shift.min(l.text.chars().take_while(|c| *c == ' ').count()) };
            // Cut `shift` characters, an ellipsis in their place (a space
            // where only indentation went).
            let (text, off): (String, isize) = if shift > 0 {
                let mark = if i == 0 { '…' } else { ' ' };
                (std::iter::once(mark).chain(l.text.chars().skip(shift)).collect(), 1 - shift as isize)
            } else {
                (l.text.clone(), 0)
            };
            if let (Some((a, b)), false) = (l.hl, dim) {
                let (a, b) = ((a as isize + off).max(0) as f32, (b as isize + off).max(0) as f32);
                if b > a {
                    self.ssr_band(x0 + a * cw, x0 + b * cw, y + 1.0, LINE_ROW - 2.0, clip, strong);
                }
            }
            if let Some((m, c)) = mark {
                self.text.draw_text_kind(&self.queue, m, x0 - cw - 3.0, y + 1.5, CODE_SIZE, if dim { th.fg_faint } else { c }, FontKind::Mono);
            }
            let fg = if dim { th.fg_faint } else { th.fg_text };
            self.text.draw_text_kind(&self.queue, &text, x0, y + 1.5, CODE_SIZE, fg, FontKind::Mono);
            if dim {
                // Struck through: this match is skipped.
                self.ssr_band(x0, x0 + text.chars().count() as f32 * cw, y + (LINE_ROW * 0.5).round(), 1.0, clip, th.fg_faint);
            }
            y += LINE_ROW;
        }
        if more > 0 {
            let t = format!("… {more} more line{}", if more == 1 { "" } else { "s" });
            self.text.draw_text_kind(&self.queue, &t, x0, y + 2.0, font_size::XS, th.fg_faint, FontKind::Ui);
            y += LINE_ROW;
        }
        y
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_ssr_results(&mut self, s: &SsrPanel, sx: f32, top: f32, pw: f32, bottom: f32, focused: bool, mouse: Option<(f32, f32)>) {
        let th = self.theme;
        let right = sx + pw;
        let can = s.can_replace();
        let cw = self.text.monospace_char_width(CODE_SIZE);
        let items = s.items();
        let sel = s.flat(s.selected);
        let mut y = top;
        let prev_clip = self.text.clip_x;
        for item in items.iter().skip(s.scroll) {
            match *item {
                Item::File(fi) => {
                    if y + HEAD_ROW > bottom {
                        break;
                    }
                    let f = &s.files[fi];
                    let name = f.path.file_name().and_then(|n| n.to_str()).unwrap_or("?");
                    self.draw_file_icon(name, sx + space::LG + 6.5, y + HEAD_ROW * 0.5, None);
                    let tx = sx + space::LG + 13.0 + space::SM;
                    // Count badge (and "replace in file") at the right.
                    let mut rx = right - space::MD;
                    if can && f.skipped.iter().any(|k| !*k) && !f.stale {
                        rx -= 20.0;
                        self.ssr_icon_btn(rx, y + 3.0, ICON_REPLACE_ALL, true, mouse, SsrHit::ApplyFile(fi as u32));
                        rx -= space::XS;
                    }
                    let count = f.matches.len().to_string();
                    let bw = self.text.measure_width(&count, font_size::XS, FontKind::UiMedium).ceil() + space::MD * 2.0;
                    rx -= bw;
                    self.quads.push_rrect(rx, y + 4.0, bw, 16.0, quad::all(radius::FULL), th.bg_active);
                    self.text.draw_text_kind(&self.queue, &count, rx + space::MD, y + 5.0, font_size::XS, th.fg_muted, FontKind::UiMedium);
                    let avail = (rx - space::SM - tx).max(10.0);
                    let shown = self.fit_ui(name, font_size::MD, avail);
                    let nw = self.text.measure_width(&shown, font_size::MD, FontKind::Ui);
                    self.text.draw_text_kind(&self.queue, &shown, tx, y + 4.0, font_size::MD, th.fg_text, FontKind::Ui);
                    let dir = f.rel.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
                    if !dir.is_empty() && nw + space::SM + 20.0 < avail {
                        let d = self.fit_ui(dir, font_size::XS, avail - nw - space::SM);
                        self.text.draw_text_kind(&self.queue, &d, tx + nw + space::SM, y + 6.0, font_size::XS, th.fg_faint, FontKind::Ui);
                    }
                    y += HEAD_ROW;
                }
                Item::Match(fi, mi) => {
                    let f = &s.files[fi];
                    let m = &f.matches[mi];
                    let skipped = f.skipped[mi];
                    let (before, more_b, after) = s.shown(fi, mi);
                    let rows_b = before.len() + (more_b > 0) as usize;
                    let rows_a = after.as_ref().map(|(a, more)| a.len() + (*more > 0) as usize).unwrap_or(0);
                    let h = (rows_b + rows_a) as f32 * LINE_ROW + space::XS;
                    if y + h > bottom {
                        break;
                    }
                    let row_x = sx + space::XS;
                    let row_w = pw - space::MD;
                    let is_sel = sel == Some((fi, mi));
                    let hot = inside(mouse, sx, y, pw, h);
                    if is_sel || hot {
                        self.quads.push_rrect(row_x, y, row_w, h - 2.0, quad::all(radius::SM), if is_sel && focused { th.bg_selected } else if is_sel { th.bg_active } else { th.bg_hover });
                    }
                    self.push_zone(sx, y, pw, h - 2.0, OverlayHit::Ssr(SsrHit::Open(fi as u32, mi as u32)));
                    let ln = format!("{}", m.line + 1);
                    let lw = self.text.measure_width(&ln, font_size::XS, FontKind::Ui);
                    self.text.draw_text_kind(&self.queue, &ln, sx + 26.0 - lw, y + 3.0, font_size::XS, th.fg_faint, FontKind::Ui);
                    let diff = after.is_some() || skipped;
                    let x0 = sx + if diff { 42.0 } else { 32.0 };
                    // The buttons show on the hovered / selected row; the
                    // code gives way to them there.
                    let show_btns = is_sel || hot;
                    let clip = (sx + 29.0, if show_btns { right - ROW_BTNS_W } else { right - space::SM });
                    let band = (sx + 29.0, right - space::XS);
                    // Shift long lines left so the match itself is in view.
                    let cols = ((clip.1 - x0) / cw).floor().max(8.0) as usize;
                    let start = before.first().and_then(|l| l.hl).map(|(a, _)| a).unwrap_or(0);
                    let shift = if start + 12 > cols { start.saturating_sub(3) } else { 0 };
                    self.text.clip_x = Some(clip);
                    let kind_b = if after.is_some() { 1 } else { 0 };
                    let ry = self.ssr_code_rows(&before, more_b, x0, y, band, clip, shift, kind_b, skipped);
                    if let Some((a, more_a)) = &after {
                        self.ssr_code_rows(a, *more_a, x0, ry, band, clip, shift, 2, false);
                    }
                    self.text.clip_x = prev_clip;
                    // Per-match buttons: replace this one, skip / unskip.
                    if show_btns {
                        if skipped {
                            self.ssr_icon_btn(right - 24.0, y, icons::DISCARD, true, mouse, SsrHit::Skip(fi as u32, mi as u32));
                        } else {
                            self.ssr_icon_btn(right - 24.0, y, icons::X, true, mouse, SsrHit::Skip(fi as u32, mi as u32));
                            if can && !f.stale {
                                self.ssr_icon_btn(right - 46.0, y, ICON_REPLACE, true, mouse, SsrHit::Apply(fi as u32, mi as u32));
                            }
                        }
                    } else {
                        // Not drawn, but a click needs the pointer here,
                        // which draws them: keep the zones in step.
                        self.push_zone(right - 24.0, y, 20.0, 18.0, OverlayHit::Ssr(SsrHit::Skip(fi as u32, mi as u32)));
                        if !skipped && can && !f.stale {
                            self.push_zone(right - 46.0, y, 20.0, 18.0, OverlayHit::Ssr(SsrHit::Apply(fi as u32, mi as u32)));
                        }
                    }
                    y += h;
                }
            }
        }
        self.text.clip_x = prev_clip;
        // Where the list is, when it is scrolled.
        let n = items.len().max(1) as f32;
        if s.scroll > 0 && bottom - top > 40.0 {
            let track = bottom - top;
            let th_h = (track * (track / (n * 30.0)).min(1.0)).max(24.0);
            let ty = top + (track - th_h) * (s.scroll as f32 / (n - 1.0).max(1.0)).min(1.0);
            self.quads.push_rrect(right - 4.0, ty, 3.0, th_h, quad::all(1.5), th.scrollbar_thumb);
        }
    }
}
