//! Where text sits on the editor's monospace grid, and where the caret may
//! stop.
//!
//! The editor lays text out in cells of one code-font advance. A tab runs to
//! the next multiple of the tab size; a grapheme cluster (a user-perceived
//! character: `e` + a combining accent, an emoji with a skin tone, a ZWJ
//! family, a flag) takes the cells its East Asian width gives it, 2 for CJK
//! and emoji, 1 otherwise. Characters inside a cluster after its first take
//! none. Drawing, carets, selections, clicks, soft wrap and the minimap all
//! go through these functions, so they agree.
//!
//! Lines of plain ASCII (nearly every line of code) skip the Unicode tables.

use ropey::Rope;
use unicode_segmentation::{GraphemeCursor, UnicodeSegmentation};
use unicode_width::UnicodeWidthStr;

/// Cells one grapheme cluster takes (not a tab): 1 or 2. A cluster with no
/// width of its own (a lone combining mark, a control character) still gets
/// a cell, so the caret has somewhere to be on either side of it.
pub fn cluster_width(g: &str) -> u32 {
    if g.len() == 1 {
        return 1;
    }
    (g.width() as u32).clamp(1, 2)
}

/// Cells a tab starting at `cell` takes.
fn tab_cells(cell: u32, tab: u32) -> u32 {
    let tab = tab.max(1);
    tab - cell % tab
}

/// The cell where the character at char column `col` of `line` starts (the
/// caret's x at `col`), with tab stops every `tab` cells. A column past the
/// end gives the line's width; one inside a cluster, the cell after it.
/// `line` has no line terminator.
pub fn cell_of_col(line: &str, col: usize, tab: u32) -> u32 {
    if line.is_ascii() {
        let mut cell = 0u32;
        for &b in line.as_bytes().iter().take(col) {
            cell += if b == b'\t' { tab_cells(cell, tab) } else { 1 };
        }
        return cell;
    }
    let (mut cell, mut ci) = (0u32, 0usize);
    for g in line.graphemes(true) {
        if ci >= col {
            break;
        }
        cell += if g == "\t" { tab_cells(cell, tab) } else { cluster_width(g) };
        ci += g.chars().count();
    }
    cell
}

/// The start cell of every character of `line`, followed by the line's
/// width: `out.len()` is the char count + 1, so `out[i + 1] - out[i]` is
/// what character `i` adds (0 inside a cluster).
pub fn layout(line: &str, tab: u32, out: &mut Vec<u32>) {
    out.clear();
    let mut cell = 0u32;
    if line.is_ascii() {
        out.reserve(line.len() + 1);
        for &b in line.as_bytes() {
            out.push(cell);
            cell += if b == b'\t' { tab_cells(cell, tab) } else { 1 };
        }
        out.push(cell);
        return;
    }
    for g in line.graphemes(true) {
        let w = if g == "\t" { tab_cells(cell, tab) } else { cluster_width(g) };
        let mut chars = g.chars();
        if chars.next().is_some() {
            out.push(cell);
        }
        for _ in chars {
            out.push(cell + w);
        }
        cell += w;
    }
    out.push(cell);
}

/// The char column whose caret position is nearest to x = `cells` (a
/// fractional cell count from the line's start), never inside a cluster.
pub fn col_at_cells(line: &str, cells: f32, tab: u32) -> usize {
    let mut lay = Vec::new();
    layout(line, tab, &mut lay);
    let n = lay.len() - 1;
    let mut best = 0usize;
    for i in 0..=n {
        // Only cluster starts (and the end) are caret positions; a char
        // inside a cluster adds no width.
        if i < n && lay[i + 1] == lay[i] {
            continue;
        }
        let x = lay[i] as f32;
        if x <= cells {
            best = i;
            continue;
        }
        // Past it: the nearer of the previous position and this one.
        if x - cells < cells - lay[best] as f32 {
            best = i;
        }
        break;
    }
    best
}

/// A window of `line` around char column `col`, as a string, and the char
/// column it starts at. Short lines are taken whole; a very long line (a
/// minified bundle) only near `col`, so a caret move stays cheap.
fn window(line: &str, col: usize) -> (&str, usize) {
    const SPAN: usize = 512;
    if line.len() <= 4 * SPAN {
        return (line, 0);
    }
    let from = col.saturating_sub(SPAN);
    let to = col + SPAN;
    let mut a = line.len();
    let mut b = line.len();
    for (i, (byte, _)) in line.char_indices().enumerate() {
        if i == from {
            a = byte;
        }
        if i == to {
            b = byte;
            break;
        }
    }
    (&line[a.min(b)..b], from)
}

fn byte_of_col(s: &str, col: usize) -> usize {
    s.char_indices().nth(col).map(|(b, _)| b).unwrap_or(s.len())
}

