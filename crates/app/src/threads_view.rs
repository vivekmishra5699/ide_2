//! Drawing for the Claude panel's conversations (`threads.rs`): the strip of
//! open conversations under the header, the find bar and its highlights in
//! the transcript, History in place of the transcript, and the status-bar
//! summary. (A child module of `renderer`.)

use super::*;
use crate::threads::{Status, ThreadsHit, ThreadsUi};

const HEAD_H: f32 = 24.0;
const ROW_H: f32 = 28.0;
const FIND_H: f32 = 36.0;
const HIST_ROW: f32 = 46.0;

fn inside(mouse: Option<(f32, f32)>, x: f32, y: f32, w: f32, h: f32) -> bool {
    mouse.is_some_and(|(mx, my)| mx >= x && mx < x + w && my >= y && my < y + h)
}

fn hot_tip(mouse: Option<(f32, f32)>, x: f32, sb_y: f32, w: f32) -> bool {
    mouse.is_some_and(|(mx, my)| my >= sb_y && mx >= x && mx < x + w)
}

fn alpha(mut c: [f32; 4], a: f32) -> [f32; 4] {
    c[3] = a;
    c
}

impl Renderer {
    /// `text` cut with an ellipsis to fit `max_w` in font `kind`.
    fn threads_fit(&mut self, text: &str, size: f32, kind: FontKind, max_w: f32) -> String {
        if self.text.measure_width(text, size, kind) <= max_w {
            return text.to_string();
        }
        let chars: Vec<char> = text.chars().collect();
        let mut n = chars.len();
        while n > 1 {
            n -= 1;
            let mut cand: String = chars[..n].iter().collect::<String>().trim_end().to_string();
            cand.push('…');
            if self.text.measure_width(&cand, size, kind) <= max_w {
                return cand;
            }
        }
        "…".to_string()
    }

    /// A status's colour.
    fn thread_tint(&self, s: Status) -> [f32; 4] {
        let th = self.theme;
        match s {
            Status::Working => th.accent,
            Status::Waiting => th.warning,
            Status::Unread => th.git_added,
            Status::Error => th.error,
            Status::Idle | Status::Asleep | Status::New => th.fg_faint,
        }
    }

    /// The dot before a conversation: filled while it works, waits, has news
    /// or failed; a ring when idle; a small dim dot asleep or new.
    fn thread_dot(&mut self, cx: f32, cy: f32, s: Status) {
        let c = self.thread_tint(s);
        match s {
            Status::Idle => self.quads.push_ring(cx, cy, 3.5, 1.2, c),
            Status::Asleep | Status::New => self.quads.push_circle(cx, cy, 2.5, alpha(c, 0.7)),
            Status::Working => {
                // A soft halo says "busy" without animating.
                self.quads.push_circle(cx, cy, 6.0, alpha(c, 0.18));
                self.quads.push_circle(cx, cy, 3.5, c);
            }
            _ => self.quads.push_circle(cx, cy, 3.5, c),
        }
    }

    fn strip_button(&mut self, x: f32, y: f32, s: f32, icon: icons::Icon, hit: ThreadsHit, mouse: Option<(f32, f32)>) {
        let th = self.theme;
        let hot = inside(mouse, x, y, s, s);
        if hot {
            self.quads.push_rrect(x, y, s, s, quad::all(radius::SM), th.bg_active);
        }
        self.draw_icon(icon, x + s * 0.5, y + s * 0.5, 13.0, if hot { th.fg_text } else { th.fg_muted });
        self.push_zone(x, y, s, s, OverlayHit::Threads(hit));
    }

