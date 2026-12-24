//! Soft wrap: long lines continue on the next screen row instead of running
//! off the right edge.
//!
//! The wrap points of every line are computed together (they depend on the
//! text, the wrap width, tab stops and the inlay hints shown inline) and
//! cached until any of those change. Lines break after whitespace when
//! there is some in the row, else mid-word; continuation rows are indented
//! like the line itself (VS Code's `wrappingIndent: same`).
//!
//! A *display row* is one screen row: a line, or one segment of a wrapped
//! line. Folded lines produce none. Everything that moves by rows — scrolling,
//! revealing the cursor, up/down — goes through the functions here; with
//! wrapping off every line is a single row and they reduce to the old
//! line-based behaviour.

use std::cell::RefCell;

use ide_buffer::Buffer;

use crate::editor::Editor;

/// One screen row of the editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DisplayRow {
    pub line: u32,
    /// Index of this row among the line's rows (0 = the line's first row).
    pub seg: u32,
    /// Character columns `[start, end)` shown on this row; on the line's
    /// last row `end` is the line length.
    pub start: u32,
    pub end: u32,
    pub last: bool,
    /// Blank cells before the text on a continuation row.
    pub indent: u32,
}

#[derive(Default)]
pub struct WrapState {
    /// Wrap width in cells; `None` = soft wrap off.
    width: Option<u32>,
    tab: u32,
    /// Inline hint widths `(line, col, cells)`, sorted.
    inlays: Vec<(u32, u32, u32)>,
    cache: RefCell<WrapCache>,
}

#[derive(Default)]
struct WrapCache {
    valid: bool,
    version: u64,
    lines: usize,
    /// Wrap points of each line (columns where rows 2.. start); empty for a
    /// line that fits.
    breaks: Vec<Box<[u32]>>,
    /// Continuation indent of each wrapped line, in cells.
    indent: Vec<u16>,
    /// `prefix[i]` = rows taken by lines `0..i` (folds not considered).
    prefix: Vec<u32>,
}

/// Wrap points for one line, and the continuation indent. Cells come from
/// `cells::layout` (tab stops, wide characters, clusters) plus the hints'
/// own cells; a row never breaks inside a cluster.
fn wrap_line(text: &str, width: u32, tab: u32, hints: &[(u32, u32, u32)]) -> (Vec<u32>, u32) {
    let width = width.max(8);
    let mut lay = Vec::new();
    crate::cells::layout(text, tab, &mut lay);
    // Indent of the line's text, reused on continuation rows unless it
    // would leave too little room.
    let lead = lay[text.chars().take_while(|c| *c == ' ' || *c == '\t').count()];
    let cont = if lead * 2 <= width { lead } else { 0 };
    let mut breaks = Vec::new();
    let mut extra = 0u32;
    let mut row_start_col = 0u32;
    let mut row_start_cell = 0u32;
    let mut row_indent = 0u32;
    // Just after the last whitespace on this row: `(col, cell)`.
    let mut last_break: Option<(u32, u32)> = None;
    let mut hi = 0usize;
    for (i, c) in text.chars().enumerate() {
        let iu = i as u32;
        while hi < hints.len() && hints[hi].1 <= iu {
            extra += hints[hi].2;
            hi += 1;
        }
        let cell = lay[i] + extra;
        let w = lay[i + 1] - lay[i];
        if w > 0 && iu > row_start_col && row_indent + (cell + w - row_start_cell) > width {
            let (bcol, bcell) = match last_break {
                Some(b) if b.0 > row_start_col && b.0 <= iu => b,
                _ => (iu, cell),
            };
            breaks.push(bcol);
            row_start_col = bcol;
            row_start_cell = bcell;
            row_indent = cont;
            last_break = None;
            // A word longer than a whole row: keep splitting it.
            while row_indent + (cell + w - row_start_cell) > width && iu > row_start_col {
                breaks.push(iu);
                row_start_col = iu;
                row_start_cell = cell;
            }
        }
        if c == ' ' || c == '\t' {
            last_break = Some((iu + 1, cell + w));
        }
    }
    (breaks, cont)
}

