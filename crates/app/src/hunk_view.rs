//! Expanded changes inside the editor (`hunks::InlineBlock`): a row of
//! buttons and the removed lines, drawn as *virtual rows* between buffer
//! lines, plus the green tint of the added lines and the git gutter's
//! staged (hollow) markers and click targets. (A child module of
//! `renderer`.)
//!
//! Virtual rows exist only here. The editor's rows (`DisplayRow`: lines,
//! wrapped segments, folds) are untouched, so the caret, up/down, wrap and
//! the minimap never meet them. The frame's layout shifts each text row down
//! by the blocks above it (`InlineLayout::gap`, used by `row_top`), and
//! `inline_rows` keeps where the blocks landed so clicks map back to text
//! rows (`text_row_of`). The App takes the block rows off the viewport's
//! height, so revealing the caret still keeps it on screen.

use super::*;
use crate::hunks::InlineBlock;

/// Where the blocks of one frame sit among the text rows.
pub(super) struct InlineLayout {
    /// Virtual rows above text row `k` (cumulative), one entry per kept
    /// text row plus one for the space below the last.
    pub gap: Vec<u32>,
    /// `(block index, its first virtual row on screen)`.
    pub placed: Vec<(usize, u32)>,
    /// Text rows that still fit.
    pub keep: usize,
}

impl InlineLayout {
    pub fn gap_at(&self, k: usize) -> u32 {
        self.gap.get(k).or(self.gap.last()).copied().unwrap_or(0)
    }
}

/// Lay out `blocks` among `drows` (the text rows from the viewport top),
/// keeping at most `max_rows` screen rows in all.
pub(super) fn inline_layout(drows: &[ide_editor::wrap::DisplayRow], blocks: &[InlineBlock], line_count: u32, max_rows: usize) -> InlineLayout {
    let mut out = InlineLayout { gap: Vec::with_capacity(drows.len() + 1), placed: Vec::new(), keep: drows.len() };
    let mut gap = 0u32;
    for (k, r) in drows.iter().enumerate() {
        if r.seg == 0 {
            for (bi, b) in blocks.iter().enumerate() {
                if b.anchor == r.line && b.rows() > 0 {
                    out.placed.push((bi, k as u32 + gap));
                    gap += b.rows();
                }
            }
        }
        if k as u32 + gap >= max_rows as u32 {
            out.keep = k;
            out.gap.push(gap);
            return out;
        }
        out.gap.push(gap);
    }
    // Below the last line.
    if let Some(last) = drows.last().filter(|r| r.last && r.line + 1 >= line_count) {
        let _ = last;
        for (bi, b) in blocks.iter().enumerate() {
            if b.anchor >= line_count && b.rows() > 0 {
                out.placed.push((bi, drows.len() as u32 + gap));
                gap += b.rows();
            }
        }
    }
    out.gap.push(gap);
    out
}

impl Renderer {
    /// The text row shown at screen row `v` of the focused editor (rows from
    /// the viewport top): `Err(row below)` when `v` is inside an expanded
    /// hunk.
    pub fn text_row_of(&self, v: usize) -> Result<usize, usize> {
        let mut shift = 0usize;
        for &(start, n) in &self.inline_rows {
            let (start, n) = (start as usize, n as usize);
            if v < start {
                break;
            }
            if v < start + n {
                return Err(start - shift);
            }
            shift += n;
        }
        Ok(v - shift)
    }

