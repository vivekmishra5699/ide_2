//! Jump labels drawn over the text (`jump.rs` finds the places): every
//! visible pane is dimmed and each place gets a high-contrast one- or
//! two-letter label on top of its first character. A child module of
//! `renderer`.

use super::*;

impl Renderer {
    /// Remember which file each pane shows (only while labels are up).
    pub(super) fn jump_note_panes(&mut self, groups: &EditorGroups<'_>) {
        if self.jump.is_some() {
            self.jump_panes = (groups.active.to_vec(), groups.focused);
        }
    }

    /// Screen `(x, y)` of the character at `(line, col)` of `file` shown in
    /// pane `g` (`focused`: the pane drawn with the pixel scroll offset and
    /// expanded hunks).
    fn jump_place_xy(&mut self, file: &OpenFile, g: usize, focused: bool, line: u32, col: u32, char_w: f32) -> Option<(f32, f32)> {
        if let Some(p) = self.jump_diff_xy(file, line, col, char_w) {
            return p;
        }
        let ed = &file.editor;
        let rows = ed.display_rows(ed.viewport.height_rows as usize + 2);
        let i = rows.iter().position(|r| r.line == line)?;
        let mut k = i;
        while k + 1 < rows.len() && rows[k + 1].line == line && rows[k + 1].start <= col {
            k += 1;
        }
        let r = rows[k];
        let text = ed.buffer.line(line as usize).unwrap_or_default();
        let text = text.trim_end_matches(['\n', '\r']);
        let mut lay = Vec::new();
        ide_editor::cells::layout(text, ed.tab_size().max(1), &mut lay);
        let at = |c: u32| lay.get(c as usize).or(lay.last()).copied().unwrap_or(0);
        // Inlay hints before the place push it right.
        let hints: u32 = if self.inlay_hints {
            file.inlays.iter().filter(|h| h.line == line && h.col <= col && h.col >= r.start).map(|h| h.text.chars().count() as u32).sum()
        } else {
            0
        };
        let cell = r.indent + at(col).saturating_sub(at(r.start)) + hints;
        let pane = self.pane_rect(g);
        let left = if ed.soft_wrap() { 0.0 } else { ed.viewport.left_column as f32 * char_w };
        // The focused pane's text sits right of the blame column when it shows.
        let blame = if focused { self.diff_ui.blame_shift } else { 0.0 };
        let x = pane.0 + blame + self.gutter_of(g) + CONTENT_LEFT_PAD - left + cell as f32 * char_w;
        // Screen row: expanded hunks (and other blocks) above add rows, in
        // every pane (an unfocused pane draws its blocks too; the renderer's
        // `inline_rows` only hold the focused pane's).
        let v = if file.inline_blocks.is_empty() {
            k
        } else {
            let lay = super::hunk_view::inline_layout(&rows, &file.inline_blocks, ed.buffer.line_count() as u32, 1 << 30);
            k + lay.gap_at(k) as usize
        };
        let sub = if focused { self.scroll_sub_px } else { file.scroll.draw_sub_px() };
        let sub = sub.clamp(0.0, (line_height() - 1.0).max(0.0)).round();
        let top = pane.1 + TAB_H + BREADCRUMB_H;
        let y = top + 4.0 - sub + v as f32 * line_height();
        Some((x, y))
    }