/// Where a standalone line wraps at `width` cells: the columns where rows
/// 2.. start, and the continuation indent in cells (the diff view wraps
/// text that is not in an editor's buffer this way).
pub fn wrap_points(text: &str, width: u32, tab: u32) -> (Vec<u32>, u32) {
    if (text.chars().count() as u32).saturating_mul(tab.max(2)) <= width {
        return (Vec::new(), 0);
    }
    wrap_line(text, width, tab, &[])
}

impl WrapState {
    fn ensure(&self, buf: &Buffer) {
        let Some(width) = self.width else { return };
        let mut c = self.cache.borrow_mut();
        if c.valid && c.version == buf.version() && c.lines == buf.line_count() {
            return;
        }
        let n = buf.line_count();
        c.breaks.clear();
        c.indent.clear();
        c.prefix.clear();
        c.prefix.push(0);
        let rope = buf.rope();
        let mut hi = 0usize;
        let mut total = 0u32;
        for line in 0..n {
            let a = hi;
            while hi < self.inlays.len() && self.inlays[hi].0 == line as u32 {
                hi += 1;
            }
            // Skip hints for lines before this one (unsorted input guard).
            let hints = &self.inlays[a..hi];
            let slice = rope.line(line);
            let len = slice.len_chars();
            let hint_cells: u32 = hints.iter().map(|h| h.2).sum();
            // Fast path: short lines can't wrap (a tab widens at most to
            // `tab` cells, a wide character to 2).
            let (breaks, indent) = if (len as u32).saturating_mul(self.tab.max(2)) + hint_cells <= width {
                (Vec::new(), 0)
            } else {
                let text = slice.to_string();
                let text = text.trim_end_matches(['\n', '\r']);
                wrap_line(text, width, self.tab, hints)
            };
            total += 1 + breaks.len() as u32;
            c.breaks.push(breaks.into_boxed_slice());
            c.indent.push(indent.min(u16::MAX as u32) as u16);
            c.prefix.push(total);
        }
        c.valid = true;
        c.version = buf.version();
        c.lines = n;
    }

    fn invalidate(&self) {
        self.cache.borrow_mut().valid = false;
    }
}

impl Editor {
    /// Turn soft wrap on at `width` cells (or off with `None`). `tab` is the
    /// tab width in cells.
    pub fn set_soft_wrap(&mut self, width: Option<u32>, tab: u32) {
        let width = width.map(|w| w.max(8));
        if self.wrap.width == width && self.wrap.tab == tab.max(1) {
            return;
        }
        self.wrap.width = width;
        self.wrap.tab = tab.max(1);
        self.wrap.invalidate();
        if width.is_none() {
            self.viewport.set_top(self.viewport.top_line, 0);
        } else {
            // Wrapped text never scrolls sideways.
            self.viewport.left_column = 0;
            let segs = self.line_seg_count(self.viewport.top_line);
            let seg = self.viewport.seg().min(segs.saturating_sub(1));
            self.viewport.set_top(self.viewport.top_line, seg);
        }
    }

    pub fn soft_wrap(&self) -> bool {
        self.wrap.width.is_some()
    }

    /// The soft-wrap width in cells (`None`: off).
    pub fn wrap_width(&self) -> Option<u32> {
        self.wrap.width
    }

    /// Inline hints `(line, col, cells)` that take up room on their lines,
    /// so wrapping accounts for them.
    pub fn set_wrap_inlays(&mut self, mut inlays: Vec<(u32, u32, u32)>) {
        inlays.sort_unstable();
        if inlays != self.wrap.inlays {
            self.wrap.inlays = inlays;
            self.wrap.invalidate();
        }
    }

