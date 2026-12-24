//! Drawing for `lsp_ui.rs`: problems at the end of their line, the hover
//! with the problems under the pointer, the problem at the caret and the
//! language button in the status bar, the symbol under the caret
//! highlighted.

use super::*;
use crate::lsp::Diagnostic;
use crate::lsp_ui::{self, LspHit, LspView};

/// What this frame drew, for stickiness and `dump`.
#[derive(Default)]
pub(crate) struct LspDrawn {
    /// The hover's box, and the word it is about.
    hover: Option<([f32; 4], [f32; 4])>,
    /// Inline problems drawn: `(line, text)`.
    inline: Vec<(u32, String)>,
    /// The status bar's problem text.
    status: Option<String>,
}

/// Room for the copy and "Fix with Claude" buttons on a problem's first row.
const COPY_W: f32 = 44.0;
const ICON_W: f32 = 18.0;

impl Renderer {
    pub(super) fn lsp_begin_frame(&mut self) {
        self.lsp.hover = None;
        self.lsp.inline.clear();
        self.lsp.status = None;
    }

    /// The pane cache (`pane_cache.rs`): inline problems listed so far this
    /// frame, those listed since `n`, and listing kept ones again.
    pub(super) fn lsp_inline_len(&self) -> usize {
        self.lsp.inline.len()
    }

    pub(super) fn lsp_inline_since(&self, n: usize) -> Vec<(u32, String)> {
        self.lsp.inline[n.min(self.lsp.inline.len())..].to_vec()
    }

    pub(super) fn lsp_inline_extend(&mut self, v: &[(u32, String)]) {
        self.lsp.inline.extend_from_slice(v);
    }

    /// Whether `(x, y)` is on the hover drawn last frame or the word it is
    /// about (with the gap between them).
    pub fn hover_contains(&self, x: f32, y: f32) -> bool {
        let inside = |r: &[f32; 4], pad: f32| x >= r[0] - pad && x < r[0] + r[2] + pad && y >= r[1] - pad && y < r[1] + r[3] + pad;
        self.lsp.hover.is_some_and(|(b, a)| inside(&b, 4.0) || inside(&a, 3.0))
    }

    /// For `dump`: the inline problems and the status bar's.
    pub fn lsp_drawn(&self) -> (Vec<(u32, String)>, Option<String>) {
        (self.lsp.inline.iter().map(|(l, t)| (l + 1, t.clone())).collect(), self.lsp.status.clone())
    }

    /// The language of a file changed: highlight it again from scratch.
    pub fn invalidate_highlights(&mut self) {
        self.hl_cache = None;
        self.hl_alt.clear();
        for (_, c) in &mut self.syntax_pool {
            *c = None;
        }
    }