    /// The open conversations, under the panel's header (two or more, or
    /// one being renamed). Returns the height used.
    pub(super) fn draw_threads_strip(&mut self, x: f32, y: f32, w: f32, chat: &ChatPanel, mouse: Option<(f32, f32)>) -> f32 {
        let ui: &ThreadsUi = &chat.threads_ui;
        if ui.rows.is_empty() {
            return 0.0;
        }
        let th = self.theme;
        let now = crate::threads::now_ms();
        let n = ui.rows.len();
        // Which rows: all of them up to MAX_ROWS, else a window around the
        // active one.
        let max = crate::threads::MAX_ROWS;
        let active_i = ui.rows.iter().position(|r| r.active).unwrap_or(0);
        let first = if n <= max { 0 } else { active_i.saturating_sub(max / 2).min(n - max) };
        let shown = if ui.collapsed { 0 } else { n.min(max) };
        let h = HEAD_H + shown as f32 * ROW_H + if ui.collapsed { 0.0 } else { space::XS };
        self.quads.push_rect(x + 1.0, y, w - 1.0, h, th.bg_title);
        self.quads.push_rect(x + 1.0, y + h - 1.0, w - 1.0, 1.0, th.border);
        self.edge_shadow(x + 1.0, y + h, w - 1.0, 2, 4.0);
        // Header: fold, how many, what the others are doing.
        let hot = inside(mouse, x, y, w, HEAD_H);
        self.draw_icon(if ui.collapsed { icons::CHEVRON_RIGHT } else { icons::CHEVRON_DOWN }, x + space::LG + 4.0, y + HEAD_H * 0.5, 10.0, if hot { th.fg_text } else { th.fg_faint });
        let tx = x + space::LG + 14.0;
        let head = if ui.collapsed {
            ui.rows.get(active_i).map(|r| r.title.clone()).unwrap_or_default()
        } else {
            format!("{n} conversation{}", if n == 1 { "" } else { "s" })
        };
        let working = ui.rows.iter().filter(|r| r.status == Status::Working).count();
        let waiting = ui.rows.iter().filter(|r| r.status == Status::Waiting).count();
        let news = ui.rows.iter().filter(|r| matches!(r.status, Status::Unread | Status::Error)).count();
        // Right side: the counts, as dots and numbers.
        let mut rx = x + w - space::LG;
        for (count, s, word) in [(news, Status::Unread, "new"), (waiting, Status::Waiting, "waiting"), (working, Status::Working, "working")] {
            if count == 0 {
                continue;
            }
            let label = format!("{count} {word}");
            let lw = self.text.measure_width(&label, font_size::XS, FontKind::Ui);
            rx -= lw;
            self.text.draw_text_kind(&self.queue, &label, rx, y + 6.0, font_size::XS, self.thread_tint(s), FontKind::Ui);
            rx -= 10.0;
            self.quads.push_circle(rx + 3.0, y + HEAD_H * 0.5, 3.0, self.thread_tint(s));
            rx -= space::MD;
        }
        let head_kind = FontKind::UiMedium;
        let head_size = if ui.collapsed { font_size::SM } else { font_size::XS };
        let head_color = if ui.collapsed { th.fg_text } else { th.fg_muted };
        let shown_head = self.threads_fit(&head, head_size, head_kind, (rx - tx - space::MD).max(20.0));
        self.text.draw_text_kind(&self.queue, &shown_head, tx, y + if ui.collapsed { 5.0 } else { 6.0 }, head_size, head_color, head_kind);
        self.push_zone(x, y, w, HEAD_H, OverlayHit::Threads(ThreadsHit::ToggleStrip));
        if ui.collapsed {
            return h;
        }
        let mut ry = y + HEAD_H;
        for r in ui.rows.iter().skip(first).take(shown) {
            let rx0 = x + space::SM;
            let rw = w - space::SM * 2.0;
            let hot = inside(mouse, rx0, ry, rw, ROW_H);
            if r.active {
                self.quads.push_rrect(rx0, ry + 1.0, rw, ROW_H - 2.0, quad::all(radius::MD), th.bg_active);
                self.quads.push_rrect(rx0, ry + 6.0, 2.0, ROW_H - 12.0, quad::all(1.0), th.accent);
            } else if hot {
                self.quads.push_rrect(rx0, ry + 1.0, rw, ROW_H - 2.0, quad::all(radius::MD), th.bg_hover);
            }
            let cy = ry + ROW_H * 0.5;
            self.thread_dot(rx0 + space::LG + 2.0, cy, r.status);
            let title_x = rx0 + space::LG + 14.0;
            // Rename in place.
            if let Some(rn) = ui.rename.as_ref().filter(|rn| rn.id == r.id) {
                let fw = rx0 + rw - space::SM - title_x;
                self.quads.push_rrect_border(title_x - space::XS, ry + 3.0, fw + space::XS, ROW_H - 6.0, quad::all(radius::SM), th.bg_input, th.border_focus, 1.0);
                self.draw_field_line(title_x, ry + 7.0, fw - space::SM, 15.0, &rn.text, rn.field, font_size::SM, FontKind::Ui, th.fg_text, chat.focused);
                self.push_zone(title_x - space::XS, ry + 3.0, fw + space::XS, ROW_H - 6.0, OverlayHit::Threads(ThreadsHit::RenameField));
                ry += ROW_H;
                continue;
            }
            // Right side: what it is doing and when; on hover, rename / close.
            let mut right = rx0 + rw - space::SM;
            if hot {
                let s = 20.0;
                let by = ry + (ROW_H - s) * 0.5;
                right -= s;
                self.strip_button(right, by, s, icons::X, ThreadsHit::Close(r.id), mouse);
                right -= s + 2.0;
                self.strip_button(right, by, s, icons::Icon(icons::FILE.0, '\u{ea73}'), ThreadsHit::Rename(r.id), mouse);
                right -= space::SM;
            }
            let when = crate::threads::ago(r.activity, now);
            let ww = self.text.measure_width(&when, font_size::XS, FontKind::Ui);
            if !hot {
                self.text.draw_text_kind(&self.queue, &when, right - ww, ry + 8.0, font_size::XS, th.fg_faint, FontKind::Ui);
                right -= ww + space::MD;
            }
            let label = r.status.label();
            let lw = self.text.measure_width(label, font_size::XS, FontKind::Ui);
            let quiet = matches!(r.status, Status::Idle | Status::Asleep | Status::New);
            if right - lw - title_x > 60.0 {
                self.text.draw_text_kind(&self.queue, label, right - lw, ry + 8.0, font_size::XS, if quiet { th.fg_faint } else { self.thread_tint(r.status) }, FontKind::Ui);
                right -= lw + space::MD;
            }
            // Title, then another project's name.
            let strong = r.active || matches!(r.status, Status::Waiting | Status::Unread | Status::Error);
            let kind = if strong { FontKind::UiMedium } else { FontKind::Ui };
            let color = if r.active { th.fg_text } else if strong { th.fg_text } else { th.fg_muted };
            let avail = (right - title_x).max(20.0);
            let project_w = r.project.as_ref().map(|p| self.text.measure_width(p, font_size::XS, FontKind::Ui) + space::MD).unwrap_or(0.0);
            let title = self.threads_fit(&r.title, font_size::SM, kind, (avail - project_w.min(avail * 0.4)).max(20.0));
            self.text.draw_text_kind(&self.queue, &title, title_x, ry + 7.0, font_size::SM, color, kind);
            if let Some(p) = &r.project {
                let tw = self.text.measure_width(&title, font_size::SM, kind);
                let room = avail - tw - space::MD;
                if room > 30.0 {
                    let p = self.fit_ui(p, font_size::XS, room);
                    self.text.draw_text_kind(&self.queue, &p, title_x + tw + space::MD, ry + 8.0, font_size::XS, th.fg_faint, FontKind::Ui);
                }
            }
            // The row switches; its buttons sit above it.
            let zone_w = if hot { right - rx0 } else { rw };
            self.push_zone(rx0, ry, zone_w.max(10.0), ROW_H, OverlayHit::Threads(ThreadsHit::Switch(r.id)));
            ry += ROW_H;
        }
        h
    }