/// The char column of the grapheme boundary after `col` in `line`.
pub fn next_col(line: &str, col: usize) -> usize {
    let (s, base) = window(line, col);
    let at = byte_of_col(s, col - base);
    if at >= s.len() {
        return col + 1;
    }
    let mut cur = GraphemeCursor::new(at, s.len(), true);
    match cur.next_boundary(s, 0) {
        Ok(Some(b)) => base + s[..b].chars().count(),
        _ => col + 1,
    }
}

/// The char column of the grapheme boundary before `col` in `line`.
pub fn prev_col(line: &str, col: usize) -> usize {
    if col == 0 {
        return 0;
    }
    let (s, base) = window(line, col);
    let at = byte_of_col(s, col - base);
    let mut cur = GraphemeCursor::new(at, s.len(), true);
    match cur.prev_boundary(s, 0) {
        Ok(Some(b)) => base + s[..b].chars().count(),
        _ => col - 1,
    }
}

/// Whether a boundary between `a` and a following `b` is certain without
/// the Unicode tables: plain ASCII on both sides (other than CR, which
/// joins a following LF).
fn ascii_pair(a: char, b: char) -> bool {
    a.is_ascii() && b.is_ascii() && a != '\r'
}

/// The offset of the grapheme boundary after `off` in `rope` (one past the
/// end of the next user-perceived character). A line break is its own step.
pub fn next_boundary(rope: &Rope, off: usize) -> usize {
    let len = rope.len_chars();
    if off >= len {
        return len;
    }
    let c = rope.char(off);
    if c == '\n' || off + 1 >= len || ascii_pair(c, rope.char(off + 1)) {
        return off + 1;
    }
    let line = rope.char_to_line(off);
    let start = rope.line_to_char(line);
    let text = line_text(rope, line);
    let col = off - start;
    if col >= text.chars().count() {
        return off + 1;
    }
    start + next_col(&text, col).max(col + 1)
}

/// The offset of the grapheme boundary before `off` in `rope`.
pub fn prev_boundary(rope: &Rope, off: usize) -> usize {
    if off == 0 {
        return 0;
    }
    let off = off.min(rope.len_chars());
    let c = rope.char(off - 1);
    if c == '\n' || off < 2 || ascii_pair(rope.char(off - 2), c) {
        return off - 1;
    }
    let line = rope.char_to_line(off);
    let start = rope.line_to_char(line);
    if off == start {
        return off - 1;
    }
    let text = line_text(rope, line);
    let col = off - start;
    start + prev_col(&text, col).min(col - 1)
}

/// `off` moved back to the start of the cluster it is inside (unchanged
/// when it already sits on a boundary).
pub fn snap_to_boundary(rope: &Rope, off: usize) -> usize {
    let off = off.min(rope.len_chars());
    if off == 0 || off == rope.len_chars() {
        return off;
    }
    let (a, b) = (rope.char(off - 1), rope.char(off));
    if a == '\n' || ascii_pair(a, b) || (b.is_ascii() && b != '\n' && a.is_ascii()) {
        return off;
    }
    let line = rope.char_to_line(off);
    let start = rope.line_to_char(line);
    let text = line_text(rope, line);
    let col = off - start;
    let (s, base) = window(&text, col);
    let at = byte_of_col(s, col - base);
    let mut cur = GraphemeCursor::new(at, s.len(), true);
    match cur.is_boundary(s, 0) {
        Ok(true) | Err(_) => off,
        Ok(false) => start + prev_col(&text, col),
    }
}

