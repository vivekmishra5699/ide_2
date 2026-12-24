//! Hunks between two texts, and the inline blocks that show them in the
//! editor.
//!
//! # Pieces
//!
//! * `diff_hunks(old, new)` — the changed regions of `new` against `old`
//!   (line granularity, no context), as `TextHunk`s. Works on any two
//!   texts: HEAD vs the buffer for the git gutter, the index vs the buffer
//!   to tell staged from unstaged changes, or a file before and after
//!   Claude edited it.
//! * `word_ranges(old_line, new_line)` — the changed characters inside a
//!   modified line, for word-level highlighting.
//! * `replace_patch(...)` — a one-hunk unified diff that replaces lines of a
//!   text, for `git apply --cached --unidiff-zero` (stage / unstage a hunk).
//! * `InlineBlock` — what the editor draws for an expanded hunk: the removed
//!   lines as read-only rows above `anchor` (red), the added buffer lines
//!   tinted green, and a row of buttons whose clicks are ordinary overlay
//!   zones (`OverlayHit`) chosen by whoever made the block. Blocks live on
//!   `OpenFile::inline_blocks`; the renderer (`hunk_view.rs`) lays them out
//!   as virtual rows between buffer lines. They are not part of the buffer
//!   or of the editor's row model: the caret, folds, soft wrap and the
//!   minimap never see them; the renderer maps clicks around them.

use crate::renderer::OverlayHit;

/// One changed region (0-based lines). An empty side (`*_lines == 0`) has
/// its `*_start` at the seam: the number of that side's lines before it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TextHunk {
    pub old_start: u32,
    pub old_lines: u32,
    pub new_start: u32,
    pub new_lines: u32,
    /// The old side's lines, each with its line ending as in the text.
    pub old_text: String,
}

impl TextHunk {
    pub fn new_end(&self) -> u32 {
        self.new_start + self.new_lines
    }
    pub fn old_end(&self) -> u32 {
        self.old_start + self.old_lines
    }
    /// The old lines without their endings.
    pub fn old_lines_vec(&self) -> Vec<String> {
        self.old_text.lines().map(|l| l.trim_end_matches('\r').to_string()).collect()
    }
}

/// Whether two line ranges `[a0, a1)` / `[b0, b1)` touch. An empty range is
/// a seam: it touches a range that contains or borders it.
pub fn ranges_touch(a0: u32, a1: u32, b0: u32, b1: u32) -> bool {
    match (a0 == a1, b0 == b1) {
        (true, true) => a0 == b0,
        (true, false) => b0 <= a0 && a0 <= b1,
        (false, true) => a0 <= b0 && b0 <= a1,
        (false, false) => a0 < b1 && b0 < a1,
    }
}

/// Line-level hunks of `new` against `old`, top to bottom.
pub fn diff_hunks(old: &str, new: &str) -> Vec<TextHunk> {
    if old == new {
        return Vec::new();
    }
    let mut opts = git2::DiffOptions::new();
    opts.context_lines(0);
    let Ok(patch) = git2::Patch::from_buffers(old.as_bytes(), None, new.as_bytes(), None, Some(&mut opts)) else { return Vec::new() };
    let mut out = Vec::with_capacity(patch.num_hunks());
    for hi in 0..patch.num_hunks() {
        let Ok((h, lines)) = patch.hunk(hi) else { continue };
        // git's convention: an empty side's start is the line before the
        // seam (1-based), i.e. the count of lines before it.
        let start = |s: u32, n: u32| if n == 0 { s } else { s.saturating_sub(1) };
        let mut hunk = TextHunk {
            old_start: start(h.old_start(), h.old_lines()),
            old_lines: h.old_lines(),
            new_start: start(h.new_start(), h.new_lines()),
            new_lines: h.new_lines(),
            old_text: String::new(),
        };
        for li in 0..lines {
            let Ok(line) = patch.line_in_hunk(hi, li) else { continue };
            if line.origin() == '-' {
                hunk.old_text.push_str(&String::from_utf8_lossy(line.content()));
            }
        }
        out.push(hunk);
    }
    out
}

