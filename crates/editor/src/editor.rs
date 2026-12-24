use ide_buffer::selection::Selection;
use ide_buffer::Buffer;

use crate::viewport::Viewport;

/// The Editor wraps a Buffer and adds higher-level editing concepts
/// like viewport tracking, multi-cursor editing and input handling.
///
/// Every public editing/motion operation applies to *all* selections in the
/// buffer's selection set (the last one is primary). Operations are written
/// against a single selection and fanned out by [`Editor::each_selection`],
/// which keeps offsets consistent as earlier edits shift later cursors.
pub struct Editor {
    pub buffer: Buffer,
    pub viewport: Viewport,
    /// Preferred visual column for vertical motion, one per selection (same
    /// order as `buffer.selections.all()`). Only meaningful while
    /// `goal_valid`; any horizontal motion or edit invalidates it.
    goal_cols: Vec<usize>,
    goal_valid: bool,
    /// Selection sets saved by `expand_selection` so `shrink_selection` can
    /// walk back out. Cleared by any other operation.
    expand_stack: Vec<Vec<Selection>>,
    /// True when the current selection(s) were produced by
    /// `select_next_occurrence` from a bare cursor, so following occurrence
    /// commands keep matching whole words only.
    occurrence_whole_word: bool,
    /// Folded regions (see `folds.rs`).
    pub folds: crate::folds::FoldState,
    /// The next `each_selection` is a keystroke (typing, backspace): with
    /// several cursors its undo group may join the previous keystroke's.
    keystroke: bool,
    /// Soft wrap (see `wrap.rs`).
    pub(crate) wrap: crate::wrap::WrapState,
    /// Tabs or spaces, and the tab size (see `indent.rs`).
    pub indent: crate::indent::Indent,
}

impl Editor {
    pub fn new(buffer: Buffer) -> Self {
        Self {
            buffer,
            viewport: Viewport::default(),
            goal_cols: Vec::new(),
            goal_valid: false,
            expand_stack: Vec::new(),
            occurrence_whole_word: false,
            folds: Default::default(),
            keystroke: false,
            wrap: Default::default(),
            indent: Default::default(),
        }
    }

    /// Get the range of visible buffer lines.
    pub fn visible_lines(&self) -> std::ops::Range<usize> {
        let r = self.viewport.visible_line_range(self.buffer.line_count() as u32);
        r.start as usize..r.end as usize
    }

    /// Move the primary cursor to a character offset (collapses secondary
    /// cursors: this is the "click somewhere" primitive).
    pub fn move_cursor_to(&mut self, offset: usize) {
        let offset = offset.min(self.buffer.len_chars());
        self.buffer.selections.clear_secondary();
        self.buffer.selections.set_primary(Selection::cursor(offset));
        self.invalidate_goal();
    }

    /// Replace all selections with a single one.
    pub fn set_selection(&mut self, sel: Selection) {
        let len = self.buffer.len_chars();
        self.buffer.selections.clear_secondary();
        self.buffer
            .selections
            .set_primary(Selection::new(sel.anchor.min(len), sel.head.min(len)));
        self.invalidate_goal();
    }

    /// Replace the selection set wholesale (last = primary).
    pub fn set_selections(&mut self, sels: Vec<Selection>) {
        let len = self.buffer.len_chars();
        let sels = sels
            .into_iter()
            .map(|s| Selection::new(s.anchor.min(len), s.head.min(len)))
            .collect();
        self.buffer.selections.set_all(sels);
        self.buffer.selections.merge_overlapping();
        self.invalidate_goal();
    }

    /// Drop secondary cursors, keeping the primary.
    pub fn collapse_to_primary(&mut self) {
        self.buffer.selections.clear_secondary();
        self.invalidate_goal();
    }

    pub fn has_multiple_cursors(&self) -> bool {
        self.buffer.selections.is_multi()
    }

    /// Scroll the viewport so the primary cursor is visible. Call after any
    /// action that may have moved the cursor off-screen.
    pub fn reveal_cursor(&mut self) {
        let head = self.buffer.selections.primary().head;
        let (line, col) = self.buffer.offset_to_line_col(head);
        if self.soft_wrap() {
            // Rows, not lines; nothing to scroll sideways.
            self.reveal_cursor_rows();
            self.viewport.left_column = 0;
            return;
        }
        if self.folds.is_empty() {
            self.viewport.reveal_line(line as u32);
        } else {
            // Rows, not lines: a folded region occupies a single row.
            let line = self.folds.visible_at_or_before(line as u32);
            let top = self.folds.visible_at_or_before(self.viewport.top_line);
            let rows = self.viewport.height_rows.max(1);
            if line < top {
                self.viewport.top_line = line;
            } else if self.folds.rows_between(top, line) >= rows {
                let mut t = line;
                for _ in 0..rows.saturating_sub(1) {
                    match self.folds.prev_visible(t) {
                        Some(p) => t = p,
                        None => break,
                    }
                }
                self.viewport.top_line = t;
            } else {
                self.viewport.top_line = top;
            }
        }
        // Horizontal: keep the cursor column inside the visible columns with
        // a small margin.
        let cols = self.viewport.width_cols.max(10);
        let margin = 4u32.min(cols / 4);
        let col = crate::cells::cell_of_col(&self.line_text(line), col, self.tab_size());
        let left = self.viewport.left_column;
        if col < left + margin {
            self.viewport.left_column = col.saturating_sub(margin);
        } else if col + margin >= left + cols {
            self.viewport.left_column = col + margin + 1 - cols;
        }
    }

    /// Undo the last step; the cursor lands where it was before it.
    pub fn undo(&mut self) -> bool {
        let ok = self.buffer.undo();
        self.invalidate_goal();
        self.expand_stack.clear();
        ok
    }

    pub fn redo(&mut self) -> bool {
        let ok = self.buffer.redo();
        self.invalidate_goal();
        self.expand_stack.clear();
        ok
    }

    /// Mark an undo boundary (cursor moved by mouse, file saved…).
    pub fn undo_boundary(&mut self) {
        self.buffer.undo_boundary();
    }

    // ---- selection fan-out ----

    fn invalidate_goal(&mut self) {
        self.goal_valid = false;
        self.expand_stack.clear();
        self.occurrence_whole_word = false;
    }

    /// Run `f` once per selection, ascending by position, with the buffer's
    /// primary slot temporarily set to that selection so single-selection
    /// helpers work unchanged. `f` returns the selection's new value in
    /// post-edit coordinates; later selections are shifted by the length
    /// change each earlier `f` produced. Overlapping results are merged.
    fn each_selection(&mut self, mut f: impl FnMut(&mut Editor, Selection) -> Selection) {
        let keystroke = std::mem::take(&mut self.keystroke);
        let sels: Vec<Selection> = self.buffer.selections.all().to_vec();
        let n = sels.len();
        if n == 1 {
            let ns = f(self, sels[0]);
            self.buffer.selections.set_all(vec![ns]);
            return;
        }
        let mut order: Vec<usize> = (0..n).collect();
        order.sort_by_key(|&i| (sels[i].start(), sels[i].end()));
        let mut out = sels.clone();
        let mut delta: isize = 0;
        let multi = self.buffer.selections.is_multi();
        if multi && keystroke {
            self.buffer.begin_typing_transaction();
        } else if multi {
            self.buffer.begin_transaction();
        }
        for &i in &order {
            let s = shift_sel(sels[i], delta);
            let before = self.buffer.len_chars() as isize;
            self.buffer.selections.set_primary(s);
            let ns = f(self, s);
            delta += self.buffer.len_chars() as isize - before;
            out[i] = ns;
        }
        self.buffer.selections.set_all(out);
        self.buffer.selections.merge_overlapping();
        // Closed only now, so the undo step remembers the final cursors
        // (redo puts them back).
        if multi {
            self.buffer.end_transaction();
        }
    }

    /// Like `each_selection` but for pure motions (no edits): also maintains
    /// the vertical goal column when `vertical` is set.
    pub(crate) fn each_motion(&mut self, vertical: bool, mut f: impl FnMut(&mut Editor, Selection, Option<usize>) -> Selection) {
        let sels: Vec<Selection> = self.buffer.selections.all().to_vec();
        let n = sels.len();
        if !vertical || !self.goal_valid || self.goal_cols.len() != n {
            self.goal_cols = sels.iter().map(|s| self.goal_col_of(s.head)).collect();
        }
        let mut out = sels.clone();
        for i in 0..n {
            let goal = if vertical { Some(self.goal_cols[i]) } else { None };
            self.buffer.selections.set_primary(sels[i]);
            out[i] = f(self, sels[i], goal);
        }
        self.buffer.selections.set_all(out);
        self.buffer.selections.merge_overlapping();
        // After a merge the goal list may be stale in length; recompute
        // unless we're mid-vertical-run.
        if vertical {
            let m = self.buffer.selections.len();
            if self.goal_cols.len() != m {
                let heads: Vec<usize> = self.buffer.selections.all().iter().map(|s| s.head).collect();
                self.goal_cols = heads.into_iter().map(|h| self.goal_col_of(h)).collect();
            }
            self.goal_valid = true;
        } else {
            self.goal_valid = false;
        }
        self.expand_stack.clear();
    }

    /// What up/down tries to keep: the visual cell (tabs and wide
    /// characters counted), on the row with soft wrap.
    fn goal_col_of(&self, head: usize) -> usize {
        let (line, col) = self.buffer.offset_to_line_col(head);
        if self.soft_wrap() {
            self.row_cell(line as u32, col as u32) as usize
        } else {
            crate::cells::cell_of_col(&self.line_text(line), col, self.tab_size()) as usize
        }
    }

    // ---- primitives (operate on the primary slot) ----

    fn head(&self) -> usize {
        self.buffer.selections.primary().head
    }

    fn char_at(&self, i: usize) -> Option<char> {
        if i < self.buffer.len_chars() {
            Some(self.buffer.rope().char(i))
        } else {
            None
        }
    }

    /// Char-offset `[start, end)` of `line`, where `end` is the start of the
    /// next line (i.e. includes the trailing newline) or the buffer end.
    fn line_char_range(&self, line: usize) -> (usize, usize) {
        let start = self.buffer.line_col_to_offset(line, 0).unwrap_or(0);
        let end = self
            .buffer
            .line_col_to_offset(line + 1, 0)
            .unwrap_or_else(|| self.buffer.len_chars());
        (start, end)
    }

    /// Length of `line` in chars, excluding the line terminator.
    fn line_len(&self, line: usize) -> usize {
        self.buffer
            .line(line)
            .map(|s| s.trim_end_matches(['\n', '\r']).chars().count())
            .unwrap_or(0)
    }

    fn line_text(&self, line: usize) -> String {
        self.buffer
            .line(line)
            .map(|s| s.trim_end_matches(['\n', '\r']).to_string())
            .unwrap_or_default()
    }

    fn offset_at(&self, line: usize, col: usize) -> usize {
        let col = col.min(self.line_len(line));
        self.buffer
            .line_col_to_offset(line, col)
            .unwrap_or_else(|| self.buffer.len_chars())
    }

    pub(crate) fn placed(&self, sel: Selection, head: usize, extend: bool) -> Selection {
        let head = head.min(self.buffer.len_chars());
        if extend {
            Selection::new(sel.anchor, head)
        } else {
            Selection::cursor(head)
        }
    }

    /// Insert `text` at the primary selection, replacing it if non-empty.
    /// Returns the resulting cursor.
    fn type_text_one(&mut self, sel: Selection, text: &str) -> Selection {
        let text_chars = text.chars().count();
        if !sel.is_empty() {
            self.buffer.replace(sel.start(), sel.end(), text);
            Selection::cursor(sel.start() + text_chars)
        } else {
            self.buffer.insert(sel.head, text);
            Selection::cursor(sel.head + text_chars)
        }
    }

    /// The selected text of the primary selection, or `None` when empty.
    pub fn selected_text(&self) -> Option<String> {
        let sel = *self.buffer.selections.primary();
        if sel.is_empty() {
            return None;
        }
        Some(self.buffer.rope().slice(sel.start()..sel.end()).to_string())
    }

