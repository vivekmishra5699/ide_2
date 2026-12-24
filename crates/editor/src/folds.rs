//! Code folding.
//!
//! A fold hides the lines after a header line, up to and including its last
//! line. Folds are stored as buffer anchors so they follow edits; they are
//! re-resolved (and re-anchored at the current version) whenever the buffer
//! version moves, which also lets the buffer prune its anchor edit log.
//!
//! Foldable regions come from the language's grammar when the app has
//! handed them over for the current buffer version (`set_syntax_folds`:
//! tree-sitter, or a language server's `foldingRange`); otherwise they are
//! indentation based: the lines below a header that are indented deeper
//! than it (blank lines inside the block included), which works for every
//! language, with or without a grammar.

use ide_buffer::{Anchor, Bias, Buffer};

#[derive(Debug, Default, Clone)]
pub struct FoldState {
    /// `(header line start, end of last hidden line)` anchors.
    anchors: Vec<(Anchor, Anchor)>,
    /// Resolved `(header_line, last_hidden_line)`, sorted, non-overlapping
    /// (nested folds collapse into their outermost fold).
    resolved: Vec<(u32, u32)>,
    /// Buffer version `resolved` is valid for.
    version: u64,
    /// Foldable regions from the grammar, `(header, last line)` sorted by
    /// header, and the buffer version they describe.
    syntax: Option<(u64, Vec<(u32, u32)>)>,
    /// Folds restored from the last session that the indentation could
    /// not place (a Markdown section), with the line count they were
    /// saved for: tried again when the grammar's regions arrive (if the
    /// text still has that many lines).
    pending: Option<(usize, Vec<u32>)>,
}

impl FoldState {
    /// Resolved folds `(header_line, last_hidden_line)`, sorted.
    pub fn ranges(&self) -> &[(u32, u32)] {
        &self.resolved
    }

    pub fn is_empty(&self) -> bool {
        self.resolved.is_empty()
    }

    /// The grammar's foldable regions, when they describe buffer `version`.
    pub fn syntax_ranges(&self, version: u64) -> Option<&[(u32, u32)]> {
        self.syntax.as_ref().filter(|(v, _)| *v == version).map(|(_, r)| r.as_slice())
    }

    /// Whether the grammar has handed over regions for some version.
    pub fn has_syntax(&self) -> bool {
        self.syntax.is_some()
    }

    /// The fold hiding `line`, if any.
    pub fn hiding(&self, line: u32) -> Option<(u32, u32)> {
        let i = self.resolved.partition_point(|&(h, _)| h < line);
        // Candidate: the last fold whose header is before `line`.
        let f = *self.resolved.get(i.checked_sub(1)?)?;
        (line > f.0 && line <= f.1).then_some(f)
    }

    pub fn is_hidden(&self, line: u32) -> bool {
        self.hiding(line).is_some()
    }

    /// Fold whose header is `line`.
    pub fn header_at(&self, line: u32) -> Option<(u32, u32)> {
        self.resolved.binary_search_by_key(&line, |&(h, _)| h).ok().map(|i| self.resolved[i])
    }

    /// First visible line strictly after `line` (`None` past the end).
    pub fn next_visible(&self, line: u32, line_count: u32) -> Option<u32> {
        let mut l = line + 1;
        if let Some((_, end)) = self.hiding(l) {
            l = end + 1;
        }
        (l < line_count).then_some(l)
    }

    /// First visible line strictly before `line`.
    pub fn prev_visible(&self, line: u32) -> Option<u32> {
        let l = line.checked_sub(1)?;
        Some(self.hiding(l).map(|(h, _)| h).unwrap_or(l))
    }

    /// `line` if visible, else the header of the fold hiding it.
    pub fn visible_at_or_before(&self, line: u32) -> u32 {
        self.hiding(line).map(|(h, _)| h).unwrap_or(line)
    }

    /// Number of visible lines in `[a, b)`.
    pub fn rows_between(&self, a: u32, b: u32) -> u32 {
        if b <= a {
            return 0;
        }
        let mut hidden = 0;
        for &(h, e) in &self.resolved {
            let s = h + 1;
            let lo = s.max(a);
            let hi = (e + 1).min(b);
            if hi > lo {
                hidden += hi - lo;
            }
        }
        (b - a) - hidden
    }