    /// The symbol under the caret elsewhere in the visible lines: the
    /// server's places (written ones warmer), else the same word.
    pub(super) fn draw_doc_highlights(
        &mut self,
        view: &LspView,
        active: &OpenFile,
        lines: (usize, usize),
        range_rects: &dyn Fn(&ide_buffer::Buffer, usize, usize, usize) -> Vec<(f32, f32, f32, bool)>,
        clip: (f32, f32),
    ) {
        let Some(hl) = view.highlights else { return };
        let th = self.theme;
        let read = [th.selection[0], th.selection[1], th.selection[2], th.selection[3] * 0.5];
        let write = [th.warning[0], th.warning[1], th.warning[2], 0.20];
        let buf = &active.editor.buffer;
        let mut rects: Vec<(usize, usize, usize, bool)> = Vec::new();
        if let Some(word) = &hl.word {
            let rope = buf.rope();
            let lo = rope.line_to_char(lines.0.min(rope.len_lines()));
            let hi = if lines.1 < rope.len_lines() { rope.line_to_char(lines.1) } else { rope.len_chars() };
            // Not on very long lines (minified code): every place costs a
            // pass over its line, and one 200 KB line holds thousands of
            // them (1.2 s a frame). The language server's answer is kept.
            const LONG_LINE: usize = 10_000;
            let mut long: Option<(usize, bool)> = None;
            let scan = if hi.saturating_sub(lo) > 20 * LONG_LINE { Vec::new() } else { active.editor.occurrences_in(word, true, lo..hi) };
            for (a, b) in scan {
                let (l, c0) = buf.offset_to_line_col(a);
                let is_long = match long {
                    Some((ll, v)) if ll == l => v,
                    _ => {
                        let v = rope.line(l).len_bytes() > LONG_LINE;
                        long = Some((l, v));
                        v
                    }
                };
                if is_long {
                    continue;
                }
                let (_, c1) = buf.offset_to_line_col(b);
                rects.push((l, c0, c1, false));
            }
        } else {
            for &(l, a, b, w) in hl.ranges.iter().filter(|r| (r.0 as usize) >= lines.0 && (r.0 as usize) < lines.1) {
                rects.push((l as usize, a as usize, b as usize, w));
            }
        }
        for (l, c0, c1, w) in rects {
            for (y, x0, x1, _) in range_rects(buf, l, c0, c1) {
                let (a, b) = (x0.max(clip.0), x1.min(clip.1));
                if b > a {
                    self.quads.push_rect(a, y, b - a, line_height(), if w { write } else { read });
                    if w {
                        // Written places also get a line under them.
                        self.quads.push_rect(a, y + line_height() - 2.0, b - a, 1.0, [th.warning[0], th.warning[1], th.warning[2], 0.55]);
                    }
                }
            }
        }
    }

    /// Problems at the end of their first line, coloured by severity,
    /// shortened to the room left (setting `inline_diagnostics`). `lines`
    /// are the document lines on screen; `eol(line)` is `(y, x)` just past
    /// a line's text; `taken` the x already used after a line (moved on).
    pub(super) fn draw_inline_diagnostics(
        &mut self,
        view: &LspView,
        active: &OpenFile,
        lines: &[u32],
        eol: &dyn Fn(u32) -> Option<(f32, f32)>,
        taken: &mut Vec<(u32, f32)>,
        clip: (f32, f32),
        char_w: f32,
    ) {
        let diags = &active.diagnostics;
        if view.inline == 0 || diags.is_empty() || active.diff.is_some() {
            return;
        }
        let worst_shown = if view.inline == 1 { 1 } else { 4 };
        let th = self.theme;
        for &line in lines {
            let first = diags.partition_point(|d| d.start_line < line);
            let on_line: Vec<&Diagnostic> = diags[first..].iter().take_while(|d| d.start_line == line).filter(|d| d.severity <= worst_shown && !d.message.trim().is_empty() && d.server != "tests").collect();
            let Some(d) = on_line.iter().min_by_key(|d| d.severity) else { continue };
            let msg = d.message.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
            if active.ext_decos.iter().any(|e| e.end.0 == line && says_the_same(&e.style.after_text, msg)) {
                continue; // Error Lens has written it there already.
            }
            let Some((y, x_end)) = eol(line) else { continue };
            let slot = taken.iter().position(|(l, _)| *l == line);
            let x = match slot {
                Some(i) => taken[i].1,
                None => x_end + char_w * 3.0,
            }
            .round();
            let more = on_line.len() - 1;
            let badge = if more > 0 { format!("+{more}") } else { String::new() };
            let badge_w = if badge.is_empty() { 0.0 } else { self.text.measure_width(&badge, font_size::XS, FontKind::Ui) + space::MD };
            let avail = clip.1 - x - space::MD;
            if x < clip.0 || avail < ICON_W + badge_w + 48.0 {
                continue;
            }
            let shown = self.fit_ui(msg, font_size::SM, avail - ICON_W - badge_w - space::MD * 2.0);
            let tw = self.text.measure_width(&shown, font_size::SM, FontKind::Ui);
            let w = (space::SM + ICON_W + tw + badge_w + space::MD).ceil();
            let color = diag_color(d.severity, &th);
            let h = line_height() - 4.0;
            self.quads.push_rrect(x, y + 2.0, w, h, quad::all(radius::SM), [color[0], color[1], color[2], 0.13]);
            let icon = match d.severity {
                1 => icons::ALERT_CIRCLE,
                2 => icons::ALERT_TRIANGLE,
                _ => icons::INFO,
            };
            self.draw_icon(icon, x + space::SM + ICON_W * 0.5 - 2.0, y + line_height() * 0.5, 12.0, color);
            let text_c = mix(color, th.fg_text, 0.30);
            self.text.draw_text_kind(&self.queue, &shown, x + space::SM + ICON_W, y + (line_height() - 14.0) * 0.5 + 1.0, font_size::SM, text_c, FontKind::Ui);
            if !badge.is_empty() {
                self.text.draw_text_kind(&self.queue, &badge, x + space::SM + ICON_W + tw + space::MD, y + (line_height() - 12.0) * 0.5 + 1.0, font_size::XS, th.fg_faint, FontKind::Ui);
            }
            self.lsp.inline.push((line, shown));
            match slot {
                Some(i) => taken[i].1 = x + w + char_w,
                None => taken.push((line, x + w + char_w)),
            }
        }
    }