    /// Text of every selection (document order), joined by newlines. Empty
    /// selections contribute their whole line (`linewise` = every selection
    /// was empty).
    pub fn copy_text(&self) -> (String, bool) {
        let mut sels: Vec<Selection> = self.buffer.selections.all().to_vec();
        sels.sort_by_key(|s| s.start());
        let linewise = sels.iter().all(|s| s.is_empty());
        let mut parts: Vec<String> = Vec::new();
        let mut seen_lines: Vec<usize> = Vec::new();
        for s in &sels {
            if s.is_empty() {
                let (line, _) = self.buffer.offset_to_line_col(s.head);
                if seen_lines.contains(&line) {
                    continue;
                }
                seen_lines.push(line);
                let (a, b) = self.line_char_range(line);
                let mut t = self.buffer.rope().slice(a..b).to_string();
                if !t.ends_with('\n') {
                    t.push('\n');
                }
                parts.push(t);
            } else {
                parts.push(self.buffer.rope().slice(s.start()..s.end()).to_string());
            }
        }
        if linewise {
            (parts.concat(), true)
        } else {
            (parts.join("\n"), false)
        }
    }

    /// Paste. With as many text lines as cursors, each cursor gets one line
    /// (the multi-cursor copy round-trip). `linewise` text is inserted on
    /// its own line above the cursor's line.
    pub fn paste(&mut self, text: &str, linewise: bool) {
        // The buffer holds `\n` line breaks (CRLF goes back on save), so a
        // clipboard from Windows or a web page doesn't mix them in.
        let normalized = ide_buffer::normalize_line_endings(text);
        let text: &str = &normalized;
        let n = self.buffer.selections.len();
        let lines: Vec<&str> = text.lines().collect();
        if n > 1 && lines.len() == n && !linewise {
            let mut ordered: Vec<(usize, Selection)> = self
                .buffer
                .selections
                .all()
                .iter()
                .copied()
                .enumerate()
                .collect();
            ordered.sort_by_key(|(_, s)| s.start());
            // Map each selection (by document order) to its line.
            let mut which = vec![0usize; n];
            for (rank, (i, _)) in ordered.iter().enumerate() {
                which[*i] = rank;
            }
            let sels = self.buffer.selections.all().to_vec();
            let mut k = 0usize;
            let owned: Vec<String> = lines.iter().map(|s| s.to_string()).collect();
            // each_selection walks in document order, so hand out lines in
            // that order.
            let _ = &sels;
            let _ = &which;
            self.each_selection(|e, s| {
                let t = owned.get(k).cloned().unwrap_or_default();
                k += 1;
                e.type_text_one(s, &t)
            });
            self.invalidate_goal();
            return;
        }
        if linewise {
            self.each_selection(|e, s| {
                if !s.is_empty() {
                    return e.type_text_one(s, text);
                }
                let (line, col) = e.buffer.offset_to_line_col(s.head);
                let (start, _) = e.line_char_range(line);
                let mut t = text.to_string();
                if !t.ends_with('\n') {
                    t.push('\n');
                }
                e.buffer.insert(start, &t);
                let pasted_lines = t.matches('\n').count();
                Selection::cursor(e.offset_at(line + pasted_lines, col))
            });
        } else {
            self.each_selection(|e, s| e.type_text_one(s, text));
        }
        self.invalidate_goal();
    }

    // ---- typing ----

    /// Type text at every cursor.
    pub fn type_text(&mut self, text: &str) {
        self.keystroke = true;
        self.each_selection(|e, s| e.type_text_one(s, text));
        self.invalidate_goal();
    }

    /// Delete the character before the cursor (or the selection).
    pub fn backspace(&mut self) {
        self.keystroke = true;
        self.each_selection(|e, s| {
            if !s.is_empty() {
                e.buffer.delete(s.start(), s.end());
                Selection::cursor(s.start())
            } else if s.head > 0 {
                let from = crate::cells::prev_boundary(e.buffer.rope(), s.head);
                e.buffer.delete(from, s.head);
                Selection::cursor(from)
            } else {
                s
            }
        });
        self.invalidate_goal();
    }

    /// Delete the character at the cursor (Delete key), or the selection.
    pub fn delete_forward(&mut self) {
        self.each_selection(|e, s| {
            if !s.is_empty() {
                e.buffer.delete(s.start(), s.end());
                Selection::cursor(s.start())
            } else {
                if s.head < e.buffer.len_chars() {
                    let to = crate::cells::next_boundary(e.buffer.rope(), s.head);
                    e.buffer.delete(s.head, to);
                }
                Selection::cursor(s.head)
            }
        });
        self.invalidate_goal();
    }

    /// Backspace, also removing the matching closer of an empty pair, and
    /// eating a whole indent level when the cursor sits in leading whitespace.
    pub fn backspace_smart(&mut self) {
        self.keystroke = true;
        self.each_selection(|e, s| {
            if s.is_empty() && s.head > 0 {
                let before = e.char_at(s.head - 1);
                let after = e.char_at(s.head);
                let empty_pair = matches!(
                    (before, after),
                    (Some('('), Some(')'))
                        | (Some('['), Some(']'))
                        | (Some('{'), Some('}'))
                        | (Some('"'), Some('"'))
                        | (Some('\''), Some('\''))
                        | (Some('`'), Some('`'))
                );
                if empty_pair {
                    e.buffer.delete(s.head - 1, s.head + 1);
                    return Selection::cursor(s.head - 1);
                }
                // In leading whitespace made of spaces: remove back to the
                // previous multiple of the indent size (a soft-tab).
                let (line, col) = e.buffer.offset_to_line_col(s.head);
                let text = e.line_text(line);
                let prefix: String = text.chars().take(col).collect();
                if col > 0 && !prefix.is_empty() && prefix.chars().all(|c| c == ' ') {
                    let size = e.tab_size() as usize;
                    let remove = ((col - 1) % size) + 1;
                    e.buffer.delete(s.head - remove, s.head);
                    return Selection::cursor(s.head - remove);
                }
            }
            if !s.is_empty() {
                e.buffer.delete(s.start(), s.end());
                Selection::cursor(s.start())
            } else if s.head > 0 {
                let from = crate::cells::prev_boundary(e.buffer.rope(), s.head);
                e.buffer.delete(from, s.head);
                Selection::cursor(from)
            } else {
                s
            }
        });
        self.invalidate_goal();
    }

    /// Delete from the cursor back to the start of the previous word.
    pub fn delete_word_left(&mut self) {
        self.each_selection(|e, s| {
            if !s.is_empty() {
                e.buffer.delete(s.start(), s.end());
                return Selection::cursor(s.start());
            }
            let target = e.word_left_from(s.head);
            if target < s.head {
                e.buffer.delete(target, s.head);
            }
            Selection::cursor(target)
        });
        self.invalidate_goal();
    }

    /// Delete from the cursor forward to the end of the next word.
    pub fn delete_word_right(&mut self) {
        self.each_selection(|e, s| {
            if !s.is_empty() {
                e.buffer.delete(s.start(), s.end());
                return Selection::cursor(s.start());
            }
            let target = e.word_right_from(s.head);
            if target > s.head {
                e.buffer.delete(s.head, target);
            }
            Selection::cursor(s.head)
        });
        self.invalidate_goal();
    }

    /// Delete from the cursor to the start of its line (Cmd+Backspace).
    pub fn delete_to_line_start(&mut self) {
        self.each_selection(|e, s| {
            if !s.is_empty() {
                e.buffer.delete(s.start(), s.end());
                return Selection::cursor(s.start());
            }
            let (line, col) = e.buffer.offset_to_line_col(s.head);
            if col == 0 {
                if s.head > 0 {
                    e.buffer.delete(s.head - 1, s.head);
                    return Selection::cursor(s.head - 1);
                }
                return s;
            }
            let start = e.offset_at(line, 0);
            e.buffer.delete(start, s.head);
            Selection::cursor(start)
        });
        self.invalidate_goal();
    }

    /// Delete from the cursor to the end of its line (Cmd+Delete / Ctrl+K).
    pub fn delete_to_line_end(&mut self) {
        self.each_selection(|e, s| {
            if !s.is_empty() {
                e.buffer.delete(s.start(), s.end());
                return Selection::cursor(s.start());
            }
            let (line, _) = e.buffer.offset_to_line_col(s.head);
            let end = e.offset_at(line, usize::MAX);
            if end > s.head {
                e.buffer.delete(s.head, end);
            } else if s.head < e.buffer.len_chars() {
                // At EOL: join with the next line.
                e.buffer.delete(s.head, s.head + 1);
            }
            Selection::cursor(s.head)
        });
        self.invalidate_goal();
    }

    /// Insert a newline that preserves the current line's leading indentation,
    /// and adds a level after an opening bracket (splitting an empty pair onto
    /// three lines, editor-style). `tab` is one indent unit (e.g. 4 spaces).
    pub fn insert_newline(&mut self, tab: &str) {
        let tab = tab.to_string();
        self.each_selection(|e, s| {
            let mut s = s;
            if !s.is_empty() {
                e.buffer.delete(s.start(), s.end());
                s = Selection::cursor(s.start());
            }
            let head = s.head;
            let (line, col) = e.buffer.offset_to_line_col(head);
            let line_str = e.line_text(line);
            let indent: String = line_str
                .chars()
                .take_while(|c| *c == ' ' || *c == '\t')
                .collect();
            // Only the indent up to the cursor applies when the cursor sits
            // inside the leading whitespace.
            let indent: String = indent.chars().take(col.max(0)).collect();
            let before = if head > 0 { e.char_at(head - 1) } else { None };
            let after = e.char_at(head);
            let pair = matches!(
                (before, after),
                (Some('{'), Some('}')) | (Some('['), Some(']')) | (Some('('), Some(')'))
            );
            let opens = matches!(before, Some('{') | Some('[') | Some('(') | Some(':'))
                && !matches!(before, Some(':') if !line_str.trim_start().starts_with(|c: char| c.is_alphabetic()));
            // Continue line comments ("// " / "# " / "-- ") when the cursor
            // is at the end of a comment line with content after the marker.
            let trimmed = line_str.trim_start();
            let comment_prefix = ["// ", "# ", "-- ", "/// ", "//! "]
                .iter()
                .find(|p| trimmed.starts_with(*p) && trimmed.len() > p.len())
                .map(|p| p.to_string());
            let at_eol = col >= line_str.chars().count();
            if pair {
                let mid = format!("\n{indent}{tab}");
                let mid_len = mid.chars().count();
                let insert = format!("{mid}\n{indent}");
                e.buffer.insert(head, &insert);
                Selection::cursor(head + mid_len)
            } else if opens {
                e.type_text_one(s, &format!("\n{indent}{tab}"))
            } else if let (Some(p), true) = (comment_prefix, at_eol) {
                e.type_text_one(s, &format!("\n{indent}{p}"))
            } else {
                e.type_text_one(s, &format!("\n{indent}"))
            }
        });
        self.invalidate_goal();
    }

    /// Open a new indented line below the cursor's line and move onto it
    /// (Cmd+Enter), regardless of where in the line the cursor is.
    pub fn newline_below(&mut self, tab: &str) {
        let tab = tab.to_string();
        self.each_selection(|e, s| {
            let (line, _) = e.buffer.offset_to_line_col(s.head);
            let text = e.line_text(line);
            let mut indent: String = text.chars().take_while(|c| *c == ' ' || *c == '\t').collect();
            if text.trim_end().ends_with(['{', '(', '[', ':']) {
                indent.push_str(&tab);
            }
            let end = e.offset_at(line, usize::MAX);
            let ins = format!("\n{indent}");
            e.buffer.insert(end, &ins);
            Selection::cursor(end + ins.chars().count())
        });
        self.invalidate_goal();
    }

    /// Open a new line above the cursor's line (Cmd+Shift+Enter).
    pub fn newline_above(&mut self, _tab: &str) {
        self.each_selection(|e, s| {
            let (line, _) = e.buffer.offset_to_line_col(s.head);
            let text = e.line_text(line);
            let indent: String = text.chars().take_while(|c| *c == ' ' || *c == '\t').collect();
            let start = e.offset_at(line, 0);
            let ins = format!("{indent}\n");
            e.buffer.insert(start, &ins);
            Selection::cursor(start + indent.chars().count())
        });
        self.invalidate_goal();
    }