    /// Re-resolve after edits. Returns true when anything changed.
    fn sync(&mut self, buf: &mut Buffer) -> bool {
        if self.version == buf.version() {
            return false;
        }
        let mut out: Vec<(u32, u32)> = Vec::with_capacity(self.anchors.len());
        for &(a, b) in &self.anchors {
            // A fold whose text was deleted (or the whole buffer replaced)
            // is gone, not stretched over what was inserted there.
            let Some((sa, sb)) = buf.resolve_span(a, b) else { continue };
            let (h, _) = buf.offset_to_line_col(sa);
            let (e, _) = buf.offset_to_line_col(sb);
            if e > h {
                out.push((h as u32, e as u32));
            }
        }
        self.set_resolved(buf, out);
        true
    }

    /// Sort, drop folds nested in another, re-anchor at the current version.
    fn set_resolved(&mut self, buf: &mut Buffer, mut ranges: Vec<(u32, u32)>) {
        ranges.sort_unstable();
        let mut merged: Vec<(u32, u32)> = Vec::with_capacity(ranges.len());
        for r in ranges {
            match merged.last_mut() {
                Some(last) if r.0 <= last.1 => {
                    // Nested or overlapping: the outer fold wins.
                    if r.0 == last.0 {
                        last.1 = last.1.max(r.1);
                    }
                }
                _ => merged.push(r),
            }
        }
        self.anchors = merged
            .iter()
            .map(|&(h, e)| {
                let start = buf.line_col_to_offset(h as usize, 0).unwrap_or(0);
                let end_line_len = buf.line(e as usize).map(|t| t.trim_end_matches(['\n', '\r']).chars().count()).unwrap_or(0);
                let end = buf.line_col_to_offset(e as usize, end_line_len).unwrap_or(buf.len_chars());
                (buf.anchor_at(start, Bias::Left), buf.anchor_at(end, Bias::Right))
            })
            .collect();
        self.resolved = merged;
        self.version = buf.version();
        // Every live anchor is now at the current version, so older log
        // entries can never be needed again.
        buf.prune_edit_log(self.version);
    }
}

fn indent_of(buf: &Buffer, line: usize, tab: usize) -> Option<usize> {
    let t = buf.line(line)?;
    let t = t.trim_end_matches(['\n', '\r']);
    if t.trim().is_empty() {
        return None;
    }
    let mut w = 0;
    for c in t.chars() {
        match c {
            ' ' => w += 1,
            '\t' => w += tab - (w % tab),
            _ => break,
        }
    }
    Some(w)
}

/// `indent_of` for every line (`None` for a blank one), read from the rope
/// chunk by chunk.
pub fn line_indents(buf: &Buffer, tab: usize) -> Vec<Option<usize>> {
    let rope = buf.rope();
    let mut out = Vec::with_capacity(rope.len_lines());
    for line in rope.lines() {
        let (mut w, mut leading, mut blank) = (0usize, true, true);
        for c in line.chars() {
            if leading {
                match c {
                    ' ' => {
                        w += 1;
                        continue;
                    }
                    '\t' => {
                        w += tab - (w % tab);
                        continue;
                    }
                    _ => leading = false,
                }
            }
            if !c.is_whitespace() {
                blank = false;
                break;
            }
        }
        out.push((!blank).then_some(w));
    }
    out
}

/// Every indentation region `(header, last line)`, sorted by header, in
/// one pass over `line_indents` (nested regions included).
pub fn indent_ranges(indents: &[Option<usize>]) -> Vec<(u32, u32)> {
    let mut out = Vec::new();
    // Open headers: (line, indent, index in `out` once closed).
    let mut stack: Vec<(usize, usize)> = Vec::new();
    let mut last_text: Option<usize> = None;
    let mut order: Vec<(u32, u32)> = Vec::new();
    for (l, ind) in indents.iter().enumerate() {
        let Some(ind) = *ind else { continue };
        while let Some(&(h, hi)) = stack.last() {
            if ind <= hi {
                stack.pop();
                if let Some(lt) = last_text.filter(|&lt| lt > h) {
                    order.push((h as u32, lt as u32));
                }
            } else {
                break;
            }
        }
        stack.push((l, ind));
        last_text = Some(l);
    }
    while let Some((h, _)) = stack.pop() {
        if let Some(lt) = last_text.filter(|&lt| lt > h) {
            order.push((h as u32, lt as u32));
        }
    }
    out.append(&mut order);
    out.sort_unstable();
    out
}

