/// Re-export and extensions for the ropey crate.
///
/// This module provides utility functions for working with ropes
/// that integrate with our buffer's needs (e.g., tree-sitter callbacks).
use ropey::Rope;

/// Provides rope chunk data to tree-sitter's parse_with callback.
/// This avoids materializing the entire rope into a single string.
pub fn rope_chunk_at_byte(rope: &Rope, byte_idx: usize) -> &str {
    let char_idx = rope.byte_to_char(byte_idx);
    let (chunk, chunk_byte_start, _, _) = rope.chunk_at_char(char_idx);
    let start = byte_idx - chunk_byte_start;
    &chunk[start..]
}

/// Count the number of bytes in the rope.
pub fn byte_len(rope: &Rope) -> usize {
    rope.len_bytes()
}

/// The bytes of `rope` from byte `at` to the end of the chunk holding it
/// (empty at or past the end). Any byte offset works, char boundary or not:
/// this is what a tree-sitter input callback wants.
pub fn bytes_at(rope: &Rope, at: usize) -> &[u8] {
    if at >= rope.len_bytes() {
        return &[];
    }
    let (chunk, start, _, _) = rope.chunk_at_byte(at);
    &chunk.as_bytes()[at - start..]
}

/// The bytes of `rope` in `range`, as the rope's own chunks (no copy).
/// Offsets need not be char boundaries; the range is clamped to the rope.
pub fn byte_chunks(rope: &Rope, range: std::ops::Range<usize>) -> ByteChunks<'_> {
    let end = range.end.min(rope.len_bytes());
    let start = range.start.min(end);
    let (it, pos, _, _) = rope.chunks_at_byte(start);
    ByteChunks { it, pos, start, end }
}

/// See `byte_chunks`.
pub struct ByteChunks<'a> {
    it: ropey::iter::Chunks<'a>,
    /// Byte offset of the next chunk `it` yields.
    pos: usize,
    start: usize,
    end: usize,
}

impl<'a> Iterator for ByteChunks<'a> {
    type Item = &'a [u8];
    fn next(&mut self) -> Option<&'a [u8]> {
        while self.pos < self.end {
            let c = self.it.next()?.as_bytes();
            let cs = self.pos;
            self.pos += c.len();
            let a = self.start.saturating_sub(cs).min(c.len());
            let b = (self.end - cs).min(c.len());
            if a < b {
                return Some(&c[a..b]);
            }
        }
        None
    }
}

/// The bytes of `rope` in `range` as a `String` (lossy at broken char
/// boundaries). For short ranges: labels, names.
pub fn byte_string(rope: &Rope, range: std::ops::Range<usize>) -> String {
    let mut v = Vec::with_capacity(range.len().min(1 << 16));
    for c in byte_chunks(rope, range) {
        v.extend_from_slice(c);
    }
    match String::from_utf8(v) {
        Ok(s) => s,
        Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
    }
}

fn slice_prefix(a: &[u8], b: &[u8]) -> usize {
    let n = a.len().min(b.len());
    let mut i = 0;
    // 64-byte blocks compare as memcmp; finish byte by byte.
    while i + 64 <= n && a[i..i + 64] == b[i..i + 64] {
        i += 64;
    }
    while i < n && a[i] == b[i] {
        i += 1;
    }
    i
}

fn slice_suffix(a: &[u8], b: &[u8]) -> usize {
    let (la, lb) = (a.len(), b.len());
    let n = la.min(lb);
    let mut i = 0;
    while i + 64 <= n && a[la - i - 64..la - i] == b[lb - i - 64..lb - i] {
        i += 64;
    }
    while i < n && a[la - 1 - i] == b[lb - 1 - i] {
        i += 1;
    }
    i
}

/// Length in bytes of the longest common prefix of two ropes, compared
/// chunk by chunk (nothing is copied; chunk boundaries may differ).
pub fn common_prefix(a: &Rope, b: &Rope) -> usize {
    let (mut ia, mut ib) = (a.chunks(), b.chunks());
    let (mut ca, mut cb): (&[u8], &[u8]) = (&[], &[]);
    let mut n = 0;
    loop {
        while ca.is_empty() {
            match ia.next() {
                Some(c) => ca = c.as_bytes(),
                None => return n,
            }
        }
        while cb.is_empty() {
            match ib.next() {
                Some(c) => cb = c.as_bytes(),
                None => return n,
            }
        }
        // A rope and an edited clone of it share every untouched chunk:
        // the same memory, so equal without looking at the bytes.
        if ca.as_ptr() == cb.as_ptr() && ca.len() == cb.len() {
            n += ca.len();
            ca = &[];
            cb = &[];
            continue;
        }
        let k = ca.len().min(cb.len());
        let p = slice_prefix(&ca[..k], &cb[..k]);
        n += p;
        if p < k {
            return n;
        }
        ca = &ca[k..];
        cb = &cb[k..];
    }
}

