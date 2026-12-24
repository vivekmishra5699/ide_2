//! Structural ("syntax-aware") diff: two versions of a file compared by
//! their syntax trees' tokens instead of their lines, as a `FileModel` the
//! diff tab draws like any other (`diff_model.rs`).
//!
//! * Both sides are parsed with the grammars structural search uses
//!   (`ssr::parse`). Each leaf of the tree is a token; whitespace and line
//!   breaks are not tokens, so reindenting, rewrapping or reformatting code
//!   changes nothing here.
//! * The token sequences are diffed (each token becomes one line of a
//!   stand-in text for libgit2's patience diff, so this is fast on big
//!   files). A renamed identifier is one token out and one in: only it is
//!   marked, not the line.
//! * Moved code: a syntax node (a function, a statement, a class member)
//!   whose tokens are all (nearly all) gone on one side and appear in the
//!   same order on the other is a move, not a delete and an add: its rows
//!   are drawn as moved, with no marks.
//! * Rows: lines are aligned through the tokens both sides share; a line
//!   whose tokens all have a partner is unchanged, whatever its layout. The
//!   rows between two shared lines pair up top to bottom.
//! * Degrades to the line diff (and says why in `FileModel::mode`) when
//!   there is no grammar for the file or either side doesn't parse.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::Path;

use crate::diff_model::{split_lines, Change, FileModel, Kind, Options, Row, NONE};
use crate::hunks::TextHunk;
use crate::syntax::Lang;

/// One leaf of a syntax tree.
#[derive(Clone, Debug)]
struct Tok {
    hash: u64,
    /// Byte range in the source.
    start: usize,
    end: usize,
    /// Line of `start` (0-based).
    line: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum St {
    /// Paired with a token on the other side.
    Same,
    Changed,
    Moved,
}

fn label(lang: Lang) -> &'static str {
    match lang {
        Lang::Rust => "Rust",
        Lang::Js => "JavaScript",
        Lang::Ts => "TypeScript",
        Lang::Tsx => "TSX",
        Lang::Python => "Python",
        Lang::Go => "Go",
        Lang::C => "C",
        Lang::Cpp => "C++",
        Lang::Dart => "Dart",
        Lang::Css => "CSS",
        Lang::Scss => "SCSS",
        Lang::Less => "Less",
        Lang::Bash => "Bash",
        _ => "",
    }
}

/// The text diff with a note on why it isn't structural.
fn fallback(old: &str, new: &str, ignore_ws: bool, why: String) -> FileModel {
    let mut m = FileModel::build(old, new, Options { ignore_whitespace: ignore_ws });
    m.mode = format!("Text · {why}");
    m
}

/// The structural diff of `new` against `old` (the file at `path`).
pub fn build(old: &str, new: &str, path: &Path, ignore_ws: bool) -> FileModel {
    let Some(lang) = Lang::from_path(path).filter(|l| crate::ssr::ts_language(*l).is_some()) else {
        return fallback(old, new, ignore_ws, "no grammar for a structural diff of this file".into());
    };
    let mut parser = tree_sitter::Parser::new();
    let (Some(ot), Some(nt)) = (crate::ssr::parse(&mut parser, lang, old), crate::ssr::parse(&mut parser, lang, new)) else {
        return fallback(old, new, ignore_ws, "could not parse".into());
    };
    for (t, side) in [(&ot, "old"), (&nt, "new")] {
        if t.root_node().has_error() {
            let line = first_error_line(t.root_node()).map(|l| format!(" (line {})", l + 1)).unwrap_or_default();
            return fallback(old, new, ignore_ws, format!("the {side} side doesn't parse{line}"));
        }
    }
    let mut m = structural(old, new, &ot, &nt);
    m.mode = format!("Structural · {}", label(lang));
    m
}

fn first_error_line(n: tree_sitter::Node) -> Option<u32> {
    if n.is_error() || n.is_missing() {
        return Some(n.start_position().row as u32);
    }
    let mut c = n.walk();
    for ch in n.children(&mut c) {
        if ch.has_error() {
            return first_error_line(ch).or(Some(ch.start_position().row as u32));
        }
    }
    None
}