    /// Type a character with bracket/quote auto-closing, skip-over, wrapping
    /// of selections, and auto-outdent when a closer is typed on an
    /// otherwise-blank line.
    pub fn type_char_autopair(&mut self, c: char) {
        self.keystroke = true;
        self.each_selection(|e, sel| {
            if !sel.is_empty() {
                if let Some(close) = close_for(c) {
                    // Wrap the selection in the pair.
                    let (s, en) = (sel.start(), sel.end());
                    let inner = e.buffer.rope().slice(s..en).to_string();
                    e.buffer.replace(s, en, &format!("{c}{inner}{close}"));
                    return Selection::new(s + 1, en + 1);
                }
                return e.type_text_one(sel, &c.to_string());
            }
            let head = sel.head;
            let next = e.char_at(head);
            // Skip over a closing char that's already there.
            if is_closer(c) && next == Some(c) {
                return Selection::cursor(head + 1);
            }
            // Auto-outdent: typing `}` on a whitespace-only line pulls the
            // line back to the indent of the matching opener's line.
            if matches!(c, '}' | ')' | ']') {
                let (line, col) = e.buffer.offset_to_line_col(head);
                let text = e.line_text(line);
                let prefix: String = text.chars().take(col).collect();
                if !prefix.is_empty() && prefix.chars().all(|ch| ch == ' ' || ch == '\t') && text.trim().is_empty() {
                    if let Some(open_off) = e.find_unmatched_opener(head, c) {
                        let (oline, _) = e.buffer.offset_to_line_col(open_off);
                        let otext = e.line_text(oline);
                        let oindent: String = otext.chars().take_while(|ch| *ch == ' ' || *ch == '\t').collect();
                        let ls = e.offset_at(line, 0);
                        e.buffer.replace(ls, head, &format!("{oindent}{c}"));
                        return Selection::cursor(ls + oindent.chars().count() + 1);
                    }
                }
            }
            if let Some(close) = close_for(c) {
                // Don't auto-close a quote that abuts a word (an apostrophe),
                // or an opener directly before a word char.
                let next_is_word = next.is_some_and(is_word_char);
                let prev = if head > 0 { e.char_at(head - 1) } else { None };
                if matches!(c, '"' | '\'' | '`') && (next_is_word || prev.is_some_and(is_word_char)) {
                    return e.type_text_one(sel, &c.to_string());
                }
                if next_is_word {
                    return e.type_text_one(sel, &c.to_string());
                }
                e.buffer.insert(head, &format!("{c}{close}"));
                return Selection::cursor(head + 1);
            }
            e.type_text_one(sel, &c.to_string())
        });
        self.invalidate_goal();
    }

    /// Offset of the unmatched opener for `closer` scanning backwards from
    /// `from`, or `None`.
    fn find_unmatched_opener(&self, from: usize, closer: char) -> Option<usize> {
        let opener = match closer {
            '}' => '{',
            ')' => '(',
            ']' => '[',
            _ => return None,
        };
        let mut depth = 0i32;
        let mut i = from;
        while i > 0 {
            i -= 1;
            match self.char_at(i) {
                Some(ch) if ch == closer => depth += 1,
                Some(ch) if ch == opener => {
                    if depth == 0 {
                        return Some(i);
                    }
                    depth -= 1;
                }
                _ => {}
            }
        }
        None
    }

    // ---- motions ----

    pub fn move_left(&mut self, extend: bool) {
        self.each_motion(false, |e, s, _| {
            if !s.is_empty() && !extend {
                return Selection::cursor(s.start());
            }
            let to = crate::cells::prev_boundary(e.buffer.rope(), s.head);
            e.placed(s, to, extend)
        });
    }

    pub fn move_right(&mut self, extend: bool) {
        self.each_motion(false, |e, s, _| {
            if !s.is_empty() && !extend {
                return Selection::cursor(s.end());
            }
            let to = crate::cells::next_boundary(e.buffer.rope(), s.head);
            e.placed(s, to, extend)
        });
    }

    fn move_vertical(&mut self, delta: isize, extend: bool) {
        if self.soft_wrap() {
            self.move_rows(delta, extend);
            return;
        }
        self.each_motion(true, |e, s, goal| {
            let (line, col) = e.buffer.offset_to_line_col(s.head);
            let want = goal.unwrap_or(col);
            let total = e.buffer.line_count();
            // Step over folded regions: each counts as one line.
            let mut target = line as isize;
            for _ in 0..delta.unsigned_abs() {
                let next = if delta > 0 {
                    e.folds.next_visible(target as u32, total as u32).map(|l| l as isize).unwrap_or(total as isize)
                } else if target <= 0 {
                    -1
                } else {
                    e.folds.prev_visible(target as u32).map(|l| l as isize).unwrap_or(-1)
                };
                target = next;
                if target < 0 || target as usize >= total {
                    break;
                }
            }
            if target < 0 {
                return e.placed(s, 0, extend);
            }
            if target as usize >= total {
                return e.placed(s, e.buffer.len_chars(), extend);
            }
            let col = crate::cells::col_at_cells(&e.line_text(target as usize), want as f32, e.tab_size());
            let off = e.offset_at(target as usize, col);
            e.placed(s, off, extend)
        });
    }

    pub fn move_up(&mut self, extend: bool) {
        self.move_vertical(-1, extend);
    }

    pub fn move_down(&mut self, extend: bool) {
        self.move_vertical(1, extend);
    }

    /// Home: first press goes to the first non-blank column; pressing again
    /// (or when already there) goes to column 0.
    pub fn move_home(&mut self, extend: bool) {
        self.each_motion(false, |e, s, _| {
            // A wrapped row's own start first (the line's first row keeps
            // the smart-home behaviour below).
            if let Some((a, _, first)) = e.row_bounds_at(s.head) {
                if !first && s.head != a {
                    return e.placed(s, a, extend);
                }
                if !first {
                    let (line, _) = e.buffer.offset_to_line_col(s.head);
                    let prev = e.line_rows(line as u32).iter().rev().find(|r| r.start < (a - e.buffer.line_col_to_offset(line, 0).unwrap_or(0)) as u32).map(|r| r.start).unwrap_or(0);
                    let base = e.buffer.line_col_to_offset(line, 0).unwrap_or(0);
                    return e.placed(s, base + prev as usize, extend);
                }
            }
            let (line, col) = e.buffer.offset_to_line_col(s.head);
            let text = e.line_text(line);
            let first_non_ws = text.chars().take_while(|c| c.is_whitespace()).count();
            let target_col = if col == first_non_ws || first_non_ws >= text.chars().count() {
                0
            } else {
                first_non_ws
            };
            e.placed(s, e.offset_at(line, target_col), extend)
        });
    }

    pub fn move_end(&mut self, extend: bool) {
        self.each_motion(false, |e, s, _| {
            // A wrapped row's own end first; again for the line's end.
            if let Some((_, b, _)) = e.row_bounds_at(s.head) {
                if s.head != b {
                    return e.placed(s, b, extend);
                }
            }
            let (line, _) = e.buffer.offset_to_line_col(s.head);
            e.placed(s, e.offset_at(line, usize::MAX), extend)
        });
    }

    /// Start of the previous word from `from` (skips whitespace first).
    fn word_left_from(&self, from: usize) -> usize {
        let mut h = from;
        while h > 0 && self.char_at(h - 1).is_some_and(|c| c.is_whitespace() && c != '\n') {
            h -= 1;
        }
        if h > 0 && self.char_at(h - 1) == Some('\n') && h == from {
            return h - 1;
        }
        if h > 0 {
            let word = self.char_at(h - 1).is_some_and(is_word_char);
            while h > 0 {
                match self.char_at(h - 1) {
                    Some(c) if !c.is_whitespace() && is_word_char(c) == word => h -= 1,
                    _ => break,
                }
            }
        }
        h
    }

    /// End of the next word from `from`.
    fn word_right_from(&self, from: usize) -> usize {
        let len = self.buffer.len_chars();
        let mut h = from;
        if self.char_at(h) == Some('\n') {
            return (h + 1).min(len);
        }
        while h < len && self.char_at(h).is_some_and(|c| c.is_whitespace() && c != '\n') {
            h += 1;
        }
        if h < len {
            let word = self.char_at(h).is_some_and(is_word_char);
            while h < len {
                match self.char_at(h) {
                    Some(c) if !c.is_whitespace() && is_word_char(c) == word => h += 1,
                    _ => break,
                }
            }
        }
        h
    }

    pub fn move_word_left(&mut self, extend: bool) {
        self.each_motion(false, |e, s, _| {
            let t = crate::cells::snap_to_boundary(e.buffer.rope(), e.word_left_from(s.head));
            e.placed(s, t, extend)
        });
    }

    pub fn move_word_right(&mut self, extend: bool) {
        self.each_motion(false, |e, s, _| {
            let t = e.word_right_from(s.head);
            // A word ending in a combining mark ends after the mark.
            let snapped = crate::cells::snap_to_boundary(e.buffer.rope(), t);
            let t = if snapped == t { t } else { crate::cells::next_boundary(e.buffer.rope(), snapped) };
            e.placed(s, t, extend)
        });
    }

    pub fn move_doc_start(&mut self, extend: bool) {
        self.each_motion(false, |e, s, _| e.placed(s, 0, extend));
    }

    pub fn move_doc_end(&mut self, extend: bool) {
        self.each_motion(false, |e, s, _| e.placed(s, e.buffer.len_chars(), extend));
    }

    pub fn move_page_up(&mut self, extend: bool) {
        let rows = self.viewport.height_rows.max(1) as isize;
        if self.soft_wrap() {
            self.move_rows(-rows, extend);
            self.scroll_rows(-(rows as i32));
            return;
        }
        self.move_vertical(-rows, extend);
        self.viewport.top_line = self.viewport.top_line.saturating_sub(rows as u32);
    }

    pub fn move_page_down(&mut self, extend: bool) {
        let rows = self.viewport.height_rows.max(1) as isize;
        if self.soft_wrap() {
            self.move_rows(rows, extend);
            let max = self.total_rows().saturating_sub(1);
            let top = (self.top_row() + rows as u32).min(max);
            self.set_top_row(top);
            return;
        }
        self.move_vertical(rows, extend);
        let max_top = (self.buffer.line_count() as u32).saturating_sub(1);
        self.viewport.top_line = (self.viewport.top_line + rows as u32).min(max_top);
    }

    /// Move to the start/end of the paragraph (blank-line delimited).
    pub fn move_paragraph(&mut self, forward: bool, extend: bool) {
        self.each_motion(false, |e, s, _| {
            let (line, _) = e.buffer.offset_to_line_col(s.head);
            let total = e.buffer.line_count();
            let blank = |e: &Editor, l: usize| e.line_text(l).trim().is_empty();
            let target = if forward {
                let mut l = line;
                while l + 1 < total && blank(e, l) {
                    l += 1;
                }
                while l + 1 < total && !blank(e, l) {
                    l += 1;
                }
                l
            } else {
                let mut l = line;
                while l > 0 && blank(e, l) {
                    l -= 1;
                }
                while l > 0 && !blank(e, l) {
                    l -= 1;
                }
                l
            };
            let off = if forward && target + 1 >= total && !blank(e, target) {
                e.buffer.len_chars()
            } else {
                e.offset_at(target, 0)
            };
            e.placed(s, off, extend)
        });
    }

    /// Jump the primary cursor to `line`/`col` (0-based), collapsing others.
    pub fn goto_line_col(&mut self, line: usize, col: usize) {
        let line = line.min(self.buffer.line_count().saturating_sub(1));
        let off = self.offset_at(line, col);
        self.move_cursor_to(off);
    }

    // ---- brackets ----

    /// The offset of the bracket matching the one at (or just before) the
    /// primary cursor, together with the bracket's own offset.
    pub fn bracket_pair_at_cursor(&self) -> Option<(usize, usize)> {
        let head = self.head();
        let candidates = [head, head.wrapping_sub(1)];
        for &pos in &candidates {
            if pos >= self.buffer.len_chars() {
                continue;
            }
            let c = self.char_at(pos)?;
            if is_bracket(c) {
                if let Some(m) = self.matching_bracket(pos) {
                    return Some((pos, m));
                }
            }
        }
        None
    }