    /// The hover: problems under the pointer first (icon, message, source
    /// and code, related places, a copy button), then the servers' text.
    /// `(ax, ay)` is the top-left of the hovered word's row; `word` its
    /// x range; the box goes below the row, or above when it doesn't fit.
    pub(super) fn draw_lsp_hover(&mut self, hp: &crate::HoverPopup, ax: f32, ay: f32, word: (f32, f32), screen_w: f32, screen_h: f32, mouse: Option<(f32, f32)>) {
        let th = self.theme;
        let max_inner = (POPUP_MAX_W - POPUP_PAD * 2.0).min(screen_w - 24.0).max(160.0);
        let md = if hp.contents.trim().is_empty() { None } else { self.layout_popup_text(&hp.contents, max_inner) };
        let anchor = [word.0, ay, (word.1 - word.0).max(8.0), line_height()];
        if hp.diags.is_empty() {
            let Some(boxed) = md else { return };
            let (w, h) = (boxed.inner_w + POPUP_PAD * 2.0, boxed.inner_h + POPUP_PAD * 2.0);
            let (px, py) = popup_place(ax, ay, w, h, screen_w, screen_h);
            self.paint_popup_text(px, py, &boxed);
            self.lsp.hover = Some(([px, py, w, h], anchor));
            return;
        }
        // Lay the problems out: rows of (kind, text) per problem.
        struct Block {
            sev: u32,
            msg: Vec<String>,
            source: Option<String>,
            related: Vec<String>,
        }
        let text_w = max_inner - ICON_W - COPY_W;
        let mut blocks = Vec::new();
        let mut inner_w: f32 = 0.0;
        for d in &hp.diags {
            let mut msg = Vec::new();
            for para in d.message.lines().take(12) {
                msg.extend(self.wrap_ui(para, POPUP_TEXT_SIZE, text_w));
            }
            msg.truncate(14);
            let related: Vec<String> = lsp_ui::diag_related(d)
                .into_iter()
                .take(4)
                .map(|(uri, l, _, m)| {
                    let name = uri.rsplit('/').next().unwrap_or("").to_string();
                    let name = crate::lsp::file_uri_to_path(&uri).map(|p| p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()).unwrap_or(name);
                    format!("{name}:{}  {m}", l + 1)
                })
                .collect();
            for l in &msg {
                inner_w = inner_w.max(self.text.measure_width(l, POPUP_TEXT_SIZE, FontKind::Ui) + ICON_W + COPY_W);
            }
            if let Some(s) = lsp_ui::diag_source_code(d) {
                inner_w = inner_w.max(self.text.measure_width(&s, font_size::XS, FontKind::Ui) + ICON_W + COPY_W);
            }
            for r in &related {
                inner_w = inner_w.max((self.text.measure_width(r, font_size::XS, FontKind::Ui) + ICON_W + 14.0).min(max_inner));
            }
            blocks.push(Block { sev: d.severity, msg, source: lsp_ui::diag_source_code(d), related });
        }
        if let Some(b) = &md {
            inner_w = inner_w.max(b.inner_w);
        }
        let inner_w = inner_w.clamp(200.0, max_inner);
        let block_h = |b: &Block| -> f32 { b.msg.len() as f32 * POPUP_LINE_H + if b.source.is_some() { 15.0 } else { 0.0 } + b.related.len() as f32 * 16.0 + if b.related.is_empty() { 0.0 } else { 3.0 } };
        const GAP: f32 = 9.0;
        let diag_h: f32 = blocks.iter().map(block_h).sum::<f32>() + GAP * (blocks.len() as f32 - 1.0);
        let md_h = md.as_ref().map(|b| b.inner_h + GAP * 2.0 + 1.0).unwrap_or(0.0);
        let (w, h) = (inner_w + POPUP_PAD * 2.0, diag_h + md_h + POPUP_PAD * 2.0);
        let (px, py) = popup_place(ax, ay, w, h, screen_w, screen_h);
        self.surface(px, py, w, h, radius::MD, elevation::MED);
        self.push_zone(px, py, w, h, OverlayHit::Lsp(LspHit::HoverBody));
        self.text.clip_x = Some((px + 1.0, px + w - POPUP_PAD * 0.5));
        let mut y = py + POPUP_PAD;
        for (i, b) in blocks.iter().enumerate() {
            if i > 0 {
                self.quads.push_rect(px + POPUP_PAD, (y + GAP * 0.5 - 1.0).round(), w - POPUP_PAD * 2.0, 1.0, th.border);
                y += GAP;
            }
            let color = diag_color(b.sev, &th);
            let bh = block_h(b);
            // The severity's colour down the block's edge.
            self.quads.push_rrect(px + 3.0, y + 1.0, 2.0, bh - 2.0, quad::all(1.0), color);
            let icon = match b.sev {
                1 => icons::ALERT_CIRCLE,
                2 => icons::ALERT_TRIANGLE,
                _ => icons::INFO,
            };
            let tx = px + POPUP_PAD + ICON_W;
            self.draw_icon(icon, px + POPUP_PAD + 6.0, y + POPUP_LINE_H * 0.5, 13.0, color);
            // Copy, at the block's top right.
            let (cx, cy) = (px + w - POPUP_PAD - 20.0, y - 2.0);
            let hot = mouse.is_some_and(|(mx, my)| mx >= cx && mx < cx + 20.0 && my >= cy && my < cy + 20.0);
            if hot {
                self.quads.push_rrect(cx, cy, 20.0, 20.0, quad::all(radius::SM), th.bg_active);
            }
            self.draw_icon(icons::COPY, cx + 10.0, cy + 10.0, 12.0, if hot { th.fg_text } else { th.fg_faint });
            self.push_zone(cx, cy, 20.0, 20.0, OverlayHit::Lsp(LspHit::CopyDiagnostic(i as u8)));
            // Fix with Claude: the inline assistant, the problem as its
            // instruction (`inline_assist.rs`).
            let fx = cx - 22.0;
            let hot = mouse.is_some_and(|(mx, my)| mx >= fx && mx < fx + 20.0 && my >= cy && my < cy + 20.0);
            if hot {
                self.quads.push_rrect(fx, cy, 20.0, 20.0, quad::all(radius::SM), th.bg_active);
            }
            self.draw_icon(icons::SPARKLE, fx + 10.0, cy + 10.0, 12.0, if hot { th.accent } else { th.fg_faint });
            self.push_zone(fx, cy, 20.0, 20.0, OverlayHit::Assist(crate::inline_assist::AssistHit::FixProblem(i as u8)));
            for l in &b.msg {
                self.text.draw_text_kind(&self.queue, l, tx, y, POPUP_TEXT_SIZE, th.fg_text, FontKind::Ui);
                y += POPUP_LINE_H;
            }
            if let Some(s) = &b.source {
                self.text.draw_text_kind(&self.queue, s, tx, y + 1.0, font_size::XS, th.fg_faint, FontKind::Ui);
                y += 15.0;
            }
            if !b.related.is_empty() {
                y += 3.0;
            }
            for (j, r) in b.related.iter().enumerate() {
                let rw = w - POPUP_PAD * 2.0 - ICON_W;
                let hot = mouse.is_some_and(|(mx, my)| mx >= tx && mx < tx + rw && my >= y && my < y + 16.0);
                if hot {
                    self.quads.push_rrect(tx - 4.0, y, rw + 4.0, 16.0, quad::all(radius::SM), th.bg_hover);
                }
                self.draw_icon(icons::ARROW_RIGHT, tx + 5.0, y + 8.0, 10.0, th.fg_faint);
                let shown = self.fit_ui(r, font_size::XS, rw - 16.0);
                self.text.draw_text_kind(&self.queue, &shown, tx + 14.0, y + 1.0, font_size::XS, if hot { th.fg_text } else { th.fg_muted }, FontKind::Ui);
                self.push_zone(tx - 4.0, y, rw + 4.0, 16.0, OverlayHit::Lsp(LspHit::Related(i as u8, j as u8)));
                y += 16.0;
            }
        }
        self.text.clip_x = None;
        // The servers' text under the problems, as the plain hover draws it.
        if let Some(b) = md {
            y += GAP;
            self.quads.push_rect(px + 1.0, y.round(), w - 2.0, 1.0, th.border_strong);
            y += GAP + 1.0;
            self.paint_popup_rows(px, y, w, &b);
        }
        self.lsp.hover = Some(([px, py, w, h], anchor));
    }