/// The leaves of `tree` (zero-width ones, such as a missing `;`, skipped).
fn tokens(tree: &tree_sitter::Tree, src: &str) -> Vec<Tok> {
    let mut out = Vec::new();
    let mut c = tree.walk();
    let mut descend = true;
    loop {
        let n = c.node();
        if descend && n.child_count() == 0 {
            let (s, e) = (n.start_byte(), n.end_byte());
            if e > s && e <= src.len() {
                let text = &src[s..e];
                if !text.trim().is_empty() {
                    let mut h = std::collections::hash_map::DefaultHasher::new();
                    n.kind_id().hash(&mut h);
                    text.hash(&mut h);
                    out.push(Tok { hash: h.finish(), start: s, end: e, line: n.start_position().row as u32 });
                }
            }
        }
        if descend && c.goto_first_child() {
            continue;
        }
        if c.goto_next_sibling() {
            descend = true;
            continue;
        }
        if !c.goto_parent() {
            break;
        }
        descend = false;
    }
    out
}

/// Pairs of token indices `(old, new)` that the token diff keeps, in order.
fn pair_tokens(a: &[Tok], b: &[Tok]) -> Vec<(usize, usize)> {
    let text = |t: &[Tok]| -> String { t.iter().map(|k| format!("{:016x}\n", k.hash)).collect() };
    let (ta, tb) = (text(a), text(b));
    let mut opts = git2::DiffOptions::new();
    opts.context_lines(0).patience(true);
    let mut pairs = Vec::new();
    let mut hunks: Vec<(usize, usize, usize, usize)> = Vec::new();
    if ta != tb {
        if let Ok(patch) = git2::Patch::from_buffers(ta.as_bytes(), None, tb.as_bytes(), None, Some(&mut opts)) {
            for hi in 0..patch.num_hunks() {
                if let Ok((h, _)) = patch.hunk(hi) {
                    let start = |s: u32, n: u32| if n == 0 { s as usize } else { s.saturating_sub(1) as usize };
                    hunks.push((start(h.old_start(), h.old_lines()), h.old_lines() as usize, start(h.new_start(), h.new_lines()), h.new_lines() as usize));
                }
            }
        }
    }
    let (mut i, mut j) = (0usize, 0usize);
    for (os, ol, ns, _nl) in hunks.iter().copied() {
        while i < os && j < ns {
            pairs.push((i, j));
            i += 1;
            j += 1;
        }
        i = os + ol;
        j = ns + _nl;
    }
    while i < a.len() && j < b.len() {
        pairs.push((i, j));
        i += 1;
        j += 1;
    }
    pairs
}

/// Syntax nodes whose tokens are (nearly) all unpaired, at their largest:
/// `(first token, end token, hash of the tokens in order)`.
fn loose_nodes(tree: &tree_sitter::Tree, toks: &[Tok], st: &[St]) -> Vec<(usize, usize, u64)> {
    let mut out = Vec::new();
    let mut stack = vec![tree.root_node()];
    while let Some(n) = stack.pop() {
        let (s, e) = (n.start_byte(), n.end_byte());
        let a = toks.partition_point(|t| t.start < s);
        let b = toks.partition_point(|t| t.end <= e);
        let count = b.saturating_sub(a);
        if count == 0 {
            continue;
        }
        let loose = st[a..b].iter().filter(|s| **s == St::Changed).count();
        // A node of a few tokens or more, at least four fifths unpaired.
        if n.parent().is_some() && count >= 4 && loose * 5 >= count * 4 {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            for t in &toks[a..b] {
                t.hash.hash(&mut h);
            }
            out.push((a, b, h.finish()));
            continue;
        }
        let mut c = n.walk();
        let kids: Vec<tree_sitter::Node> = n.children(&mut c).collect();
        stack.extend(kids.into_iter().rev());
    }
    out
}

/// Character column of byte `b` in `src`, given the byte where its line
/// starts.
fn col(src: &str, line_start: usize, b: usize) -> u32 {
    src.get(line_start..b).map(|s| s.chars().count() as u32).unwrap_or(0)
}

fn line_starts(src: &str) -> Vec<usize> {
    let mut v = vec![0];
    for (i, c) in src.bytes().enumerate() {
        if c == b'\n' {
            v.push(i + 1);
        }
    }
    v
}