/// Length in bytes of the longest common suffix of two ropes, at most
/// `max` (pass `min(len) - common_prefix` so the two never overlap).
pub fn common_suffix(a: &Rope, b: &Rope, max: usize) -> usize {
    let (mut ia, _, _, _) = a.chunks_at_byte(a.len_bytes());
    let (mut ib, _, _, _) = b.chunks_at_byte(b.len_bytes());
    let (mut ca, mut cb): (&[u8], &[u8]) = (&[], &[]);
    let mut n = 0;
    while n < max {
        while ca.is_empty() {
            match ia.prev() {
                Some(c) => ca = c.as_bytes(),
                None => return n,
            }
        }
        while cb.is_empty() {
            match ib.prev() {
                Some(c) => cb = c.as_bytes(),
                None => return n,
            }
        }
        if ca.as_ptr() == cb.as_ptr() && ca.len() == cb.len() && ca.len() <= max - n {
            n += ca.len();
            ca = &[];
            cb = &[];
            continue;
        }
        let k = ca.len().min(cb.len()).min(max - n);
        let s = slice_suffix(&ca[ca.len() - k..], &cb[cb.len() - k..]);
        n += s;
        if s < k {
            return n;
        }
        ca = &ca[..ca.len() - k];
        cb = &cb[..cb.len() - k];
    }
    n.min(max)
}

/// The byte ranges that differ between `old` and `new`: `(start,
/// old_end, new_end)` with everything before `start` and after the ends
/// equal. `None` when the texts are equal.
pub fn diff_bytes(old: &Rope, new: &Rope) -> Option<(usize, usize, usize)> {
    let (lo, ln) = (old.len_bytes(), new.len_bytes());
    let pre = common_prefix(old, new);
    if pre == lo && pre == ln {
        return None;
    }
    let suf = common_suffix(old, new, lo.min(ln) - pre);
    Some((pre, lo - suf, ln - suf))
}

/// Like `diff_bytes`, in chars, with the ends on char boundaries:
/// `(start, old_end, new_end)` char offsets such that replacing
/// `old[start..old_end]` with `new[start..new_end]` turns `old` into `new`.
pub fn diff_chars(old: &Rope, new: &Rope) -> Option<(usize, usize, usize)> {
    let (pre, oe, _) = diff_bytes(old, new)?;
    // A shared prefix can end inside a character (é vs è share their
    // first byte): back up to its start, and move the old end forward to
    // the next boundary, so the ranges are whole characters. (The bytes
    // before the start and after the end are the same in both texts, so
    // those are boundaries in `new` too, at the same char index before.)
    let start = old.byte_to_char(pre);
    let old_end_c = old.byte_to_char(oe);
    let old_end_c = if old.char_to_byte(old_end_c) < oe { old_end_c + 1 } else { old_end_c };
    let suffix = old.len_bytes() - old.char_to_byte(old_end_c);
    let new_end_c = new.byte_to_char(new.len_bytes() - suffix);
    Some((start, old_end_c, new_end_c.max(start)))
}

/// Whether `needle` occurs in `rope` (also across chunk boundaries).
pub fn contains(rope: &Rope, needle: &str) -> bool {
    let nb = needle.as_bytes();
    if nb.is_empty() {
        return true;
    }
    let keep = nb.len() - 1;
    let mut carry: Vec<u8> = Vec::new();
    for c in rope.chunks() {
        let cb = c.as_bytes();
        if !carry.is_empty() {
            // The needle straddling the previous chunk and this one.
            let take = keep.min(cb.len());
            let mut joint = carry.clone();
            joint.extend_from_slice(&cb[..take]);
            if find(&joint, nb) {
                return true;
            }
        }
        if find(cb, nb) {
            return true;
        }
        if cb.len() >= keep {
            carry.clear();
            carry.extend_from_slice(&cb[cb.len() - keep..]);
        } else {
            carry.extend_from_slice(cb);
            let cut = carry.len().saturating_sub(keep);
            carry.drain(..cut);
        }
    }
    false
}