    /// Offset of the bracket matching the one at `pos`, if any.
    pub fn matching_bracket(&self, pos: usize) -> Option<usize> {
        let c = self.char_at(pos)?;
        let (open, close, forward) = match c {
            '(' => ('(', ')', true),
            '[' => ('[', ']', true),
            '{' => ('{', '}', true),
            ')' => ('(', ')', false),
            ']' => ('[', ']', false),
            '}' => ('{', '}', false),
            _ => return None,
        };
        let len = self.buffer.len_chars();
        let mut depth = 0i32;
        if forward {
            let mut i = pos;
            while i < len {
                let ch = self.char_at(i)?;
                if ch == open {
                    depth += 1;
                } else if ch == close {
                    depth -= 1;
                    if depth == 0 {
                        return Some(i);
                    }
                }
                i += 1;
                if i - pos > 200_000 {
                    break;
                }
            }
        } else {
            let mut i = pos as isize;
            while i >= 0 {
                let ch = self.char_at(i as usize)?;
                if ch == close {
                    depth += 1;
                } else if ch == open {
                    depth -= 1;
                    if depth == 0 {
                        return Some(i as usize);
                    }
                }
                i -= 1;
                if pos as isize - i > 200_000 {
                    break;
                }
            }
        }
        None
    }

    /// Jump to the bracket matching the one under the cursor; when not on a
    /// bracket, jump to the enclosing pair's opener/closer alternately.
    pub fn move_to_matching_bracket(&mut self, extend: bool) {
        let head = self.head();
        let target = if let Some((at, m)) = self.bracket_pair_at_cursor() {
            let _ = at;
            Some(m)
        } else {
            self.enclosing_pair(head).map(|(o, c)| if head == o { c } else { o })
        };
        if let Some(t) = target {
            let sel = *self.buffer.selections.primary();
            let ns = self.placed(sel, t, extend);
            self.buffer.selections.clear_secondary();
            self.buffer.selections.set_primary(ns);
            self.invalidate_goal();
        }
    }

    /// The innermost bracket pair enclosing `pos` (offsets of opener and
    /// closer).
    fn enclosing_pair(&self, pos: usize) -> Option<(usize, usize)> {
        let mut best: Option<(usize, usize)> = None;
        for closer in ['}', ')', ']'] {
            if let Some(o) = self.find_unmatched_opener(pos, closer) {
                if let Some(c) = self.matching_bracket(o) {
                    if c >= pos && best.is_none_or(|(bo, _)| o > bo) {
                        best = Some((o, c));
                    }
                }
            }
        }
        best
    }

    // ---- selection ----

    /// Select the whole current line (including trailing newline) at each
    /// cursor; a following call extends by one more line.
    pub fn select_line(&mut self) {
        self.each_selection(|e, s| {
            let (sl, _) = e.buffer.offset_to_line_col(s.start());
            let (el, ec) = e.buffer.offset_to_line_col(s.end());
            let (a, _) = e.line_char_range(sl);
            // If the selection already ends at a line start (previous
            // select_line), grow by one line.
            let end_line = if !s.is_empty() && ec == 0 && el > sl { el } else { el };
            let (_, b) = e.line_char_range(end_line);
            Selection::new(a, b)
        });
        self.invalidate_goal();
    }

    pub fn select_all(&mut self) {
        let len = self.buffer.len_chars();
        self.set_selection(Selection::new(0, len));
    }

    /// Bounds of the identifier word containing `off`, or the single
    /// non-word char there.
    pub fn word_bounds(&self, off: usize) -> (usize, usize) {
        let len = self.buffer.len_chars();
        if len == 0 {
            return (0, 0);
        }
        let mut probe = off.min(len - 1);
        if !self.char_at(probe).is_some_and(is_word_char) && probe > 0 && self.char_at(probe - 1).is_some_and(is_word_char) {
            probe -= 1;
        }
        if !self.char_at(probe).is_some_and(is_word_char) {
            return (probe, probe + 1);
        }
        let mut s = probe;
        while s > 0 && self.char_at(s - 1).is_some_and(is_word_char) {
            s -= 1;
        }
        let mut e = probe;
        while e < len && self.char_at(e).is_some_and(is_word_char) {
            e += 1;
        }
        (s, e)
    }

    /// Select the word under each empty cursor. Non-empty selections stay.
    pub fn select_word(&mut self) {
        self.each_selection(|e, s| {
            if !s.is_empty() {
                return s;
            }
            let (a, b) = e.word_bounds(s.head);
            Selection::new(a, b)
        });
        self.invalidate_goal();
    }

    /// Text of the primary selection, or the word under it when empty, used
    /// as the needle for occurrence-based selection commands.
    fn occurrence_needle(&self) -> Option<(String, bool)> {
        let sel = *self.buffer.selections.primary();
        if sel.is_empty() {
            let (a, b) = self.word_bounds(sel.head);
            if a == b {
                return None;
            }
            let t = self.buffer.rope().slice(a..b).to_string();
            if !t.chars().all(is_word_char) {
                return None;
            }
            Some((t, true))
        } else {
            let t = self.buffer.rope().slice(sel.start()..sel.end()).to_string();
            if t.contains('\n') || t.is_empty() {
                return None;
            }
            let whole = self.occurrence_whole_word && t.chars().all(is_word_char);
            Some((t, whole))
        }
    }

    /// All `(start, end)` occurrences of `needle`; `whole_word` requires
    /// word boundaries on both sides.
    pub fn occurrences(&self, needle: &str, whole_word: bool) -> Vec<(usize, usize)> {
        self.occurrences_in(needle, whole_word, 0..self.buffer.len_chars())
    }

    /// `occurrences` that start and end within chars `range` (the rows on
    /// screen, for the selection highlight): only that part of the text is
    /// looked at. Matches are found as over the whole text (left to right;
    /// a failed word-boundary test moves on by one char), so for a range
    /// starting at 0 the result is exactly `occurrences` up to its end.
    pub fn occurrences_in(&self, needle: &str, whole_word: bool, range: std::ops::Range<usize>) -> Vec<(usize, usize)> {
        let nlen = needle.chars().count();
        if nlen == 0 {
            return Vec::new();
        }
        let rope = self.buffer.rope();
        let total = rope.len_chars();
        let (start, end) = (range.start.min(total), range.end.min(total));
        if end < start + nlen {
            return Vec::new();
        }
        // One char of context either side for the word-boundary test.
        let before = if start > 0 { Some(rope.char(start - 1)) } else { None };
        let after_end = |e: usize| if e < total { Some(rope.char(e)) } else { None };
        let hay: String = rope.slice(start..end).into();
        let mut out = Vec::new();
        let (mut from, mut at_char) = (0usize, 0usize);
        while let Some(p) = hay[from..].find(needle) {
            let b = from + p;
            // Chars between the last position and this match.
            at_char += hay[from..b].chars().count();
            let s = start + at_char;
            let e = s + nlen;
            let ok = !whole_word || {
                let prev = if b == 0 { before } else { hay[..b].chars().next_back() };
                let next = if b + needle.len() < hay.len() { hay[b + needle.len()..].chars().next() } else { after_end(e) };
                !prev.is_some_and(is_word_char) && !next.is_some_and(is_word_char)
            };
            if ok {
                out.push((s, e));
                from = b + needle.len();
                at_char += nlen;
            } else {
                // Move on by one char, as the char-by-char scan did.
                let step = hay[b..].chars().next().map(char::len_utf8).unwrap_or(1);
                from = b + step;
                at_char += 1;
            }
        }
        out
    }

    /// Cmd+D: with an empty primary selection, select the word under it;
    /// otherwise add a cursor on the next occurrence of the selected text
    /// (wrapping around the document).
    pub fn select_next_occurrence(&mut self) {
        let sel = *self.buffer.selections.primary();
        if sel.is_empty() {
            let (a, b) = self.word_bounds(sel.head);
            if a < b {
                self.buffer.selections.set_primary(Selection::new(a, b));
            }
            self.invalidate_goal();
            self.occurrence_whole_word = true;
            return;
        }
        let Some((needle, whole)) = self.occurrence_needle() else { return };
        let keep_whole = whole;
        let occ = self.occurrences(&needle, whole);
        if occ.is_empty() {
            return;
        }
        let existing: Vec<Selection> = self.buffer.selections.all().to_vec();
        let taken = |a: usize, b: usize| existing.iter().any(|s| s.start() == a && s.end() == b);
        // Search forward from the primary's end, wrapping.
        let from = sel.end();
        let mut candidates = occ.iter().filter(|(a, _)| *a >= from).chain(occ.iter().filter(|(a, _)| *a < from));
        if let Some(&(a, b)) = candidates.find(|(a, b)| !taken(*a, *b)) {
            let forward = sel.head >= sel.anchor;
            let ns = if forward { Selection::new(a, b) } else { Selection::new(b, a) };
            self.buffer.selections.add(ns);
            self.buffer.selections.merge_overlapping();
        }
        self.invalidate_goal();
        self.occurrence_whole_word = keep_whole;
    }

    /// Cmd+Shift+L: a selection on every occurrence of the selected text.
    pub fn select_all_occurrences(&mut self) {
        let sel = *self.buffer.selections.primary();
        let mut whole_override = None;
        if sel.is_empty() {
            let (a, b) = self.word_bounds(sel.head);
            if a >= b {
                return;
            }
            self.buffer.selections.set_primary(Selection::new(a, b));
            whole_override = Some(true);
        }
        let Some((needle, whole)) = self.occurrence_needle() else { return };
        let whole = whole_override.unwrap_or(whole);
        let occ = self.occurrences(&needle, whole);
        if occ.is_empty() {
            return;
        }
        let primary = *self.buffer.selections.primary();
        let forward = primary.head >= primary.anchor;
        let mut sels: Vec<Selection> = occ
            .iter()
            .filter(|(a, b)| !(*a == primary.start() && *b == primary.end()))
            .map(|&(a, b)| if forward { Selection::new(a, b) } else { Selection::new(b, a) })
            .collect();
        sels.push(primary);
        self.buffer.selections.set_all(sels);
        self.invalidate_goal();
    }

    /// Add a cursor on the line above/below every existing cursor at the
    /// same column (Cmd+Alt+Up/Down).
    pub fn add_cursor_vertical(&mut self, below: bool) {
        let sels: Vec<Selection> = self.buffer.selections.all().to_vec();
        let n = sels.len();
        // Goal columns let repeated presses keep the original column across
        // short lines.
        let goals: Vec<usize> = if self.goal_valid && self.goal_cols.len() == n {
            self.goal_cols.clone()
        } else {
            sels.iter().map(|s| self.buffer.offset_to_line_col(s.head).1).collect()
        };
        let total = self.buffer.line_count();
        let mut all: Vec<(Selection, usize)> = sels.iter().copied().zip(goals.iter().copied()).collect();
        let mut added = false;
        for (i, s) in sels.iter().enumerate() {
            let (line, _) = self.buffer.offset_to_line_col(s.head);
            let target = if below { line + 1 } else { line.wrapping_sub(1) };
            if target >= total {
                continue;
            }
            let col = goals[i];
            let off = self.offset_at(target, col);
            let ns = if s.is_empty() {
                Selection::cursor(off)
            } else {
                let (al, ac) = self.buffer.offset_to_line_col(s.anchor);
                let a_target = if below { al + 1 } else { al.wrapping_sub(1) };
                if a_target >= total {
                    continue;
                }
                Selection::new(self.offset_at(a_target, ac), off)
            };
            if all.iter().any(|(e, _)| *e == ns) {
                continue;
            }
            all.push((ns, col));
            added = true;
        }
        if !added {
            return;
        }
        // The primary should be the outermost cursor in the growth direction
        // so repeated presses keep extending.
        let primary_idx = if below {
            (0..all.len()).max_by_key(|&i| all[i].0.head).unwrap()
        } else {
            (0..all.len()).min_by_key(|&i| all[i].0.head).unwrap()
        };
        let p = all.remove(primary_idx);
        all.push(p);
        let (sels, goals): (Vec<Selection>, Vec<usize>) = all.into_iter().unzip();
        self.buffer.selections.set_all(sels);
        // Merge could drop cursors; only keep goals if the count is intact.
        let before = self.buffer.selections.len();
        self.buffer.selections.merge_overlapping();
        if self.buffer.selections.len() == before {
            self.goal_cols = goals;
            self.goal_valid = true;
        } else {
            self.goal_valid = false;
        }
        self.expand_stack.clear();
        self.occurrence_whole_word = false;
    }