    /// The header's Follow toggle: an eye, lit while on.
    pub(super) fn draw_threads_follow(&mut self, x: f32, y: f32, s: f32, chat: &ChatPanel, mouse: Option<(f32, f32)>) {
        let th = self.theme;
        let on = chat.threads_ui.follow;
        let hot = inside(mouse, x, y, s, s);
        if on {
            self.quads.push_rrect(x, y, s, s, quad::all(radius::SM), alpha(th.accent, 0.18));
        } else if hot {
            self.quads.push_rrect(x, y, s, s, quad::all(radius::SM), th.bg_active);
        }
        // Codicons: eye.
        let eye = icons::Icon(icons::FILE.0, '\u{ea70}');
        self.draw_icon(eye, x + s * 0.5, y + s * 0.5, 14.0, if on { th.accent } else if hot { th.fg_text } else { th.fg_muted });
        self.push_zone(x, y, s, s, OverlayHit::Threads(ThreadsHit::Follow));
    }

    // ---- find ----

    pub(super) fn threads_find_h(&self, chat: &ChatPanel) -> f32 {
        if chat.threads_ui.find.is_some() {
            FIND_H
        } else {
            0.0
        }
    }

    /// Find the query in the transcript's rows (each frame while the bar is
    /// up); when the current match is to be shown, the scroll that shows it.
    pub(super) fn threads_find_scroll(&mut self, rows: &[ChatRow], chat: &ChatPanel, visible: usize, max_scroll: usize) -> Option<usize> {
        self.threads_draw.matches.clear();
        self.threads_draw.total = 0;
        self.threads_draw.current = 0;
        let f = chat.threads_ui.find.as_ref()?;
        if f.query.is_empty() {
            return None;
        }
        // Smart case: a capital asks for exact case.
        let exact = f.query.chars().any(char::is_uppercase);
        let fold = |c: char| if exact { c } else { c.to_lowercase().next().unwrap_or(c) };
        let q: Vec<char> = f.query.chars().map(fold).collect();
        let mut found: Vec<(usize, usize, usize)> = Vec::new();
        for (ri, r) in rows.iter().enumerate() {
            let ChatRow::Text { text, .. } = r else { continue };
            let hay: Vec<char> = text.chars().filter(|c| !is_marker(*c)).map(fold).collect();
            let mut i = 0;
            while i + q.len() <= hay.len() {
                if hay[i..i + q.len()] == q[..] {
                    found.push((ri, i, q.len()));
                    i += q.len();
                } else {
                    i += 1;
                }
            }
        }
        let total = found.len();
        if total == 0 {
            return None;
        }
        let cur = f.current.rem_euclid(total as i64) as usize;
        self.threads_draw.total = total;
        self.threads_draw.current = cur;
        self.threads_draw.matches = found.iter().enumerate().map(|(k, &(r, s, l))| (r, s, l, k == cur)).collect();
        if f.reveal != self.threads_draw.revealed {
            self.threads_draw.revealed = f.reveal;
            let row = found[cur].0 as i64;
            let scroll = (rows.len() as i64 - row - (visible as i64) / 2 - 1).clamp(0, max_scroll as i64) as usize;
            self.threads_draw.scroll = Some(scroll);
            return Some(scroll);
        }
        None
    }