/// `indent_fold_range` over precomputed `line_indents`.
fn fold_range_in(indents: &[Option<usize>], line: u32) -> Option<(u32, u32)> {
    let base = (*indents.get(line as usize)?)?;
    let mut last = line as usize;
    for (l, ind) in indents.iter().enumerate().skip(line as usize + 1) {
        match ind {
            None => continue,
            Some(i) if *i > base => last = l,
            Some(_) => break,
        }
    }
    (last > line as usize).then_some((line, last as u32))
}

/// Indentation-based foldable region with header `line`:
/// `(line, last deeper-indented line)`, or `None`.
pub fn indent_fold_range(buf: &Buffer, line: u32) -> Option<(u32, u32)> {
    let n = buf.line_count();
    let base = indent_of(buf, line as usize, 4)?;
    let mut last = line as usize;
    for l in line as usize + 1..n {
        match indent_of(buf, l, 4) {
            None => continue,
            Some(i) if i > base => last = l,
            Some(_) => break,
        }
    }
    (last > line as usize).then_some((line, last as u32))
}

impl crate::editor::Editor {
    /// Bring folds up to date with the buffer. Also unfolds any fold the
    /// primary cursor ended up inside (search, go-to-line, an edit) and keeps
    /// the viewport's top line visible.
    pub fn sync_folds(&mut self) {
        let changed = self.folds.sync(&mut self.buffer);
        if self.folds.is_empty() {
            if changed || self.buffer.edit_log_len() > 0 {
                // No anchors are alive: the whole log is dead weight.
                let v = self.buffer.version();
                self.buffer.prune_edit_log(v);
            }
            return;
        }
        let head = self.buffer.selections.primary().head;
        let (cl, _) = self.buffer.offset_to_line_col(head);
        if let Some((h, _)) = self.folds.hiding(cl as u32) {
            self.unfold_line(h);
        }
        let top = self.folds.visible_at_or_before(self.viewport.top_line);
        if top != self.viewport.top_line {
            self.viewport.top_line = top;
        }
    }

    /// The grammar's foldable regions for this buffer version (`version`
    /// is the buffer version they were computed for; stale ones are kept
    /// but unused until the next arrive). Folds restored before they came
    /// are placed now.
    pub fn set_syntax_folds(&mut self, version: u64, ranges: Vec<(u32, u32)>) {
        self.folds.syntax = Some((version, ranges));
        if version != self.buffer.version() {
            return;
        }
        if let Some((lines, headers)) = self.folds.pending.take() {
            if lines == self.buffer.line_count() {
                for h in headers {
                    self.restore_fold(h);
                }
            }
        }
    }

    /// The grammar's regions when they match the buffer (else `None`).
    fn syntax_now(&self) -> Option<&[(u32, u32)]> {
        self.folds.syntax_ranges(self.buffer.version())
    }

    /// Whether `line` heads a foldable region, by the grammar (`None` when
    /// its regions are not up to date: the caller guesses by indentation).
    pub fn syntax_fold_header(&self, line: u32) -> Option<bool> {
        let r = self.syntax_now()?;
        Some(r.binary_search_by_key(&line, |&(h, _)| h).is_ok())
    }

    /// Every foldable region `(header, last line)`, sorted: the grammar's,
    /// else by indentation.
    pub fn fold_candidates(&self) -> Vec<(u32, u32)> {
        match self.syntax_now() {
            Some(r) => r.to_vec(),
            None => indent_ranges(&line_indents(&self.buffer, 4)),
        }
    }

    /// Fold all these regions at once (Fold Level N, fold the functions).
    pub fn fold_ranges(&mut self, ranges: &[(u32, u32)]) {
        self.folds.sync(&mut self.buffer);
        let mut r = self.folds.resolved.clone();
        r.extend(ranges.iter().copied().filter(|(h, e)| e > h));
        self.folds.set_resolved(&mut self.buffer, r);
        self.move_out_of_folds();
    }