    /// Add a cursor at `offset` (Alt+click). Clicking an existing cursor
    /// removes it instead.
    pub fn toggle_cursor_at(&mut self, offset: usize) {
        let offset = offset.min(self.buffer.len_chars());
        let mut sels: Vec<Selection> = self.buffer.selections.all().to_vec();
        if sels.len() > 1 {
            if let Some(i) = sels.iter().position(|s| s.is_empty() && s.head == offset) {
                sels.remove(i);
                self.buffer.selections.set_all(sels);
                self.invalidate_goal();
                return;
            }
        }
        sels.push(Selection::cursor(offset));
        self.buffer.selections.set_all(sels);
        self.buffer.selections.merge_overlapping();
        self.invalidate_goal();
    }

    /// Turn a multi-line selection into one cursor at the end of each line.
    pub fn split_selection_into_lines(&mut self) {
        let sels: Vec<Selection> = self.buffer.selections.all().to_vec();
        let mut out = Vec::new();
        for s in sels {
            if s.is_empty() {
                out.push(s);
                continue;
            }
            let (sl, _) = self.buffer.offset_to_line_col(s.start());
            let (el, ec) = self.buffer.offset_to_line_col(s.end());
            let el = if ec == 0 && el > sl { el - 1 } else { el };
            for l in sl..=el {
                out.push(Selection::cursor(self.offset_at(l, usize::MAX)));
            }
        }
        self.buffer.selections.set_all(out);
        self.buffer.selections.merge_overlapping();
        self.invalidate_goal();
    }

    /// Grow each selection to the next enclosing unit: word → quoted string
    /// contents → bracket contents → including brackets → line → whole
    /// document. Callers with a syntax tree can pass better ranges via
    /// `expand_selection_to`.
    pub fn expand_selection(&mut self) {
        let sels: Vec<Selection> = self.buffer.selections.all().to_vec();
        let mut ranges = Vec::new();
        for s in &sels {
            ranges.push(self.next_enclosing_range(s.start(), s.end()));
        }
        self.expand_selection_to(ranges);
    }

    /// Replace each selection with the given `(start, end)` (same order as
    /// `selections.all()`), remembering the previous set for `shrink`.
    pub fn expand_selection_to(&mut self, ranges: Vec<(usize, usize)>) {
        let sels: Vec<Selection> = self.buffer.selections.all().to_vec();
        if ranges.len() != sels.len() {
            return;
        }
        let new: Vec<Selection> = sels
            .iter()
            .zip(ranges)
            .map(|(s, (a, b))| {
                let forward = s.head >= s.anchor;
                if forward { Selection::new(a, b) } else { Selection::new(b, a) }
            })
            .collect();
        if new == sels {
            return;
        }
        self.expand_stack.push(sels);
        self.buffer.selections.set_all(new);
        self.buffer.selections.merge_overlapping();
        self.goal_valid = false;
    }

    /// Undo the last `expand_selection`.
    pub fn shrink_selection(&mut self) {
        if let Some(prev) = self.expand_stack.pop() {
            self.buffer.selections.set_all(prev);
        } else {
            // Nothing to shrink to: collapse to the word or cursor.
            let sels: Vec<Selection> = self.buffer.selections.all().to_vec();
            let new = sels
                .iter()
                .map(|s| {
                    if s.is_empty() {
                        *s
                    } else {
                        let (a, b) = self.word_bounds(s.head.min(s.end().saturating_sub(1)));
                        if a >= s.start() && b <= s.end() && (a, b) != (s.start(), s.end()) {
                            Selection::new(a, b)
                        } else {
                            Selection::cursor(s.head)
                        }
                    }
                })
                .collect();
            self.buffer.selections.set_all(new);
        }
        self.goal_valid = false;
    }

    fn next_enclosing_range(&self, start: usize, end: usize) -> (usize, usize) {
        let len = self.buffer.len_chars();
        // 1. word
        if start == end {
            let (a, b) = self.word_bounds(start);
            if a < b && (a, b) != (start, end) && a <= start && b >= end {
                return (a, b);
            }
        }
        // 2. quoted string contents / with quotes
        let (line, _) = self.buffer.offset_to_line_col(start);
        let (ls, _) = self.line_char_range(line);
        let text = self.line_text(line);
        let chars: Vec<char> = text.chars().collect();
        for q in ['"', '\'', '`'] {
            let mut open: Option<usize> = None;
            let mut i = 0;
            let mut best: Option<(usize, usize)> = None;
            while i < chars.len() {
                if chars[i] == q && (i == 0 || chars[i - 1] != '\\') {
                    match open {
                        None => open = Some(i),
                        Some(o) => {
                            let (a, b) = (ls + o, ls + i + 1);
                            if a <= start && b >= end {
                                best = Some((a, b));
                            }
                            open = None;
                        }
                    }
                }
                i += 1;
            }
            if let Some((a, b)) = best {
                if (a + 1, b - 1) != (start, end) && a + 1 <= start && b - 1 >= end && start != end {
                    return (a + 1, b - 1);
                }
                if (a + 1, b - 1) == (start, end) {
                    return (a, b);
                }
                if start == end {
                    return (a + 1, b - 1);
                }
            }
        }
        // 3. bracket contents / with brackets
        let probe = if start > 0 && start == end { start } else { start };
        if let Some((o, c)) = self.enclosing_pair_strict(probe, end) {
            if (o + 1, c) != (start, end) && o + 1 <= start && c >= end {
                return (o + 1, c);
            }
            if (o + 1, c) == (start, end) {
                return (o, c + 1);
            }
        }
        // 4. line(s)
        let (sl, _) = self.buffer.offset_to_line_col(start);
        let (el, ec) = self.buffer.offset_to_line_col(end);
        let (a, _) = self.line_char_range(sl);
        let (_, b) = self.line_char_range(if ec == 0 && el > sl { el - 1 } else { el });
        if (a, b) != (start, end) && a <= start && b >= end {
            return (a, b);
        }
        // 5. document
        (0, len)
    }

    /// Innermost bracket pair strictly enclosing `[start, end)`.
    fn enclosing_pair_strict(&self, start: usize, end: usize) -> Option<(usize, usize)> {
        let mut best: Option<(usize, usize)> = None;
        // Walk outwards from `start` finding unmatched openers.
        for closer in ['}', ')', ']'] {
            let mut from = start;
            loop {
                let Some(o) = self.find_unmatched_opener(from, closer) else { break };
                let Some(c) = self.matching_bracket(o) else { break };
                if c >= end && o < start || (o == start.saturating_sub(1) && c + 1 >= end) {
                    if best.is_none_or(|(bo, _)| o > bo) && c >= end.saturating_sub(1) {
                        if o < start && c >= end || (o + 1 == start && c == end) {
                            best = Some((o, c));
                        }
                    }
                    break;
                }
                if o == 0 {
                    break;
                }
                from = o;
            }
        }
        best
    }

    // ---- line operations ----

    /// Distinct buffer lines touched by any selection, ascending.
    fn selected_lines(&self) -> Vec<usize> {
        let mut lines: Vec<usize> = Vec::new();
        for s in self.buffer.selections.all() {
            let (sl, _) = self.buffer.offset_to_line_col(s.start());
            let (el, ec) = self.buffer.offset_to_line_col(s.end());
            let el = if !s.is_empty() && ec == 0 && el > sl { el - 1 } else { el };
            for l in sl..=el {
                if !lines.contains(&l) {
                    lines.push(l);
                }
            }
        }
        lines.sort_unstable();
        lines
    }

    /// Duplicate the current line(s) below and keep cursors on the copies.
    pub fn duplicate_line(&mut self) {
        self.each_selection(|e, s| {
            let (sl, _) = e.buffer.offset_to_line_col(s.start());
            let (el, ec) = e.buffer.offset_to_line_col(s.end());
            let el = if !s.is_empty() && ec == 0 && el > sl { el - 1 } else { el };
            let (a, _) = e.line_char_range(sl);
            let (_, b) = e.line_char_range(el);
            let mut block = e.buffer.rope().slice(a..b).to_string();
            let had_nl = block.ends_with('\n');
            if !had_nl {
                block = format!("\n{block}");
            }
            e.buffer.insert(b, &block);
            let n = block.chars().count();
            let shift = if had_nl { n } else { n };
            Selection::new(s.anchor + shift, s.head + shift)
        });
        self.invalidate_goal();
    }

    /// Delete the current line(s); cursors stay at the same column.
    pub fn delete_line(&mut self) {
        let lines = self.selected_lines();
        if lines.is_empty() {
            return;
        }
        let cols: Vec<usize> = self
            .buffer
            .selections
            .all()
            .iter()
            .map(|s| self.buffer.offset_to_line_col(s.head).1)
            .collect();
        let first_line = lines[0];
        self.buffer.begin_transaction();
        for &line in lines.iter().rev() {
            let (mut s, e) = self.line_char_range(line);
            if e == self.buffer.len_chars() && s > 0 {
                s -= 1;
            }
            self.buffer.delete(s, e);
        }
        self.buffer.end_transaction();
        let new_last = self.buffer.line_count().saturating_sub(1);
        let col = cols.last().copied().unwrap_or(0);
        let off = self.offset_at(first_line.min(new_last), col);
        self.buffer.selections.set_all(vec![Selection::cursor(off)]);
        self.invalidate_goal();
    }

    /// Move the selected line block(s) up or down by one line.
    pub fn move_lines(&mut self, down: bool) {
        // Group selections into contiguous line blocks and move each block.
        let sels: Vec<Selection> = self.buffer.selections.all().to_vec();
        let mut blocks: Vec<(usize, usize)> = Vec::new(); // inclusive line ranges
        for s in &sels {
            let (sl, _) = self.buffer.offset_to_line_col(s.start());
            let (el, ec) = self.buffer.offset_to_line_col(s.end());
            let el = if !s.is_empty() && ec == 0 && el > sl { el - 1 } else { el };
            blocks.push((sl, el));
        }
        blocks.sort_unstable();
        let mut merged: Vec<(usize, usize)> = Vec::new();
        for (a, b) in blocks {
            if let Some(last) = merged.last_mut() {
                if a <= last.1 + 1 {
                    last.1 = last.1.max(b);
                    continue;
                }
            }
            merged.push((a, b));
        }
        let total = self.buffer.line_count();
        // Bail if any block is already at the edge.
        if merged.iter().any(|&(a, b)| if down { b + 1 >= total } else { a == 0 }) {
            return;
        }
        // Convert selections to (line, col) so we can rebuild after moving.
        let sel_lc: Vec<((usize, usize), (usize, usize))> = sels
            .iter()
            .map(|s| (self.buffer.offset_to_line_col(s.anchor), self.buffer.offset_to_line_col(s.head)))
            .collect();
        self.buffer.begin_transaction();
        let order: Vec<(usize, usize)> = if down { merged.iter().rev().copied().collect() } else { merged.clone() };
        for (a, b) in order {
            if down {
                self.swap_block(a, b, b + 1);
            } else {
                self.swap_block(a - 1, a - 1, b);
            }
        }
        self.buffer.end_transaction();
        let delta: isize = if down { 1 } else { -1 };
        let new_sels: Vec<Selection> = sel_lc
            .iter()
            .map(|((al, ac), (hl, hc))| {
                let a = self.offset_at((*al as isize + delta) as usize, *ac);
                let h = self.offset_at((*hl as isize + delta) as usize, *hc);
                Selection::new(a, h)
            })
            .collect();
        self.buffer.selections.set_all(new_sels);
        self.invalidate_goal();
    }

    pub fn move_line_up(&mut self) {
        self.move_lines(false);
    }

    pub fn move_line_down(&mut self) {
        self.move_lines(true);
    }