/// Map a line of `old` to `new` through `hunks` (of `new` against `old`).
/// A line inside a changed region maps to the region's start.
pub fn map_line(hunks: &[TextHunk], line: u32) -> u32 {
    let mut delta: i64 = 0;
    for h in hunks {
        if line < h.old_start {
            break;
        }
        if line < h.old_end() {
            return h.new_start;
        }
        delta = h.new_end() as i64 - h.old_end() as i64;
    }
    (line as i64 + delta).max(0) as u32
}

/// Carry someone else's edits into an agent's "before" text.
///
/// `base` is `from` with the agent's (not yet reviewed) changes taken out.
/// The text then went from `from` to `to` by other hands (the user typing,
/// a save, a formatter): those edits go into `base` too, except where they
/// touch one of the agent's changes — there they become part of that
/// change. So `diff_hunks(result, to)` is still exactly the agent's work,
/// and the user's own edits elsewhere never show as the agent's.
pub fn rebase(base: &str, from: &str, to: &str) -> String {
    if from == to {
        return base.to_string();
    }
    if base == from {
        return to.to_string();
    }
    let agent = diff_hunks(base, from);
    let user = diff_hunks(from, to);
    // Does a user hunk (lines `[u0, u1)` of `from`) touch an agent hunk?
    // Pure insertions only when strictly inside one; two insertions at the
    // same seam do.
    let touches = |u0: u32, u1: u32| {
        agent.iter().any(|a| {
            let (a0, a1) = (a.new_start, a.new_end());
            match (u0 == u1, a0 == a1) {
                (false, false) => u0 < a1 && a0 < u1,
                (true, false) => a0 < u0 && u0 < a1,
                (false, true) => u0 < a0 && a0 < u1,
                (true, true) => u0 == a0,
            }
        })
    };
    // A line of `from` outside the agent's changes, as a line of `base`.
    let map = |x: u32| -> u32 {
        let mut d: i64 = 0;
        for a in &agent {
            if a.new_end() <= x {
                d += a.old_lines as i64 - a.new_lines as i64;
            }
        }
        (x as i64 + d).max(0) as u32
    };
    let b_lines = split_lines_keep(base);
    let t_lines = split_lines_keep(to);
    let mut out = String::with_capacity(base.len() + to.len().saturating_sub(from.len()));
    let mut at = 0usize;
    for u in &user {
        if touches(u.old_start, u.old_end()) {
            continue;
        }
        let b0 = (map(u.old_start) as usize).min(b_lines.len());
        let b1 = (b0 + u.old_lines as usize).min(b_lines.len());
        if b0 < at {
            continue;
        }
        for l in &b_lines[at..b0] {
            out.push_str(l);
        }
        // A replaced last line without its newline, now followed by more.
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        for l in &t_lines[(u.new_start as usize).min(t_lines.len())..(u.new_end() as usize).min(t_lines.len())] {
            out.push_str(l);
        }
        at = b1;
    }
    if at < b_lines.len() && !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    for l in &b_lines[at.min(b_lines.len())..] {
        out.push_str(l);
    }
    out
}

/// `text` with lines `[a, b)` replaced by `with` (whole lines, each with
/// its ending).
pub fn splice_lines(text: &str, a: u32, b: u32, with: &str) -> String {
    let lines = split_lines_keep(text);
    let (a, b) = ((a as usize).min(lines.len()), (b as usize).min(lines.len()));
    let mut out = String::with_capacity(text.len() + with.len());
    for l in &lines[..a] {
        out.push_str(l);
    }
    if !out.is_empty() && !out.ends_with('\n') && !with.is_empty() {
        out.push('\n');
    }
    out.push_str(with);
    if b < lines.len() && !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    for l in &lines[b.max(a).min(lines.len())..] {
        out.push_str(l);
    }
    out
}