    /// The rows of a laid-out popup at `(px, top)`, without the box.
    fn paint_popup_rows(&mut self, px: f32, top: f32, popup_w: f32, boxed: &PopupText) {
        let th = self.theme;
        let rows = &boxed.rows;
        let is_rule = |st: LineStyle, t: &str| st == LineStyle::Quote && t.starts_with('─');
        self.text.clip_x = Some((px + 1.0, px + popup_w - POPUP_PAD * 0.5));
        let mut ry = top;
        for (i, (st, t)) in rows.iter().enumerate() {
            ry += popup_gap_before(rows, i);
            let tx = px + POPUP_PAD;
            match st {
                _ if is_rule(*st, t) => self.quads.push_rect(px + 1.0, (ry + POPUP_LINE_H * 0.5).round(), popup_w - 2.0, 1.0, th.border_strong),
                LineStyle::Code => self.text.draw_text(&self.queue, t, tx, ry, POPUP_TEXT_SIZE, th.fg_text),
                LineStyle::Heading => self.draw_rich_line(t, tx, ry, POPUP_TEXT_SIZE, th.fg_text, FontKind::UiBold, POPUP_LINE_H),
                LineStyle::Quote => self.draw_rich_line(t, tx, ry, POPUP_TEXT_SIZE, th.fg_faint, FontKind::Ui, POPUP_LINE_H),
                _ => self.draw_rich_line(t, tx, ry, POPUP_TEXT_SIZE, th.fg_muted, FontKind::Ui, POPUP_LINE_H),
            }
            ry += POPUP_LINE_H;
        }
        self.text.clip_x = None;
    }