/// Per line: whether it has changed / moved tokens, and the changed
/// tokens' character ranges.
fn line_info(src: &str, toks: &[Tok], st: &[St], lines: usize) -> (Vec<(bool, bool, bool)>, HashMap<u32, Vec<(u32, u32)>>) {
    let starts = line_starts(src);
    // (changed, moved, any token)
    let mut info = vec![(false, false, false); lines];
    let mut marks: HashMap<u32, Vec<(u32, u32)>> = HashMap::new();
    for (t, s) in toks.iter().zip(st) {
        // A token may span lines (a block comment, a template string).
        let mut b = t.start;
        let mut line = t.line as usize;
        while b < t.end && line < lines {
            let ls = starts.get(line).copied().unwrap_or(0);
            let le = starts.get(line + 1).map(|x| x - 1).unwrap_or(src.len()).min(t.end).max(b);
            let e = le;
            let slot = &mut info[line];
            slot.2 = true;
            match s {
                St::Changed => {
                    slot.0 = true;
                    let (c0, c1) = (col(src, ls, b), col(src, ls, e.min(src.len())));
                    if c1 > c0 {
                        let v = marks.entry(line as u32).or_default();
                        // Neighbouring changed tokens (only spaces between)
                        // make one mark.
                        let joins = v.last().is_some_and(|last| last.1 <= c0 && src[ls..].chars().skip(last.1 as usize).take((c0 - last.1) as usize).all(char::is_whitespace));
                        match v.last_mut() {
                            Some(last) if joins => last.1 = c1,
                            _ => v.push((c0, c1)),
                        }
                    }
                }
                St::Moved => slot.1 = true,
                St::Same => {}
            }
            line += 1;
            b = starts.get(line).copied().unwrap_or(t.end);
        }
    }
    (info, marks)
}