    /// A diff tab drawn by `diff_tab_view.rs` (`None`: not one): where
    /// this frame put new-side line `line`, column `col` (`Some(None)`: not
    /// on screen, e.g. scrolled out sideways).
    fn jump_diff_xy(&self, file: &OpenFile, line: u32, col: u32, char_w: f32) -> Option<Option<(f32, f32)>> {
        use crate::diff_tab::Line;
        let id = file.editor.buffer.id.0;
        let fr = self.diff_ui.frame(id)?;
        let Some(h) = self.diff_ui.hits.iter().find(|h| h.tab == id) else { return Some(None) };
        let mut best = None;
        for hr in &h.rows {
            let Some(Line::Row { file: fi, row }) = fr.lines.get(hr.line).copied() else { continue };
            let Some(r) = fr.files.get(fi as usize).and_then(|f| f.model.rows(fr.split).get(row as usize).copied()) else { continue };
            if r.new == line && hr.new_start <= col && best.is_none_or(|b: crate::diff_tab::HitRow| hr.new_start >= b.new_start) {
                best = Some(*hr);
            }
        }
        let Some(hr) = best else { return Some(None) };
        let text = file.editor.buffer.line(line as usize).unwrap_or_default();
        let text = text.trim_end_matches(['\n', '\r']);
        let mut lay = Vec::new();
        ide_editor::cells::layout(text, file.editor.tab_size().max(1), &mut lay);
        let at = |c: u32| lay.get(c as usize).or(lay.last()).copied().unwrap_or(0);
        let x = h.right.text_x + (hr.new_indent + at(col).saturating_sub(at(hr.new_start))) as f32 * char_w;
        if x < h.right.x0 - 1.0 || x + char_w > h.right.x1 + 1.0 {
            return Some(None);
        }
        Some(Some((x, hr.y)))
    }

    /// Over the editors, below popups: dim the panes and draw the labels.
    pub(super) fn draw_jump_labels(&mut self, files: &[OpenFile]) {
        let Some(view) = self.jump.clone() else { return };
        let (pane_files, focused) = self.jump_panes.clone();
        let th = self.theme;
        let char_w = self.text.monospace_char_width(self.font_size);
        self.begin_layer();
        let n = self.group_count.max(1);
        let panes: Vec<usize> = (0..n).filter(|&g| self.pane_visible(g)).collect();
        for g in panes {
            let r = self.pane_rect(g);
            let x0 = r.0 + if g == focused { self.diff_ui.blame_shift } else { 0.0 } + self.gutter_of(g);
            let top = r.1 + TAB_H + BREADCRUMB_H;
            let dim = [th.bg_editor[0], th.bg_editor[1], th.bg_editor[2], 0.55];
            self.quads.push_rect(x0, top, (r.2 - x0 - SCROLLBAR_W).max(0.0), (r.3 - top).max(0.0), dim);
        }
        // Amber on near-black: readable on every theme's code colours.
        let bg = [1.0, 0.76, 0.18, 1.0];
        let bg_rest = [0.98, 0.55, 0.12, 1.0];
        let fg = [0.04, 0.04, 0.04, 1.0];
        for t in &view.targets {
            if let Some(p) = view.prefix {
                if !t.label.starts_with(p) {
                    continue;
                }
            }
            let Some(g) = (0..n).find(|&g| self.pane_visible(g) && pane_files.get(g).copied() == Some(t.file)) else { continue };
            let Some(file) = files.get(t.file) else { continue };
            let Some((x, y)) = self.jump_place_xy(file, g, g == focused, t.line, t.col, char_w) else { continue };
            let pane = self.pane_rect(g);
            let top = pane.1 + TAB_H + BREADCRUMB_H;
            let text_x0 = pane.0 + if g == focused { self.diff_ui.blame_shift } else { 0.0 } + self.gutter_of(g);
            if y < top - 2.0 || y + line_height() > pane.3 + 2.0 || x < text_x0 - 1.0 || x > pane.2 - SCROLLBAR_W {
                continue;
            }
            // With a first letter typed, only the second one is left to type.
            let shown: String = match view.prefix {
                Some(_) => t.label.chars().skip(1).collect(),
                None => t.label.clone(),
            };
            let w = shown.chars().count().max(1) as f32 * char_w + 4.0;
            let lh = line_height();
            self.quads.push_rrect(x - 2.0, y + 1.0, w, lh - 2.0, quad::all(3.0), if t.label.len() > 1 && view.prefix.is_none() { bg_rest } else { bg });
            self.text.draw_text_kind(&self.queue, &shown, x, self.code_text_y(y), self.font_size, fg, FontKind::MonoBold);
        }
    }
}