    /// Status bar, between the left and right clusters: the first line of
    /// the problem at the caret (else the worst on its line). Click shows
    /// its hover.
    pub(super) fn draw_status_diagnostic(&mut self, active: &OpenFile, caret: (u32, u32), lx: f32, rx: f32, sb_y: f32, sb_text_y: f32, mouse: Option<(f32, f32)>) {
        let (line, col) = caret;
        let diags = &active.diagnostics;
        if diags.is_empty() || active.diff.is_some() {
            return;
        }
        let covering = diags.iter().filter(|d| lsp_ui::diag_covers(d, line, col)).min_by_key(|d| d.severity);
        let Some(d) = covering.or_else(|| diags.iter().filter(|d| d.start_line <= line && line <= d.end_line).min_by_key(|d| d.severity)) else { return };
        let x0 = lx + space::LG;
        let avail = rx - x0 - space::XL;
        if avail < 120.0 {
            return;
        }
        let th = self.theme;
        let msg = d.message.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
        let shown = self.fit_ui(msg, font_size::SM, avail - ICON_W - space::SM);
        let tw = self.text.measure_width(&shown, font_size::SM, FontKind::Ui);
        let w = ICON_W + tw + space::MD * 2.0;
        let hot = mouse.is_some_and(|(mx, my)| mx >= x0 && mx < x0 + w && my >= sb_y);
        if hot {
            self.quads.push_rect(x0, sb_y + 1.0, w, STATUS_BAR_H - 1.0, th.bg_hover);
        }
        let color = diag_color(d.severity, &th);
        let icon = match d.severity {
            1 => icons::ALERT_CIRCLE,
            2 => icons::ALERT_TRIANGLE,
            _ => icons::INFO,
        };
        self.draw_icon(icon, x0 + space::MD + 6.0, sb_y + STATUS_BAR_H * 0.5, 12.0, color);
        self.status_left(x0 + space::MD + ICON_W, sb_text_y, &shown, if hot { th.fg_text } else { th.fg_status_text });
        self.push_zone(x0, sb_y, w, STATUS_BAR_H, OverlayHit::Lsp(LspHit::DiagnosticMessage));
        self.lsp.status = Some(shown);
    }

