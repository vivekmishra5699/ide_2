//! The `didChange` range for a keystroke, from ropes.
//!
//! Each open file keeps the text its servers last saw as a rope (a clone of
//! the buffer's: free, and shared with it). The change since then is the
//! byte range where the two ropes differ, found by comparing their chunks;
//! its LSP positions come from the rope's line index. Before, every
//! keystroke copied the whole text, scanned both copies and counted the
//! newlines before the edit (about three passes over the file, and a
//! second copy of it kept per file).
//!
//! The result is exactly `lsp::TextChange::between` on the two texts (the
//! test below checks it on random edits). LSP lines here are counted at
//! `\n`; when the text has breaks the rope counts and `\n` counting does
//! not (a lone `\r`, U+2028…), the plain string version is used.

use ide_buffer::rope as rp;
use ide_buffer::ropey::Rope;

use crate::lsp::TextChange;

/// The text the servers have for a file, and whether it has line breaks
/// other than `\n` / `\r\n` (see the module docs).
#[derive(Clone)]
pub struct SentText {
    pub rope: Rope,
    odd_breaks: bool,
}

impl SentText {
    pub fn new(rope: Rope) -> Self {
        let odd_breaks = crate::syntax::has_odd_breaks(&rope, 0..rope.len_bytes());
        Self { rope, odd_breaks }
    }

    /// The change from this text to `new`, and the new text to keep.
    pub fn change_to(&self, new: &Rope) -> (TextChange, SentText) {
        let (change, odd) = text_change(&self.rope, new, self.odd_breaks);
        (change, SentText { rope: new.clone(), odd_breaks: odd })
    }
}

fn is_boundary(r: &Rope, b: usize) -> bool {
    b >= r.len_bytes() || r.char_to_byte(r.byte_to_char(b)) == b
}

/// UTF-16 length of bytes `range` (char boundaries) of `r`.
fn utf16_len(r: &Rope, range: std::ops::Range<usize>) -> u32 {
    (r.char_to_utf16_cu(r.byte_to_char(range.end)) - r.char_to_utf16_cu(r.byte_to_char(range.start))) as u32
}

/// `TextChange::between(old, new)`; `odd` as in `SentText`. Returns the
/// change and whether the new text has odd line breaks.
fn text_change(old: &Rope, new: &Rope, odd: bool) -> (TextChange, bool) {
    let (lo, ln) = (old.len_bytes(), new.len_bytes());
    let mut pre = rp::common_prefix(old, new);
    while !is_boundary(old, pre) || !is_boundary(new, pre) {
        pre -= 1;
    }
    let max_suf = lo.min(ln) - pre;
    let mut suf = rp::common_suffix(old, new, max_suf);
    while !is_boundary(old, lo - suf) || !is_boundary(new, ln - suf) {
        suf -= 1;
    }
    let (old_end, new_end) = (lo - suf, ln - suf);
    // Breaks only the rope counts, in what was typed (a few bytes either
    // side: a `\r` whose `\n` was deleted, a multi-byte break).
    let odd = odd || crate::syntax::has_odd_breaks(new, pre.saturating_sub(3)..(new_end + 3).min(ln));
    if odd {
        return (TextChange::between(&old.to_string(), &new.to_string()), true);
    }
    let line = old.byte_to_line(pre);
    let start = (line as u32, utf16_len(old, old.line_to_byte(line)..pre));
    let end_line = old.byte_to_line(old_end);
    let end = if end_line == line { (start.0, start.1 + utf16_len(old, pre..old_end)) } else { (end_line as u32, utf16_len(old, old.line_to_byte(end_line)..old_end)) };
    (TextChange { start, end, text: rp::byte_string(new, pre..new_end) }, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_the_string_version_on_random_edits() {
        let mut seed: u64 = 0x2545_f491_4f6c_dd1d;
        let mut rnd = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n.max(1) as u64) as usize
        };
        let pieces = ["a", "\n", "é", "😀", "  ", "x\ny", "\r\n", "日本", "\r", "\u{2028}", "abcdefghijklmnopqrstuvwxyz0123456789"];
        let mut text: String = (0..300).map(|i| pieces[i % 8]).collect();
        let mut sent = SentText::new(Rope::from_str(&text));
        for _ in 0..1500 {
            let chars: Vec<char> = text.chars().collect();
            let at = rnd(chars.len() + 1);
            let del = if rnd(3) == 0 { rnd(40).min(chars.len() - at) } else { 0 };
            let ins: String = (0..rnd(4)).map(|_| pieces[rnd(pieces.len())]).collect();
            let new: String = chars[..at].iter().collect::<String>() + &ins + &chars[at + del..].iter().collect::<String>();
            // Rebuild from pieces of the old rope, as edits do (chunks differ).
            let mut rope = sent.rope.clone();
            rope.remove(at..at + del);
            rope.insert(at, &ins);
            assert_eq!(rope.to_string(), new);
            let (got, next) = sent.change_to(&rope);
            assert_eq!(got, TextChange::between(&text, &new), "{text:?} -> {new:?}");
            text = new;
            sent = next;
        }
    }
}