/// Lines `[a, b)` of `text`, with their endings.
pub fn lines_of(text: &str, a: u32, b: u32) -> String {
    let lines = split_lines_keep(text);
    let (a, b) = ((a as usize).min(lines.len()), (b as usize).min(lines.len()));
    lines[a..b.max(a)].concat()
}

/// Character ranges `[a, b)` that differ between two versions of a line:
/// `(in old, in new)`. Tokens are runs of word characters, runs of
/// whitespace, and single other characters; long lines are skipped (empty
/// result) to keep this cheap.
pub fn word_ranges(old: &str, new: &str) -> (Vec<(u32, u32)>, Vec<(u32, u32)>) {
    let a = tokens(old);
    let b = tokens(new);
    if a.len() > 400 || b.len() > 400 || a.is_empty() || b.is_empty() {
        return (Vec::new(), Vec::new());
    }
    // Longest common subsequence of tokens.
    let (n, m) = (a.len(), b.len());
    let mut dp = vec![0u16; (n + 1) * (m + 1)];
    let at = |i: usize, j: usize| i * (m + 1) + j;
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            dp[at(i, j)] = if a[i].2 == b[j].2 { dp[at(i + 1, j + 1)] + 1 } else { dp[at(i + 1, j)].max(dp[at(i, j + 1)]) };
        }
    }
    let (mut i, mut j) = (0, 0);
    let mut keep_a = vec![false; n];
    let mut keep_b = vec![false; m];
    while i < n && j < m {
        if a[i].2 == b[j].2 {
            keep_a[i] = true;
            keep_b[j] = true;
            i += 1;
            j += 1;
        } else if dp[at(i + 1, j)] >= dp[at(i, j + 1)] {
            i += 1;
        } else {
            j += 1;
        }
    }
    // Little in common (under 40 % of the new line's visible text): the
    // whole line changed, which the row tint already says; marking the odd
    // shared bracket would only be noise.
    let visible = |toks: &[(u32, u32, &str)], keep: &[bool], kept: bool| -> usize {
        toks.iter().zip(keep).filter(|(_, k)| **k == kept || !kept).map(|(t, _)| t.2.chars().filter(|c| !c.is_whitespace()).count()).sum()
    };
    let (shared, total) = (visible(&b, &keep_b, true), visible(&b, &keep_b, false));
    if shared * 10 < total * 4 {
        return (Vec::new(), Vec::new());
    }
    (ranges_of(&a, &keep_a), ranges_of(&b, &keep_b))
}

fn ranges_of(toks: &[(u32, u32, &str)], keep: &[bool]) -> Vec<(u32, u32)> {
    let mut out: Vec<(u32, u32)> = Vec::new();
    for (t, &k) in toks.iter().zip(keep) {
        if k {
            continue;
        }
        match out.last_mut() {
            Some(last) if last.1 == t.0 => last.1 = t.1,
            _ => out.push((t.0, t.1)),
        }
    }
    out
}

/// `(start char, end char, text)` tokens of a line.
fn tokens(s: &str) -> Vec<(u32, u32, &str)> {
    let mut out = Vec::new();
    let mut it = s.char_indices().peekable();
    let mut ci = 0u32;
    while let Some((bi, c)) = it.next() {
        let class = |c: char| if c.is_alphanumeric() || c == '_' { 0 } else if c.is_whitespace() { 1 } else { 2 };
        let k = class(c);
        let mut end_b = bi + c.len_utf8();
        let mut n = 1u32;
        if k != 2 {
            while let Some(&(nb, nc)) = it.peek() {
                if class(nc) != k {
                    break;
                }
                end_b = nb + nc.len_utf8();
                n += 1;
                it.next();
            }
        }
        out.push((ci, ci + n, &s[bi..end_b]));
        ci += n;
    }
    out
}

/// Lines of `text` with their endings (the last may have none).
pub fn split_lines_keep(text: &str) -> Vec<&str> {
    text.split_inclusive('\n').collect()
}