    /// Put back a fold saved with the session (its header line): the
    /// grammar's region there, else the indentation's; when neither is
    /// known yet, once the grammar's regions arrive.
    pub fn restore_fold(&mut self, header: u32) -> bool {
        self.folds.sync(&mut self.buffer);
        if let Some(r) = self.syntax_now() {
            let hit = r.binary_search_by_key(&header, |&(h, _)| h).ok().map(|i| r[i]);
            return match hit {
                Some((h, e)) => {
                    self.fold_lines(h, e);
                    true
                }
                None => false,
            };
        }
        if indent_fold_range(&self.buffer, header).is_some() {
            return self.fold_at(header);
        }
        let lines = self.buffer.line_count();
        match &mut self.folds.pending {
            Some((pl, hs)) if *pl == lines => hs.push(header),
            p => *p = Some((lines, vec![header])),
        }
        false
    }

    /// Fold the region headed by `line` (or the innermost one enclosing
    /// it): the grammar's when known, else by indentation. Returns false
    /// when there is nothing to fold.
    pub fn fold_at(&mut self, line: u32) -> bool {
        self.folds.sync(&mut self.buffer);
        if let Some(r) = self.syntax_now() {
            // Innermost region covering `line` that is not folded yet.
            let end = r.partition_point(|&(h, _)| h <= line);
            let found = r[..end].iter().rev().take(5000).copied().find(|&(h, e)| e >= line && self.folds.header_at(h).is_none());
            return match found {
                Some((h, e)) => {
                    let mut all = self.folds.resolved.clone();
                    all.push((h, e));
                    self.folds.set_resolved(&mut self.buffer, all);
                    self.move_out_of_folds();
                    true
                }
                None => false,
            };
        }
        let mut probe = line as i64;
        // Header of the innermost region containing `line`: walk up to the
        // first line with a smaller indent whose region covers `line`.
        while probe >= 0 {
            if let Some((h, e)) = indent_fold_range(&self.buffer, probe as u32) {
                if e >= line && self.folds.header_at(h).is_none() {
                    let mut r = self.folds.resolved.clone();
                    r.push((h, e));
                    self.folds.set_resolved(&mut self.buffer, r);
                    self.move_out_of_folds();
                    return true;
                }
            }
            probe -= 1;
        }
        false
    }

    /// Unfold the fold headed by, or hiding, `line`.
    pub fn unfold_line(&mut self, line: u32) -> bool {
        self.folds.sync(&mut self.buffer);
        let before = self.folds.resolved.len();
        let r: Vec<(u32, u32)> = self
            .folds
            .resolved
            .iter()
            .copied()
            .filter(|&(h, e)| !(h == line || (line > h && line <= e)))
            .collect();
        let changed = r.len() != before;
        if changed {
            self.folds.set_resolved(&mut self.buffer, r);
        }
        changed
    }

    /// Toggle the fold on gutter line `line`.
    pub fn toggle_fold(&mut self, line: u32) {
        if !self.unfold_line(line) {
            self.fold_at(line);
        }
    }

    /// Fold every region (outermost wins): the grammar's when known, else
    /// by indentation.
    pub fn fold_all(&mut self) {
        if let Some(syn) = self.syntax_now() {
            let mut r = Vec::new();
            let mut covered: Option<u32> = None;
            for &(h, e) in syn {
                if covered.is_some_and(|c| h <= c) {
                    continue;
                }
                r.push((h, e));
                covered = Some(e);
            }
            self.folds.set_resolved(&mut self.buffer, r);
            self.move_out_of_folds();
            return;
        }
        // Every line's indent in one pass over the rope (no copy of each
        // line), then the same walk as `indent_fold_range` over it.
        let indents = line_indents(&self.buffer, 4);
        let n = indents.len() as u32;
        let mut r = Vec::new();
        let mut l = 0;
        while l < n {
            if let Some((h, e)) = fold_range_in(&indents, l) {
                r.push((h, e));
                l = e + 1;
            } else {
                l += 1;
            }
        }
        self.folds.set_resolved(&mut self.buffer, r);
        self.move_out_of_folds();
    }

    pub fn unfold_all(&mut self) {
        self.folds.set_resolved(&mut self.buffer, Vec::new());
    }