    /// Column where each row of `line` starts (`[0]` for an unwrapped line).
    pub fn line_seg_starts(&self, line: u32) -> Vec<u32> {
        let mut out = vec![0];
        if self.wrap.width.is_some() {
            self.wrap.ensure(&self.buffer);
            let c = self.wrap.cache.borrow();
            if let Some(b) = c.breaks.get(line as usize) {
                out.extend_from_slice(b);
            }
        }
        out
    }

    /// Rows `line` takes on screen when not folded.
    pub fn line_seg_count(&self, line: u32) -> u32 {
        if self.wrap.width.is_none() {
            return 1;
        }
        self.wrap.ensure(&self.buffer);
        let c = self.wrap.cache.borrow();
        c.breaks.get(line as usize).map(|b| b.len() as u32 + 1).unwrap_or(1)
    }

    fn line_len_u32(&self, line: u32) -> u32 {
        self.buffer
            .line(line as usize)
            .map(|s| s.trim_end_matches(['\n', '\r']).chars().count() as u32)
            .unwrap_or(0)
    }

    /// Every row of `line`, top to bottom.
    pub fn line_rows(&self, line: u32) -> Vec<DisplayRow> {
        let starts = self.line_seg_starts(line);
        let len = self.line_len_u32(line);
        let indent = if starts.len() > 1 {
            self.wrap.cache.borrow().indent.get(line as usize).copied().unwrap_or(0) as u32
        } else {
            0
        };
        let n = starts.len();
        (0..n)
            .map(|i| DisplayRow {
                line,
                seg: i as u32,
                start: starts[i],
                end: if i + 1 < n { starts[i + 1] } else { len },
                last: i + 1 == n,
                indent: if i == 0 { 0 } else { indent },
            })
            .collect()
    }

    /// Which row of its line column `col` of `line` is on. A column on a
    /// wrap point belongs to the row it starts.
    pub fn seg_of(&self, line: u32, col: u32) -> u32 {
        let starts = self.line_seg_starts(line);
        (starts.partition_point(|&s| s <= col) as u32).saturating_sub(1)
    }

    /// The rows filling the viewport, top to bottom (at most `rows + 1`).
    pub fn display_rows(&self, rows: usize) -> Vec<DisplayRow> {
        let n = self.buffer.line_count() as u32;
        let mut out = Vec::with_capacity(rows + 1);
        if n == 0 {
            return out;
        }
        let mut l = self.folds.visible_at_or_before(self.viewport.top_line.min(n - 1));
        let mut skip = if l == self.viewport.top_line { self.viewport.seg() as usize } else { 0 };
        loop {
            for r in self.line_rows(l).into_iter().skip(skip) {
                out.push(r);
                if out.len() > rows {
                    return out;
                }
            }
            skip = 0;
            match self.folds.next_visible(l, n) {
                Some(x) => l = x,
                None => break,
            }
        }
        out
    }

    /// Scroll by `delta` display rows (wrapped segments count; a folded
    /// region is one row).
    pub fn scroll_rows(&mut self, delta: i32) {
        let n = self.buffer.line_count() as u32;
        if n == 0 {
            return;
        }
        let mut l = self.folds.visible_at_or_before(self.viewport.top_line.min(n - 1));
        let mut seg = if l == self.viewport.top_line { self.viewport.seg() } else { 0 };
        if delta > 0 {
            for _ in 0..delta {
                if seg + 1 < self.line_seg_count(l) {
                    seg += 1;
                    continue;
                }
                match self.folds.next_visible(l, n) {
                    Some(x) => {
                        l = x;
                        seg = 0;
                    }
                    None => break,
                }
            }
        } else {
            for _ in 0..(-delta) {
                if seg > 0 {
                    seg -= 1;
                    continue;
                }
                match self.folds.prev_visible(l) {
                    Some(x) => {
                        l = x;
                        seg = self.line_seg_count(l).saturating_sub(1);
                    }
                    None => break,
                }
            }
        }
        self.viewport.set_top(l, seg);
    }

