//! The rows a diff view draws, from two texts.
//!
//! * `FileModel::build(old, new, opts)` — the changes of `new` against
//!   `old` (`hunks::diff_hunks`, or with whitespace ignored), laid out two
//!   ways: `split` rows pair a change's old and new lines side by side (the
//!   side with fewer lines gets filler rows, so both sides stay aligned row
//!   for row), `unified` rows put a change's removed lines above its added
//!   ones. Lines changed in place get word-level ranges (`marks_old` /
//!   `marks_new`, character columns).
//! * `fold_context(rows, n)` — views of many files show only `n` lines of
//!   context around each change; longer unchanged stretches become one
//!   "⋯ N unchanged lines" item.
//! * The structural mode (`diff_syntax.rs`) fills the same model from
//!   syntax trees instead of lines.
//!
//! No UI here: `diff_tab.rs` keeps the models of open diff tabs, and the
//! renderer's `diff_tab_view.rs` draws them.

use std::collections::HashMap;

use crate::hunks::{self, TextHunk};

/// "No line on this side" (a filler row).
pub const NONE: u32 = u32::MAX;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Unchanged (or, in structural mode, changed only in layout).
    Same,
    /// Both sides present and different (split rows only).
    Changed,
    /// Only the old side.
    Removed,
    /// Only the new side.
    Added,
    /// Part of a block that moved (structural mode): the side present is
    /// where it was (old) or where it went (new).
    Moved,
}

/// One row of a layout: a line of each side (`NONE` = filler).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Row {
    pub old: u32,
    pub new: u32,
    pub kind: Kind,
    /// Index into `FileModel::changes`, or `NONE` for an unchanged row.
    pub change: u32,
}

impl Row {
    fn same(old: u32, new: u32) -> Row {
        Row { old, new, kind: Kind::Same, change: NONE }
    }
}

/// One change of the file and where its rows start in each layout.
#[derive(Clone, Debug, Default)]
pub struct Change {
    pub hunk: TextHunk,
    pub split_row: u32,
    pub unified_row: u32,
    /// A moved block (structural mode): `hunk` holds where it was (old) or
    /// where it went (new); `moved_to` is the other end's first line.
    pub moved: Option<u32>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Options {
    /// Whitespace-only changes are not changes (`git diff -w`).
    pub ignore_whitespace: bool,
}

/// Both sides of one file's diff, laid out.
#[derive(Clone, Debug, Default)]
pub struct FileModel {
    pub old: Vec<String>,
    pub new: Vec<String>,
    pub changes: Vec<Change>,
    pub split: Vec<Row>,
    pub unified: Vec<Row>,
    /// Changed character ranges `[a, b)` per line of each side.
    pub marks_old: HashMap<u32, Vec<(u32, u32)>>,
    pub marks_new: HashMap<u32, Vec<(u32, u32)>>,
    pub added: usize,
    pub removed: usize,
    /// Which algorithm made it, for the toolbar ("Text", "Structural ·
    /// TypeScript", "Text · no grammar for this file").
    pub mode: String,
}

/// Lines of `text` without their endings (`\r\n` and `\n`).
pub fn split_lines(text: &str) -> Vec<String> {
    text.lines().map(str::to_string).collect()
}

/// `hunks::diff_hunks` with options (whitespace ignored).
pub fn diff_hunks_opts(old: &str, new: &str, opts: Options) -> Vec<TextHunk> {
    if !opts.ignore_whitespace {
        return hunks::diff_hunks(old, new);
    }
    if old == new {
        return Vec::new();
    }
    let mut o = git2::DiffOptions::new();
    o.context_lines(0).ignore_whitespace(true);
    let Ok(patch) = git2::Patch::from_buffers(old.as_bytes(), None, new.as_bytes(), None, Some(&mut o)) else { return Vec::new() };
    let mut out = Vec::with_capacity(patch.num_hunks());
    for hi in 0..patch.num_hunks() {
        let Ok((h, lines)) = patch.hunk(hi) else { continue };
        let start = |s: u32, n: u32| if n == 0 { s } else { s.saturating_sub(1) };
        let mut hunk = TextHunk { old_start: start(h.old_start(), h.old_lines()), old_lines: h.old_lines(), new_start: start(h.new_start(), h.new_lines()), new_lines: h.new_lines(), old_text: String::new() };
        for li in 0..lines {
            if let Ok(line) = patch.line_in_hunk(hi, li) {
                if line.origin() == '-' {
                    hunk.old_text.push_str(&String::from_utf8_lossy(line.content()));
                }
            }
        }
        // `-w` can report a hunk whose lines differ only in whitespace
        // when they sit next to a real change; nothing else to do.
        out.push(hunk);
    }
    out
}

impl FileModel {
    /// The line diff of `new` against `old`.
    pub fn build(old: &str, new: &str, opts: Options) -> FileModel {
        let hunks = diff_hunks_opts(old, new, opts);
        let mut m = FileModel::from_hunks(split_lines(old), split_lines(new), hunks);
        m.mode = if opts.ignore_whitespace { "Text · whitespace ignored".into() } else { "Text".into() };
        m
    }