    /// Move the block of lines `[a, b]` past line `other` where `other` is
    /// either `a - 1` (block moves up) or `b + 1` (block moves down). Called
    /// as `swap_block(a, b, b+1)` for down and `swap_block(a-1, a-1, b)` for
    /// up (i.e. always: first block `[x, y]` swaps with the following block
    /// `[y+1, z]`).
    fn swap_block(&mut self, x: usize, y: usize, z: usize) {
        let (start, _) = self.line_char_range(x);
        let (_, mid) = self.line_char_range(y);
        let (_, end) = self.line_char_range(z);
        let first = self.buffer.rope().slice(start..mid).to_string();
        let second = self.buffer.rope().slice(mid..end).to_string();
        let had_nl = second.ends_with('\n');
        let mut first = first;
        let mut second = second;
        if !had_nl {
            // Last line has no terminator: move it between the two.
            second.push('\n');
            first = first.trim_end_matches('\n').to_string();
        }
        let rebuilt = format!("{second}{first}");
        self.buffer.replace(start, end, &rebuilt);
    }

    /// Join the current line with the next (Ctrl+J / vim J): trailing and
    /// leading whitespace collapse to one space.
    pub fn join_lines(&mut self) {
        self.each_selection(|e, s| {
            let (sl, _) = e.buffer.offset_to_line_col(s.start());
            let (el, ec) = e.buffer.offset_to_line_col(s.end());
            let el = if !s.is_empty() && ec == 0 && el > sl { el - 1 } else { el };
            let el = if el == sl { sl + 1 } else { el };
            if el >= e.buffer.line_count() {
                return s;
            }
            let (a, _) = e.line_char_range(sl);
            let (_, b) = e.line_char_range(el);
            let block = e.buffer.rope().slice(a..b).to_string();
            let trailing_nl = block.ends_with('\n');
            let body = block.trim_end_matches('\n');
            let mut joined = String::new();
            for (i, part) in body.split('\n').enumerate() {
                if i == 0 {
                    joined.push_str(part.trim_end());
                } else {
                    let p = part.trim();
                    if !p.is_empty() {
                        if !joined.is_empty() && !joined.ends_with(' ') && !p.starts_with(')') {
                            joined.push(' ');
                        }
                        joined.push_str(p);
                    }
                }
            }
            let cursor_col = joined.chars().count();
            if trailing_nl {
                joined.push('\n');
            }
            e.buffer.replace(a, b, &joined);
            // Cursor at the join point of the first two lines.
            let first_len = body.split('\n').next().unwrap_or("").trim_end().chars().count();
            let _ = cursor_col;
            Selection::cursor(a + first_len)
        });
        self.invalidate_goal();
    }

    /// Indent every line touched by the selection by one `tab` unit. With an
    /// empty selection, inserts `tab` at the cursor instead (soft-tab aligned).
    pub fn indent(&mut self, tab: &str) {
        let tab = tab.to_string();
        let any_range = self.buffer.selections.all().iter().any(|s| !s.is_empty());
        if !any_range {
            self.each_selection(|e, s| {
                // Align to the next tab stop when using spaces.
                if tab.chars().all(|c| c == ' ') && !tab.is_empty() {
                    let (line, col) = e.buffer.offset_to_line_col(s.head);
                    let col = crate::cells::cell_of_col(&e.line_text(line), col, e.tab_size()) as usize;
                    let w = tab.chars().count();
                    let n = w - (col % w);
                    return e.type_text_one(s, &" ".repeat(n));
                }
                e.type_text_one(s, &tab)
            });
            self.invalidate_goal();
            return;
        }
        self.indent_lines(&tab);
    }

    /// Indent all lines touched by every selection (Cmd+]).
    pub fn indent_lines(&mut self, tab: &str) {
        let tab = tab.to_string();
        let tab_n = tab.chars().count();
        self.each_selection(|e, s| {
            let (sl, _) = e.buffer.offset_to_line_col(s.start());
            let (el, ec) = e.buffer.offset_to_line_col(s.end());
            let el = if !s.is_empty() && ec == 0 && el > sl { el - 1 } else { el };
            e.buffer.begin_transaction();
            let mut inserted_before_anchor = 0;
            let mut inserted_before_head = 0;
            for line in sl..=el {
                // The rope's own line index, no copy of each line to test
                // it for blankness.
                if line < e.buffer.line_count() {
                    let start = e.buffer.rope().line_to_char(line);
                    let l = e.buffer.rope().line(line);
                    let blank = l.len_chars() <= 2 && l.chars().all(|c| c == '\n' || c == '\r');
                    if blank && sl != el {
                        continue;
                    }
                    e.buffer.insert(start, &tab);
                    if start <= s.anchor + inserted_before_anchor {
                        inserted_before_anchor += tab_n;
                    }
                    if start <= s.head + inserted_before_head {
                        inserted_before_head += tab_n;
                    }
                }
            }
            e.buffer.end_transaction();
            Selection::new(s.anchor + inserted_before_anchor, s.head + inserted_before_head)
        });
        self.invalidate_goal();
    }

    /// Remove up to one `tab`-worth of leading whitespace from every line in
    /// the selection (or the current line if the selection is empty).
    pub fn dedent(&mut self, tab_width: usize) {
        // With tabs the caller's unit is one char long; spaces before a tab
        // still come off a tab's worth at a time.
        let tab_width = if self.indent.hard_tabs { tab_width.max(self.tab_size() as usize) } else { tab_width };
        self.each_selection(|e, s| {
            let (sl, _) = e.buffer.offset_to_line_col(s.start());
            let (el, ec) = e.buffer.offset_to_line_col(s.end());
            let el = if !s.is_empty() && ec == 0 && el > sl { el - 1 } else { el };
            let mut anchor = s.anchor;
            let mut head = s.head;
            e.buffer.begin_transaction();
            // Walk lines bottom-up so offsets above stay valid.
            for line in (sl..=el).rev() {
                let Some(start) = e.buffer.line_col_to_offset(line, 0) else { continue };
                let line_str = e.line_text(line);
                let mut remove = 0usize;
                for c in line_str.chars() {
                    if c == '\t' {
                        remove += 1;
                        break;
                    } else if c == ' ' && remove < tab_width {
                        remove += 1;
                    } else {
                        break;
                    }
                }
                if remove > 0 {
                    e.buffer.delete(start, start + remove);
                    let adj = |p: usize| -> usize {
                        if p >= start + remove {
                            p - remove
                        } else if p > start {
                            start
                        } else {
                            p
                        }
                    };
                    anchor = adj(anchor);
                    head = adj(head);
                }
            }
            e.buffer.end_transaction();
            Selection::new(anchor, head)
        });
        self.invalidate_goal();
    }

    /// Toggle a line comment on every selected line using `prefix` (e.g.
    /// "//"). If every non-blank line is already commented, uncomment; else
    /// comment all at the shallowest indent.
    pub fn toggle_line_comment(&mut self, prefix: &str) {
        let prefix = prefix.to_string();
        let marker = format!("{prefix} ");
        self.each_selection(|e, s| {
            let (sl, _) = e.buffer.offset_to_line_col(s.start());
            let (el, ec) = e.buffer.offset_to_line_col(s.end());
            let el = if !s.is_empty() && ec == 0 && el > sl { el - 1 } else { el };
            let lines: Vec<String> = (sl..=el).map(|l| e.line_text(l)).collect();
            let non_blank: Vec<&String> = lines.iter().filter(|l| !l.trim().is_empty()).collect();
            let all_commented = !non_blank.is_empty()
                && non_blank.iter().all(|l| l.trim_start().starts_with(prefix.as_str()));
            let min_indent = non_blank
                .iter()
                .map(|l| l.chars().take_while(|c| c.is_whitespace()).count())
                .min()
                .unwrap_or(0);
            let mut anchor = s.anchor;
            let mut head = s.head;
            e.buffer.begin_transaction();
            for (i, line) in (sl..=el).rev().enumerate() {
                let text = &lines[lines.len() - 1 - i];
                let Some(start) = e.buffer.line_col_to_offset(line, 0) else { continue };
                if all_commented {
                    let ws = text.chars().take_while(|c| c.is_whitespace()).count();
                    let rest: String = text.chars().skip(ws).collect();
                    let n = if rest.starts_with(&marker) {
                        marker.chars().count()
                    } else if rest.starts_with(prefix.as_str()) {
                        prefix.chars().count()
                    } else {
                        continue;
                    };
                    let at = start + ws;
                    e.buffer.delete(at, at + n);
                    let adj = |p: usize| if p >= at + n { p - n } else if p > at { at } else { p };
                    anchor = adj(anchor);
                    head = adj(head);
                } else {
                    if text.trim().is_empty() && lines.len() > 1 {
                        continue;
                    }
                    let at = start + min_indent.min(text.chars().count());
                    e.buffer.insert(at, &marker);
                    let n = marker.chars().count();
                    let adj = |p: usize| if p >= at { p + n } else { p };
                    anchor = adj(anchor);
                    head = adj(head);
                }
            }
            e.buffer.end_transaction();
            Selection::new(anchor, head)
        });
        self.invalidate_goal();
    }

    /// Wrap/unwrap the selection in a block comment (`/* … */`).
    pub fn toggle_block_comment(&mut self, open: &str, close: &str) {
        let (open, close) = (open.to_string(), close.to_string());
        self.each_selection(|e, s| {
            if s.is_empty() {
                return s;
            }
            let text = e.buffer.rope().slice(s.start()..s.end()).to_string();
            if text.starts_with(&open) && text.ends_with(&close) && text.len() >= open.len() + close.len() {
                let inner = &text[open.len()..text.len() - close.len()];
                e.buffer.replace(s.start(), s.end(), inner);
                Selection::new(s.start(), s.start() + inner.chars().count())
            } else {
                let wrapped = format!("{open}{text}{close}");
                e.buffer.replace(s.start(), s.end(), &wrapped);
                Selection::new(s.start(), s.start() + wrapped.chars().count())
            }
        });
        self.invalidate_goal();
    }

    /// Line-wise block comment, for languages without line comments (HTML,
    /// CSS): wrap the selected lines' text in `open`…`close`, or unwrap it
    /// when it already is.
    pub fn toggle_lines_block_comment(&mut self, open: &str, close: &str) {
        let (open, close) = (open.to_string(), close.to_string());
        let (ot, ct) = (open.trim().to_string(), close.trim().to_string());
        self.each_selection(|e, s| {
            let (sl, _) = e.buffer.offset_to_line_col(s.start());
            let (el, ec) = e.buffer.offset_to_line_col(s.end());
            let el = if !s.is_empty() && ec == 0 && el > sl { el - 1 } else { el };
            let first = e.line_text(sl);
            let last = e.line_text(el);
            let ws = first.chars().take_while(|c| c.is_whitespace()).count();
            let end_len = last.trim_end().chars().count();
            let (Some(a), Some(b)) = (e.buffer.line_col_to_offset(sl, ws), e.buffer.line_col_to_offset(el, end_len)) else { return s };
            if a >= b {
                return s;
            }
            let text = e.buffer.rope().slice(a..b).to_string();
            e.buffer.begin_transaction();
            let sel = if text.starts_with(&ot) && text.ends_with(&ct) && text.chars().count() >= ot.chars().count() + ct.chars().count() {
                let mut inner = &text[ot.len()..text.len() - ct.len()];
                inner = inner.strip_prefix(' ').unwrap_or(inner);
                inner = inner.strip_suffix(' ').unwrap_or(inner);
                e.buffer.replace(a, b, inner);
                let removed = text.chars().count() - inner.chars().count();
                let lead = ot.chars().count() + usize::from(text[ot.len()..].starts_with(' '));
                let adj = |p: usize| if p <= a { p } else if p >= b { p - removed } else { p.saturating_sub(lead).max(a) };
                Selection::new(adj(s.anchor), adj(s.head))
            } else {
                let wrapped = format!("{open}{text}{close}");
                e.buffer.replace(a, b, &wrapped);
                let n = open.chars().count();
                let total = n + close.chars().count();
                let adj = |p: usize| if p < a { p } else if p > b { p + total } else { p + n };
                Selection::new(adj(s.anchor), adj(s.head))
            };
            e.buffer.end_transaction();
            sel
        });
        self.invalidate_goal();
    }