    /// Fold an arbitrary line range: `header` stays visible, the lines
    /// after it up to `last` are hidden (vim `zf`, `:fold`).
    pub fn fold_lines(&mut self, header: u32, last: u32) {
        if last <= header {
            return;
        }
        self.folds.sync(&mut self.buffer);
        let mut r = self.folds.resolved.clone();
        r.retain(|&(h, e)| !(h >= header && e <= last));
        r.push((header, last));
        self.folds.set_resolved(&mut self.buffer, r);
        self.move_out_of_folds();
    }

    /// Lines that occupy the viewport's rows, top to bottom (at most
    /// `rows + 1`, the last one possibly partially visible).
    pub fn display_lines(&self, rows: usize) -> Vec<u32> {
        let n = self.buffer.line_count() as u32;
        let mut out = Vec::with_capacity(rows + 1);
        let mut l = self.folds.visible_at_or_before(self.viewport.top_line.min(n.saturating_sub(1)));
        if n == 0 {
            return out;
        }
        loop {
            out.push(l);
            if out.len() > rows {
                break;
            }
            match self.folds.next_visible(l, n) {
                Some(x) => l = x,
                None => break,
            }
        }
        out
    }

    /// Cursors left inside a freshly folded region move to its header.
    fn move_out_of_folds(&mut self) {
        let head = self.buffer.selections.primary().head;
        let (l, _) = self.buffer.offset_to_line_col(head);
        if let Some((h, _)) = self.folds.hiding(l as u32) {
            let off = self.buffer.line_col_to_offset(h as usize, 0).unwrap_or(0);
            let end = self.buffer.line(h as usize).map(|t| t.trim_end_matches(['\n', '\r']).chars().count()).unwrap_or(0);
            self.move_cursor_to(off + end);
        }
        self.viewport.top_line = self.folds.visible_at_or_before(self.viewport.top_line);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::Editor;
    use ide_buffer::{Buffer, BufferId};

    fn ed(text: &str) -> Editor {
        Editor::new(Buffer::from_text(BufferId(1), text))
    }

    const SRC: &str = "fn a() {\n    one;\n    two;\n}\nfn b() {\n    three;\n}\n";

    #[test]
    fn indent_region_hides_the_body_only() {
        let e = ed(SRC);
        assert_eq!(indent_fold_range(&e.buffer, 0), Some((0, 2)));
        assert_eq!(indent_fold_range(&e.buffer, 1), None);
    }

    #[test]
    fn fold_hides_lines_and_rows_skip_them() {
        let mut e = ed(SRC);
        assert!(e.fold_at(0));
        assert!(e.folds.is_hidden(1) && e.folds.is_hidden(2) && !e.folds.is_hidden(3));
        e.viewport.height_rows = 10;
        assert_eq!(e.display_lines(10), vec![0, 3, 4, 5, 6, 7]);
        assert_eq!(e.folds.rows_between(0, 4), 2);
        // Folding from inside the body folds the enclosing block.
        e.unfold_all();
        assert!(e.fold_at(5));
        assert_eq!(e.folds.ranges(), &[(4, 5)]);
    }

    #[test]
    fn folds_follow_edits_above_them() {
        let mut e = ed(SRC);
        e.fold_at(4);
        assert_eq!(e.folds.ranges(), &[(4, 5)]);
        e.move_cursor_to(0);
        e.type_text("// header\n");
        e.sync_folds();
        assert_eq!(e.folds.ranges(), &[(5, 6)]);
        assert_eq!(e.buffer.edit_log_len(), 0, "edit log pruned once folds re-anchor");
    }

    #[test]
    fn replacing_the_whole_text_drops_folds_instead_of_folding_everything() {
        // Hot exit and a reload from disk delete everything, then insert.
        let mut e = ed(SRC);
        e.fold_at(4);
        let len = e.buffer.len_chars();
        e.buffer.begin_transaction();
        e.buffer.delete(0, len);
        e.buffer.insert(0, SRC);
        e.buffer.end_transaction();
        e.sync_folds();
        assert_eq!(e.folds.ranges(), &[] as &[(u32, u32)]);
        // Deleting a folded region (header to last line) drops it too.
        let mut e = ed(SRC);
        e.fold_at(0);
        assert_eq!(e.folds.ranges(), &[(0, 2)]);
        e.buffer.delete(0, 29);
        e.sync_folds();
        assert_eq!(e.folds.ranges(), &[] as &[(u32, u32)]);
    }

    #[test]
    fn cursor_inside_a_fold_unfolds_it() {
        let mut e = ed(SRC);
        e.fold_at(0);
        let off = e.buffer.line_col_to_offset(1, 2).unwrap();
        e.move_cursor_to(off);
        e.sync_folds();
        assert!(e.folds.is_empty());
    }

    #[test]
    fn vertical_motion_skips_folded_lines() {
        let mut e = ed(SRC);
        e.fold_at(0);
        e.move_cursor_to(0);
        e.move_down(false);
        assert_eq!(e.buffer.offset_to_line_col(e.buffer.selections.primary().head).0, 3);
        e.move_up(false);
        assert_eq!(e.buffer.offset_to_line_col(e.buffer.selections.primary().head).0, 0);
    }

    #[test]
    fn syntax_folds_win_while_current_and_indentation_otherwise() {
        // A Markdown-like text indentation can't fold.
        let mut e = ed("# A\ntext\n## B\nmore\n# C\n");
        assert!(!e.fold_at(0));
        let v = e.buffer.version();
        e.set_syntax_folds(v, vec![(0, 3), (2, 3)]);
        assert_eq!(e.syntax_fold_header(0), Some(true));
        assert_eq!(e.syntax_fold_header(1), Some(false));
        // Innermost region around line 3 first, then the enclosing one.
        assert!(e.fold_at(3));
        assert_eq!(e.folds.ranges(), &[(2, 3)]);
        assert!(e.fold_at(3) || e.fold_at(1));
        assert_eq!(e.folds.ranges(), &[(0, 3)]);
        e.unfold_all();
        e.fold_all();
        assert_eq!(e.folds.ranges(), &[(0, 3)]);
        // After an edit the regions are stale: indentation again.
        e.unfold_all();
        e.move_cursor_to(0);
        e.type_text("x");
        assert_eq!(e.syntax_fold_header(0), None);
        let mut code = ed(SRC);
        let v = code.buffer.version();
        code.set_syntax_folds(v + 1, vec![(0, 5)]);
        assert!(code.fold_at(1));
        assert_eq!(code.folds.ranges(), &[(0, 2)]);
    }

    #[test]
    fn restored_folds_wait_for_the_grammar() {
        let mut e = ed("# A\ntext\n# B\n");
        assert!(!e.restore_fold(0));
        assert!(e.folds.is_empty());
        let v = e.buffer.version();
        e.set_syntax_folds(v, vec![(0, 1)]);
        assert_eq!(e.folds.ranges(), &[(0, 1)]);
    }

    #[test]
    fn indent_ranges_list_nested_regions() {
        let e = ed("a\n  b\n    c\n  d\ne\n  f\n");
        assert_eq!(indent_ranges(&line_indents(&e.buffer, 4)), vec![(0, 3), (1, 2), (4, 5)]);
        let e = ed(SRC);
        let all = indent_ranges(&line_indents(&e.buffer, 4));
        for (h, last) in &all {
            assert_eq!(indent_fold_range(&e.buffer, *h), Some((*h, *last)));
        }
    }
}

#[cfg(test)]
mod indent_array_tests {
    use super::*;
    use ide_buffer::{Buffer, BufferId};

    #[test]
    fn line_indents_match_indent_of_and_ranges_match() {
        let mut x: u64 = 9;
        let mut rnd = |m: usize| {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (x >> 33) as usize % m.max(1)
        };
        let pieces = ["    ", "\t", " ", "x", "fn a() {", "}", "\n", "\r\n", "\u{a0}", "é", "  \n", "\n\n"];
        for _ in 0..300 {
            let text: String = (0..rnd(80)).map(|_| pieces[rnd(pieces.len())]).collect();
            let buf = Buffer::from_text(BufferId(1), &text);
            let ind = line_indents(&buf, 4);
            assert_eq!(ind.len(), buf.line_count());
            for l in 0..buf.line_count() {
                assert_eq!(ind[l], indent_of(&buf, l, 4), "{text:?} line {l}");
                assert_eq!(fold_range_in(&ind, l as u32), indent_fold_range(&buf, l as u32), "{text:?} line {l}");
            }
        }
    }
}
