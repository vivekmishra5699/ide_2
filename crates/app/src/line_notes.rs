//! Line notes: short annotations drawn after the end of a source line, with
//! a detail popup on hover — the editor's generic way for a feature to say
//! something about a line of a file ("▸ {id: 7}  ×12", "→ 200 · 34 ms",
//! "rendered 47×", a profiler's "12 ms").
//!
//! # API (for features)
//!
//! The store is `App::line_notes: LineNotes`. Notes are grouped per file and
//! per *source* (`NoteSource`: one variant per feature), so features never
//! touch each other's notes.
//!
//! * `set_notes(source, path, notes, origin)` replaces every note `source`
//!   has on `path` (an empty `notes` removes them). Lines are 0-based.
//! * `clear_notes(source)` removes all of `source`'s notes; `clear_file`
//!   just one file's.
//! * `notes_for(path)` — what the renderer shows: every source's notes on
//!   `path` in *current buffer* lines, sorted by line. `count(source)`,
//!   `note_at(path, line, idx)` (click targets), `all_shown()` (dumps).
//!
//! `origin` is the text the notes' line numbers refer to — the source the
//! running program was built from (a source map's `sourcesContent`, or the
//! script as the page fetched it). The store diffs it against the file's
//! open buffer (`sync`, called once per frame before drawing) and shows each
//! note on the line its text is now on: notes follow their line when text
//! above is inserted or removed, and a note whose line was edited (or never
//! matched the buffer) is hidden rather than shown on the wrong line. With
//! `origin: None` the file as it is at the next `sync` is the origin.
//! Lines are compared ignoring leading and trailing whitespace.
//!
//! A note carries `text` (drawn in a pill, tinted by `kind`), an optional
//! `badge` drawn fainter at its end ("×12"), a Markdown `detail` for the
//! hover popup, and an opaque `link` its source uses when the note is
//! clicked (`OverlayHit::LineNote(line, idx)` → `note_at` → dispatch on the
//! source in `App::line_note_clicked`).
//!
//! Drawing is `Renderer::draw_line_notes` (`line_notes_view.rs`): pills after
//! the end of the line, after any extension decoration text on that line and
//! before inline git blame, never past the editor's text area.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Which feature a note belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum NoteSource {
    /// Runtime values from the browser panel's page (`live_values.rs`).
    LiveValues,
    /// Profiler heat map (`profiler.rs`).
    Profile,
    /// Variable values on the debugger's stopped frame (`debug_ui.rs`).
    Debugger,
    /// A failed test's message at the line it failed on (`test_ui.rs`).
    Tests,
}

/// How a note is tinted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoteKind {
    Info,
    Warn,
    Error,
    Muted,
    Accent,
}

impl NoteKind {
    pub fn label(self) -> &'static str {
        match self {
            NoteKind::Info => "info",
            NoteKind::Warn => "warn",
            NoteKind::Error => "error",
            NoteKind::Muted => "muted",
            NoteKind::Accent => "accent",
        }
    }
}

#[derive(Clone, Debug)]
pub struct LineNote {
    /// 0-based line: in the origin text's lines when set, in the buffer's
    /// lines as returned by `notes_for`.
    pub line: u32,
    pub text: String,
    /// Drawn after `text`, fainter (a repeat count). May be empty.
    pub badge: String,
    pub kind: NoteKind,
    /// Markdown for the hover popup (empty: no popup).
    pub detail: String,
    /// The source's own id for the note (what a click opens).
    pub link: u64,
}

impl LineNote {
    #[allow(dead_code)]
    pub fn new(line: u32, text: impl Into<String>, kind: NoteKind) -> Self {
        LineNote { line, text: text.into(), badge: String::new(), kind, detail: String::new(), link: 0 }
    }
}

/// A text the notes' line numbers refer to, as one hash per line.
#[derive(Debug, PartialEq, Eq)]
pub struct Origin {
    hashes: Vec<u64>,
}

impl Origin {
    pub fn from_text(text: &str) -> Arc<Origin> {
        Arc::new(Origin { hashes: text.split('\n').map(|l| line_hash(l.as_bytes())).collect() })
    }