    /// Rows from the document start to row `seg` of `line` (folds
    /// collapse their bodies).
    pub fn row_index(&self, line: u32, seg: u32) -> u32 {
        let fold_hidden_before = |me: &Self, line: u32| -> u32 {
            me.folds
                .ranges()
                .iter()
                .filter(|&&(h, _)| h < line)
                .map(|&(h, e)| me.rows_in(h + 1, e.min(line.saturating_sub(1)) + 1))
                .sum()
        };
        self.rows_in(0, line) - fold_hidden_before(self, line) + seg
    }

    /// Rows lines `[a, b)` take, ignoring folds.
    fn rows_in(&self, a: u32, b: u32) -> u32 {
        if b <= a {
            return 0;
        }
        if self.wrap.width.is_none() {
            return b - a;
        }
        self.wrap.ensure(&self.buffer);
        let c = self.wrap.cache.borrow();
        let n = c.prefix.len().saturating_sub(1) as u32;
        let (a, b) = (a.min(n), b.min(n));
        c.prefix[b as usize] - c.prefix[a as usize]
    }

    /// All display rows of the document.
    pub fn total_rows(&self) -> u32 {
        let n = self.buffer.line_count() as u32;
        if n == 0 {
            return 0;
        }
        let last = self.folds.visible_at_or_before(n - 1);
        self.row_index(last, 0) + self.line_seg_count(last)
    }

    /// Display row of the viewport's top edge.
    pub fn top_row(&self) -> u32 {
        let l = self.folds.visible_at_or_before(self.viewport.top_line);
        let seg = if l == self.viewport.top_line { self.viewport.seg() } else { 0 };
        self.row_index(l, seg)
    }

    /// Put display row `row` at the top of the viewport.
    pub fn set_top_row(&mut self, row: u32) {
        let cur = self.top_row() as i64;
        let target = row.min(self.total_rows().saturating_sub(1)) as i64;
        self.scroll_rows((target - cur).clamp(i32::MIN as i64, i32::MAX as i64) as i32);
    }

    /// `(line, seg)` of the primary cursor.
    pub(crate) fn cursor_row(&self) -> (u32, u32) {
        let head = self.buffer.selections.primary().head;
        let (line, col) = self.buffer.offset_to_line_col(head);
        (line as u32, self.seg_of(line as u32, col as u32))
    }

    /// Visual cell of `col` on its row, counting the row's indent (the
    /// goal column for up/down with wrapping on).
    pub(crate) fn row_cell(&self, line: u32, col: u32) -> u32 {
        let rows = self.line_rows(line);
        let seg = self.seg_of(line, col) as usize;
        let r = rows[seg.min(rows.len() - 1)];
        let text = self.buffer.line(line as usize).unwrap_or_default();
        let mut lay = Vec::new();
        crate::cells::layout(text.trim_end_matches(['\n', '\r']), self.wrap.tab.max(1), &mut lay);
        let at = |c: u32| lay[(c as usize).min(lay.len() - 1)];
        let start_cell = at(r.start.min(col));
        r.indent + at(col).saturating_sub(start_cell)
    }

    /// The column on row `r` closest to visual cell `goal` (row-relative,
    /// indent included). Stays before the wrap point on non-final rows.
    pub(crate) fn col_at_cell(&self, r: DisplayRow, goal: u32) -> u32 {
        let text = self.buffer.line(r.line as usize).unwrap_or_default();
        let tab = self.wrap.tab.max(1);
        let mut lay = Vec::new();
        crate::cells::layout(text.trim_end_matches(['\n', '\r']), tab, &mut lay);
        let n = lay.len() - 1;
        let start_cell = lay[(r.start as usize).min(n)];
        let mut col = r.start;
        for i in (r.start as usize)..n.min(r.end as usize) {
            let (cell, w) = (lay[i], lay[i + 1] - lay[i]);
            if w == 0 {
                // Inside a cluster: not a caret position.
                continue;
            }
            let x = r.indent + cell - start_cell;
            if x >= goal {
                col = i as u32;
                break;
            }
            if x + w > goal {
                // Inside a tab or a wide character: the nearer edge.
                col = if goal - x <= w / 2 { i as u32 } else { crate::cells::next_col(text.trim_end_matches(['\n', '\r']), i) as u32 };
                break;
            }
            col = crate::cells::next_col(text.trim_end_matches(['\n', '\r']), i) as u32;
        }
        let max = if r.last { r.end } else { r.end.saturating_sub(1).max(r.start) };
        col.clamp(r.start, max)
    }