    /// Transform the text of each selection (or the word under an empty
    /// cursor) with `f`.
    pub fn transform_selections(&mut self, f: impl Fn(&str) -> String) {
        self.each_selection(|e, s| {
            let (a, b) = if s.is_empty() { e.word_bounds(s.head) } else { (s.start(), s.end()) };
            if a >= b {
                return s;
            }
            let text = e.buffer.rope().slice(a..b).to_string();
            let out = f(&text);
            if out == text {
                return s;
            }
            e.buffer.replace(a, b, &out);
            let n = out.chars().count();
            if s.is_empty() {
                Selection::cursor((a + (s.head - a)).min(a + n))
            } else if s.head >= s.anchor {
                Selection::new(a, a + n)
            } else {
                Selection::new(a + n, a)
            }
        });
        self.invalidate_goal();
    }

    pub fn to_uppercase(&mut self) {
        self.transform_selections(|t| t.to_uppercase());
    }

    pub fn to_lowercase(&mut self) {
        self.transform_selections(|t| t.to_lowercase());
    }

    pub fn to_title_case(&mut self) {
        self.transform_selections(|t| {
            let mut out = String::with_capacity(t.len());
            let mut start = true;
            for c in t.chars() {
                if c.is_alphanumeric() {
                    if start {
                        out.extend(c.to_uppercase());
                    } else {
                        out.extend(c.to_lowercase());
                    }
                    start = false;
                } else {
                    out.push(c);
                    start = true;
                }
            }
            out
        });
    }

    pub fn to_snake_case(&mut self) {
        self.transform_selections(|t| {
            let mut out = String::new();
            let mut prev_lower = false;
            for c in t.chars() {
                if c.is_uppercase() {
                    if prev_lower {
                        out.push('_');
                    }
                    out.extend(c.to_lowercase());
                    prev_lower = false;
                } else if c == '-' || c == ' ' {
                    out.push('_');
                    prev_lower = false;
                } else {
                    out.push(c);
                    prev_lower = c.is_lowercase() || c.is_ascii_digit();
                }
            }
            out
        });
    }

    pub fn to_camel_case(&mut self) {
        self.transform_selections(|t| {
            let mut out = String::new();
            let mut up = false;
            for c in t.chars() {
                if c == '_' || c == '-' || c == ' ' {
                    up = true;
                } else if up {
                    out.extend(c.to_uppercase());
                    up = false;
                } else {
                    out.push(c);
                }
            }
            out
        });
    }

    /// Sort the selected lines (or the whole buffer when nothing is
    /// selected). Stable, byte-wise.
    pub fn sort_lines(&mut self, reverse: bool) {
        self.line_block_transform(|lines| {
            let mut v = lines.to_vec();
            v.sort();
            if reverse {
                v.reverse();
            }
            v
        });
    }

    pub fn reverse_lines(&mut self) {
        self.line_block_transform(|lines| lines.iter().rev().cloned().collect());
    }

    pub fn unique_lines(&mut self) {
        self.line_block_transform(|lines| {
            let mut seen = std::collections::HashSet::new();
            lines.iter().filter(|l| seen.insert((*l).clone())).cloned().collect()
        });
    }

    fn line_block_transform(&mut self, f: impl Fn(&[String]) -> Vec<String>) {
        self.each_selection(|e, s| {
            let (sl, el) = if s.is_empty() {
                (0, e.buffer.line_count().saturating_sub(1))
            } else {
                let (sl, _) = e.buffer.offset_to_line_col(s.start());
                let (el, ec) = e.buffer.offset_to_line_col(s.end());
                (sl, if ec == 0 && el > sl { el - 1 } else { el })
            };
            if el <= sl {
                return s;
            }
            let (a, _) = e.line_char_range(sl);
            let (_, b) = e.line_char_range(el);
            let block = e.buffer.rope().slice(a..b).to_string();
            let had_nl = block.ends_with('\n');
            let lines: Vec<String> = block.trim_end_matches('\n').split('\n').map(str::to_string).collect();
            let out = f(&lines);
            let mut rebuilt = out.join("\n");
            if had_nl {
                rebuilt.push('\n');
            }
            if rebuilt == block {
                return s;
            }
            e.buffer.replace(a, b, &rebuilt);
            Selection::new(a, a + rebuilt.chars().count())
        });
        self.invalidate_goal();
    }

    /// Swap the characters around the cursor (Ctrl+T).
    pub fn transpose(&mut self) {
        self.each_selection(|e, s| {
            if !s.is_empty() {
                return s;
            }
            let len = e.buffer.len_chars();
            let h = s.head;
            if len < 2 {
                return s;
            }
            let (i, j) = if h >= len { (len - 2, len - 1) } else if h == 0 { (0, 1) } else { (h - 1, h) };
            let a = e.char_at(i).unwrap_or(' ');
            let b = e.char_at(j).unwrap_or(' ');
            if a == '\n' || b == '\n' {
                return s;
            }
            e.buffer.replace(i, j + 1, &format!("{b}{a}"));
            Selection::cursor((j + 1).min(len))
        });
        self.invalidate_goal();
    }

    /// Strip trailing whitespace from every line and make sure the buffer
    /// ends with exactly one newline. Cursors keep their line/column (clamped).
    /// Returns true if anything changed.
    pub fn clean_on_save(&mut self, trim_trailing: bool, final_newline: bool) -> bool {
        let sels: Vec<((usize, usize), (usize, usize))> = self
            .buffer
            .selections
            .all()
            .iter()
            .map(|s| (self.buffer.offset_to_line_col(s.anchor), self.buffer.offset_to_line_col(s.head)))
            .collect();
        let mut changed = false;
        self.buffer.begin_transaction();
        if trim_trailing {
            let n = self.buffer.line_count();
            for line in (0..n).rev() {
                let text = self.line_text(line);
                let trimmed_len = text.trim_end_matches([' ', '\t']).chars().count();
                let full = text.chars().count();
                if trimmed_len < full {
                    let start = self.offset_at(line, trimmed_len);
                    self.buffer.delete(start, start + (full - trimmed_len));
                    changed = true;
                }
            }
        }
        if final_newline {
            let len = self.buffer.len_chars();
            if len > 0 && self.char_at(len - 1) != Some('\n') {
                self.buffer.insert(len, "\n");
                changed = true;
            }
        }
        self.buffer.end_transaction();
        if changed {
            let new_sels = sels
                .iter()
                .map(|((al, ac), (hl, hc))| Selection::new(self.offset_at(*al, *ac), self.offset_at(*hl, *hc)))
                .collect();
            self.buffer.selections.set_all(new_sels);
        }
        changed
    }