    /// Lay out `old` and `new` around `hunks` (sorted, of `new` against
    /// `old`), with word ranges for lines changed in place.
    pub fn from_hunks(old: Vec<String>, new: Vec<String>, hunks: Vec<TextHunk>) -> FileModel {
        let mut m = FileModel { old, new, ..Default::default() };
        let (no, nn) = (m.old.len() as u32, m.new.len() as u32);
        let (mut o, mut n) = (0u32, 0u32);
        for (ci, h) in hunks.into_iter().enumerate() {
            // A hunk past the end (a text without its last newline) is
            // clamped so rows never point outside the lines.
            let (os, ol) = (h.old_start.min(no), h.old_lines.min(no.saturating_sub(h.old_start.min(no))));
            let (ns, nl) = (h.new_start.min(nn), h.new_lines.min(nn.saturating_sub(h.new_start.min(nn))));
            while o < os && n < ns {
                m.split.push(Row::same(o, n));
                m.unified.push(Row::same(o, n));
                o += 1;
                n += 1;
            }
            // Out of step (should not happen with a real diff): show the
            // stragglers as changed rather than misalign the rest.
            while o < os {
                m.split.push(Row { old: o, new: NONE, kind: Kind::Removed, change: ci as u32 });
                m.unified.push(Row { old: o, new: NONE, kind: Kind::Removed, change: ci as u32 });
                o += 1;
            }
            while n < ns {
                m.split.push(Row { old: NONE, new: n, kind: Kind::Added, change: ci as u32 });
                m.unified.push(Row { old: NONE, new: n, kind: Kind::Added, change: ci as u32 });
                n += 1;
            }
            let c = Change { split_row: m.split.len() as u32, unified_row: m.unified.len() as u32, hunk: h, moved: None };
            for i in 0..ol.max(nl) {
                let (a, b) = (if i < ol { os + i } else { NONE }, if i < nl { ns + i } else { NONE });
                let kind = match (a != NONE, b != NONE) {
                    (true, true) => Kind::Changed,
                    (true, false) => Kind::Removed,
                    _ => Kind::Added,
                };
                m.split.push(Row { old: a, new: b, kind, change: ci as u32 });
            }
            for i in 0..ol {
                m.unified.push(Row { old: os + i, new: NONE, kind: Kind::Removed, change: ci as u32 });
            }
            for i in 0..nl {
                m.unified.push(Row { old: NONE, new: ns + i, kind: Kind::Added, change: ci as u32 });
            }
            // Word ranges for line pairs of small changes.
            if ol > 0 && nl > 0 && ol <= 60 && nl <= 60 {
                for i in 0..ol.min(nl) {
                    let (a, b) = (os + i, ns + i);
                    let (wo, wn) = hunks::word_ranges(&m.old[a as usize], &m.new[b as usize]);
                    if !wo.is_empty() {
                        m.marks_old.insert(a, wo);
                    }
                    if !wn.is_empty() {
                        m.marks_new.insert(b, wn);
                    }
                }
            }
            m.removed += ol as usize;
            m.added += nl as usize;
            o = os + ol;
            n = ns + nl;
            m.changes.push(c);
        }
        while o < no && n < nn {
            m.split.push(Row::same(o, n));
            m.unified.push(Row::same(o, n));
            o += 1;
            n += 1;
        }
        while o < no {
            m.split.push(Row { old: o, new: NONE, kind: Kind::Removed, change: NONE });
            m.unified.push(Row { old: o, new: NONE, kind: Kind::Removed, change: NONE });
            o += 1;
        }
        while n < nn {
            m.split.push(Row { old: NONE, new: n, kind: Kind::Added, change: NONE });
            m.unified.push(Row { old: NONE, new: n, kind: Kind::Added, change: NONE });
            n += 1;
        }
        m
    }