    /// Move every cursor `delta` rows up/down, keeping its visual column.
    pub(crate) fn move_rows(&mut self, delta: isize, extend: bool) {
        self.each_motion(true, |e, s, goal| {
            let goal = goal.unwrap_or(0) as u32;
            let (line, col) = e.buffer.offset_to_line_col(s.head);
            let (line, col) = (line as u32, col as u32);
            let n = e.buffer.line_count() as u32;
            let mut l = line;
            let mut seg = e.seg_of(line, col);
            let mut moved = 0usize;
            for _ in 0..delta.unsigned_abs() {
                if delta > 0 {
                    if seg + 1 < e.line_seg_count(l) {
                        seg += 1;
                    } else if let Some(x) = e.folds.next_visible(l, n) {
                        l = x;
                        seg = 0;
                    } else {
                        break;
                    }
                } else if seg > 0 {
                    seg -= 1;
                } else if let Some(x) = e.folds.prev_visible(l) {
                    l = x;
                    seg = e.line_seg_count(l).saturating_sub(1);
                } else {
                    break;
                }
                moved += 1;
            }
            if moved == 0 {
                // Already on the first/last row: go to the document edge.
                let to = if delta < 0 { 0 } else { e.buffer.len_chars() };
                return e.placed(s, to, extend);
            }
            let rows = e.line_rows(l);
            let r = rows[(seg as usize).min(rows.len() - 1)];
            let c = e.col_at_cell(r, goal);
            let off = e.buffer.line_col_to_offset(l as usize, c as usize).unwrap_or_else(|| e.buffer.len_chars());
            e.placed(s, off, extend)
        });
    }

    /// Scroll so the primary cursor's row is on screen (rows, not lines).
    pub(crate) fn reveal_cursor_rows(&mut self) {
        let (line, seg) = self.cursor_row();
        let line = self.folds.visible_at_or_before(line);
        let cur = self.row_index(line, seg);
        let top = self.top_row();
        let rows = self.viewport.height_rows.max(1);
        if cur < top {
            self.set_top_row(cur);
        } else if cur >= top + rows {
            self.set_top_row(cur + 1 - rows);
        }
    }

    /// Like `scroll_cursor`, by rows.
    pub(crate) fn scroll_cursor_rows(&mut self, where_: crate::editor::ScrollTo) {
        let (line, seg) = self.cursor_row();
        let line = self.folds.visible_at_or_before(line);
        let cur = self.row_index(line, seg);
        let rows = self.viewport.height_rows.max(1);
        let top = match where_ {
            crate::editor::ScrollTo::Center => cur.saturating_sub(rows / 2),
            crate::editor::ScrollTo::Top => cur,
            crate::editor::ScrollTo::Bottom => cur.saturating_sub(rows.saturating_sub(1)),
        };
        self.set_top_row(top);
    }

