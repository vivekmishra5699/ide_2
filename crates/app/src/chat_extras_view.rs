//! Drawing for the Claude panel's extras (`chat_extras.rs`): question forms
//! and the failed-turn card in the transcript, and the edited-files bar and
//! message queue above the prompt. (A child module of `renderer`, so it can
//! use the renderer's pipelines and helpers directly.)

use super::*;
use crate::chat_extras::{ChatHit, FailKind, FormState, QuestionForm};

const ROW: f32 = CHAT_LINE_H;
/// Rows of the bars above the prompt.
const BAR_HEAD: f32 = 26.0;
const BAR_ROW: f32 = 24.0;
const QUEUE_ROW: f32 = 26.0;
const MAX_FILE_ROWS: usize = 6;
const MAX_QUEUE_ROWS: usize = 4;
/// Codicons: edit (pencil).
const ICON_EDIT: icons::Icon = icons::Icon(icons::FILE.0, '\u{ea73}');

/// One transcript row of a question form or the failure card.
pub(super) enum XRow {
    /// Card heading. `tint`: 0 accent, 1 error, 2 success, 3 faint.
    Head { text: String, tint: u8 },
    /// A line of a question, with its short header as a chip on the first.
    QText { text: String, chip: Option<String> },
    /// `kind`: 0 prose, 1 muted, 2 faint, 3 an answer.
    Text { text: String, kind: u8 },
    /// Option `o` of question `q`; `part` 0 draws the button over `rows`
    /// rows, later parts only hold the space.
    Opt { q: usize, o: usize, part: u8, rows: u8, desc: Vec<String> },
    /// The "Other" answer of question `q`.
    Other { q: usize },
    /// Submit / Skip (two rows: part 0 draws).
    Buttons { part: u8 },
    /// Retry / Compact under a failed turn (two rows).
    FailButtons { part: u8 },
}

fn inside(mouse: Option<(f32, f32)>, x: f32, y: f32, w: f32, h: f32) -> bool {
    mouse.is_some_and(|(mx, my)| mx >= x && mx < x + w && my >= y && my < y + h)
}

fn alpha(mut c: [f32; 4], a: f32) -> [f32; 4] {
    c[3] = a;
    c
}

impl Renderer {
    // ---- transcript rows ----

    /// Rows of the question form at transcript entry `mi`.
    pub(super) fn chat_form_rows(&mut self, rows: &mut Vec<ChatRow>, mi: usize, form: &QuestionForm, prose_w: f32, adv: &[f32; 128]) {
        let push = |rows: &mut Vec<ChatRow>, row: XRow| rows.push(ChatRow::Extra { group: mi, row, alert: false });
        rows.push(ChatRow::Gap);
        let n = form.questions.len();
        match form.state {
            FormState::Pending => {
                let head = if n == 1 { "Claude has a question".to_string() } else { format!("Claude has {n} questions") };
                push(rows, XRow::Head { text: head, tint: 0 });
                for (q, question) in form.questions.iter().enumerate() {
                    if q > 0 {
                        push(rows, XRow::Text { text: String::new(), kind: 2 });
                    }
                    let chip = Some(question.header.clone()).filter(|h| !h.is_empty());
                    let chip_w = chip.as_ref().map(|c| c.chars().count() as f32 * 7.0 + 18.0).unwrap_or(0.0);
                    for (i, l) in wrap_px_max(&question.question, prose_w - 28.0 - chip_w, adv, 6).into_iter().enumerate() {
                        push(rows, XRow::QText { text: l, chip: if i == 0 { chip.clone() } else { None } });
                    }
                    push(rows, XRow::Text { text: if question.multi { "Pick any that apply".into() } else { "Pick one".into() }, kind: 2 });
                    for (o, (_, desc)) in question.options.iter().enumerate() {
                        // The description wraps (up to three lines) under the label.
                        let lines = if desc.trim().is_empty() { Vec::new() } else { wrap_px_max(desc.trim(), prose_w - 64.0, adv, 3) };
                        let tall = 1 + lines.len() as u8;
                        push(rows, XRow::Opt { q, o, part: 0, rows: tall, desc: lines });
                        for part in 1..tall {
                            push(rows, XRow::Opt { q, o, part, rows: tall, desc: Vec::new() });
                        }
                    }
                    push(rows, XRow::Other { q });
                }
                push(rows, XRow::Buttons { part: 0 });
                push(rows, XRow::Buttons { part: 1 });
            }
            state => {
                let (text, tint) = match state {
                    FormState::Answered => ("You answered", 2),
                    FormState::Skipped => ("Question skipped — Claude was told you declined", 3),
                    _ => ("Question expired — the turn ended before an answer", 3),
                };
                push(rows, XRow::Head { text: text.to_string(), tint });
                for (question, answer) in form.summary() {
                    for l in wrap_px_max(&question, prose_w - 28.0, adv, 4) {
                        push(rows, XRow::Text { text: l, kind: 1 });
                    }
                    if state == FormState::Answered {
                        for l in wrap_px_max(&format!("→ {answer}"), prose_w - 28.0, adv, 4) {
                            push(rows, XRow::Text { text: l, kind: 3 });
                        }
                    }
                }
            }
        }
    }