    pub fn rows(&self, split: bool) -> &[Row] {
        if split {
            &self.split
        } else {
            &self.unified
        }
    }

    /// First row (in the given layout) showing new line `line`, or the row
    /// nearest above it.
    pub fn row_of_new(&self, split: bool, line: u32) -> usize {
        let rows = self.rows(split);
        let i = rows.partition_point(|r| r.new == NONE || r.new < line);
        // Fillers before it belong to the change above.
        i.min(rows.len().saturating_sub(1))
    }

    /// First row (in the given layout) showing old line `line`.
    pub fn row_of_old(&self, split: bool, line: u32) -> usize {
        let rows = self.rows(split);
        rows.iter().position(|r| r.old != NONE && r.old >= line).unwrap_or(rows.len().saturating_sub(1))
    }

    /// Index of the change at new line `line` (a deletion counts at its
    /// seam and on the line above it).
    pub fn change_at_new(&self, line: u32) -> Option<usize> {
        self.changes.iter().position(|c| {
            let h = &c.hunk;
            if h.new_lines == 0 {
                line == h.new_start || line + 1 == h.new_start
            } else {
                line >= h.new_start && line < h.new_end()
            }
        })
    }
}

/// An entry of a folded layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Item {
    Row(u32),
    /// Rows `[from, to)` hidden (unchanged).
    Fold { from: u32, to: u32 },
}

/// `rows` with only `ctx` unchanged rows kept around each change; longer
/// unchanged stretches fold to one item (stretches of up to three rows are
/// shown rather than folded: a fold line would save nothing).
pub fn fold_context(rows: &[Row], ctx: u32) -> Vec<Item> {
    let n = rows.len();
    let mut keep = vec![false; n];
    let ctx = ctx as usize;
    for (i, r) in rows.iter().enumerate() {
        if r.kind != Kind::Same {
            for k in keep.iter_mut().take((i + ctx + 1).min(n)).skip(i.saturating_sub(ctx)) {
                *k = true;
            }
        }
    }
    let mut out = Vec::new();
    let mut i = 0;
    while i < n {
        if keep[i] {
            out.push(Item::Row(i as u32));
            i += 1;
            continue;
        }
        let start = i;
        while i < n && !keep[i] {
            i += 1;
        }
        if i - start <= 3 {
            out.extend((start..i).map(|k| Item::Row(k as u32)));
        } else {
            out.push(Item::Fold { from: start as u32, to: i as u32 });
        }
    }
    out
}