    /// Scroll so the primary cursor's line is centered / at top / at bottom.
    pub fn scroll_cursor(&mut self, where_: ScrollTo) {
        if self.soft_wrap() {
            self.scroll_cursor_rows(where_);
            return;
        }
        let (line, _) = self.buffer.offset_to_line_col(self.head());
        let rows = self.viewport.height_rows.max(1);
        let line = line as u32;
        self.viewport.top_line = match where_ {
            ScrollTo::Center => line.saturating_sub(rows / 2),
            ScrollTo::Top => line,
            ScrollTo::Bottom => line.saturating_sub(rows.saturating_sub(1)),
        };
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollTo {
    Center,
    Top,
    Bottom,
}

fn shift_sel(s: Selection, delta: isize) -> Selection {
    let f = |p: usize| (p as isize + delta).max(0) as usize;
    Selection::new(f(s.anchor), f(s.head))
}

/// `true` for characters that are part of an identifier "word".
pub fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn is_bracket(c: char) -> bool {
    matches!(c, '(' | ')' | '[' | ']' | '{' | '}')
}

/// The auto-close partner for an opening bracket/quote, if any.
fn close_for(c: char) -> Option<char> {
    match c {
        '(' => Some(')'),
        '[' => Some(']'),
        '{' => Some('}'),
        '"' => Some('"'),
        '\'' => Some('\''),
        '`' => Some('`'),
        _ => None,
    }
}

fn is_closer(c: char) -> bool {
    matches!(c, ')' | ']' | '}' | '"' | '\'' | '`')
}

#[cfg(test)]
mod edit_ops_tests {
    use super::*;
    use ide_buffer::{Buffer, BufferId};

    /// The old whole-text scan, kept as the reference for `occurrences_in`.
    fn occurrences_reference(text: &str, needle: &str, whole_word: bool) -> Vec<(usize, usize)> {
        let n: Vec<char> = needle.chars().collect();
        let text: Vec<char> = text.chars().collect();
        let mut out = Vec::new();
        let mut i = 0;
        while !n.is_empty() && i + n.len() <= text.len() {
            if text[i..i + n.len()] == n[..] {
                let ok = !whole_word || ((i == 0 || !is_word_char(text[i - 1])) && (i + n.len() >= text.len() || !is_word_char(text[i + n.len()])));
                if ok {
                    out.push((i, i + n.len()));
                    i += n.len();
                    continue;
                }
            }
            i += 1;
        }
        out
    }

    #[test]
    fn occurrences_match_the_char_scan_randomized() {
        let mut x: u64 = 5;
        let mut rnd = |m: usize| {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (x >> 33) as usize % m.max(1)
        };
        let parts = ["ab", "a", "b", " ", "_", "é", "日", "\n", "aba", "x"];
        for _ in 0..3000 {
            let text: String = (0..rnd(40)).map(|_| parts[rnd(parts.len())]).collect();
            let needle: String = (0..1 + rnd(3)).map(|_| parts[rnd(4)]).collect();
            let whole = rnd(2) == 0;
            let e = ed(&text);
            let want = occurrences_reference(&text, &needle, whole);
            assert_eq!(e.occurrences(&needle, whole), want, "{text:?} {needle:?} {whole}");
            let n = text.chars().count();
            let b = rnd(n + 1);
            // From 0: exactly the reference's matches up to the end.
            let inside: Vec<(usize, usize)> = want.iter().copied().filter(|m| m.1 <= b).collect();
            assert_eq!(e.occurrences_in(&needle, whole, 0..b), inside, "{text:?} {needle:?} {whole} 0..{b}");
            // Any window: only matches inside it, each one a real match.
            let a = rnd(n + 1);
            for m in e.occurrences_in(&needle, whole, a..b.max(a)) {
                assert!(m.0 >= a && m.1 <= b.max(a));
                let t: String = text.chars().skip(m.0).take(m.1 - m.0).collect();
                assert_eq!(t, needle);
            }
        }
    }

    fn ed(text: &str) -> Editor {
        Editor::new(Buffer::from_text(BufferId(1), text))
    }
    fn at(e: &mut Editor, off: usize) {
        e.move_cursor_to(off);
    }
    fn sel(e: &mut Editor, a: usize, h: usize) {
        e.set_selection(Selection::new(a, h));
    }

    #[test]
    fn word_motions() {
        let mut e = ed("foo bar_baz  qux");
        at(&mut e, 0);
        e.move_word_right(false);
        assert_eq!(e.head(), 3, "to the end of 'foo'");
        e.move_word_right(false);
        assert_eq!(e.head(), 11, "to the end of 'bar_baz'");
        e.move_word_left(false);
        assert_eq!(e.head(), 4, "back to start of 'bar_baz'");
    }

    #[test]
    fn duplicate_and_delete_line() {
        let mut e = ed("alpha\nbeta\n");
        at(&mut e, 0);
        e.duplicate_line();
        assert_eq!(e.buffer.text(), "alpha\nalpha\nbeta\n");
        assert_eq!(e.head(), 6, "cursor moves onto the copy");
        e.delete_line();
        assert_eq!(e.buffer.text(), "alpha\nbeta\n");
    }

    #[test]
    fn move_line_down_then_up_roundtrips() {
        let mut e = ed("one\ntwo\nthree\n");
        at(&mut e, 0); // on "one"
        e.move_line_down();
        assert_eq!(e.buffer.text(), "two\none\nthree\n");
        assert_eq!(e.head(), 4);
        e.move_line_up();
        assert_eq!(e.buffer.text(), "one\ntwo\nthree\n");
        assert_eq!(e.head(), 0);
    }

    #[test]
    fn move_line_down_last_no_newline() {
        let mut e = ed("a\nb");
        at(&mut e, 0);
        e.move_line_down();
        assert_eq!(e.buffer.text(), "b\na");
    }

    #[test]
    fn move_selected_block_down() {
        let mut e = ed("a\nb\nc\nd\n");
        sel(&mut e, 0, 3); // "a\nb"
        e.move_line_down();
        assert_eq!(e.buffer.text(), "c\na\nb\nd\n");
        assert_eq!(*e.buffer.selections.primary(), Selection::new(2, 5));
    }

    #[test]
    fn indent_and_dedent_block() {
        let mut e = ed("a\nb\n");
        sel(&mut e, 0, 3);
        e.indent("  ");
        assert_eq!(e.buffer.text(), "  a\n  b\n");
        e.dedent(2);
        assert_eq!(e.buffer.text(), "a\nb\n");
    }

    #[test]
    fn autopair_inserts_and_skips() {
        let mut e = ed("");
        e.type_char_autopair('(');
        assert_eq!(e.buffer.text(), "()");
        assert_eq!(e.head(), 1, "cursor between the pair");
        e.type_char_autopair(')');
        assert_eq!(e.buffer.text(), "()", "skips over existing closer");
        assert_eq!(e.head(), 2);
    }

    #[test]
    fn closer_auto_outdents() {
        let mut e = ed("fn f() {\n        ");
        let end = e.buffer.len_chars();
        at(&mut e, end);
        e.type_char_autopair('}');
        assert_eq!(e.buffer.text(), "fn f() {\n}");
    }

    #[test]
    fn backspace_smart_removes_empty_pair() {
        let mut e = ed("");
        e.type_char_autopair('[');
        e.backspace_smart();
        assert_eq!(e.buffer.text(), "");
    }

    #[test]
    fn backspace_smart_eats_soft_tab() {
        let mut e = ed("        x");
        at(&mut e, 8);
        e.backspace_smart();
        assert_eq!(e.buffer.text(), "    x");
    }

    #[test]
    fn newline_preserves_indent() {
        let mut e = ed("    x");
        at(&mut e, 5); // end of line
        e.insert_newline("    ");
        assert_eq!(e.buffer.text(), "    x\n    ");
    }

    #[test]
    fn newline_between_braces_splits() {
        let mut e = ed("{}");
        at(&mut e, 1); // between braces
        e.insert_newline("    ");
        assert_eq!(e.buffer.text(), "{\n    \n}");
    }

    #[test]
    fn newline_below_and_above() {
        let mut e = ed("  foo\nbar");
        at(&mut e, 3);
        e.newline_below("  ");
        assert_eq!(e.buffer.text(), "  foo\n  \nbar");
        assert_eq!(e.head(), 8);
        e.newline_above("  ");
        assert_eq!(e.buffer.text(), "  foo\n  \n  \nbar");
    }

    #[test]
    fn selected_text_reads_range() {
        let mut e = ed("hello world");
        sel(&mut e, 0, 5);
        assert_eq!(e.selected_text().as_deref(), Some("hello"));
    }

    #[test]
    fn multi_cursor_typing_keeps_offsets_in_sync() {
        let mut e = ed("a\nb\nc\n");
        e.set_selections(vec![Selection::cursor(0), Selection::cursor(2), Selection::cursor(4)]);
        e.type_text("xy");
        assert_eq!(e.buffer.text(), "xya\nxyb\nxyc\n");
        let heads: Vec<usize> = e.buffer.selections.all().iter().map(|s| s.head).collect();
        assert_eq!(heads, vec![2, 6, 10]);
        e.backspace();
        assert_eq!(e.buffer.text(), "xa\nxb\nxc\n");
        assert!(e.undo());
        assert_eq!(e.buffer.text(), "xya\nxyb\nxyc\n", "multi-cursor backspace is one undo step");
    }

    #[test]
    fn select_next_occurrence_adds_cursors() {
        let mut e = ed("foo bar foo baz foo");
        at(&mut e, 1);
        e.select_next_occurrence();
        assert_eq!(*e.buffer.selections.primary(), Selection::new(0, 3));
        e.select_next_occurrence();
        assert_eq!(e.buffer.selections.len(), 2);
        assert_eq!(*e.buffer.selections.primary(), Selection::new(8, 11));
        e.select_next_occurrence();
        assert_eq!(e.buffer.selections.len(), 3);
        e.select_next_occurrence();
        assert_eq!(e.buffer.selections.len(), 3, "no more matches: unchanged");
        e.type_text("X");
        assert_eq!(e.buffer.text(), "X bar X baz X");
    }

    #[test]
    fn select_all_occurrences_is_whole_word() {
        let mut e = ed("foo foobar foo");
        at(&mut e, 0);
        e.select_all_occurrences();
        assert_eq!(e.buffer.selections.len(), 2);
    }

    #[test]
    fn add_cursor_below_and_type() {
        let mut e = ed("aaa\nbb\ncccc\n");
        at(&mut e, 3);
        e.add_cursor_vertical(true);
        e.add_cursor_vertical(true);
        assert_eq!(e.buffer.selections.len(), 3);
        e.type_text("!");
        assert_eq!(e.buffer.text(), "aaa!\nbb!\nccc!c\n");
    }

    #[test]
    fn toggle_line_comment_roundtrip() {
        let mut e = ed("fn a() {\n    x();\n\n    y();\n}\n");
        sel(&mut e, 9, 24);
        e.toggle_line_comment("//");
        assert_eq!(e.buffer.text(), "fn a() {\n    // x();\n\n    // y();\n}\n");
        e.toggle_line_comment("//");
        assert_eq!(e.buffer.text(), "fn a() {\n    x();\n\n    y();\n}\n");
    }

    #[test]
    fn toggle_comment_single_line_keeps_cursor() {
        let mut e = ed("let x = 1;\n");
        at(&mut e, 4);
        e.toggle_line_comment("//");
        assert_eq!(e.buffer.text(), "// let x = 1;\n");
        assert_eq!(e.head(), 7);
    }

    #[test]
    fn join_lines_collapses_whitespace() {
        let mut e = ed("foo  \n    bar\nbaz");
        at(&mut e, 0);
        e.join_lines();
        assert_eq!(e.buffer.text(), "foo bar\nbaz");
        assert_eq!(e.head(), 3);
    }

    #[test]
    fn delete_word_left_and_right() {
        let mut e = ed("hello big world");
        at(&mut e, 9);
        e.delete_word_left();
        assert_eq!(e.buffer.text(), "hello  world");
        e.delete_word_right();
        assert_eq!(e.buffer.text(), "hello ");
    }

    #[test]
    fn delete_to_line_start_end() {
        let mut e = ed("abc def\nx");
        at(&mut e, 3);
        e.delete_to_line_end();
        assert_eq!(e.buffer.text(), "abc\nx");
        e.delete_to_line_start();
        assert_eq!(e.buffer.text(), "\nx");
    }

    #[test]
    fn smart_home_toggles() {
        let mut e = ed("    code");
        at(&mut e, 8);
        e.move_home(false);
        assert_eq!(e.head(), 4);
        e.move_home(false);
        assert_eq!(e.head(), 0);
        e.move_home(false);
        assert_eq!(e.head(), 4);
    }

    #[test]
    fn vertical_goal_column_survives_short_lines() {
        let mut e = ed("abcdef\nx\nabcdef");
        at(&mut e, 5);
        e.move_down(false);
        assert_eq!(e.head(), 8, "clamped to short line");
        e.move_down(false);
        assert_eq!(e.head(), 14, "goal column restored");
    }

    #[test]
    fn matching_bracket_and_jump() {
        let mut e = ed("f(a, (b))");
        assert_eq!(e.matching_bracket(1), Some(8));
        assert_eq!(e.matching_bracket(8), Some(1));
        at(&mut e, 1);
        e.move_to_matching_bracket(false);
        assert_eq!(e.head(), 8);
        // Right after an opener counts as on it.
        at(&mut e, 6);
        e.move_to_matching_bracket(false);
        assert_eq!(e.head(), 7);
        // Not on a bracket: jump to the enclosing pair's opener.
        at(&mut e, 3);
        e.move_to_matching_bracket(false);
        assert_eq!(e.head(), 1);
    }

    #[test]
    fn expand_selection_word_then_brackets_then_line() {
        let mut e = ed("call(foo, bar)\n");
        at(&mut e, 6);
        e.expand_selection();
        assert_eq!(*e.buffer.selections.primary(), Selection::new(5, 8), "word");
        e.expand_selection();
        assert_eq!(*e.buffer.selections.primary(), Selection::new(5, 13), "inside parens");
        e.expand_selection();
        assert_eq!(*e.buffer.selections.primary(), Selection::new(4, 14), "with parens");
        e.expand_selection();
        assert_eq!(*e.buffer.selections.primary(), Selection::new(0, 15), "line");
        e.shrink_selection();
        assert_eq!(*e.buffer.selections.primary(), Selection::new(4, 14));
    }

    #[test]
    fn case_transforms() {
        let mut e = ed("hello_world");
        sel(&mut e, 0, 11);
        e.to_camel_case();
        assert_eq!(e.buffer.text(), "helloWorld");
        e.to_snake_case();
        assert_eq!(e.buffer.text(), "hello_world");
        e.to_uppercase();
        assert_eq!(e.buffer.text(), "HELLO_WORLD");
    }

    #[test]
    fn sort_and_unique_lines() {
        let mut e = ed("b\na\nb\nc\n");
        e.select_all();
        e.sort_lines(false);
        assert_eq!(e.buffer.text(), "a\nb\nb\nc\n");
        e.unique_lines();
        assert_eq!(e.buffer.text(), "a\nb\nc\n");
    }

    #[test]
    fn transpose_swaps() {
        let mut e = ed("ab");
        at(&mut e, 1);
        e.transpose();
        assert_eq!(e.buffer.text(), "ba");
        assert_eq!(e.head(), 2);
    }

    #[test]
    fn clean_on_save_trims_and_adds_newline() {
        let mut e = ed("a  \nb\t\nc");
        at(&mut e, 8);
        assert!(e.clean_on_save(true, true));
        assert_eq!(e.buffer.text(), "a\nb\nc\n");
        assert_eq!(e.head(), 5);
    }

    #[test]
    fn copy_paste_multi_cursor_roundtrip() {
        let mut e = ed("one\ntwo\n");
        e.set_selections(vec![Selection::new(0, 3), Selection::new(4, 7)]);
        let (text, linewise) = e.copy_text();
        assert_eq!(text, "one\ntwo");
        assert!(!linewise);
        e.set_selections(vec![Selection::cursor(3), Selection::cursor(7)]);
        e.paste(&text, false);
        assert_eq!(e.buffer.text(), "oneone\ntwotwo\n");
    }

    #[test]
    fn linewise_paste_inserts_above() {
        let mut e = ed("a\nb\n");
        at(&mut e, 2);
        e.paste("z\n", true);
        assert_eq!(e.buffer.text(), "a\nz\nb\n");
        assert_eq!(e.head(), 4);
    }

    #[test]
    fn split_selection_into_lines_places_cursor_at_ends() {
        let mut e = ed("ab\ncd\nef\n");
        sel(&mut e, 0, 7);
        e.split_selection_into_lines();
        let heads: Vec<usize> = e.buffer.selections.all().iter().map(|s| s.head).collect();
        assert_eq!(heads, vec![2, 5, 8]);
    }

    #[test]
    fn a_word_typed_at_several_cursors_is_one_undo() {
        let mut e = ed("a\nb\nc\n");
        e.set_selections(vec![Selection::cursor(1), Selection::cursor(3), Selection::cursor(5)]);
        for ch in "qux".chars() {
            e.type_char_autopair(ch);
        }
        assert_eq!(e.buffer.text(), "aqux\nbqux\ncqux\n");
        e.undo();
        assert_eq!(e.buffer.text(), "a\nb\nc\n");
        e.redo();
        assert_eq!(e.buffer.text(), "aqux\nbqux\ncqux\n");
        // A different kind of edit is its own step.
        e.backspace();
        assert_eq!(e.buffer.text(), "aqu\nbqu\ncqu\n");
        e.undo();
        assert_eq!(e.buffer.text(), "aqux\nbqux\ncqux\n");
    }

}