    /// Rows of the failure card that replaces the "✗ …" line `mi`.
    pub(super) fn chat_fail_rows(&mut self, rows: &mut Vec<ChatRow>, mi: usize, chat: &ChatPanel, prose_w: f32, adv: &[f32; 128]) {
        let Some(f) = chat.extra.failure.as_ref() else { return };
        let push = |rows: &mut Vec<ChatRow>, row: XRow| rows.push(ChatRow::Extra { group: mi, row, alert: true });
        let (title, advice) = crate::chat_extras::fail_text(f.kind);
        rows.push(ChatRow::Gap);
        push(rows, XRow::Head { text: title.to_string(), tint: 1 });
        for l in wrap_px_max(advice, prose_w - 28.0, adv, 4) {
            push(rows, XRow::Text { text: l, kind: 1 });
        }
        let detail = crate::chat_extras::failure_detail(f);
        if !detail.trim().is_empty() {
            for l in wrap_px_max(detail.trim(), prose_w - 28.0, adv, 3) {
                push(rows, XRow::Text { text: l, kind: 2 });
            }
        }
        push(rows, XRow::FailButtons { part: 0 });
        push(rows, XRow::FailButtons { part: 1 });
    }

    /// Draw one row of a form / failure card at `ry`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_chat_xrow(&mut self, group: usize, row: &XRow, ry: f32, card_x: f32, card_w: f32, chat: &ChatPanel, mouse: Option<(f32, f32)>) {
        let th = self.theme;
        let lx = card_x + space::LG;
        let right = card_x + card_w - space::LG;
        let form = chat.extra.forms.get(&group);
        let pending = form.is_some_and(|f| f.state == FormState::Pending);
        match row {
            XRow::Head { text, tint } => {
                let (icon, color) = match tint {
                    1 => (icons::ALERT_TRIANGLE, th.error),
                    2 => (icons::CHECK, th.git_added),
                    3 => (icons::INFO, th.fg_faint),
                    _ => (icons::MESSAGE, th.accent),
                };
                self.draw_icon(icon, lx + 6.0, ry + ROW * 0.5 - 1.0, 13.0, color);
                let shown = self.fit_ui(text, CHAT_TEXT_SIZE, right - lx - 20.0);
                self.text.draw_text_kind(&self.queue, &shown, lx + 18.0, ry, CHAT_TEXT_SIZE, if *tint == 3 { th.fg_muted } else { color }, FontKind::UiBold);
            }
            XRow::QText { text, chip } => {
                let mut tx = lx;
                if let Some(c) = chip {
                    let cw = self.text.measure_width(c, font_size::XS, FontKind::UiMedium) + space::MD * 2.0;
                    self.quads.push_rrect(tx, ry + 1.0, cw, ROW - 3.0, quad::all(radius::SM), th.accent_soft);
                    self.text.draw_text_kind(&self.queue, c, tx + space::MD, ry + 3.0, font_size::XS, th.accent, FontKind::UiMedium);
                    tx += cw + space::SM;
                }
                self.text.draw_text_kind(&self.queue, text, tx, ry, CHAT_TEXT_SIZE, th.fg_text, FontKind::UiMedium);
            }
            XRow::Text { text, kind } => {
                if text.is_empty() {
                    return;
                }
                let (color, size, font) = match kind {
                    0 => (th.fg_text, CHAT_TEXT_SIZE, FontKind::Ui),
                    1 => (th.fg_muted, CHAT_TEXT_SIZE, FontKind::Ui),
                    3 => (th.fg_text, CHAT_TEXT_SIZE, FontKind::UiMedium),
                    _ => (th.fg_faint, font_size::SM, FontKind::Ui),
                };
                self.text.draw_text_kind(&self.queue, text, lx + if *kind == 3 { 8.0 } else { 0.0 }, ry + if *kind == 2 { 1.0 } else { 0.0 }, size, color, font);
            }
            XRow::Opt { q, o, part, rows, desc } => {
                if *part != 0 {
                    return;
                }
                let Some(form) = form else { return };
                let Some(question) = form.questions.get(*q) else { return };
                let Some((label, _)) = question.options.get(*o) else { return };
                let picked = form.picked[*q].contains(o);
                let (bx, by, bw, bh) = (lx, ry - 1.0, right - lx, *rows as f32 * ROW - 3.0);
                let hot = pending && inside(mouse, bx, by, bw, bh);
                let (fill, border) = if picked {
                    (alpha(th.accent, 0.16), th.accent)
                } else if hot {
                    (th.bg_hover, th.border_strong)
                } else {
                    (th.bg_input, th.border)
                };
                self.quads.push_rrect_border(bx, by, bw, bh, quad::all(radius::MD), fill, border, 1.0);
                if !picked {
                    self.quads.push_rect(bx + radius::MD, by + 1.0, bw - radius::MD * 2.0, 1.0, th.highlight());
                }
                // Radio / check box.
                let (cx, cy) = (bx + 14.0, by + 10.0);
                self.draw_choice_mark(cx, cy, question.multi, picked);
                let tx = bx + 28.0;
                let label_s = self.fit_ui(label, CHAT_TEXT_SIZE, bx + bw - tx - space::MD);
                self.text.draw_text_kind(&self.queue, &label_s, tx, by + 2.0, CHAT_TEXT_SIZE, th.fg_text, FontKind::UiMedium);
                for (i, line) in desc.iter().enumerate() {
                    let d = self.fit_ui(line, font_size::SM, bx + bw - tx - space::MD);
                    self.text.draw_text_kind(&self.queue, &d, tx, by + ROW * (i + 1) as f32 + 1.0, font_size::SM, th.fg_muted, FontKind::Ui);
                }
                if pending {
                    self.push_zone(bx, by, bw, bh, OverlayHit::ChatX(ChatHit::FormPick(group, *q, *o)));
                }
            }
            XRow::Other { q } => {
                let Some(form) = form else { return };
                let on = form.other_on.get(*q).copied().unwrap_or(false);
                let multi = form.questions.get(*q).is_some_and(|x| x.multi);
                let focused = chat.focused && pending && form.focus == Some(*q);
                let text = form.other.get(*q).cloned().unwrap_or_default();
                let (bx, by, bw, bh) = (lx, ry - 1.0, right - lx, ROW - 3.0 + 4.0);
                let hot = pending && inside(mouse, bx, by, bw, bh);
                let border = if focused { th.border_focus } else if on { th.accent } else if hot { th.border_strong } else { th.border };
                self.quads.push_rrect_border(bx, by, bw, bh, quad::all(radius::MD), if on { alpha(th.accent, 0.10) } else { th.bg_input }, border, 1.0);
                self.draw_choice_mark(bx + 14.0, by + bh * 0.5, multi, on);
                let tx = bx + 28.0;
                let lab = "Other:";
                self.text.draw_text_kind(&self.queue, lab, tx, by + 3.0, font_size::SM, th.fg_muted, FontKind::UiMedium);
                let fx = tx + self.text.measure_width(lab, font_size::SM, FontKind::UiMedium) + space::SM;
                if text.is_empty() && !focused {
                    self.text.draw_text_kind(&self.queue, "type your own answer", fx, by + 3.0, font_size::SM, th.fg_faint, FontKind::Ui);
                } else {
                    let shown = self.fit_ui(&text, font_size::SM, bx + bw - fx - space::MD);
                    self.text.draw_text_kind(&self.queue, &shown, fx, by + 3.0, font_size::SM, th.fg_text, FontKind::Ui);
                    if focused {
                        let mut st = form.field;
                        st.clamp(&text);
                        let before: String = text[..st.cursor.min(text.len())].to_string();
                        let cx = fx + self.text.measure_width(&before, font_size::SM, FontKind::Ui).min(bx + bw - fx - space::MD);
                        self.quads.push_rect(cx, by + 3.0, CURSOR_W, bh - 6.0, th.cursor);
                        self.ime_caret = Some((cx, by + 3.0, bh - 6.0));
                    }
                }
                if pending {
                    self.push_zone(bx, by, bw, bh, OverlayHit::ChatX(ChatHit::FormOther(group, *q)));
                }
            }
            XRow::Buttons { part } => {
                if *part != 0 {
                    return;
                }
                let Some(form) = form else { return };
                let ready = form.complete();
                let (by, bh) = (ry + 2.0, ROW * 2.0 - 8.0);
                let mut bx = lx;
                for (label, hit, primary) in [("Submit answers", ChatHit::FormSubmit(group), true), ("Skip", ChatHit::FormSkip(group), false)] {
                    let w = self.text.measure_width(label, font_size::SM, FontKind::UiMedium) + space::XL;
                    let hot = inside(mouse, bx, by, w, bh);
                    let fill = match (primary, ready) {
                        (true, true) => if hot { th.border_focus } else { th.accent },
                        (true, false) => th.bg_hover,
                        _ => if hot { th.bg_active } else { th.bg_hover },
                    };
                    self.raised(bx, by, w, bh, quad::all(radius::MD), fill);
                    let tc = match (primary, ready) {
                        (true, true) => [1.0, 1.0, 1.0, 1.0],
                        (true, false) => th.fg_faint,
                        _ => th.fg_text,
                    };
                    self.text.draw_text_kind(&self.queue, label, bx + space::XL * 0.5, by + (bh - 15.0) * 0.5, font_size::SM, tc, FontKind::UiMedium);
                    self.push_zone(bx, by, w, bh, OverlayHit::ChatX(hit));
                    bx += w + space::SM;
                }
                if !ready {
                    self.text.draw_text_kind(&self.queue, "Answer each question to submit", bx + space::XS, by + (bh - 14.0) * 0.5, font_size::XS, th.fg_faint, FontKind::Ui);
                }
            }
            XRow::FailButtons { part } => {
                if *part != 0 {
                    return;
                }
                let kind = chat.extra.failure.as_ref().map(|f| f.kind);
                let (by, bh) = (ry + 2.0, ROW * 2.0 - 8.0);
                let mut bx = lx;
                let mut buttons = vec![("Retry", ChatHit::Retry, kind != Some(FailKind::ContextFull))];
                if kind == Some(FailKind::ContextFull) {
                    buttons.insert(0, ("Compact", ChatHit::Compact, true));
                }
                for (label, hit, primary) in buttons {
                    let w = self.text.measure_width(label, font_size::SM, FontKind::UiMedium) + space::XL + 16.0;
                    let hot = inside(mouse, bx, by, w, bh);
                    let fill = if primary { if hot { th.border_focus } else { th.accent } } else if hot { th.bg_active } else { th.bg_hover };
                    self.raised(bx, by, w, bh, quad::all(radius::MD), fill);
                    let tc = if primary { [1.0, 1.0, 1.0, 1.0] } else { th.fg_text };
                    let icon = if hit == ChatHit::Retry { icons::REFRESH } else { icons::COLLAPSE_ALL };
                    self.draw_icon(icon, bx + space::MD + 6.0, by + bh * 0.5, 12.0, tc);
                    self.text.draw_text_kind(&self.queue, label, bx + space::MD + 16.0, by + (bh - 15.0) * 0.5, font_size::SM, tc, FontKind::UiMedium);
                    self.push_zone(bx, by, w, bh, OverlayHit::ChatX(hit));
                    bx += w + space::SM;
                }
            }
        }
    }

    /// A radio button (one answer) or a check box (several), centred on
    /// (`cx`, `cy`).
    fn draw_choice_mark(&mut self, cx: f32, cy: f32, multi: bool, on: bool) {
        let th = self.theme;
        if multi {
            let s = 12.0;
            if on {
                self.quads.push_rrect(cx - s * 0.5, cy - s * 0.5, s, s, quad::all(3.0), th.accent);
                self.draw_icon(icons::CHECK, cx, cy, 11.0, [1.0, 1.0, 1.0, 1.0]);
            } else {
                self.quads.push_rrect_border(cx - s * 0.5, cy - s * 0.5, s, s, quad::all(3.0), th.bg_input, th.fg_faint, 1.0);
            }
        } else {
            self.quads.push_circle(cx, cy, 6.5, if on { th.accent } else { th.fg_faint });
            self.quads.push_circle(cx, cy, 5.5, th.bg_input);
            if on {
                self.quads.push_circle(cx, cy, 3.5, th.accent);
            }
        }
    }

    // ---- above the prompt ----

    /// Height of the edited-files bar and the queue (with their gaps).
    pub(super) fn chat_bars_height(&self, chat: &ChatPanel) -> f32 {
        let mut h = 0.0;
        let files = chat.extra.edits.files.len();
        if files > 0 {
            h += BAR_HEAD + 2.0;
            if !chat.extra.edits.collapsed {
                h += files.min(MAX_FILE_ROWS) as f32 * BAR_ROW + if files > MAX_FILE_ROWS { BAR_ROW } else { 0.0 } + space::XS;
            }
            h += space::SM;
        }
        let queued = chat.extra.queue.len();
        if queued > 0 {
            h += 20.0 + queued.min(MAX_QUEUE_ROWS) as f32 * (QUEUE_ROW + 2.0) + if queued > MAX_QUEUE_ROWS { 18.0 } else { 0.0 } + space::SM;
        }
        h
    }

    /// Draw the edited-files bar, then the queue, from `y` down.
    pub(super) fn draw_chat_bars(&mut self, x: f32, y: f32, w: f32, chat: &ChatPanel, mouse: Option<(f32, f32)>) {
        let mut y = y;
        if !chat.extra.edits.files.is_empty() {
            y = self.draw_edits_bar(x, y, w, chat, mouse) + space::SM;
        }
        if !chat.extra.queue.is_empty() {
            self.draw_queue(x, y, w, chat, mouse);
        }
    }

    fn small_button(&mut self, x: f32, y: f32, h: f32, label: &str, hit: ChatHit, mouse: Option<(f32, f32)>, tint: Option<[f32; 4]>) -> f32 {
        let th = self.theme;
        let w = self.text.measure_width(label, font_size::XS, FontKind::UiMedium) + space::LG;
        let hot = inside(mouse, x, y, w, h);
        self.raised(x, y, w, h, quad::all(radius::SM), if hot { th.bg_active } else { th.bg_hover });
        self.text.draw_text_kind(&self.queue, label, x + space::LG * 0.5, y + (h - 13.0) * 0.5, font_size::XS, tint.unwrap_or(th.fg_text), FontKind::UiMedium);
        self.push_zone(x, y, w, h, OverlayHit::ChatX(hit));
        w
    }

    fn icon_button(&mut self, x: f32, y: f32, s: f32, icon: icons::Icon, hit: ChatHit, mouse: Option<(f32, f32)>, color: [f32; 4]) {
        let th = self.theme;
        let hot = inside(mouse, x, y, s, s);
        if hot {
            self.quads.push_rrect(x, y, s, s, quad::all(radius::SM), th.bg_active);
        }
        self.draw_icon(icon, x + s * 0.5, y + s * 0.5, 14.0, if hot { th.fg_text } else { color });
        self.push_zone(x, y, s, s, OverlayHit::ChatX(hit));
    }

    /// "N files changed  +a −r   [Reject all] [Keep all]" and a row per
    /// file. Returns the bottom edge.
    fn draw_edits_bar(&mut self, x: f32, y: f32, w: f32, chat: &ChatPanel, mouse: Option<(f32, f32)>) -> f32 {
        let th = self.theme;
        let files = &chat.extra.edits.files;
        let collapsed = chat.extra.edits.collapsed;
        let shown = if collapsed { 0 } else { files.len().min(MAX_FILE_ROWS) };
        let more = !collapsed && files.len() > MAX_FILE_ROWS;
        let h = BAR_HEAD + 2.0 + if collapsed { 0.0 } else { shown as f32 * BAR_ROW + if more { BAR_ROW } else { 0.0 } + space::XS };
        self.quads.push_shadow(x, y + 3.0, w, h, quad::all(radius::MD), 12.0, -3.0, th.shadow);
        self.quads.push_rrect_border(x, y, w, h, quad::all(radius::MD), th.bg_code_block, th.border, 1.0);
        self.quads.push_rect(x + radius::MD, y + 1.0, w - radius::MD * 2.0, 1.0, th.highlight());
        // Header.
        let hy = y + 1.0;
        let head_hot = inside(mouse, x, hy, w * 0.5, BAR_HEAD);
        self.draw_icon(if collapsed { icons::CHEVRON_RIGHT } else { icons::CHEVRON_DOWN }, x + space::LG, hy + BAR_HEAD * 0.5, 10.0, if head_hot { th.fg_text } else { th.fg_muted });
        let n = files.len();
        let title = format!("{n} file{} changed", if n == 1 { "" } else { "s" });
        let tx = x + space::LG + 12.0;
        self.text.draw_text_kind(&self.queue, &title, tx, hy + 6.0, font_size::SM, th.fg_text, FontKind::UiMedium);
        let mut cx = tx + self.text.measure_width(&title, font_size::SM, FontKind::UiMedium) + space::MD;
        let (a, r): (u32, u32) = files.iter().fold((0, 0), |(a, r), f| (a + f.added, r + f.removed));
        let plus = format!("+{a}");
        self.text.draw_text_kind(&self.queue, &plus, cx, hy + 7.0, font_size::XS, th.git_added, FontKind::UiMedium);
        cx += self.text.measure_width(&plus, font_size::XS, FontKind::UiMedium) + space::XS;
        self.text.draw_text_kind(&self.queue, &format!("−{r}"), cx, hy + 7.0, font_size::XS, th.git_deleted, FontKind::UiMedium);
        // Toggle zone over the left part of the header, buttons on the right.
        let bh = 20.0;
        let by = hy + (BAR_HEAD - bh) * 0.5;
        let keep_w = self.text.measure_width("Keep all", font_size::XS, FontKind::UiMedium) + space::LG;
        let rej_w = self.text.measure_width("Reject all", font_size::XS, FontKind::UiMedium) + space::LG;
        let mut bx = x + w - space::SM - keep_w;
        self.push_zone(x, hy, (bx - rej_w - space::XS) - x, BAR_HEAD, OverlayHit::ChatX(ChatHit::EditsToggle));
        self.small_button(bx, by, bh, "Keep all", ChatHit::EditsKeepAll, mouse, Some(th.git_added));
        bx -= rej_w + space::XS;
        self.small_button(bx, by, bh, "Reject all", ChatHit::EditsRejectAll, mouse, Some(th.error));
        let mut ry = hy + BAR_HEAD;
        if collapsed {
            return y + h;
        }
        self.quads.push_rect(x + 1.0, ry, w - 2.0, 1.0, th.border);
        ry += space::XS * 0.5;
        for (i, f) in files.iter().take(shown).enumerate() {
            let row_hot = inside(mouse, x, ry, w, BAR_ROW);
            if row_hot {
                self.quads.push_rect(x + 1.0, ry, w - 2.0, BAR_ROW, th.bg_hover);
            }
            let name = f.rel.rsplit('/').next().unwrap_or(&f.rel).to_string();
            let dir = f.rel.rsplit_once('/').map(|(d, _)| d.to_string()).unwrap_or_default();
            self.draw_file_icon(&name, x + space::LG + 6.0, ry + BAR_ROW * 0.5, None);
            // Right side first: buttons, then the counts, so the name gets
            // what is left.
            let s = 20.0;
            let mut rx = x + w - space::SM - s;
            let iy = ry + (BAR_ROW - s) * 0.5;
            self.icon_button(rx, iy, s, icons::DISCARD, ChatHit::EditsReject(i), mouse, th.fg_muted);
            rx -= s + 2.0;
            self.icon_button(rx, iy, s, icons::CHECK, ChatHit::EditsKeep(i), mouse, th.fg_muted);
            rx -= s + 2.0;
            self.icon_button(rx, iy, s, icons::DIFF, ChatHit::EditsOpen(i), mouse, th.fg_muted);
            rx -= space::SM;
            let moved = f.moved_to.as_ref().map(|to| format!("renamed → {}", to.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()));
            let counts = if let Some(m) = &moved { m.clone() } else if f.unknown { "no earlier copy".to_string() } else if f.created { format!("new +{}", f.added) } else { format!("+{} −{}", f.added, f.removed) };
            let cw = self.text.measure_width(&counts, font_size::XS, FontKind::Ui);
            if moved.is_some() {
                self.text.draw_text_kind(&self.queue, &counts, rx - cw, ry + 5.0, font_size::XS, th.warning, FontKind::Ui);
            } else if f.unknown || f.created {
                self.text.draw_text_kind(&self.queue, &counts, rx - cw, ry + 5.0, font_size::XS, if f.unknown { th.warning } else { th.git_added }, FontKind::Ui);
            } else {
                let p = format!("+{}", f.added);
                let pw = self.text.measure_width(&p, font_size::XS, FontKind::Ui);
                self.text.draw_text_kind(&self.queue, &p, rx - cw, ry + 5.0, font_size::XS, th.git_added, FontKind::Ui);
                let sp = self.text.measure_width(" ", font_size::XS, FontKind::Ui);
                self.text.draw_text_kind(&self.queue, &format!("−{}", f.removed), rx - cw + pw + sp, ry + 5.0, font_size::XS, th.git_deleted, FontKind::Ui);
            }
            // How far the editor's per-hunk review has got (`agent_review.rs`).
            let cw = match f.review.filter(|r| r.1 > 0 && !f.unknown) {
                Some((n, m)) => {
                    let r = format!("{n} of {m} reviewed ·");
                    let rw = self.text.measure_width(&r, font_size::XS, FontKind::Ui);
                    self.text.draw_text_kind(&self.queue, &r, rx - cw - space::SM - rw, ry + 5.0, font_size::XS, if n > 0 { th.fg_muted } else { th.fg_faint }, FontKind::Ui);
                    cw + space::SM + rw
                }
                None => cw,
            };
            let nx = x + space::LG + 16.0;
            let avail = rx - cw - space::MD - nx;
            let name_s = self.fit_ui(&name, font_size::SM, avail.max(20.0));
            self.text.draw_text_kind(&self.queue, &name_s, nx, ry + 4.0, font_size::SM, th.fg_text, FontKind::Ui);
            let nw = self.text.measure_width(&name_s, font_size::SM, FontKind::Ui);
            if !dir.is_empty() && avail - nw > 40.0 {
                let d = self.fit_ui(&dir, font_size::XS, avail - nw - space::SM);
                self.text.draw_text_kind(&self.queue, &d, nx + nw + space::SM, ry + 5.0, font_size::XS, th.fg_faint, FontKind::Ui);
            }
            // The name opens the diff.
            self.push_zone(nx, ry, (rx - cw - space::MD - nx).max(10.0), BAR_ROW, OverlayHit::ChatX(ChatHit::EditsOpen(i)));
            ry += BAR_ROW;
        }
        if more {
            let t = format!("… and {} more (Keep all / Reject all include them)", files.len() - shown);
            self.text.draw_text_kind(&self.queue, &t, x + space::LG + 16.0, ry + 5.0, font_size::XS, th.fg_faint, FontKind::Ui);
        }
        y + h
    }

    /// The queued messages: a caption, then one row each with Edit, Send
    /// now and Remove.
    fn draw_queue(&mut self, x: f32, y: f32, w: f32, chat: &ChatPanel, mouse: Option<(f32, f32)>) {
        let th = self.theme;
        let q = &chat.extra.queue;
        let caption = if chat.extra.held {
            format!("{} queued from last time · Send now starts them", q.len())
        } else if chat.streaming {
            format!("{} queued · sent in order when Claude finishes", q.len())
        } else if chat.stopping {
            format!("{} queued · waiting for the stopped turn to end", q.len())
        } else {
            format!("{} queued · paused after Stop — Send now, or send a message to continue", q.len())
        };
        let cap = self.fit_ui(&caption, font_size::XS, w - space::MD);
        self.draw_icon(icons::LIST, x + 8.0, y + 9.0, 12.0, th.fg_faint);
        self.text.draw_text_kind(&self.queue, &cap, x + 20.0, y + 2.0, font_size::XS, th.fg_faint, FontKind::Ui);
        let mut ry = y + 20.0;
        for (i, item) in q.iter().enumerate().take(MAX_QUEUE_ROWS) {
            let editing = chat.extra.editing == Some(i);
            let hot = inside(mouse, x, ry, w, QUEUE_ROW);
            let fill = if editing { alpha(th.accent, 0.12) } else if hot { th.bg_hover } else { th.bg_input };
            self.quads.push_rrect_border(x, ry, w, QUEUE_ROW, quad::all(radius::MD), fill, if editing { th.accent } else { th.border }, 1.0);
            self.quads.push_rect(x + radius::MD, ry + 1.0, w - radius::MD * 2.0, 1.0, th.highlight());
            // Number badge.
            let badge = format!("{}", i + 1);
            self.quads.push_circle(x + 13.0, ry + QUEUE_ROW * 0.5, 8.0, th.bg_active);
            let bw = self.text.measure_width(&badge, font_size::XS, FontKind::UiMedium);
            self.text.draw_text_kind(&self.queue, &badge, x + 13.0 - bw * 0.5, ry + 6.0, font_size::XS, th.fg_muted, FontKind::UiMedium);
            // Buttons from the right: remove, send now, edit.
            let s = 20.0;
            let by = ry + (QUEUE_ROW - s) * 0.5;
            let mut rx = x + w - space::XS - s;
            self.icon_button(rx, by, s, icons::X, ChatHit::QueueRemove(i), mouse, th.fg_muted);
            let send_w = self.text.measure_width("Send now", font_size::XS, FontKind::UiMedium) + space::LG;
            rx -= send_w + space::XS;
            if !editing {
                self.small_button(rx, by, s, "Send now", ChatHit::QueueSendNow(i), mouse, Some(th.accent));
            }
            rx -= s + space::XS;
            self.icon_button(rx, by, s, ICON_EDIT, ChatHit::QueueEdit(i), mouse, if editing { th.accent } else { th.fg_muted });
            // The text, one line; attachments as a count.
            let mut text = item.text.replace('\n', " ⏎ ");
            if !item.images.is_empty() {
                text.push_str(&format!("  ▣ {}", item.images.len()));
            }
            if !item.elements.is_empty() {
                text.push_str(&format!("  ⌖ {}", item.elements.len()));
            }
            let tx = x + 27.0;
            let label = if editing { "editing in the prompt — Enter saves, Esc cancels".to_string() } else { text };
            let shown = self.fit_ui(&label, font_size::SM, rx - space::SM - tx);
            self.text.draw_text_kind(&self.queue, &shown, tx, ry + 6.0, font_size::SM, if editing { th.accent } else { th.fg_text }, FontKind::Ui);
            ry += QUEUE_ROW + 2.0;
        }
        if q.len() > MAX_QUEUE_ROWS {
            self.text.draw_text_kind(&self.queue, &format!("+ {} more", q.len() - MAX_QUEUE_ROWS), x + 27.0, ry + 1.0, font_size::XS, th.fg_faint, FontKind::Ui);
        }
    }
}