    /// The status bar's language label as a button (`[left, right)` is
    /// where it was drawn).
    pub(super) fn lsp_language_button(&mut self, left: f32, right: f32, sb_y: f32, mouse: Option<(f32, f32)>) {
        let (x, w) = (left - space::SM, right - left + space::SM * 2.0);
        if mouse.is_some_and(|(mx, my)| my >= sb_y && mx >= x && mx < x + w) {
            self.quads.push_rect(x, sb_y + 1.0, w, STATUS_BAR_H - 1.0, self.theme.bg_hover);
        }
        self.push_zone(x, sb_y, w, STATUS_BAR_H, OverlayHit::Lsp(LspHit::Language));
    }
}

/// Where a popup of `w × h` goes for a row at `(ax, ay)`: below the row,
/// or above it when it would run off the bottom; inside the screen.
fn popup_place(ax: f32, ay: f32, w: f32, h: f32, screen_w: f32, screen_h: f32) -> (f32, f32) {
    let px = ax.min(screen_w - w - 4.0).max(4.0);
    let below = ay + line_height() + 2.0;
    let py = if below + h > screen_h - 28.0 { (ay - h - 4.0).max(4.0) } else { below };
    (px, py)
}

/// Whether the text an extension put after a line is the problem's own
/// message, whole or cut short (Error Lens shortens long ones).
fn says_the_same(after: &str, message: &str) -> bool {
    let flat = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    let head: String = flat(message).chars().take(40).collect();
    !head.is_empty() && flat(after).contains(&head)
}

/// The identifier around character column `col` of `text` (`(col, col+1)`
/// off a word).
pub(super) fn word_cols(text: &str, col: u32) -> (u32, u32) {
    let chars: Vec<char> = text.trim_end_matches(['\n', '\r']).chars().collect();
    let is_word = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
    let col = (col as usize).min(chars.len());
    if !chars.get(col).is_some_and(|&c| is_word(c)) {
        return (col as u32, col as u32 + 1);
    }
    let (mut a, mut b) = (col, col);
    while a > 0 && is_word(chars[a - 1]) {
        a -= 1;
    }
    while b < chars.len() && is_word(chars[b]) {
        b += 1;
    }
    (a as u32, b as u32)
}