    /// x of plain character `n` of a rich row (markers not counted), as
    /// `draw_rich_line` lays it out.
    fn rich_x(&mut self, text: &str, n: usize, size: f32, base: FontKind) -> f32 {
        let (mut bold, mut italic, mut code) = (false, false, false);
        let mut x = 0.0;
        let mut seg = String::new();
        let mut count = 0usize;
        let flush = |me: &mut Self, seg: &mut String, bold: bool, italic: bool, code: bool| -> f32 {
            if seg.is_empty() {
                return 0.0;
            }
            let w = if code {
                seg.chars().count() as f32 * me.text.monospace_char_width(size - 0.5)
            } else {
                let kind = if bold { FontKind::UiBold } else if italic { FontKind::UiItalic } else { base };
                me.text.measure_width(seg, size, kind)
            };
            seg.clear();
            w
        };
        for c in text.chars() {
            if is_marker(c) {
                x += flush(self, &mut seg, bold, italic, code);
                match c {
                    MK_BOLD_ON => bold = true,
                    MK_BOLD_OFF => bold = false,
                    MK_ITALIC_ON => italic = true,
                    MK_ITALIC_OFF => italic = false,
                    MK_CODE_ON => code = true,
                    _ => code = false,
                }
                continue;
            }
            if count == n {
                break;
            }
            seg.push(c);
            count += 1;
        }
        x + flush(self, &mut seg, bold, italic, code)
    }