fn structural(old: &str, new: &str, ot: &tree_sitter::Tree, nt: &tree_sitter::Tree) -> FileModel {
    let (ta, tb) = (tokens(ot, old), tokens(nt, new));
    let pairs = pair_tokens(&ta, &tb);
    let mut sa = vec![St::Changed; ta.len()];
    let mut sb = vec![St::Changed; tb.len()];
    for &(i, j) in &pairs {
        sa[i] = St::Same;
        sb[j] = St::Same;
    }
    // Moves: an unpaired node on one side whose tokens are an unpaired
    // node's on the other.
    let (la, lb) = (loose_nodes(ot, &ta, &sa), loose_nodes(nt, &tb, &sb));
    let mut by_hash: HashMap<u64, Vec<(usize, usize)>> = HashMap::new();
    for &(a, b, h) in &lb {
        by_hash.entry(h).or_default().push((a, b));
    }
    // (old first line, new first line, old lines, new lines) of each move.
    let mut moves: Vec<(u32, u32)> = Vec::new();
    for &(a, b, h) in &la {
        let Some(list) = by_hash.get_mut(&h) else { continue };
        if list.is_empty() {
            continue;
        }
        let (c, d) = list.remove(0);
        for s in &mut sa[a..b] {
            *s = St::Moved;
        }
        for s in &mut sb[c..d] {
            *s = St::Moved;
        }
        moves.push((ta[a].line, tb[c].line));
    }
    // With the moved code set aside, diff what is left again: a token of a
    // moved node may have been paired with one that now finds its real
    // partner (`def` with `def`).
    let pairs = if moves.is_empty() {
        pairs
    } else {
        let keep_a: Vec<usize> = (0..ta.len()).filter(|&i| sa[i] != St::Moved).collect();
        let keep_b: Vec<usize> = (0..tb.len()).filter(|&j| sb[j] != St::Moved).collect();
        let sub_a: Vec<Tok> = keep_a.iter().map(|&i| ta[i].clone()).collect();
        let sub_b: Vec<Tok> = keep_b.iter().map(|&j| tb[j].clone()).collect();
        for &i in &keep_a {
            sa[i] = St::Changed;
        }
        for &j in &keep_b {
            sb[j] = St::Changed;
        }
        let again: Vec<(usize, usize)> = pair_tokens(&sub_a, &sub_b).into_iter().map(|(i, j)| (keep_a[i], keep_b[j])).collect();
        for &(i, j) in &again {
            sa[i] = St::Same;
            sb[j] = St::Same;
        }
        again
    };
    let (old_lines, new_lines) = (split_lines(old), split_lines(new));
    let (ia, marks_old) = line_info(old, &ta, &sa, old_lines.len());
    let (ib, marks_new) = line_info(new, &tb, &sb, new_lines.len());
    // Anchors: lines joined by a pair of tokens that both stayed paired,
    // strictly increasing on both sides.
    let mut anchors: Vec<(u32, u32)> = Vec::new();
    for &(i, j) in &pairs {
        if sa[i] != St::Same || sb[j] != St::Same {
            continue;
        }
        let (la, lb) = (ta[i].line, tb[j].line);
        match anchors.last() {
            Some(&(pa, pb)) if la <= pa || lb <= pb => {}
            _ => anchors.push((la, lb)),
        }
    }
    let kind_of = |o: Option<(bool, bool, bool)>, n: Option<(bool, bool, bool)>| -> Kind {
        let changed = o.is_some_and(|x| x.0) || n.is_some_and(|x| x.0);
        let moved = o.is_some_and(|x| x.1) || n.is_some_and(|x| x.1);
        match (o.is_some(), n.is_some()) {
            _ if !changed && !moved => Kind::Same,
            _ if !changed => Kind::Moved,
            (true, true) => Kind::Changed,
            (true, false) => Kind::Removed,
            _ => Kind::Added,
        }
    };
    let mut split: Vec<Row> = Vec::new();
    let (mut o, mut n) = (0u32, 0u32);
    let (no, nn) = (old_lines.len() as u32, new_lines.len() as u32);
    let push_gap = |split: &mut Vec<Row>, o0: u32, o1: u32, n0: u32, n1: u32| {
        let k = (o1 - o0).max(n1 - n0);
        for x in 0..k {
            let a = (o0 + x < o1).then_some(o0 + x);
            let b = (n0 + x < n1).then_some(n0 + x);
            let kind = kind_of(a.map(|l| ia[l as usize]), b.map(|l| ib[l as usize]));
            split.push(Row { old: a.unwrap_or(NONE), new: b.unwrap_or(NONE), kind, change: NONE });
        }
    };
    for &(la, lb) in &anchors {
        if la < o || lb < n || la >= no || lb >= nn {
            continue;
        }
        push_gap(&mut split, o, la, n, lb);
        let kind = kind_of(Some(ia[la as usize]), Some(ib[lb as usize]));
        split.push(Row { old: la, new: lb, kind, change: NONE });
        o = la + 1;
        n = lb + 1;
    }
    push_gap(&mut split, o, no, n, nn);
    // Changes: runs of rows that aren't the same.
    let mut changes: Vec<Change> = Vec::new();
    let mut i = 0;
    while i < split.len() {
        if split[i].kind == Kind::Same {
            i += 1;
            continue;
        }
        let s = i;
        while i < split.len() && split[i].kind != Kind::Same {
            split[i].change = changes.len() as u32;
            i += 1;
        }
        let rows = &split[s..i];
        let olds: Vec<u32> = rows.iter().map(|r| r.old).filter(|&x| x != NONE).collect();
        let news: Vec<u32> = rows.iter().map(|r| r.new).filter(|&x| x != NONE).collect();
        // A side with no lines here: the seam is where the side's next
        // line would be.
        let seam_old = split[..s].iter().rev().map(|r| r.old).find(|&x| x != NONE).map(|x| x + 1).unwrap_or(0);
        let seam_new = split[..s].iter().rev().map(|r| r.new).find(|&x| x != NONE).map(|x| x + 1).unwrap_or(0);
        let (os, ol) = match (olds.first(), olds.last()) {
            (Some(&a), Some(&b)) => (a, b + 1 - a),
            _ => (seam_old, 0),
        };
        let (ns, nl) = match (news.first(), news.last()) {
            (Some(&a), Some(&b)) => (a, b + 1 - a),
            _ => (seam_new, 0),
        };
        let old_text: String = old_lines[os as usize..(os + ol) as usize].iter().map(|l| format!("{l}\n")).collect();
        let all_moved = rows.iter().all(|r| r.kind == Kind::Moved);
        let moved = all_moved.then(|| {
            // The other end of the move.
            if ol > 0 {
                moves.iter().find(|m| m.0 >= os && m.0 < os + ol).map(|m| m.1).unwrap_or(0)
            } else {
                moves.iter().find(|m| m.1 >= ns && m.1 < ns + nl).map(|m| m.0).unwrap_or(0)
            }
        });
        changes.push(Change { hunk: TextHunk { old_start: os, old_lines: ol, new_start: ns, new_lines: nl, old_text }, split_row: s as u32, unified_row: 0, moved });
    }
    // Unified: within each change, its old lines first, then its new ones.
    let mut unified: Vec<Row> = Vec::new();
    let mut k = 0;
    while k < split.len() {
        let r = split[k];
        if r.change == NONE {
            if r.old != NONE && r.new != NONE {
                unified.push(r);
            } else if r.old != NONE {
                unified.push(Row { new: NONE, ..r });
            } else {
                unified.push(Row { old: NONE, ..r });
            }
            k += 1;
            continue;
        }
        let c = r.change;
        changes[c as usize].unified_row = unified.len() as u32;
        let end = split[k..].iter().position(|x| x.change != c).map(|p| k + p).unwrap_or(split.len());
        for x in &split[k..end] {
            if x.old != NONE {
                let kind = if x.kind == Kind::Moved { Kind::Moved } else if ia[x.old as usize].0 { Kind::Removed } else { Kind::Same };
                unified.push(Row { old: x.old, new: NONE, kind, change: c });
            }
        }
        for x in &split[k..end] {
            if x.new != NONE {
                let kind = if x.kind == Kind::Moved { Kind::Moved } else if ib[x.new as usize].0 { Kind::Added } else { Kind::Same };
                unified.push(Row { old: NONE, new: x.new, kind, change: c });
            }
        }
        k = end;
    }
    let removed = ia.iter().filter(|x| x.0).count();
    let added = ib.iter().filter(|x| x.0).count();
    FileModel { old: old_lines, new: new_lines, changes, split, unified, marks_old, marks_new, added, removed, mode: String::new() }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(m: &FileModel) -> String {
        m.split
            .iter()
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
    fn reformatting_is_not_a_change() {
        let old = "export function area(w: number, h: number): number {\n  return w * h;\n}\n";
        let new = "export function area(\n    w: number,\n    h: number,\n): number {\n    return w*h;\n}\n";
        let m = build(old, new, Path::new("a.ts"), false);
        assert!(m.mode.starts_with("Structural · TypeScript"), "{}", m.mode);
        // The trailing comma is the only new token.
        assert_eq!(m.marks_old.len(), 0, "{:?}", m.marks_old);
        assert_eq!(m.marks_new.len(), 1, "{:?}", m.marks_new);
        // The line diff marks every reformatted line.
        let text = FileModel::build(old, new, Options::default());
        assert!(text.added >= 4, "{}", text.added);
    }

    #[test]
    fn renamed_identifier_is_marked_alone() {
        let old = "def total(items):\n    return sum(i.price for i in items)\n";
        let new = "def total(rows):\n    return sum(i.price for i in rows)\n";
        let m = build(old, new, Path::new("a.py"), false);
        assert_eq!(m.marks_old.get(&0), Some(&vec![(10, 15)]));
        assert_eq!(m.marks_new.get(&0), Some(&vec![(10, 14)]));
        assert_eq!(m.marks_new.get(&1), Some(&vec![(32, 36)]));
        assert_eq!(kinds(&m), "~~");
    }

    #[test]
    fn swapped_functions_are_moved() {
        let old = "def a(x):\n    return x + 1\n\n\ndef b(y):\n    return y * 2\n";
        let new = "def b(y):\n    return y * 2\n\n\ndef a(x):\n    return x + 1\n";
        let m = build(old, new, Path::new("m.py"), false);
        assert!(m.changes.iter().all(|c| c.moved.is_some()), "{:?}", m.changes);
        assert!(m.split.iter().all(|r| r.kind == Kind::Same || r.kind == Kind::Moved), "{}", kinds(&m));
        assert!(m.marks_old.is_empty() && m.marks_new.is_empty());
        // Every line of each side shows once.
        let olds: Vec<u32> = m.split.iter().map(|r| r.old).filter(|&x| x != NONE).collect();
        assert_eq!(olds, (0..6).collect::<Vec<u32>>());
    }

    #[test]
    fn falls_back_without_grammar_or_parse() {
        let m = build("a\n", "b\n", Path::new("x.txt"), false);
        assert!(m.mode.starts_with("Text · no grammar"), "{}", m.mode);
        let m = build("fn a() {}\n", "fn a( {}\n", Path::new("x.rs"), false);
        assert!(m.mode.starts_with("Text · the new side doesn't parse"), "{}", m.mode);
        assert_eq!(m.changes.len(), 1);
    }
}