    pub(crate) fn from_buffer(buf: &ide_buffer::Buffer) -> Arc<Origin> {
        let mut hashes = Vec::with_capacity(buf.line_count());
        let mut line = String::new();
        for l in buf.rope().lines() {
            line.clear();
            for chunk in l.chunks() {
                line.push_str(chunk);
            }
            hashes.push(line_hash(line.as_bytes()));
        }
        Arc::new(Origin { hashes })
    }

    /// The hashes of `new`, given those of `old` (an earlier state of the
    /// same text): only the lines between the first and the last byte that
    /// differ are hashed again, so a keystroke in a 20,000-line file costs a
    /// line or two instead of every line. `None` when they don't line up.
    fn rehashed(old: &ide_buffer::BufferSnapshot, old_hashes: &[u64], new: &ide_buffer::BufferSnapshot) -> Option<Arc<Origin>> {
        let (a, b) = (&old.rope, &new.rope);
        let (n0, n1) = (a.len_lines(), b.len_lines());
        let (la, lb) = (a.len_bytes(), b.len_bytes());
        if old_hashes.len() != n0 {
            return None;
        }
        let max = la.min(lb);
        // Common prefix, then common suffix (not overlapping it), in bytes;
        // whole chunks compare at memcmp speed.
        let mut p = 0usize;
        let (mut ca, mut cb) = (a.chunks(), b.chunks());
        let (mut sa, mut sb): (&[u8], &[u8]) = (&[], &[]);
        loop {
            if sa.is_empty() {
                match ca.next() {
                    Some(c) => sa = c.as_bytes(),
                    None => break,
                }
                continue;
            }
            if sb.is_empty() {
                match cb.next() {
                    Some(c) => sb = c.as_bytes(),
                    None => break,
                }
                continue;
            }
            let k = sa.len().min(sb.len());
            if sa[..k] == sb[..k] {
                p += k;
                sa = &sa[k..];
                sb = &sb[k..];
            } else {
                p += sa.iter().zip(sb).take_while(|(x, y)| x == y).count();
                break;
            }
        }
        let p = p.min(max);
        let mut s = 0usize;
        let (mut ca, mut cb) = (a.chunks_at_byte(la).0.reversed(), b.chunks_at_byte(lb).0.reversed());
        let (mut sa, mut sb): (&[u8], &[u8]) = (&[], &[]);
        while s < max - p {
            if sa.is_empty() {
                match ca.next() {
                    Some(c) => sa = c.as_bytes(),
                    None => break,
                }
                continue;
            }
            if sb.is_empty() {
                match cb.next() {
                    Some(c) => sb = c.as_bytes(),
                    None => break,
                }
                continue;
            }
            let k = sa.len().min(sb.len());
            if sa[sa.len() - k..] == sb[sb.len() - k..] {
                s += k;
                sa = &sa[..sa.len() - k];
                sb = &sb[..sb.len() - k];
            } else {
                s += sa.iter().rev().zip(sb.iter().rev()).take_while(|(x, y)| x == y).count();
                break;
            }
        }
        let s = s.min(max - p);
        // Lines wholly inside the prefix / suffix are unchanged (a couple of
        // bytes of margin so a `\r\n` split by the edit is still seen).
        let l = a.byte_to_line(p.saturating_sub(2));
        let m0 = (a.byte_to_line((la - s + 2).min(la)) + 1).min(n0);
        let m1 = (m0 + n1).checked_sub(n0)?;
        if m0 < l || m1 < l || m1 > n1 {
            return None;
        }
        let mut hashes = Vec::with_capacity(n1);
        hashes.extend_from_slice(&old_hashes[..l]);
        let mut line = String::new();
        for i in l..m1 {
            line.clear();
            for chunk in b.line(i).chunks() {
                line.push_str(chunk);
            }
            hashes.push(line_hash(line.as_bytes()));
        }
        hashes.extend_from_slice(&old_hashes[m0..]);
        (hashes.len() == n1).then(|| Arc::new(Origin { hashes }))
    }

    pub fn line_count(&self) -> usize {
        self.hashes.len()
    }

    /// Where each line of `self` is in `other` (`None`: changed or gone).
    pub fn map_to(&self, other: &Origin) -> Vec<Option<u32>> {
        line_map(&self.hashes, &other.hashes)
    }
}