    /// Highlight the find matches in transcript row `row` (drawn at `tx`, `ry`).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn threads_find_mark(&mut self, row: usize, text: &str, tx: f32, ry: f32, size: f32, mono: bool, kind: FontKind) {
        if self.threads_draw.matches.is_empty() {
            return;
        }
        let here: Vec<(usize, usize, bool)> = self.threads_draw.matches.iter().filter(|m| m.0 == row).map(|m| (m.1, m.2, m.3)).collect();
        if here.is_empty() {
            return;
        }
        let th = self.theme;
        for (s, l, current) in here {
            let (x0, x1) = if mono {
                let cw = self.text.monospace_char_width(size);
                (s as f32 * cw, (s + l) as f32 * cw)
            } else {
                (self.rich_x(text, s, size, kind), self.rich_x(text, s + l, size, kind))
            };
            if current {
                // The current one stands out: accent fill and edge.
                self.quads.push_rrect_border(tx + x0 - 2.0, ry - 1.0, (x1 - x0) + 4.0, CHAT_LINE_H - 1.0, quad::all(3.0), alpha(th.accent, 0.38), th.accent, 1.0);
            } else {
                self.quads.push_rrect(tx + x0 - 1.0, ry - 1.0, (x1 - x0) + 2.0, CHAT_LINE_H - 1.0, quad::all(3.0), th.match_bg);
            }
        }
    }

    /// The find bar over the transcript: field, "3 of 12", ↑ ↓, ×.
    pub(super) fn draw_threads_find(&mut self, x: f32, y: f32, w: f32, chat: &ChatPanel, mouse: Option<(f32, f32)>) {
        let Some(f) = chat.threads_ui.find.as_ref() else { return };
        let th = self.theme;
        self.quads.push_rect(x + 1.0, y, w - 1.0, FIND_H, th.bg_chat);
        self.quads.push_rect(x + 1.0, y + FIND_H - 1.0, w - 1.0, 1.0, th.border);
        let s = 22.0;
        let by = y + (FIND_H - s) * 0.5;
        let mut rx = x + w - space::MD - s;
        self.strip_button(rx, by, s, icons::X, ThreadsHit::FindClose, mouse);
        rx -= s + 2.0;
        self.strip_button(rx, by, s, icons::ARROW_DOWN, ThreadsHit::FindNext, mouse);
        rx -= s + 2.0;
        self.strip_button(rx, by, s, icons::ARROW_UP, ThreadsHit::FindPrev, mouse);
        rx -= space::SM;
        let fx = x + space::MD;
        let fw = rx - fx;
        let fh = 26.0;
        let fy = y + (FIND_H - fh) * 0.5;
        let focused = f.focused && chat.focused;
        self.quads.push_rrect_border(fx, fy, fw, fh, quad::all(radius::MD), th.bg_input, if focused { th.border_focus } else { th.border }, 1.0);
        self.edge_shadow(fx + radius::MD, fy + 1.0, fw - radius::MD * 2.0, 2, 3.0);
        self.draw_icon(icons::SEARCH, fx + 13.0, fy + fh * 0.5, 13.0, th.fg_faint);
        // The count at the field's right end.
        let count = if f.query.is_empty() {
            String::new()
        } else if self.threads_draw.total == 0 {
            "No results".to_string()
        } else {
            format!("{} of {}", self.threads_draw.current + 1, self.threads_draw.total)
        };
        let cw = self.text.measure_width(&count, font_size::XS, FontKind::Ui);
        if !count.is_empty() {
            let tint = if self.threads_draw.total == 0 { th.error } else { th.fg_muted };
            self.text.draw_text_kind(&self.queue, &count, fx + fw - space::MD - cw, fy + 6.0, font_size::XS, tint, FontKind::Ui);
        }
        let tx = fx + 26.0;
        let tw = (fw - 26.0 - cw - space::LG).max(20.0);
        if f.query.is_empty() && !focused {
            self.text.draw_text_kind(&self.queue, "Find in this conversation", tx, fy + 5.0, font_size::SM, th.fg_faint, FontKind::Ui);
        } else if f.query.is_empty() {
            self.text.draw_text_kind(&self.queue, "Find in this conversation", tx + 2.0, fy + 5.0, font_size::SM, th.fg_faint, FontKind::Ui);
            self.draw_field_line(tx, fy + 5.0, tw, 16.0, "", f.field, font_size::SM, FontKind::Ui, th.fg_text, true);
        } else {
            self.draw_field_line(tx, fy + 5.0, tw, 16.0, &f.query, f.field, font_size::SM, FontKind::Ui, th.fg_text, focused);
        }
        self.push_zone(fx, fy, fw, fh, OverlayHit::Threads(ThreadsHit::FindField));
    }

    // ---- History ----

    /// Past conversations in the panel's body: scope, search, rows.
    pub(super) fn draw_threads_history(&mut self, x: f32, y: f32, w: f32, h: f32, chat: &ChatPanel, mouse: Option<(f32, f32)>) {
        let Some(v) = chat.threads_ui.history.as_ref() else { return };
        let th = self.theme;
        self.push_zone(x, y, w, h, OverlayHit::Threads(ThreadsHit::HistoryBody));
        // Title row: back, "History", the scope switch.
        let ty = y + space::MD;
        let s = 24.0;
        self.strip_button(x + space::MD, ty, s, icons::ARROW_LEFT, ThreadsHit::HistoryClose, mouse);
        self.text.draw_text_kind(&self.queue, "History", x + space::MD + s + space::SM, ty + 4.0, font_size::MD, th.fg_text, FontKind::UiBold);
        // Segmented control: This project | All projects.
        let labels = ["This project", "All projects"];
        let widths: Vec<f32> = labels.iter().map(|l| self.text.measure_width(l, font_size::XS, FontKind::UiMedium) + space::LG * 2.0).collect();
        let total_w: f32 = widths.iter().sum::<f32>() + 4.0;
        let mut sx = x + w - space::MD - total_w;
        let sh = 22.0;
        let sy = ty + (s - sh) * 0.5;
        self.quads.push_rrect_border(sx, sy, total_w, sh, quad::all(radius::MD), th.bg_input, th.border, 1.0);
        sx += 2.0;
        for (i, l) in labels.iter().enumerate() {
            let on = v.all == (i == 1);
            let bw = widths[i];
            let hot = inside(mouse, sx, sy, bw, sh);
            if on {
                self.raised(sx, sy + 2.0, bw, sh - 4.0, quad::all(radius::SM), th.bg_active);
            } else if hot {
                self.quads.push_rrect(sx, sy + 2.0, bw, sh - 4.0, quad::all(radius::SM), th.bg_hover);
            }
            let lw = self.text.measure_width(l, font_size::XS, FontKind::UiMedium);
            self.text.draw_text_kind(&self.queue, l, sx + (bw - lw) * 0.5, sy + 4.0, font_size::XS, if on { th.fg_text } else { th.fg_muted }, FontKind::UiMedium);
            self.push_zone(sx, sy, bw, sh, OverlayHit::Threads(ThreadsHit::HistoryScope(i == 1)));
            sx += bw;
        }
        // Search field.
        let fy = ty + s + space::MD;
        let fx = x + space::MD;
        let fw = w - space::MD * 2.0;
        let fh = 28.0;
        self.quads.push_rrect_border(fx, fy, fw, fh, quad::all(radius::MD), th.bg_input, if chat.focused { th.border_focus } else { th.border }, 1.0);
        self.edge_shadow(fx + radius::MD, fy + 1.0, fw - radius::MD * 2.0, 2, 3.0);
        self.draw_icon(icons::SEARCH, fx + 14.0, fy + fh * 0.5, 13.0, th.fg_faint);
        let shown = v.shown();
        let status = if v.loading {
            "Reading…".to_string()
        } else if v.searching {
            format!("{} · searching the text…", shown.len())
        } else if !v.query.trim().is_empty() {
            format!("{} found", shown.len())
        } else {
            format!("{}", v.entries.len())
        };
        let stw = self.text.measure_width(&status, font_size::XS, FontKind::Ui);
        self.text.draw_text_kind(&self.queue, &status, fx + fw - space::MD - stw, fy + 7.0, font_size::XS, th.fg_faint, FontKind::Ui);
        let qx = fx + 28.0;
        let qw = (fw - 28.0 - stw - space::LG).max(20.0);
        if v.query.is_empty() {
            self.text.draw_text_kind(&self.queue, if v.all { "Search every project's conversations" } else { "Search this project's conversations" }, qx + 2.0, fy + 6.0, font_size::SM, th.fg_faint, FontKind::Ui);
        }
        self.draw_field_line(qx, fy + 6.0, qw, 16.0, &v.query, v.field, font_size::SM, FontKind::Ui, th.fg_text, chat.focused);
        self.push_zone(fx, fy, fw, fh, OverlayHit::Threads(ThreadsHit::HistoryField));
        // Rows.
        let top = fy + fh + space::MD;
        self.quads.push_rect(x + 1.0, top - 1.0, w - 1.0, 1.0, th.border);
        let bottom = y + h - space::SM;
        let fit = (((bottom - top) / HIST_ROW).floor() as usize).max(1);
        self.threads_draw.hist_fit = fit;
        if shown.is_empty() {
            let msg = if v.loading {
                "Reading saved conversations…".to_string()
            } else if !v.query.trim().is_empty() {
                if v.searching { format!("Searching for \u{201c}{}\u{201d}…", v.query.trim()) } else { format!("No conversation mentions \u{201c}{}\u{201d}", v.query.trim()) }
            } else if v.all {
                "No saved conversations".to_string()
            } else {
                "No saved conversations for this project yet".to_string()
            };
            // History lists what Claude Code has stored; the conversations
            // open in the strip are not there until it has (one never sent
            // never is): say so rather than seem to have lost them.
            let open = chat.threads_ui.rows.len();
            let sub = (open > 1 && v.query.trim().is_empty() && !v.loading).then(|| format!("The {open} open conversations appear here once Claude Code has saved them"));
            let mw = self.text.measure_width(&msg, font_size::SM, FontKind::Ui);
            self.draw_icon(icons::HISTORY, x + w * 0.5, top + 60.0, 24.0, th.fg_faint);
            self.text.draw_text_kind(&self.queue, &msg, x + (w - mw) * 0.5, top + 84.0, font_size::SM, th.fg_muted, FontKind::Ui);
            if let Some(sub) = sub {
                let sub = self.fit_ui(&sub, font_size::XS, w - space::XL * 2.0);
                let sw = self.text.measure_width(&sub, font_size::XS, FontKind::Ui);
                self.text.draw_text_kind(&self.queue, &sub, x + (w - sw) * 0.5, top + 104.0, font_size::XS, th.fg_faint, FontKind::Ui);
            }
            return;
        }
        let sel = v.sel.min(shown.len() - 1);
        let first = v.scroll.min(shown.len().saturating_sub(1)).max(sel.saturating_sub(fit - 1)).min(sel);
        let now = crate::threads::now_ms();
        let mut ry = top;
        self.text.clip_x = Some((x + space::SM, x + w - space::SM));
        for (row, &k) in shown.iter().enumerate().skip(first).take(fit) {
            let e = &v.entries[k];
            let rx0 = x + space::SM;
            let rw = w - space::SM * 2.0;
            let hot = inside(mouse, rx0, ry, rw, HIST_ROW);
            let is_sel = row == sel;
            if is_sel {
                self.quads.push_rrect(rx0, ry + 2.0, rw, HIST_ROW - 4.0, quad::all(radius::MD), th.bg_active);
            } else if hot {
                self.quads.push_rrect(rx0, ry + 2.0, rw, HIST_ROW - 4.0, quad::all(radius::MD), th.bg_hover);
            }
            let lx = rx0 + space::LG;
            let right = rx0 + rw - space::MD;
            if v.confirm.as_deref() == Some(e.id.as_str()) {
                // Delete? in the row itself.
                let q = "Move this conversation to the Trash?";
                self.text.draw_text_kind(&self.queue, q, lx, ry + 8.0, font_size::SM, th.fg_text, FontKind::UiMedium);
                let t = self.fit_ui(&e.title, font_size::XS, right - lx - 150.0);
                self.text.draw_text_kind(&self.queue, &t, lx, ry + 26.0, font_size::XS, th.fg_faint, FontKind::Ui);
                let bh = 22.0;
                let by = ry + (HIST_ROW - bh) * 0.5;
                let cancel_w = self.text.measure_width("Cancel", font_size::XS, FontKind::UiMedium) + space::LG * 2.0;
                let del_w = self.text.measure_width("Delete", font_size::XS, FontKind::UiMedium) + space::LG * 2.0;
                let cx = right - cancel_w;
                let c_hot = inside(mouse, cx, by, cancel_w, bh);
                self.raised(cx, by, cancel_w, bh, quad::all(radius::SM), if c_hot { th.bg_active } else { th.bg_hover });
                self.text.draw_text_kind(&self.queue, "Cancel", cx + space::LG, by + 4.0, font_size::XS, th.fg_text, FontKind::UiMedium);
                self.push_zone(cx, by, cancel_w, bh, OverlayHit::Threads(ThreadsHit::HistoryCancel));
                let dx = cx - space::SM - del_w;
                let d_hot = inside(mouse, dx, by, del_w, bh);
                self.raised(dx, by, del_w, bh, quad::all(radius::SM), if d_hot { th.error } else { alpha(th.error, 0.75) });
                self.text.draw_text_kind(&self.queue, "Delete", dx + space::LG, by + 4.0, font_size::XS, [1.0, 1.0, 1.0, 1.0], FontKind::UiMedium);
                self.push_zone(dx, by, del_w, bh, OverlayHit::Threads(ThreadsHit::HistoryConfirm(row)));
                ry += HIST_ROW;
                continue;
            }
            // When, at the right; the trash on hover.
            let when = if crate::timeline::day_of(e.modified) == crate::timeline::day_of(now) {
                crate::timeline::fmt_clock(e.modified, false)
            } else {
                format!("{} {}", crate::timeline::fmt_day(e.modified, now), crate::timeline::fmt_clock(e.modified, false))
            };
            let ww = self.text.measure_width(&when, font_size::XS, FontKind::Ui);
            self.text.draw_text_kind(&self.queue, &when, right - ww, ry + 9.0, font_size::XS, th.fg_faint, FontKind::Ui);
            let mut title_right = right - ww - space::MD;
            // Open in the panel now: opening it shows it.
            if v.open.contains(&e.id) {
                let tag = "open";
                let tw = self.text.measure_width(tag, font_size::XS, FontKind::UiMedium) + space::MD * 2.0;
                let tx = title_right - tw;
                self.quads.push_rrect(tx, ry + 7.0, tw, 17.0, quad::all(radius::SM), alpha(th.accent, 0.16));
                self.text.draw_text_kind(&self.queue, tag, tx + space::MD, ry + 9.0, font_size::XS, th.accent, FontKind::UiMedium);
                title_right = tx - space::SM;
            }
            if hot || is_sel {
                let s = 22.0;
                let bx = right - s;
                let by = ry + HIST_ROW - s - 4.0;
                self.strip_button(bx, by, s, icons::TRASH, ThreadsHit::HistoryDelete(row), mouse);
            }
            if v.all {
                let p = self.fit_ui(&e.project, font_size::XS, 120.0);
                let pw = self.text.measure_width(&p, font_size::XS, FontKind::UiMedium) + space::MD * 2.0;
                let px = title_right - pw;
                self.quads.push_rrect(px, ry + 7.0, pw, 17.0, quad::all(radius::SM), th.bg_hover);
                self.text.draw_text_kind(&self.queue, &p, px + space::MD, ry + 9.0, font_size::XS, th.fg_muted, FontKind::UiMedium);
                title_right = px - space::SM;
            }
            let title = self.threads_fit(&e.title, font_size::SM, FontKind::UiMedium, (title_right - lx).max(20.0));
            self.text.draw_text_kind(&self.queue, &title, lx, ry + 7.0, font_size::SM, th.fg_text, FontKind::UiMedium);
            // Second line: the first prompt (or where the text matched).
            let second = if v.text_only(e) {
                format!("mentions \u{201c}{}\u{201d} \u{b7} {}", v.query.trim(), e.first)
            } else if e.first.is_empty() || e.first == e.title {
                format!("{} KB", (e.size / 1024).max(1))
            } else {
                e.first.clone()
            };
            let sec = self.fit_ui(&second, font_size::XS, (right - 30.0 - lx).max(20.0));
            self.text.draw_text_kind(&self.queue, &sec, lx, ry + 26.0, font_size::XS, if v.text_only(e) { th.accent } else { th.fg_faint }, FontKind::Ui);
            let zone_w = if hot || is_sel { rw - 34.0 } else { rw };
            self.push_zone(rx0, ry, zone_w, HIST_ROW, OverlayHit::Threads(ThreadsHit::HistoryOpen(row)));
            ry += HIST_ROW;
        }
        self.text.clip_x = None;
        if shown.len() > fit {
            let more = format!("{}–{} of {}  ·  ↑ ↓ to move, Enter opens, ⌘⌫ deletes", first + 1, (first + fit).min(shown.len()), shown.len());
            let mw = self.text.measure_width(&more, font_size::XS, FontKind::Ui);
            self.text.draw_text_kind(&self.queue, &more, x + (w - mw) * 0.5, y + h - 18.0, font_size::XS, th.fg_faint, FontKind::Ui);
        }
    }

    // ---- status bar ----

    /// "● 2 working  ● 1 waiting" while conversations need watching and the
    /// panel does not show them. Returns the x after it.
    pub(super) fn draw_threads_chip(&mut self, lx: f32, sb_y: f32, text_y: f32, cy: f32, mouse: Option<(f32, f32)>) -> f32 {
        let Some((working, waiting)) = self.threads_draw.chip else { return lx };
        let th = self.theme;
        let parts_for = |short: bool| -> Vec<(String, [f32; 4])> {
            let mut parts = Vec::new();
            if waiting > 0 {
                parts.push((if short { waiting.to_string() } else { format!("{waiting} waiting") }, th.warning));
            }
            if working > 0 {
                parts.push((if short { working.to_string() } else { format!("{working} working") }, th.accent));
            }
            parts
        };
        let width_of = |me: &mut Self, parts: &[(String, [f32; 4])]| -> f32 {
            let mut w = 16.0 + space::XS;
            for (t, _) in parts {
                w += 10.0 + me.text.measure_width(t, font_size::SM, FontKind::Ui) + space::MD;
            }
            w
        };
        // A narrow window keeps the numbers only, clear of the right-hand
        // items (language, server, memory).
        let mut parts = parts_for(false);
        let mut w = width_of(self, &parts);
        if lx + w > self.lw() * 0.6 {
            parts = parts_for(true);
            w = width_of(self, &parts);
        }
        if hot_tip(mouse, lx, sb_y, w) {
            self.late_tip = Some((lx, sb_y - 4.0, format!("**Claude** \u{2014} {waiting} waiting for you, {working} working; click to show")));
        }
        let seg_x = lx - space::XS;
        let seg_w = w + space::XS;
        if mouse.is_some_and(|(mx, my)| my >= sb_y && mx >= seg_x && mx < seg_x + seg_w) {
            self.quads.push_rect(seg_x, sb_y + 1.0, seg_w, STATUS_BAR_H - 1.0, th.bg_hover);
        }
        self.draw_icon(icons::SPARKLE, lx + 7.0, cy, 13.0, th.fg_muted);
        let mut x = lx + 16.0 + space::XS;
        for (t, c) in parts {
            self.quads.push_circle(x + 3.5, cy, 3.5, c);
            x += 10.0;
            self.text.draw_text_kind(&self.queue, &t, x, text_y, font_size::SM, th.fg_status_text, FontKind::Ui);
            x += self.text.measure_width(&t, font_size::SM, FontKind::Ui) + space::MD;
        }
        self.push_zone(seg_x, sb_y, seg_w, STATUS_BAR_H, OverlayHit::Threads(ThreadsHit::Chip));
        lx + seg_w + 10.0
    }
}