impl Renderer {
    /// A row of the location picker: file icon, `name:line` bright with its
    /// folder faint, then the code on that line in the code font.
    pub(super) fn draw_location_row(&mut self, px: f32, row_y: f32, palette_w: f32, row_h: f32, label: &str, code: &str) {
        let th = self.theme;
        let text_y = row_y + (row_h - 14.0) * 0.5;
        let (dir, name) = match label.rfind('/') {
            Some(i) => (&label[..i], &label[i + 1..]),
            None => ("", label),
        };
        let file = name.rsplit_once(':').map(|(f, _)| f).unwrap_or(name);
        let mut x = px + space::LG;
        self.draw_file_icon(file, x + 7.0, row_y + row_h * 0.5, None);
        x += 16.0 + space::SM;
        self.text.draw_text_kind(&self.queue, name, x, text_y, font_size::MD, th.fg_text, FontKind::Ui);
        x += self.text.measure_width(name, font_size::MD, FontKind::Ui) + space::MD;
        if !dir.is_empty() {
            let shown = self.fit_ui(dir, font_size::SM, 180.0);
            self.text.draw_text_kind(&self.queue, &shown, x, text_y + 1.0, font_size::SM, th.fg_faint, FontKind::Ui);
            x += self.text.measure_width(&shown, font_size::SM, FontKind::Ui) + space::LG;
        }
        let right = px + palette_w - space::LG;
        let cw = self.text.monospace_char_width(12.0);
        let room = ((right - x) / cw).floor() as usize;
        if room > 6 && !code.is_empty() {
            let shown: String = if code.chars().count() > room { code.chars().take(room - 1).collect::<String>() + "…" } else { code.to_string() };
            self.text.draw_text(&self.queue, &shown, right - shown.chars().count() as f32 * cw, text_y + 1.0, 12.0, th.fg_muted);
        }
    }
}

impl Renderer {
    /// Problems tagged unnecessary (unused code) faded, deprecated ones
    /// struck through. Drawn over the text, in its first overlay layer.
    pub(super) fn draw_diag_tags(
        &mut self,
        active: &OpenFile,
        lines: (u32, u32),
        cursor_line: u32,
        line_wash: bool,
        range_rects: &dyn Fn(&ide_buffer::Buffer, usize, usize, usize) -> Vec<(f32, f32, f32, bool)>,
        clip: (f32, f32),
    ) {
        let th = self.theme;
        let buf = &active.editor.buffer;
        let first = active.diagnostics.partition_point(|d| d.end_line < lines.0);
        for d in active.diagnostics[first..].iter().take_while(|d| d.start_line <= lines.1) {
            let deprecated = d.raw.get("tags").and_then(serde_json::Value::as_array).is_some_and(|t| t.iter().any(|v| v.as_u64() == Some(2)));
            if !d.unnecessary && !deprecated {
                continue;
            }
            for line in d.start_line.max(lines.0)..=d.end_line.min(lines.1) {
                let len = buf.line(line as usize).map(|t| t.trim_end_matches(['\n', '\r']).chars().count()).unwrap_or(0);
                let c0 = if line == d.start_line { d.start_col as usize } else { 0 };
                let c1 = if line == d.end_line { d.end_col as usize } else { len };
                // The editor's own colour over the text, the line's wash
                // included where it shows.
                let base = if line == cursor_line && line_wash { mix(th.bg_editor, [th.line_highlight[0], th.line_highlight[1], th.line_highlight[2], 1.0], th.line_highlight[3]) } else { th.bg_editor };
                for (y, x0, x1, _) in range_rects(buf, line as usize, c0, c1.max(c0)) {
                    let (a, b) = (x0.max(clip.0), x1.min(clip.1));
                    if b <= a {
                        continue;
                    }
                    if d.unnecessary {
                        self.quads.push_rect(a, y, b - a, line_height(), [base[0], base[1], base[2], 0.45]);
                    }
                    if deprecated {
                        self.quads.push_rect(a, (y + line_height() * 0.5).round(), b - a, 1.0, th.fg_muted);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::says_the_same;

    #[test]
    fn a_message_an_extension_wrote_is_known() {
        let long = "Type 'string' is not assignable to type 'number'. The expected type comes from property 'n'.";
        assert!(says_the_same("Expected '===' and instead saw '=='.", "Expected '===' and instead saw '=='."));
        assert!(says_the_same(" ⛔ Type 'string' is not assignable to type 'number'. The exp…", long));
        assert!(!says_the_same("You, 3 days ago • first commit", long), "GitLens' blame is something else");
        assert!(!says_the_same("anything", ""));
    }
}