/// FNV-1a of a line without its surrounding whitespace (and line break).
fn line_hash(line: &[u8]) -> u64 {
    let is_ws = |b: &u8| matches!(b, b' ' | b'\t' | b'\r' | b'\n');
    let start = line.iter().position(|b| !is_ws(b)).unwrap_or(line.len());
    let end = line.iter().rposition(|b| !is_ws(b)).map(|i| i + 1).unwrap_or(start);
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in &line[start..end.max(start)] {
        h ^= b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// Where each line of `a` is in `b` (`None`: changed or removed). Common
/// prefix and suffix first, then a Myers diff of what is left between
/// them (given up beyond `MAX_D` differences: those lines stay `None`).
pub fn line_map(a: &[u64], b: &[u64]) -> Vec<Option<u32>> {
    let mut map = vec![None; a.len()];
    let mut p = 0;
    while p < a.len() && p < b.len() && a[p] == b[p] {
        map[p] = Some(p as u32);
        p += 1;
    }
    let mut s = 0;
    while s < a.len() - p && s < b.len() - p && a[a.len() - 1 - s] == b[b.len() - 1 - s] {
        map[a.len() - 1 - s] = Some((b.len() - 1 - s) as u32);
        s += 1;
    }
    let (am, bm) = (&a[p..a.len() - s], &b[p..b.len() - s]);
    if am.is_empty() || bm.is_empty() {
        return map;
    }
    if let Some(pairs) = myers(am, bm, 400) {
        for (i, j) in pairs {
            map[p + i] = Some((p + j) as u32);
        }
    }
    map
}

/// Matched `(i, j)` pairs of a shortest edit script from `a` to `b`, or
/// `None` when it takes more than `max_d` insertions and deletions.
fn myers(a: &[u64], b: &[u64], max_d: usize) -> Option<Vec<(usize, usize)>> {
    let (n, m) = (a.len() as i64, b.len() as i64);
    let lim = ((n + m) as usize).min(max_d) as i64;
    let off = lim + 1;
    let mut v = vec![0i64; (2 * lim + 3) as usize];
    let mut trace: Vec<Vec<i64>> = Vec::new();
    for d in 0..=lim {
        trace.push(v.clone());
        let mut k = -d;
        while k <= d {
            let down = k == -d || (k != d && v[(off + k - 1) as usize] < v[(off + k + 1) as usize]);
            let mut x = if down { v[(off + k + 1) as usize] } else { v[(off + k - 1) as usize] + 1 };
            let mut y = x - k;
            while x < n && y < m && a[x as usize] == b[y as usize] {
                x += 1;
                y += 1;
            }
            v[(off + k) as usize] = x;
            if x >= n && y >= m {
                // Walk back through the trace collecting the diagonals.
                let mut pairs = Vec::new();
                let (mut x, mut y) = (n, m);
                for dd in (1..=d).rev() {
                    let vv = &trace[dd as usize];
                    let k = x - y;
                    let down = k == -dd || (k != dd && vv[(off + k - 1) as usize] < vv[(off + k + 1) as usize]);
                    let pk = if down { k + 1 } else { k - 1 };
                    let px = vv[(off + pk) as usize];
                    let py = px - pk;
                    while x > px && y > py && x > 0 && y > 0 {
                        pairs.push(((x - 1) as usize, (y - 1) as usize));
                        x -= 1;
                        y -= 1;
                    }
                    x = px;
                    y = py;
                }
                while x > 0 && y > 0 {
                    pairs.push(((x - 1) as usize, (y - 1) as usize));
                    x -= 1;
                    y -= 1;
                }
                return Some(pairs);
            }
            k += 2;
        }
    }
    None
}

struct Entry {
    /// `None` until a buffer (or the first `sync`) supplies it.
    origin: Option<Arc<Origin>>,
    /// As set, in origin lines.
    notes: Vec<LineNote>,
    /// In buffer lines, sorted; what is drawn.
    shown: Vec<LineNote>,
    /// `(buffer id, version)` `shown` was worked out for.
    shown_for: Option<(u64, u64)>,
}

#[derive(Default)]
pub struct LineNotes {
    entries: BTreeMap<(PathBuf, NoteSource), Entry>,
    /// Line hashes of open buffers that have notes, per `(id, version)`.
    buffers: HashMap<PathBuf, ((u64, u64), Arc<Origin>)>,
    /// The text those hashes are of (a rope snapshot: O(1)), so the next
    /// edit re-hashes only the lines it touched.
    texts: HashMap<PathBuf, ide_buffer::BufferSnapshot>,
    /// How many times `sync` hashed a buffer again, and how long those
    /// `sync`s took in µs (recorded with `IDE2_PERF`).
    pub rehashes: u64,
    pub sync_us: Vec<u32>,
    /// The note under the pointer (`(line, idx)` of the last frame's click
    /// zone), so moving on or off one redraws.
    pub hover: Option<(u32, u16)>,
}

impl LineNotes {
    /// Replace `source`'s notes on `path`. See the module docs for `origin`.
    pub fn set_notes(&mut self, source: NoteSource, path: &Path, mut notes: Vec<LineNote>, origin: Option<Arc<Origin>>) {
        let key = (path.to_path_buf(), source);
        if notes.is_empty() {
            self.entries.remove(&key);
            self.forget_unused_buffers();
            return;
        }
        notes.sort_by_key(|n| n.line);
        let e = self.entries.entry(key).or_insert_with(|| Entry { origin: None, notes: Vec::new(), shown: Vec::new(), shown_for: None });
        // Same text as before: keep the buffer snapshot taken for it.
        match (&e.origin, origin) {
            (Some(old), Some(new)) if **old == *new => {}
            (_, Some(new)) => e.origin = Some(new),
            (_, None) => {}
        }
        e.shown = notes.clone();
        e.notes = notes;
        e.shown_for = None;
    }

    pub fn clear_notes(&mut self, source: NoteSource) {
        self.entries.retain(|(_, s), _| *s != source);
        self.forget_unused_buffers();
        self.hover = None;
    }

    pub fn clear_file(&mut self, source: NoteSource, path: &Path) {
        self.entries.remove(&(path.to_path_buf(), source));
        self.forget_unused_buffers();
    }

    fn forget_unused_buffers(&mut self) {
        let entries = &self.entries;
        self.buffers.retain(|p, _| entries.keys().any(|(q, _)| q == p));
        let buffers = &self.buffers;
        self.texts.retain(|p, _| buffers.contains_key(p));
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Bring every file's shown notes up to date with its buffer: call once
    /// before drawing. Cheap when nothing changed (no notes, or no buffer
    /// with notes was edited). Returns whether anything moved.
    pub fn sync<'a>(&mut self, open: impl Iterator<Item = (&'a Path, &'a ide_buffer::Buffer)>) -> bool {
        if self.entries.is_empty() {
            return false;
        }
        let mut changed = false;
        for (path, buf) in open {
            let stamp = (buf.id.0, buf.version());
            let mut range = self.entries.range((path.to_path_buf(), NoteSource::LiveValues)..).take_while(|((p, _), _)| p == path).peekable();
            if range.peek().is_none() || range.all(|(_, e)| e.shown_for == Some(stamp)) {
                continue;
            }
            let current = match self.buffers.get(path) {
                Some((s, o)) if *s == stamp => o.clone(),
                prev => {
                    let snap = buf.snapshot();
                    let o = match (prev, self.texts.get(path)) {
                        (Some((_, old)), Some(text)) => Origin::rehashed(text, &old.hashes, &snap),
                        _ => None,
                    }
                    .unwrap_or_else(|| Origin::from_buffer(buf));
                    self.buffers.insert(path.to_path_buf(), (stamp, o.clone()));
                    self.texts.insert(path.to_path_buf(), snap);
                    self.rehashes += 1;
                    o
                }
            };
            for ((p, _), e) in self.entries.range_mut((path.to_path_buf(), NoteSource::LiveValues)..) {
                if p != path {
                    break;
                }
                if e.shown_for == Some(stamp) {
                    continue;
                }
                let origin = e.origin.get_or_insert_with(|| current.clone()).clone();
                let map = if Arc::ptr_eq(&origin, &current) || *origin == *current { None } else { Some(line_map(&origin.hashes, &current.hashes)) };
                let before: Vec<u32> = e.shown.iter().map(|n| n.line).collect();
                e.shown = e
                    .notes
                    .iter()
                    .filter_map(|n| {
                        let line = match &map {
                            None => ((n.line as usize) < current.hashes.len()).then_some(n.line),
                            Some(m) => m.get(n.line as usize).copied().flatten(),
                        }?;
                        Some(LineNote { line, ..n.clone() })
                    })
                    .collect();
                e.shown.sort_by_key(|n| n.line);
                e.shown_for = Some(stamp);
                changed |= before != e.shown.iter().map(|n| n.line).collect::<Vec<_>>();
            }
        }
        changed
    }

    /// Every source's notes on `path`, in buffer lines, sorted by line.
    pub fn notes_for(&self, path: &Path) -> Vec<(NoteSource, &LineNote)> {
        let mut out: Vec<(NoteSource, &LineNote)> = Vec::new();
        for ((p, s), e) in self.entries.range((path.to_path_buf(), NoteSource::LiveValues)..) {
            if p != path {
                break;
            }
            out.extend(e.shown.iter().map(|n| (*s, n)));
        }
        // On one line an error (a failed test's message) comes first: the
        // muted values after it are what gets cut when the line is full.
        out.sort_by_key(|(s, n)| (n.line, n.kind != NoteKind::Error, *s));
        out
    }

    /// The `idx`-th note drawn on `line` of `path` (as `notes_for` orders them).
    pub fn note_at(&self, path: &Path, line: u32, idx: u16) -> Option<(NoteSource, LineNote)> {
        self.notes_for(path).into_iter().filter(|(_, n)| n.line == line).nth(idx as usize).map(|(s, n)| (s, n.clone()))
    }

    /// How many of `source`'s notes are shown, over all files.
    pub fn count(&self, source: NoteSource) -> usize {
        self.entries.iter().filter(|((_, s), _)| *s == source).map(|(_, e)| e.shown.len()).sum()
    }

    /// Every shown note: `(path, source, note)` (for state dumps).
    pub fn all_shown(&self) -> impl Iterator<Item = (&Path, NoteSource, &LineNote)> {
        self.entries.iter().flat_map(|((p, s), e)| e.shown.iter().map(move |n| (p.as_path(), *s, n)))
    }

    /// The line hashes `sync` took of `path`'s buffer at `stamp` (buffer
    /// id, version), if it has notes: other features mapping lines the same
    /// way reuse them instead of hashing the buffer again.
    pub fn buffer_origin(&self, path: &Path, stamp: (u64, u64)) -> Option<Arc<Origin>> {
        self.buffers.get(path).filter(|(s, _)| *s == stamp).map(|(_, o)| o.clone())
    }

    /// Where `source`'s origin line `line` of `path` is shown now.
    #[allow(dead_code)]
    pub fn current_line(&self, source: NoteSource, path: &Path, line: u32) -> Option<u32> {
        let e = self.entries.get(&(path.to_path_buf(), source))?;
        let (origin, (_, current)) = (e.origin.as_ref()?, self.buffers.get(path)?);
        if **origin == **current {
            return Some(line);
        }
        line_map(&origin.hashes, &current.hashes).get(line as usize).copied().flatten()
    }
}

impl crate::App {
    /// Bring notes up to date with the open buffers (before drawing).
    pub(crate) fn sync_line_notes(&mut self) {
        if self.line_notes.is_empty() {
            return;
        }
        let (before, t0) = (self.line_notes.rehashes, std::time::Instant::now());
        self.line_notes.sync(self.files.iter().filter(|f| f.is_doc()).map(|f| (f.path.as_path(), &f.editor.buffer)));
        if self.perf.is_some() && self.line_notes.rehashes != before {
            self.line_notes.sync_us.push(t0.elapsed().as_micros() as u32);
        }
    }

    /// The pointer moved: redraw when it goes onto or off a note (its pill
    /// lights up and its popup shows) or the Live Values chip.
    pub(crate) fn line_notes_pointer(&mut self, x: f32, y: f32) {
        use crate::renderer::OverlayHit;
        if self.line_notes.is_empty() && !self.browser.visible {
            return;
        }
        let hit = self.renderer.as_ref().and_then(|r| r.hit_test_overlay(x, y));
        let over = match hit {
            Some(OverlayHit::LineNote(l, i)) => Some((l, i)),
            Some(OverlayHit::LiveValuesChip) => Some((u32::MAX, 0)),
            _ => None,
        };
        if over != self.line_notes.hover {
            self.line_notes.hover = over;
            self.request_redraw();
        }
    }

    /// Whether the pointer is on a note (its popup replaces the language
    /// server's hover there).
    pub(crate) fn pointer_on_line_note(&self) -> bool {
        self.line_notes.hover.is_some_and(|(l, _)| l != u32::MAX)
    }

    /// A note was clicked: its source decides what that opens.
    pub(crate) fn line_note_clicked(&mut self, line: u32, idx: u16) {
        let path = self.active_file().path.clone();
        let Some((source, note)) = self.line_notes.note_at(&path, line, idx) else { return };
        match source {
            NoteSource::LiveValues => self.live_values_note_clicked(note.link),
            NoteSource::Profile => self.profile_note_clicked(note.link),
            NoteSource::Debugger | NoteSource::Tests => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(lines: &[&str]) -> Vec<u64> {
        lines.iter().map(|l| line_hash(l.as_bytes())).collect()
    }

    #[test]
    fn map_follows_inserted_and_removed_lines() {
        let a = h(&["a", "b", "c", "d"]);
        // Two lines inserted above `c`.
        assert_eq!(line_map(&a, &h(&["a", "b", "x", "y", "c", "d"])), vec![Some(0), Some(1), Some(4), Some(5)]);
        // `a` removed.
        assert_eq!(line_map(&a, &h(&["b", "c", "d"])), vec![None, Some(0), Some(1), Some(2)]);
        // `b` edited: only it is lost.
        assert_eq!(line_map(&a, &h(&["a", "B", "c", "d"])), vec![Some(0), None, Some(2), Some(3)]);
        // Indentation alone is not an edit.
        assert_eq!(line_map(&a, &h(&["a", "    b", "c\r", "d"])), vec![Some(0), Some(1), Some(2), Some(3)]);
    }

    #[test]
    fn map_survives_scattered_edits() {
        let a = h(&["1", "2", "3", "4", "5", "6", "7", "8"]);
        let b = h(&["0", "1", "2", "three", "4", "5", "new", "6", "7"]);
        assert_eq!(line_map(&a, &b), vec![Some(1), Some(2), None, Some(4), Some(5), Some(7), Some(8), None]);
        // Duplicate lines still map one-to-one.
        let a = h(&["x", "x", "y"]);
        let b = h(&["z", "x", "x", "y"]);
        assert_eq!(line_map(&a, &b), vec![Some(1), Some(2), Some(3)]);
    }

    #[test]
    fn notes_move_with_the_buffer_and_vanish_when_their_line_is_edited() {
        use ide_buffer::{Buffer, BufferId};
        let text = "let a = 1;\nconsole.log(a);\nfetch('/x');\n";
        let mut buf = Buffer::from_text(BufferId(7), text);
        let path = Path::new("/p/app.js");
        let mut ln = LineNotes::default();
        let notes = vec![LineNote::new(1, "▸ 1", NoteKind::Info), LineNote::new(2, "→ 200", NoteKind::Info)];
        ln.set_notes(NoteSource::LiveValues, path, notes, Some(Origin::from_text(text)));
        ln.sync(std::iter::once((path, &buf)));
        assert_eq!(ln.notes_for(path).iter().map(|(_, n)| n.line).collect::<Vec<_>>(), vec![1, 2]);
        // A line inserted at the top moves both down.
        buf.insert(0, "// hi\n");
        assert!(ln.sync(std::iter::once((path, &buf))));
        assert_eq!(ln.notes_for(path).iter().map(|(_, n)| n.line).collect::<Vec<_>>(), vec![2, 3]);
        assert_eq!(ln.current_line(NoteSource::LiveValues, path, 1), Some(2));
        // Editing the console.log line hides its note only.
        let at = buf.line_col_to_offset(2, 14).unwrap();
        buf.insert(at, " + 1");
        ln.sync(std::iter::once((path, &buf)));
        let shown = ln.notes_for(path);
        assert_eq!(shown.len(), 1);
        assert_eq!((shown[0].1.line, shown[0].1.text.as_str()), (3, "→ 200"));
        assert_eq!(ln.count(NoteSource::LiveValues), 1);
        ln.clear_notes(NoteSource::LiveValues);
        assert!(ln.is_empty());
    }

    #[test]
    fn rehashing_only_the_edited_lines_matches_hashing_everything() {
        use ide_buffer::{Buffer, BufferId};
        let base: String = (0..300).map(|i| format!("    line_{i} = {}\r\n", i % 7)).collect::<String>() + "tail";
        // (char offset, chars deleted, text inserted)
        let edits: Vec<(usize, usize, &str)> = vec![
            (0, 0, "x"),
            (0, 0, "\n"),
            (5, 0, "abc"),
            (40, 0, "\n\n"),
            (41, 1, ""),
            (100, 30, ""),
            (100, 0, "a\r\nb\nc"),
            (2000, 500, "zz"),
            (9999, 0, "\nend"),
            (0, 99999, "all new\nlines\n"),
            (0, 99999, ""),
            (0, 0, "again\r\n"),
        ];
        let mut buf = Buffer::from_text(BufferId(3), &base);
        let mut snap = buf.snapshot();
        let mut hashes = Origin::from_buffer(&buf).hashes.clone();
        // Between `\r` and `\n` of a CRLF too.
        let crlf = base.find("\r\n").unwrap();
        for (at, del, ins) in edits.into_iter().chain(std::iter::once((crlf + 1, 0, "q"))) {
            let len = buf.len_chars();
            let at = at.min(len);
            buf.delete(at, (at + del).min(len));
            buf.insert(at, ins);
            let next = buf.snapshot();
            let want = Origin::from_buffer(&buf);
            let got = Origin::rehashed(&snap, &hashes, &next).expect("lines up");
            assert_eq!(got.hashes, want.hashes, "after editing at {at}");
            hashes = got.hashes.clone();
            snap = next;
        }
        // Random edits of random line-ish text.
        let mut seed: u64 = 0x2545_f491_4f6c_dd1d;
        let mut rnd = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n.max(1) as u64) as usize
        };
        let pieces = ["a", "bb", "\n", "\r\n", " ", "  x\n", "é", "\r", "line\n"];
        for _ in 0..400 {
            let len = buf.len_chars();
            let at = rnd(len + 1);
            let del = if rnd(3) == 0 { rnd(12).min(len - at) } else { 0 };
            let ins: String = (0..rnd(4)).map(|_| pieces[rnd(pieces.len())]).collect();
            buf.delete(at, at + del);
            buf.insert(at, &ins);
            let next = buf.snapshot();
            let want = Origin::from_buffer(&buf);
            let got = Origin::rehashed(&snap, &hashes, &next).unwrap_or_else(|| want.clone());
            assert_eq!(got.hashes, want.hashes);
            hashes = got.hashes.clone();
            snap = next;
        }
    }

    #[test]
    fn notes_without_origin_adopt_the_buffer() {
        use ide_buffer::{Buffer, BufferId};
        let mut buf = Buffer::from_text(BufferId(1), "a\nb\nc\n");
        let path = Path::new("/p/a.txt");
        let mut ln = LineNotes::default();
        ln.set_notes(NoteSource::Profile, path, vec![LineNote::new(2, "12 ms", NoteKind::Warn)], None);
        ln.sync(std::iter::once((path, &buf)));
        buf.insert(0, "z\n");
        ln.sync(std::iter::once((path, &buf)));
        assert_eq!(ln.notes_for(path)[0].1.line, 3);
        assert_eq!(ln.note_at(path, 3, 0).map(|(s, n)| (s, n.text)), Some((NoteSource::Profile, "12 ms".to_string())));
    }

    #[test]
    fn an_error_comes_first_on_its_line() {
        use ide_buffer::{Buffer, BufferId};
        let buf = Buffer::from_text(BufferId(1), "a\nb\nc\n");
        let path = Path::new("/p/t.py");
        let mut ln = LineNotes::default();
        ln.set_notes(NoteSource::Debugger, path, vec![LineNote::new(1, "total = 2", NoteKind::Muted)], None);
        ln.set_notes(NoteSource::Tests, path, vec![LineNote::new(1, "✗ failed", NoteKind::Error)], None);
        ln.sync(std::iter::once((path, &buf)));
        let order: Vec<NoteSource> = ln.notes_for(path).iter().map(|(s, _)| *s).collect();
        assert_eq!(order, [NoteSource::Tests, NoteSource::Debugger]);
        assert_eq!(ln.note_at(path, 1, 0).map(|(s, _)| s), Some(NoteSource::Tests));
    }
}