/// A unified diff for `git apply --unidiff-zero` that replaces lines
/// `[a, b)` of `base` (the file at `rel` as the target holds it) with
/// `new_lines` (each with its ending). `None` when nothing would change.
pub fn replace_patch(rel: &str, base: &str, a: u32, b: u32, new_lines: &[&str]) -> Option<String> {
    let lines = split_lines_keep(base);
    let (a, b) = (a as usize, (b as usize).min(lines.len()));
    if a > b || a > lines.len() {
        return None;
    }
    let old = &lines[a..b];
    if old.len() == new_lines.len() && old.iter().zip(new_lines).all(|(x, y)| x == y) {
        return None;
    }
    let (od, nd) = (old.len(), new_lines.len());
    // One hunk: the lines before it are the same on both sides.
    let hdr = |n: usize| if n == 0 { a } else { a + 1 };
    let mut p = format!("diff --git a/{rel} b/{rel}\n--- a/{rel}\n+++ b/{rel}\n@@ -{},{od} +{},{nd} @@\n", hdr(od), hdr(nd));
    let push = |p: &mut String, sign: char, l: &str| {
        p.push(sign);
        p.push_str(l);
        if !l.ends_with('\n') {
            p.push_str("\n\\ No newline at end of file\n");
        }
    };
    for l in old {
        push(&mut p, '-', l);
    }
    for l in new_lines {
        push(&mut p, '+', l);
    }
    Some(p)
}

/// One expanded change drawn inside the editor (see the module docs).
#[derive(Debug, Clone, Default)]
pub struct InlineBlock {
    /// The buffer line the removed rows sit above (the line count: below
    /// the last line).
    pub anchor: u32,
    /// The removed lines (no endings), drawn read-only on a red tint.
    pub deleted: Vec<String>,
    /// Per removed line: changed character ranges (stronger red).
    pub deleted_words: Vec<Vec<(u32, u32)>>,
    /// Buffer lines `[a, b)` drawn on a green tint.
    pub added: (u32, u32),
    /// Changed character ranges in added lines: `(line, a, b)`.
    pub added_words: Vec<(u32, u32, u32)>,
    /// The button row above the removed lines (empty = no button row).
    pub buttons: Vec<BlockButton>,
    /// Small text at the right end of the button row ("−2 +3 · staged").
    pub note: String,
    /// Which feature made the block (`"git"`); each replaces only its own.
    pub source: &'static str,
    /// A text field row above the button row (the inline assistant's
    /// prompt), drawn by `assist_view.rs`.
    pub field: Option<BlockField>,
}

/// A one-line text field inside a block, with a line of status under it.
#[derive(Debug, Clone, Default)]
pub struct BlockField {
    pub text: String,
    pub state: crate::field::FieldState,
    pub placeholder: String,
    /// Under the field: what is going on, or what went wrong.
    pub status: String,
    pub error: bool,
    /// The field has the keyboard (caret drawn).
    pub focused: bool,
    /// A reply is streaming (the status line shows a spinner).
    pub busy: bool,
    /// Clicking the field.
    pub hit: Option<OverlayHit>,
}

impl BlockField {
    /// Virtual rows the field takes (the field, and its status line).
    pub const ROWS: u32 = 2;
}

#[derive(Debug, Clone)]
pub struct BlockButton {
    pub label: String,
    /// Keyboard shortcut shown faintly after the label.
    pub key: Option<String>,
    pub hit: OverlayHit,
    /// Drawn as the main action (accent).
    pub primary: bool,
}

impl InlineBlock {
    /// Virtual rows the block adds between buffer lines.
    pub fn rows(&self) -> u32 {
        self.deleted.len() as u32 + u32::from(!self.buttons.is_empty()) + self.field.as_ref().map_or(0, |_| BlockField::ROWS)
    }