fn find(hay: &[u8], needle: &[u8]) -> bool {
    if needle.len() > hay.len() {
        return false;
    }
    let first = needle[0];
    let mut i = 0;
    while let Some(p) = hay[i..=hay.len() - needle.len()].iter().position(|&b| b == first) {
        let at = i + p;
        if &hay[at..at + needle.len()] == needle {
            return true;
        }
        i = at + 1;
        if i + needle.len() > hay.len() {
            break;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A rope with small, uneven chunks (so comparisons cross boundaries).
    fn chunky(s: &str, seed: u64) -> Rope {
        let mut b = ropey::RopeBuilder::new();
        let mut x = seed;
        let mut rest = s;
        while !rest.is_empty() {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let mut k = 1 + (x >> 33) as usize % 9;
            k = k.min(rest.len());
            while !rest.is_char_boundary(k) {
                k += 1;
            }
            b.append(&rest[..k]);
            rest = &rest[k..];
        }
        b.finish()
    }

    fn naive(old: &str, new: &str) -> Option<(usize, usize, usize)> {
        if old == new {
            return None;
        }
        let (o, n) = (old.as_bytes(), new.as_bytes());
        let pre = o.iter().zip(n).take_while(|(a, b)| a == b).count();
        let max = o.len().min(n.len()) - pre;
        let suf = o.iter().rev().zip(n.iter().rev()).take(max).take_while(|(a, b)| a == b).count();
        Some((pre, o.len() - suf, n.len() - suf))
    }

    #[test]
    fn diffs_match_the_simple_version() {
        let mut x: u64 = 7;
        let mut rnd = |m: usize| {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (x >> 33) as usize % m.max(1)
        };
        let alphabet = ["a", "b", "\n", "é", "è", "日", "x", "  ", "{", "}"];
        for round in 0..2000 {
            let len = rnd(60);
            let old: String = (0..len).map(|_| alphabet[rnd(alphabet.len())]).collect();
            // Edit: replace a random char range with random text.
            let chars: Vec<char> = old.chars().collect();
            let a = rnd(chars.len() + 1);
            let b = (a + rnd(6)).min(chars.len());
            let ins: String = (0..rnd(5)).map(|_| alphabet[rnd(alphabet.len())]).collect();
            let new: String = chars[..a].iter().collect::<String>() + &ins + &chars[b..].iter().collect::<String>();
            let (ro, rn) = (chunky(&old, round), chunky(&new, round * 31 + 5));
            assert_eq!(diff_bytes(&ro, &rn), naive(&old, &new), "{old:?} -> {new:?}");
            match diff_chars(&ro, &rn) {
                None => assert_eq!(old, new),
                Some((s, oe, ne)) => {
                    // Applying the char-range replacement reproduces `new`.
                    let nchars: Vec<char> = new.chars().collect();
                    let rebuilt: String = chars[..s].iter().chain(&nchars[s..ne]).chain(&chars[oe..]).collect();
                    assert_eq!(rebuilt, new, "{old:?} -> {new:?} via {s} {oe} {ne}");
                    assert!(s <= oe && s <= ne);
                }
            }
            for needle in ["ab", "é\n", "<<<", "x"] {
                assert_eq!(contains(&rn, needle), new.contains(needle));
            }
        }
    }

    /// The shared-chunk shortcut gives the same answers on a rope and an
    /// edited clone of it as on unrelated ropes with the same text.
    #[test]
    fn edited_clones_diff_like_fresh_ropes() {
        let base: String = (0..3000).map(|i| format!("line {i} é\n")).collect();
        let a = Rope::from_str(&base);
        let mut x: u64 = 1;
        for _ in 0..300 {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let n = a.len_chars();
            let at = (x >> 33) as usize % n;
            let del = ((x >> 20) as usize % 30).min(n - at);
            let mut b = a.clone();
            b.remove(at..at + del);
            b.insert(at, ["", "x", "é\n", "<<<<<<<"][(x >> 10) as usize % 4]);
            let (fa, fb) = (Rope::from_str(&a.to_string()), Rope::from_str(&b.to_string()));
            assert_eq!(diff_bytes(&a, &b), diff_bytes(&fa, &fb));
            assert_eq!(diff_bytes(&a, &b), naive(&a.to_string(), &b.to_string()));
        }
    }

    #[test]
    fn byte_chunks_cover_any_range() {
        let s = "héllo wörld\nline two\n日本語\n";
        let r = chunky(s, 3);
        for a in 0..=s.len() {
            for b in a..=s.len() {
                let got: Vec<u8> = byte_chunks(&r, a..b).flatten().copied().collect();
                assert_eq!(got, &s.as_bytes()[a..b]);
            }
        }
        assert_eq!(bytes_at(&r, s.len()), b"");
        let mut at = 0;
        let mut all = Vec::new();
        while at < s.len() {
            let c = bytes_at(&r, at);
            all.extend_from_slice(c);
            at += c.len();
        }
        assert_eq!(all, s.as_bytes());
    }
}