    /// Draw the frame's blocks: button row and removed lines in their
    /// virtual rows, green tint (and changed words) on the added lines.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_inline_blocks(
        &mut self,
        blocks: &[InlineBlock],
        layout: &InlineLayout,
        drows: &[ide_editor::wrap::DisplayRow],
        row_top: &dyn Fn(usize) -> f32,
        first_line_y: f32,
        (gutter_x, ed_right, content_x, char_w): (f32, f32, f32, f32),
        (clip_x0, clip_x1): (f32, f32),
        range_rects: &dyn Fn(usize, usize, usize) -> Vec<(f32, f32, f32, bool)>,
        mouse: Option<(f32, f32)>,
    ) {
        let th = self.theme;
        let lh = line_height();
        self.inline_rows = layout.placed.iter().map(|&(bi, v)| (v, blocks[bi].rows())).collect();
        // Added lines: a green wash, stronger behind the changed words.
        for b in blocks {
            if b.added.0 >= b.added.1 {
                continue;
            }
            for (k, r) in drows.iter().enumerate().take(layout.keep) {
                if r.line >= b.added.0 && r.line < b.added.1 {
                    self.quads.push_rect(gutter_x, row_top(k), ed_right - gutter_x, lh, with_alpha(th.git_added, 0.10));
                }
            }
            for &(line, a, c) in &b.added_words {
                for (y, x0, x1, _) in range_rects(line as usize, a as usize, c as usize) {
                    let (x0, x1) = (x0.max(clip_x0), x1.min(clip_x1));
                    if x1 > x0 {
                        self.quads.push_rect(x0, y + 1.0, x1 - x0, lh - 2.0, with_alpha(th.git_added, 0.30));
                    }
                }
            }
        }
        let editor_bottom = self.editor_bottom(self.lh());
        let prev_clip = self.text.clip_x;
        for &(bi, v) in &layout.placed {
            let b = &blocks[bi];
            let mut y = first_line_y + v as f32 * lh;
            // The inline assistant's prompt (`assist_view.rs`).
            if let Some(fl) = &b.field {
                if y < editor_bottom {
                    self.draw_block_field(fl, y, (gutter_x, ed_right), (clip_x0 + CONTENT_LEFT_PAD, clip_x1));
                }
                y += lh * crate::hunks::BlockField::ROWS as f32;
            }
            if !b.buttons.is_empty() {
                if y < editor_bottom {
                    self.draw_block_buttons(b, y, (gutter_x, ed_right), (clip_x0 + CONTENT_LEFT_PAD, clip_x1), mouse);
                }
                y += lh;
            }
            for (i, line) in b.deleted.iter().enumerate() {
                if y >= editor_bottom {
                    break;
                }
                self.quads.push_rect(gutter_x, y, ed_right - gutter_x, lh, with_alpha(th.git_deleted, 0.13));
                self.quads.push_rect(gutter_x + self.gutter_w() - 3.0, y, 3.0, lh, with_alpha(th.git_deleted, 0.85));
                self.text.draw_text_kind(&self.queue, "−", gutter_x + self.gutter_w() - 20.0, self.code_text_y(y), self.font_size, with_alpha(th.git_deleted, 0.9), FontKind::Mono);
                if let Some(words) = b.deleted_words.get(i) {
                    for &(a, c) in words {
                        let x0 = (content_x + visual_col(line, a as usize) as f32 * char_w).max(clip_x0);
                        let x1 = (content_x + visual_col(line, c as usize) as f32 * char_w).min(clip_x1);
                        if x1 > x0 {
                            self.quads.push_rect(x0, y + 1.0, x1 - x0, lh - 2.0, with_alpha(th.git_deleted, 0.34));
                        }
                    }
                }
                if !line.trim().is_empty() {
                    // On the editor's grid (tab stops, two-cell CJK and
                    // emoji), as the live lines and the word marks above.
                    self.text.clip_x = Some((clip_x0, clip_x1));
                    let fg = self.theme.fg_text;
                    self.theme.fg_text = mix(th.fg_text, th.git_deleted, 0.25);
                    self.draw_code_line(line, content_x, y, char_w, &[], &[]);
                    self.theme.fg_text = fg;
                    self.text.clip_x = prev_clip;
                }
                y += lh;
            }
        }
        self.text.clip_x = prev_clip;
    }

    /// The button row of a block: pills from the text's left edge, a note
    /// at the right.
    fn draw_block_buttons(&mut self, b: &InlineBlock, y: f32, (gutter_x, ed_right): (f32, f32), (x0, x1): (f32, f32), mouse: Option<(f32, f32)>) {
        let th = self.theme;
        let lh = line_height();
        let band = mix(th.bg_editor, th.fg_text, 0.04);
        self.quads.push_rect(gutter_x, y, ed_right - gutter_x, lh, band);
        self.quads.push_rect(gutter_x, y, ed_right - gutter_x, 1.0, th.border);
        let kind = match (b.deleted.is_empty(), b.added.0 < b.added.1) {
            (false, false) => th.git_deleted,
            (true, _) => th.git_added,
            _ => th.git_modified,
        };
        self.quads.push_rect(gutter_x + self.gutter_w() - 3.0, y, 3.0, lh, with_alpha(kind, 0.85));
        let bh = (lh - 6.0).max(14.0);
        let by = y + (lh - bh) * 0.5;
        let mut x = x0;
        let right_limit = x1 - space::MD;
        for btn in &b.buttons {
            let tw = self.text.measure_width(&btn.label, font_size::SM, FontKind::UiMedium);
            let kw = btn.key.as_deref().filter(|_| btn.primary).map(|k| self.text.measure_width(k, font_size::XS, FontKind::Ui) + space::SM).unwrap_or(0.0);
            let bw = tw + kw + space::MD * 2.0;
            if x + bw > right_limit {
                break;
            }
            let hot = mouse.is_some_and(|(mx, my)| mx >= x && mx < x + bw && my >= by && my < by + bh);
            let (fill, fg) = if btn.primary {
                (if hot { th.accent } else { th.accent_soft }, if hot { on_accent(th.accent, th.bg_editor) } else { th.accent })
            } else {
                (if hot { th.bg_active } else { th.bg_hover }, if hot { th.fg_text } else { th.fg_muted })
            };
            self.raised(x, by, bw, bh, quad::all(radius::SM), fill);
            let ty = by + (bh - 14.0) * 0.5;
            self.text.draw_text_kind(&self.queue, &btn.label, x + space::MD, ty, font_size::SM, fg, FontKind::UiMedium);
            if let (Some(k), true) = (btn.key.as_deref(), btn.primary) {
                self.text.draw_text_kind(&self.queue, k, x + space::MD + tw + space::SM, ty + 1.0, font_size::XS, with_alpha(fg, 0.7), FontKind::Ui);
            }
            self.push_zone(x, by, bw, bh, btn.hit);
            x += bw + space::XS;
        }
        if !b.note.is_empty() {
            let nw = self.text.measure_width(&b.note, font_size::XS, FontKind::Ui);
            let nx = right_limit - nw;
            if nx > x + space::MD {
                self.text.draw_text_kind(&self.queue, &b.note, nx, y + (lh - 13.0) * 0.5, font_size::XS, th.fg_faint, FontKind::Ui);
            }
        }
    }

    /// Git gutter extras: staged changes as hollow bars (unstaged ones stay
    /// filled, drawn with the line numbers), and a click target on every
    /// change's marker that expands it.
    pub(super) fn draw_hunk_gutter(&mut self, diff: &crate::git::LineDiff, drows: &[ide_editor::wrap::DisplayRow], keep: usize, row_top: &dyn Fn(usize) -> f32, gutter_x: f32, mouse: Option<(f32, f32)>) {
        if diff.hunks.is_empty() {
            return;
        }
        let th = self.theme;
        let lh = line_height();
        let mark_x = gutter_x + self.gutter_w() - 3.0;
        for g in &diff.hunks {
            let h = &g.hunk;
            let color = if h.new_lines == 0 { th.git_deleted } else if h.old_lines == 0 { th.git_added } else { th.git_modified };
            // Screen span of the change: its rows, or the seam of a deletion.
            let (y0, y1) = if h.new_lines == 0 {
                match drows.iter().take(keep).position(|r| r.line == h.new_start && r.seg == 0) {
                    Some(k) => (row_top(k) - 5.0, row_top(k) + 4.0),
                    None => continue,
                }
            } else {
                let mut span: Option<(f32, f32)> = None;
                for (k, r) in drows.iter().enumerate().take(keep) {
                    if r.line >= h.new_start && r.line < h.new_end() {
                        let y = row_top(k);
                        span = Some(span.map_or((y, y + lh), |(a, _)| (a, y + lh)));
                    }
                }
                match span {
                    Some(s) => s,
                    None => continue,
                }
            };
            let hot = mouse.is_some_and(|(mx, my)| mx >= mark_x - 3.0 && mx < mark_x + 6.0 && my >= y0 && my < y1);
            if g.staged && h.new_lines > 0 {
                self.quads.push_rrect_border(mark_x - 0.5, y0 + 0.5, 3.5, (y1 - y0 - 1.0).max(2.0), quad::all(1.0), th.bg_gutter, color, 1.0);
            } else if g.staged {
                self.quads.push_rrect_border(mark_x - 3.0, y0 + 3.0, 7.0, 3.0, quad::all(1.0), th.bg_gutter, color, 1.0);
            }
            if hot {
                self.quads.push_rrect(mark_x - 2.0, y0, 5.0, y1 - y0, quad::all(2.0), with_alpha(color, 0.9));
            }
            self.push_zone(mark_x - 3.0, y0, 9.0, y1 - y0, OverlayHit::GitMore(crate::git_ui::GitHit::HunkToggle(h.old_start)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ide_editor::wrap::DisplayRow;

    fn row(line: u32) -> DisplayRow {
        DisplayRow { line, seg: 0, start: 0, end: 10, last: true, indent: 0 }
    }

    #[test]
    fn blocks_push_rows_down_and_clip() {
        let drows: Vec<DisplayRow> = (0..10).map(row).collect();
        let b = InlineBlock { anchor: 3, deleted: vec!["x".into(), "y".into()], buttons: Vec::new(), ..Default::default() };
        let l = inline_layout(&drows, std::slice::from_ref(&b), 10, 20);
        assert_eq!(l.placed, vec![(0, 3)]);
        assert_eq!(l.gap_at(2), 0);
        assert_eq!(l.gap_at(3), 2);
        assert_eq!(l.keep, 10);
        // Only 8 screen rows: 6 text rows + 2 virtual fit.
        let l = inline_layout(&drows, std::slice::from_ref(&b), 10, 8);
        assert_eq!(l.keep, 6);
    }
}

/// Label colour on a filled accent button: white when it reads, else the
/// editor's background.
pub(super) fn on_accent(fill: [f32; 4], dark: [f32; 4]) -> [f32; 4] {
    if crate::ext::vstheme::contrast(fill, [1.0, 1.0, 1.0, 1.0]) >= 2.6 { [1.0, 1.0, 1.0, 1.0] } else { dark }
}