    /// A block for `h` (of the buffer against an older text `old`), with
    /// word-level ranges for lines changed in place.
    pub fn for_hunk(h: &TextHunk, new_text_line: &dyn Fn(u32) -> String) -> InlineBlock {
        let deleted = h.old_lines_vec();
        let mut b = InlineBlock { anchor: h.new_start, added: (h.new_start, h.new_end()), deleted_words: vec![Vec::new(); deleted.len()], ..Default::default() };
        // Word ranges for line pairs, only for small hunks.
        if h.old_lines > 0 && h.new_lines > 0 && h.old_lines <= 40 && h.new_lines <= 40 {
            for i in 0..deleted.len().min(h.new_lines as usize) {
                let line = h.new_start + i as u32;
                let (o, n) = word_ranges(&deleted[i], &new_text_line(line));
                b.deleted_words[i] = o;
                b.added_words.extend(n.into_iter().map(|(a, c)| (line, a, c)));
            }
        }
        b.deleted = deleted;
        b
    }
}

/// Virtual rows all of a file's blocks take.
pub fn block_rows(blocks: &[InlineBlock]) -> u32 {
    blocks.iter().map(InlineBlock::rows).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hunks_cover_change_insert_delete() {
        let old = "a\nb\nc\nd\ne\n";
        let new = "a\nB\nc\nx\nd\n";
        let h = diff_hunks(old, new);
        assert_eq!(h.len(), 3, "{h:?}");
        assert_eq!((h[0].old_start, h[0].old_lines, h[0].new_start, h[0].new_lines), (1, 1, 1, 1));
        assert_eq!(h[0].old_text, "b\n");
        // Pure insertion after "c": old seam at 3.
        assert_eq!((h[1].old_start, h[1].old_lines, h[1].new_start, h[1].new_lines), (3, 0, 3, 1));
        // "e" removed at the end: new seam after "d" (5 lines before it… 4 here + "x").
        assert_eq!((h[2].old_start, h[2].old_lines, h[2].new_start, h[2].new_lines), (4, 1, 5, 0));
        assert_eq!(h[2].old_text, "e\n");
        assert!(diff_hunks("same\n", "same\n").is_empty());
    }

    #[test]
    fn map_line_shifts_past_hunks() {
        let h = diff_hunks("a\nb\nc\nd\n", "a\nx\ny\nb\nc\nd\n");
        assert_eq!(map_line(&h, 0), 0);
        assert_eq!(map_line(&h, 1), 3);
        assert_eq!(map_line(&h, 3), 5);
    }

    #[test]
    fn touching_ranges() {
        assert!(ranges_touch(2, 4, 3, 5));
        assert!(!ranges_touch(2, 4, 4, 6));
        assert!(ranges_touch(4, 4, 2, 4));
        assert!(ranges_touch(2, 2, 2, 2));
        assert!(!ranges_touch(1, 1, 2, 4));
    }

    #[test]
    fn word_ranges_mark_changed_words() {
        let (o, n) = word_ranges("let total = price * qty;", "let total = price * quantity + tax;");
        assert_eq!(o, vec![(20, 23)]);
        assert_eq!(&"let total = price * quantity + tax;"[n[0].0 as usize..n[0].1 as usize], "quantity + tax");
        // Nothing (or little) in common: no ranges (the row tint says it all).
        assert_eq!(word_ranges("abc", "xyz"), (vec![], vec![]));
        assert_eq!(word_ranges("    return [Item(**r) for r in rows]", "        rows = json.load(f)  # parsed"), (vec![], vec![]));
    }

    #[test]
    fn replace_patch_shapes() {
        let base = "a\nb\nc\n";
        let p = replace_patch("f.txt", base, 1, 2, &["B\n"]).unwrap();
        assert!(p.contains("@@ -2,1 +2,1 @@\n-b\n+B\n"), "{p}");
        // Pure insertion after line 1.
        let p = replace_patch("f.txt", base, 1, 1, &["x\n"]).unwrap();
        assert!(p.contains("@@ -1,0 +2,1 @@\n+x\n"), "{p}");
        // Pure deletion of line 3.
        let p = replace_patch("f.txt", base, 2, 3, &[]).unwrap();
        assert!(p.contains("@@ -3,1 +2,0 @@\n-c\n"), "{p}");
        // Missing final newline is marked.
        let p = replace_patch("f.txt", "a\nb", 1, 2, &["B"]).unwrap();
        assert!(p.contains("-b\n\\ No newline at end of file\n+B\n\\ No newline at end of file\n"), "{p}");
        assert!(replace_patch("f.txt", base, 1, 2, &["b\n"]).is_none());
    }

    #[test]
    fn block_for_hunk_pairs_lines() {
        let new = "a\nlet x = 2;\nc\n";
        let h = &diff_hunks("a\nlet x = 1;\nc\n", new)[0];
        let lines: Vec<&str> = new.lines().collect();
        let b = InlineBlock::for_hunk(h, &|l| lines[l as usize].to_string());
        assert_eq!(b.deleted, vec!["let x = 1;"]);
        assert_eq!(b.anchor, 1);
        assert_eq!(b.added, (1, 2));
        assert_eq!(b.deleted_words[0], vec![(8, 9)]);
        assert_eq!(b.added_words, vec![(1, 8, 9)]);
    }

    #[test]
    fn rebase_keeps_user_edits_out_of_the_agents_hunks() {
        // Claude changed line 3 (c → C); the user then edited line 1 and
        // added a line at the end.
        let base = "a\nb\nc\nd\ne\n";
        let from = "a\nb\nC\nd\ne\n";
        let to = "A!\nb\nC\nd\ne\nf\n";
        let nb = rebase(base, from, to);
        assert_eq!(nb, "A!\nb\nc\nd\ne\nf\n");
        let h = diff_hunks(&nb, to);
        assert_eq!(h.len(), 1, "{h:?}");
        assert_eq!((h[0].old_start, h[0].new_start, h[0].old_text.as_str()), (2, 2, "c\n"));
        // An edit inside Claude's change becomes part of it.
        let to2 = "a\nb\nC2\nd\ne\n";
        assert_eq!(rebase(base, from, to2), base);
        // Insertions right before / after Claude's lines are the user's.
        let to3 = "a\nb\nx\nC\ny\nd\ne\n";
        let nb3 = rebase(base, from, to3);
        assert_eq!(nb3, "a\nb\nx\nc\ny\nd\ne\n");
        assert_eq!(diff_hunks(&nb3, to3).len(), 1);
        // Nothing changed / no agent changes.
        assert_eq!(rebase(base, from, from), base);
        assert_eq!(rebase(from, from, to), to);
    }

    #[test]
    fn rebase_around_inserted_and_deleted_agent_lines() {
        // Claude inserted two lines after "b" and deleted "e".
        let base = "a\nb\nc\nd\ne\nf\n";
        let from = "a\nb\nX\nY\nc\nd\nf\n";
        // The user changes "d" and "a".
        let to = "a2\nb\nX\nY\nc\nd2\nf\n";
        let nb = rebase(base, from, to);
        assert_eq!(nb, "a2\nb\nc\nd2\ne\nf\n");
        let h = diff_hunks(&nb, to);
        assert_eq!(h.len(), 2, "{h:?}");
        // Rejecting both puts back exactly the user's text without Claude's.
        assert_eq!(splice_lines(&splice_lines(to, h[1].new_start, h[1].new_end(), &h[1].old_text), h[0].new_start, h[0].new_end(), &h[0].old_text), nb);
        // No final newline.
        assert_eq!(rebase("a\nb", "a\nB", "z\na\nB"), "z\na\nb");
    }

    #[test]
    fn splice_and_lines() {
        assert_eq!(splice_lines("a\nb\nc\n", 1, 2, "B\nB2\n"), "a\nB\nB2\nc\n");
        assert_eq!(splice_lines("a\nb\nc\n", 1, 1, "x\n"), "a\nx\nb\nc\n");
        assert_eq!(splice_lines("a\nb\nc\n", 0, 3, ""), "");
        assert_eq!(splice_lines("a\nb", 1, 2, "c\n"), "a\nc\n");
        assert_eq!(lines_of("a\nb\nc\n", 1, 3), "b\nc\n");
    }
}