fn line_text(rope: &Rope, line: usize) -> String {
    let s = rope.line(line).to_string();
    let t = s.trim_end_matches(['\n', '\r']).len();
    let mut s = s;
    s.truncate(t);
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    const FAMILY: &str = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}";
    const THUMB: &str = "\u{1F44D}\u{1F3FD}";
    const FLAG: &str = "\u{1F1EF}\u{1F1F5}";

    #[test]
    fn widths_of_clusters() {
        assert_eq!(cluster_width("a"), 1);
        assert_eq!(cluster_width("é"), 1);
        assert_eq!(cluster_width("e\u{301}"), 1);
        assert_eq!(cluster_width("日"), 2);
        assert_eq!(cluster_width("\u{1F600}"), 2);
        assert_eq!(cluster_width(FAMILY), 2);
        assert_eq!(cluster_width(THUMB), 2);
        assert_eq!(cluster_width(FLAG), 2);
        assert_eq!(cluster_width("\u{301}"), 1, "a lone mark still gets a cell");
    }

    #[test]
    fn cells_with_tabs_and_wide_characters() {
        assert_eq!(cell_of_col("abc", 2, 4), 2);
        assert_eq!(cell_of_col("abc", 99, 4), 3);
        assert_eq!(cell_of_col("\tx", 1, 4), 4);
        assert_eq!(cell_of_col("ab\tx", 3, 4), 4);
        assert_eq!(cell_of_col("ab\tx", 3, 8), 8);
        assert_eq!(cell_of_col("日本x", 2, 4), 4);
        // A tab after a wide character still stops on the grid.
        assert_eq!(cell_of_col("日\tx", 2, 4), 4);
        assert_eq!(cell_of_col("a日\tx", 3, 4), 4);
        let s = format!("a{FAMILY}b");
        assert_eq!(cell_of_col(&s, 1, 4), 1);
        assert_eq!(cell_of_col(&s, 6, 4), 3, "after the 5-char family");
        assert_eq!(cell_of_col(&s, 3, 4), 3, "inside the cluster: its end");
        let mut lay = Vec::new();
        layout(&s, 4, &mut lay);
        assert_eq!(lay, vec![0, 1, 3, 3, 3, 3, 3, 4]);
        layout("a\tb", 4, &mut lay);
        assert_eq!(lay, vec![0, 1, 4, 5]);
    }

    #[test]
    fn clicks_land_on_the_nearest_boundary() {
        let s = format!("x日{THUMB}y");
        assert_eq!(col_at_cells(&s, 0.4, 4), 0);
        assert_eq!(col_at_cells(&s, 0.6, 4), 1);
        assert_eq!(col_at_cells(&s, 1.9, 4), 1, "left half of 日");
        assert_eq!(col_at_cells(&s, 2.1, 4), 2, "right half of 日");
        assert_eq!(col_at_cells(&s, 4.2, 4), 4, "after the thumb (2 chars)");
        assert_eq!(col_at_cells(&s, 3.4, 4), 2, "never between the thumb and its tone");
        assert_eq!(col_at_cells(&s, 99.0, 4), 5);
        assert_eq!(col_at_cells("\tx", 1.5, 4), 0);
        assert_eq!(col_at_cells("\tx", 2.5, 4), 1);
    }

    #[test]
    fn caret_steps_over_whole_clusters() {
        let text = format!("a{FAMILY}{FLAG}{THUMB}e\u{301}\u{65E5}b\n");
        let rope = Rope::from_str(&text);
        let mut stops = vec![0];
        let mut off = 0;
        while off < rope.len_chars() {
            off = next_boundary(&rope, off);
            stops.push(off);
        }
        // a | family(5) | flag(2) | thumb(2) | e+mark(2) | 日 | b | \n
        assert_eq!(stops, vec![0, 1, 6, 8, 10, 12, 13, 14, 15]);
        let mut back = vec![off];
        while off > 0 {
            off = prev_boundary(&rope, off);
            back.push(off);
        }
        back.reverse();
        assert_eq!(back, stops);
        assert_eq!(snap_to_boundary(&rope, 3), 1);
        assert_eq!(snap_to_boundary(&rope, 6), 6);
        assert_eq!(snap_to_boundary(&rope, 11), 10);
    }

    #[test]
    fn ascii_and_line_breaks_take_the_fast_path() {
        let rope = Rope::from_str("ab\ncd");
        assert_eq!(next_boundary(&rope, 1), 2);
        assert_eq!(next_boundary(&rope, 2), 3);
        assert_eq!(prev_boundary(&rope, 3), 2);
        assert_eq!(prev_boundary(&rope, 5), 4);
        assert_eq!(next_boundary(&rope, 5), 5);
    }

    #[test]
    fn two_flags_in_a_row_pair_up() {
        let rope = Rope::from_str(&format!("{FLAG}{FLAG}"));
        assert_eq!(next_boundary(&rope, 0), 2);
        assert_eq!(next_boundary(&rope, 2), 4);
        assert_eq!(prev_boundary(&rope, 4), 2);
    }

    struct Host;
    impl crate::vim::VimHost for Host {
        fn clipboard_get(&mut self) -> Option<String> {
            None
        }
        fn clipboard_set(&mut self, _: &str) {}
        fn line_comment_prefix(&self) -> String {
            "//".into()
        }
        fn tab_string(&self) -> String {
            "    ".into()
        }
        fn command(&mut self, _: crate::vim::HostCommand) {}
    }

    #[test]
    fn vim_h_and_l_step_over_clusters() {
        use crate::vim::{Vim, VimKey};
        let text = format!("a{FAMILY}b{THUMB}\n");
        let mut ed = crate::Editor::new(ide_buffer::Buffer::from_text(ide_buffer::BufferId(1), &text));
        ed.viewport.resize(80, 20);
        let mut vim = Vim::new();
        let mut h = Host;
        let mut at = |vim: &mut Vim, ed: &mut crate::Editor, k: char| {
            vim.handle_key(ed, VimKey::Char(k), &mut h);
            vim.cursor_offset(ed)
        };
        assert_eq!(at(&mut vim, &mut ed, 'l'), 1);
        assert_eq!(at(&mut vim, &mut ed, 'l'), 6, "over the whole family");
        assert_eq!(at(&mut vim, &mut ed, 'l'), 7, "onto the thumb");
        assert_eq!(at(&mut vim, &mut ed, 'l'), 7, "the thumb + tone is the last character");
        assert_eq!(at(&mut vim, &mut ed, 'h'), 6);
        assert_eq!(at(&mut vim, &mut ed, 'h'), 1);
        assert_eq!(at(&mut vim, &mut ed, '$'), 7, "$ rests on the cluster's start");
    }
}