    /// Home/End on a wrapped row: the row's own start/end first.
    pub(crate) fn row_bounds_at(&self, head: usize) -> Option<(usize, usize, bool)> {
        if !self.soft_wrap() {
            return None;
        }
        let (line, col) = self.buffer.offset_to_line_col(head);
        let rows = self.line_rows(line as u32);
        if rows.len() < 2 {
            return None;
        }
        let r = rows[self.seg_of(line as u32, col as u32) as usize];
        let base = self.buffer.line_col_to_offset(line, 0).unwrap_or(0);
        let end = if r.last { r.end } else { r.end.saturating_sub(1).max(r.start) };
        Some((base + r.start as usize, base + end as usize, r.seg == 0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ide_buffer::BufferId;

    fn ed(text: &str, width: u32) -> Editor {
        let mut e = Editor::new(Buffer::from_text(BufferId(1), text));
        e.set_soft_wrap(Some(width), 4);
        e.viewport.height_rows = 5;
        e
    }

    #[test]
    fn breaks_after_spaces_and_hard_breaks_long_words() {
        let (b, ind) = wrap_line("aaaa bbbb cccc dddd", 10, 4, &[]);
        assert_eq!(b, vec![10]);
        assert_eq!(ind, 0);
        let (b, _) = wrap_line("abcdefghijklmnopqrstuvwxyz", 10, 4, &[]);
        assert_eq!(b, vec![10, 20]);
        // Continuation rows keep the line's indent.
        let (b, ind) = wrap_line("    word word word word", 12, 4, &[]);
        assert_eq!(ind, 4);
        assert!(!b.is_empty());
        // Hints take room.
        let (b, _) = wrap_line("abcdefgh", 10, 4, &[(0, 4, 5)]);
        assert_eq!(b.len(), 1);
    }

    #[test]
    fn rows_scroll_and_count() {
        let mut e = ed("short\naaaa bbbb cccc dddd eeee\nend\n", 10);
        assert_eq!(e.line_seg_count(1), 3);
        assert_eq!(e.total_rows(), 1 + 3 + 1 + 1);
        let rows = e.display_rows(10);
        assert_eq!(rows.iter().map(|r| (r.line, r.seg)).collect::<Vec<_>>(), vec![(0, 0), (1, 0), (1, 1), (1, 2), (2, 0), (3, 0)]);
        e.scroll_rows(2);
        assert_eq!((e.viewport.top_line, e.viewport.seg()), (1, 1));
        assert_eq!(e.top_row(), 2);
        e.scroll_rows(-1);
        assert_eq!((e.viewport.top_line, e.viewport.seg()), (1, 0));
        e.set_top_row(4);
        assert_eq!((e.viewport.top_line, e.viewport.seg()), (2, 0));
    }

    #[test]
    fn up_down_move_by_rows() {
        let mut e = ed("aaaa bbbb cccc dddd\nxy\n", 10);
        e.move_cursor_to(2);
        e.move_down(false);
        let (l, c) = e.buffer.offset_to_line_col(e.buffer.selections.primary().head);
        assert_eq!((l, c), (0, 12), "second row of line 0, same visual column");
        e.move_down(false);
        let (l, c) = e.buffer.offset_to_line_col(e.buffer.selections.primary().head);
        assert_eq!((l, c), (1, 2));
        e.move_up(false);
        e.move_up(false);
        let (l, c) = e.buffer.offset_to_line_col(e.buffer.selections.primary().head);
        assert_eq!((l, c), (0, 2));
    }

    #[test]
    fn end_goes_to_row_end_first() {
        let mut e = ed("aaaa bbbb cccc dddd\n", 10);
        e.move_cursor_to(1);
        e.move_end(false);
        assert_eq!(e.buffer.selections.primary().head, 9);
        e.move_end(false);
        assert_eq!(e.buffer.selections.primary().head, 19);
    }

    #[test]
    fn reveal_scrolls_by_rows() {
        let mut e = ed("aaaa bbbb cccc dddd eeee ffff gggg hhhh iiii jjjj kkkk\nz\n", 10);
        e.viewport.height_rows = 2;
        let end = e.buffer.line_col_to_offset(1, 0).unwrap();
        e.move_cursor_to(end);
        e.reveal_cursor();
        let rows = e.display_rows(2);
        assert!(rows.iter().take(2).any(|r| r.line == 1), "{rows:?}");
    }
}