/// Rebuild the old text from a whole-file `git::DiffDoc` (`kinds` 0 / 2
/// rows) and the new text (0 / 1 rows).
pub fn texts_of_doc(doc: &crate::git::DiffDoc) -> (String, String) {
    let (mut old, mut new) = (String::new(), String::new());
    for (line, &k) in doc.text.lines().zip(doc.kinds.iter()) {
        if k != 1 {
            old.push_str(line);
            old.push('\n');
        }
        if k != 2 {
            new.push_str(line);
            new.push('\n');
        }
    }
    (old, new)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(rows: &[Row]) -> String {
        rows.iter()
            .map(|r| match r.kind {
                Kind::Same => '=',
                Kind::Changed => '~',
                Kind::Removed => '-',
                Kind::Added => '+',
                Kind::Moved => 'm',
            })
            .collect()
    }

    #[test]
    fn split_rows_align_with_fillers() {
        let old = "a\nb\nc\nd\ne\n";
        let new = "a\nB\nx\ny\nc\ne\n";
        let m = FileModel::build(old, new, Options::default());
        // b → B,x,y (one changed, two added beside fillers), d removed.
        assert_eq!(kinds(&m.split), "=~++=-=");
        assert_eq!(m.split[2], Row { old: NONE, new: 2, kind: Kind::Added, change: 0 });
        assert_eq!(m.split[5], Row { old: 3, new: NONE, kind: Kind::Removed, change: 1 });
        // Every line of each side appears exactly once, in order.
        let olds: Vec<u32> = m.split.iter().map(|r| r.old).filter(|&o| o != NONE).collect();
        let news: Vec<u32> = m.split.iter().map(|r| r.new).filter(|&o| o != NONE).collect();
        assert_eq!(olds, vec![0, 1, 2, 3, 4]);
        assert_eq!(news, vec![0, 1, 2, 3, 4, 5]);
        assert_eq!((m.added, m.removed), (3, 2));
        assert_eq!(m.changes[0].split_row, 1);
    }

    #[test]
    fn unified_rows_put_removed_first() {
        let m = FileModel::build("a\nb\nc\n", "a\nB\nc\n", Options::default());
        assert_eq!(kinds(&m.unified), "=-+=");
        assert_eq!(m.unified[1].old, 1);
        assert_eq!(m.unified[2].new, 1);
        assert_eq!(m.changes[0].unified_row, 1);
    }

    #[test]
    fn word_marks_on_changed_pairs() {
        let m = FileModel::build("let total = price * qty;\n", "let total = price * quantity;\n", Options::default());
        assert_eq!(m.marks_old.get(&0), Some(&vec![(20, 23)]));
        assert_eq!(m.marks_new.get(&0), Some(&vec![(20, 28)]));
    }

    #[test]
    fn ignore_whitespace_drops_reindent() {
        let old = "fn f() {\n  a();\n  b();\n}\n";
        let new = "fn f() {\n    a();\n    b();\n}\n";
        assert_eq!(FileModel::build(old, new, Options::default()).changes.len(), 1);
        let m = FileModel::build(old, new, Options { ignore_whitespace: true });
        assert!(m.changes.is_empty(), "{:?}", m.changes);
        assert_eq!(kinds(&m.split), "====");
    }

    #[test]
    fn folds_long_unchanged_stretches() {
        let old: String = (0..30).map(|i| format!("l{i}\n")).collect();
        let new = old.replace("l15\n", "L15\n");
        let m = FileModel::build(&old, &new, Options::default());
        let items = fold_context(&m.split, 3);
        assert_eq!(items.first(), Some(&Item::Fold { from: 0, to: 12 }));
        assert_eq!(items[1], Item::Row(12));
        assert_eq!(items.last(), Some(&Item::Fold { from: 19, to: 30 }));
        // A short gap is shown, not folded.
        let new2 = old.replace("l10\n", "L10\n").replace("l17\n", "L17\n");
        let m2 = FileModel::build(&old, &new2, Options::default());
        let items2 = fold_context(&m2.split, 3);
        assert!(items2.iter().all(|i| !matches!(i, Item::Fold { from, .. } if *from > 10 && *from < 17)), "{items2:?}");
    }

    #[test]
    fn texts_round_trip_through_a_diff_doc() {
        let doc = crate::git::diff_doc_for_texts("a\nb\nc\n", "a\nB\nc\nd\n");
        let (o, n) = texts_of_doc(&doc);
        assert_eq!(o, "a\nb\nc\n");
        assert_eq!(n, "a\nB\nc\nd\n");
    }

    #[test]
    fn row_lookups() {
        let m = FileModel::build("a\nb\nc\n", "a\nx\ny\nc\n", Options::default());
        assert_eq!(m.row_of_new(true, 2), 2);
        assert_eq!(m.change_at_new(1), Some(0));
        assert_eq!(m.change_at_new(3), None);
        // A pure deletion counts at its seam.
        let d = FileModel::build("a\nb\nc\n", "a\nc\n", Options::default());
        assert_eq!(d.change_at_new(1), Some(0));
        assert_eq!(d.change_at_new(0), Some(0));
    }
}
