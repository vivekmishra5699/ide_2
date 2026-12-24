pub mod anchor;
pub mod rope;
pub mod edit;
pub mod selection;
pub mod history;

pub use anchor::{Anchor, Bias};
/// The rope type the buffer is made of (so callers can name it).
pub use ropey;

use anchor::AnchorEdit;
use ropey::Rope;
use serde::{Deserialize, Serialize};

/// Unique identifier for a buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct BufferId(pub u64);

/// Line ending style detected/used in a buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LineEnding {
    Lf,
    CrLf,
}

impl Default for LineEnding {
    fn default() -> Self {
        #[cfg(windows)]
        return LineEnding::CrLf;
        #[cfg(not(windows))]
        return LineEnding::Lf;
    }
}

impl LineEnding {
    /// The line ending of `text`, from its first line break (`None` when
    /// it has none). Mixed files take the first one, as Zed does; saving
    /// then writes every line with it.
    pub fn detect(text: &str) -> Option<LineEnding> {
        let i = text.find('\n')?;
        Some(if i > 0 && text.as_bytes()[i - 1] == b'\r' { LineEnding::CrLf } else { LineEnding::Lf })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            LineEnding::Lf => "\n",
            LineEnding::CrLf => "\r\n",
        }
    }

    /// Status-bar label: `LF` / `CRLF`.
    pub fn label(self) -> &'static str {
        match self {
            LineEnding::Lf => "LF",
            LineEnding::CrLf => "CRLF",
        }
    }
}

/// `text` with every `\r\n` turned into `\n` (a lone `\r` is kept). The
/// buffer always holds `\n` line breaks; the file's own line ending is put
/// back when it is written (`with_line_ending`).
pub fn normalize_line_endings(text: &str) -> std::borrow::Cow<'_, str> {
    if text.contains("\r\n") {
        std::borrow::Cow::Owned(text.replace("\r\n", "\n"))
    } else {
        std::borrow::Cow::Borrowed(text)
    }
}

/// `text` (with `\n` line breaks) as it is written to disk with `le`: every
/// `\n` not already preceded by `\r` becomes `\r\n`, so a stray `\r\n` in the
/// buffer never turns into `\r\r\n`.
pub fn with_line_ending(text: &str, le: LineEnding) -> std::borrow::Cow<'_, str> {
    if le == LineEnding::Lf || !text.contains('\n') {
        return std::borrow::Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len() + text.len() / 16);
    let mut prev = '\0';
    for c in text.chars() {
        if c == '\n' && prev != '\r' {
            out.push('\r');
        }
        out.push(c);
        prev = c;
    }
    std::borrow::Cow::Owned(out)
}

/// Mixed into the saved-state hash so a changed line ending reads as an
/// unsaved change (and a second view of the file shares it).
fn line_ending_salt(le: LineEnding) -> u64 {
    match le {
        LineEnding::Lf => 0,
        LineEnding::CrLf => 0x9e37_79b9_7f4a_7c15,
    }
}

/// Hash of a rope's bytes, independent of how the rope splits its chunks
/// (SipHash's `write` is streaming).
fn content_hash(rope: &Rope) -> u64 {
    use std::hash::Hasher;
    // Only compared within this process, so a fast non-keyed hash will do
    // (SipHash took ~30 ms per 36 MB, twice on open).
    let mut h = rustc_hash::FxHasher::default();
    for chunk in rope.chunks() {
        h.write(chunk.as_bytes());
    }
    h.finish()
}

/// The core text buffer backed by a rope data structure.
pub struct Buffer {
    pub id: BufferId,
    rope: Rope,
    history: history::EditHistory,
    pub selections: selection::SelectionSet,
    language: Option<String>,
    line_ending: LineEnding,
    version: u64,
    modified: bool,
    /// `(byte length, content hash)` of the text as last loaded/saved, so
    /// typing and then deleting it again (or undoing back) reads as clean.
    saved: (usize, u64),
    /// `(version, is_modified)` memo so the hash runs once per edit.
    modified_memo: std::cell::Cell<(u64, bool)>,
    /// Forward-only edit log used to translate Anchors across versions.
    /// Trimmed in `prune_edit_log` when no anchors can still reference
    /// older entries (caller-driven; the buffer doesn't track liveness).
    edit_log: Vec<AnchorEdit>,
}

impl Buffer {
    /// Create a new empty buffer.
    pub fn new(id: BufferId) -> Self {
        Self {
            id,
            rope: Rope::new(),
            history: history::EditHistory::new(),
            selections: selection::SelectionSet::new(),
            language: None,
            line_ending: LineEnding::default(),
            version: 0,
            modified: false,
            saved: (0, content_hash(&Rope::new()) ^ line_ending_salt(LineEnding::default())),
            modified_memo: std::cell::Cell::new((u64::MAX, false)),
            edit_log: Vec::new(),
        }
    }

    /// Create a buffer from existing text (a file's contents): its line
    /// ending is detected and the text held with `\n` line breaks.
    pub fn from_text(id: BufferId, text: &str) -> Self {
        let line_ending = LineEnding::detect(text).unwrap_or_default();
        let text = normalize_line_endings(text);
        let rope = Rope::from_str(&text);
        let saved = (text.len(), content_hash(&rope) ^ line_ending_salt(line_ending));
        Self {
            id,
            rope,
            history: history::EditHistory::new(),
            selections: selection::SelectionSet::new(),
            language: None,
            line_ending,
            version: 0,
            modified: false,
            saved,
            modified_memo: std::cell::Cell::new((u64::MAX, false)),
            edit_log: Vec::new(),
        }
    }

    /// Get the full text content.
    pub fn text(&self) -> String {
        // One allocation of the right size (`to_string` goes through the
        // formatter a chunk at a time, growing as it goes).
        String::from(&self.rope)
    }

    /// Get a line by index (0-based).
    pub fn line(&self, idx: usize) -> Option<String> {
        if idx < self.rope.len_lines() {
            Some(self.rope.line(idx).to_string())
        } else {
            None
        }
    }

    /// Total number of lines.
    pub fn line_count(&self) -> usize {
        self.rope.len_lines()
    }

    /// Total number of characters.
    pub fn len_chars(&self) -> usize {
        self.rope.len_chars()
    }

    /// Check if the buffer is empty.
    pub fn is_empty(&self) -> bool {
        self.rope.len_chars() == 0
    }

    /// Get the current version (increments on each edit).
    pub fn version(&self) -> u64 {
        self.version
    }

    /// Whether the text differs from what was last loaded or saved.
    /// Content-based: edits that cancel out (type + delete, undo back to
    /// the saved state) leave the buffer clean.
    pub fn is_modified(&self) -> bool {
        if !self.modified {
            return false;
        }
        let (v, m) = self.modified_memo.get();
        if v == self.version {
            return m;
        }
        let m = self.rope.len_bytes() != self.saved.0 || content_hash(&self.rope) ^ line_ending_salt(self.line_ending) != self.saved.1;
        self.modified_memo.set((self.version, m));
        m
    }

    /// Mark the buffer as saved (its current text is what's on disk).
    pub fn mark_saved(&mut self) {
        self.modified = false;
        self.saved = (self.rope.len_bytes(), content_hash(&self.rope) ^ line_ending_salt(self.line_ending));
        self.modified_memo.set((self.version, false));
    }

    /// The line ending the file is written with.
    pub fn line_ending(&self) -> LineEnding {
        self.line_ending
    }

    /// Write the file with `le` from now on (Change End of Line Sequence).
    /// The text itself does not change; the buffer reads as modified until
    /// it is saved (or set back).
    pub fn set_line_ending(&mut self, le: LineEnding) {
        if le != self.line_ending {
            self.line_ending = le;
            self.modified = true;
            self.modified_memo.set((u64::MAX, false));
        }
    }

    /// The text as it goes to disk: with the buffer's line ending.
    pub fn text_for_save(&self) -> String {
        let text = self.text();
        match with_line_ending(&text, self.line_ending) {
            std::borrow::Cow::Borrowed(_) => text,
            std::borrow::Cow::Owned(t) => t,
        }
    }

    /// The rope as it would be on disk (a clone, which is O(1), for `\n`
    /// files): what diffs against the git index or HEAD.
    pub fn disk_rope(&self) -> Rope {
        match self.line_ending {
            LineEnding::Lf => self.rope.clone(),
            LineEnding::CrLf => Rope::from_str(&self.text_for_save()),
        }
    }

    /// Whether `disk` (a file's text as read, any line endings) is what this
    /// buffer would write.
    pub fn matches_disk(&self, disk: &str) -> bool {
        let le = LineEnding::detect(disk).unwrap_or(self.line_ending);
        le == self.line_ending && *normalize_line_endings(disk) == self.text()
    }

    /// Whether `disk` (a file's text as read) is still what this buffer was
    /// last loaded from or saved as: the file didn't change underneath it,
    /// whatever the unsaved edits (a watcher event after a move or a touch).
    pub fn disk_is_saved(&self, disk: &str) -> bool {
        let le = LineEnding::detect(disk).unwrap_or(self.line_ending);
        let text = normalize_line_endings(disk);
        (text.len(), content_hash(&Rope::from_str(&text)) ^ line_ending_salt(le)) == self.saved
    }

    /// Replace the whole text with `disk` (the file as read again) as one
    /// undo step, adopting its line ending, and mark the buffer saved.
    pub fn reload_from_disk(&mut self, disk: &str) {
        if let Some(le) = LineEnding::detect(disk) {
            self.line_ending = le;
        }
        let text = normalize_line_endings(disk);
        if *text != self.text() {
            let len = self.rope.len_chars();
            self.begin_transaction();
            self.delete(0, len);
            self.insert(0, &text);
            self.end_transaction();
        }
        self.mark_saved();
    }

    /// `(length, hash)` of the text as last saved (see `set_saved_state`).
    pub fn saved_state(&self) -> (usize, u64) {
        self.saved
    }

    /// Adopt another buffer's saved state (a second view of the same file:
    /// its text is the same, so is what's on disk).
    pub fn set_saved_state(&mut self, saved: (usize, u64)) {
        self.saved = saved;
        self.modified = true;
        self.modified_memo.set((u64::MAX, false));
    }

    /// Insert text at a character offset.
    pub fn insert(&mut self, char_offset: usize, text: &str) {
        if text.is_empty() {
            return;
        }
        let inserted = text.chars().count() as u64;
        let edit = edit::Edit::Insert {
            offset: char_offset,
            text: text.to_string(),
        };
        self.rope.insert(char_offset, text);
        self.version += 1;
        self.modified = true;
        self.history.push(edit, self.selections.all());
        self.edit_log.push(AnchorEdit {
            version: self.version,
            start: char_offset as u64,
            deleted: 0,
            inserted,
        });
    }

    /// Delete a range of characters [start, end).
    pub fn delete(&mut self, start: usize, end: usize) {
        let end = end.min(self.rope.len_chars());
        if start >= end {
            return;
        }
        let deleted_text = self.rope.slice(start..end).to_string();
        let deleted_chars = (end - start) as u64;
        let edit = edit::Edit::Delete {
            offset: start,
            text: deleted_text,
        };
        self.rope.remove(start..end);
        self.version += 1;
        self.modified = true;
        self.history.push(edit, self.selections.all());
        self.edit_log.push(AnchorEdit {
            version: self.version,
            start: start as u64,
            deleted: deleted_chars,
            inserted: 0,
        });
    }

    /// Replace a range with new text, as one undo step.
    pub fn replace(&mut self, start: usize, end: usize, text: &str) {
        self.begin_transaction();
        self.delete(start, end);
        self.insert(start, text);
        self.end_transaction();
    }

    /// Open an explicit undo group: every edit until `end_transaction` is
    /// undone/redone as a unit. Nestable.
    pub fn begin_transaction(&mut self) {
        self.history.begin_group(self.selections.all());
    }

    /// Open an undo group for one keystroke applied at several cursors;
    /// successive ones coalesce into a single undo step, as typing does.
    /// Closed with `end_transaction`.
    pub fn begin_typing_transaction(&mut self) {
        self.history.begin_typing_group(self.selections.all());
    }

    pub fn end_transaction(&mut self) {
        self.history.end_group(self.selections.all());
    }

    /// Mark an undo boundary: the next edit starts a fresh undo step even if
    /// it arrives right after the previous one. Call on cursor moves, saves,
    /// focus changes.
    pub fn undo_boundary(&mut self) {
        self.history.close(self.selections.all());
    }

    pub fn can_undo(&self) -> bool {
        self.history.can_undo()
    }

    pub fn can_redo(&self) -> bool {
        self.history.can_redo()
    }

    /// A mark in the undo history (see `squash_undo_since`).
    pub fn undo_mark(&self) -> usize {
        self.history.undo_len()
    }

    /// Make every edit since `mark` one undo step.
    pub fn squash_undo_since(&mut self, mark: usize) {
        self.history.squash_since(mark);
    }

    /// Forget the undo steps since `mark` (the text is back as it was then).
    pub fn drop_undo_since(&mut self, mark: usize) {
        self.history.drop_since(mark);
    }

    /// Undo the last transaction, restoring the selections it started from.
    /// Returns true if anything was undone.
    pub fn undo(&mut self) -> bool {
        let Some((inverse, before)) = self.history.undo(self.selections.all()) else {
            return false;
        };
        for e in &inverse {
            self.apply_edit_to_rope(e);
            self.version += 1;
        }
        self.modified = true;
        let len = self.rope.len_chars();
        let clamped: Vec<selection::Selection> = before
            .into_iter()
            .map(|s| selection::Selection::new(s.anchor.min(len), s.head.min(len)))
            .collect();
        self.selections.set_all(clamped);
        true
    }

    /// Redo the last undone transaction. The cursor lands where the edits
    /// left it. Returns true if anything was redone.
    pub fn redo(&mut self) -> bool {
        let Some((edits, after)) = self.history.redo() else {
            return false;
        };
        let mut last_end = None;
        for e in &edits {
            self.apply_edit_to_rope(e);
            self.version += 1;
            last_end = Some(match e {
                edit::Edit::Insert { offset, text } => offset + text.chars().count(),
                edit::Edit::Delete { offset, .. } => *offset,
            });
        }
        self.modified = true;
        let len = self.rope.len_chars();
        match after {
            Some(sels) if !sels.is_empty() => {
                let clamped = sels
                    .into_iter()
                    .map(|s| selection::Selection::new(s.anchor.min(len), s.head.min(len)))
                    .collect();
                self.selections.set_all(clamped);
            }
            _ => {
                if let Some(off) = last_end {
                    self.selections
                        .set_all(vec![selection::Selection::cursor(off.min(len))]);
                }
            }
        }
        true
    }

    /// Apply an edit directly to the rope (used by undo/redo). Also appends
    /// to the anchor edit log; bumps `version` first so the log entry's
    /// `version` field is the *post*-edit version (matches `insert`/`delete`).
    fn apply_edit_to_rope(&mut self, edit: &edit::Edit) {
        match edit {
            edit::Edit::Insert { offset, text } => {
                let inserted = text.chars().count() as u64;
                self.rope.insert(*offset, text);
                self.edit_log.push(AnchorEdit {
                    version: self.version + 1,
                    start: *offset as u64,
                    deleted: 0,
                    inserted,
                });
            }
            edit::Edit::Delete { offset, text } => {
                let char_count = text.chars().count();
                self.rope.remove(*offset..*offset + char_count);
                self.edit_log.push(AnchorEdit {
                    version: self.version + 1,
                    start: *offset as u64,
                    deleted: char_count as u64,
                    inserted: 0,
                });
            }
        }
    }

    // ---- Anchors ----

    /// Create an anchor pinned at the current char offset.
    pub fn anchor_at(&self, char_offset: usize, bias: Bias) -> Anchor {
        Anchor::new(char_offset, self.version, bias)
    }

    /// Resolve an anchor to its current char offset. Walks the edit log from
    /// the anchor's version to the current version, translating through each
    /// recorded edit.
    pub fn resolve(&self, anchor: Anchor) -> usize {
        let mut offset = anchor.char_offset;
        for edit in &self.edit_log {
            if edit.version > anchor.version {
                offset = edit.translate(offset, anchor.bias);
            }
        }
        (offset as usize).min(self.rope.len_chars())
    }

    /// Resolve a span `a`..`b` (`a` before `b`). `None` once an edit took
    /// out everything between them (the two ends met: the span was
    /// deleted, or the whole text was replaced, as a reload from disk or
    /// hot exit does) — the span is gone, even if text is inserted there
    /// afterwards.
    pub fn resolve_span(&self, a: Anchor, b: Anchor) -> Option<(usize, usize)> {
        let (mut x, mut y) = (a.char_offset, b.char_offset);
        for edit in &self.edit_log {
            if edit.version > a.version {
                x = edit.translate(x, a.bias);
            }
            if edit.version > b.version {
                y = edit.translate(y, b.bias);
            }
            if x >= y {
                return None;
            }
        }
        let n = self.rope.len_chars();
        Some(((x as usize).min(n), (y as usize).min(n)))
    }

    /// Drop edit-log entries older than `min_version`. Caller is responsible
    /// for ensuring no live anchor still references a version below the cap.
    /// Saves memory in long sessions.
    pub fn prune_edit_log(&mut self, min_version: u64) {
        self.edit_log.retain(|e| e.version > min_version);
    }

    /// Number of entries currently kept in the edit log (for diagnostics).
    pub fn edit_log_len(&self) -> usize {
        self.edit_log.len()
    }

    /// Create a cheap snapshot of the buffer for read-only access.
    pub fn snapshot(&self) -> BufferSnapshot {
        BufferSnapshot {
            rope: self.rope.clone(), // O(1) copy-on-write
            version: self.version,
        }
    }

    /// Get a reference to the underlying rope.
    pub fn rope(&self) -> &Rope {
        &self.rope
    }

    /// Convert a (line, column) position to a character offset.
    pub fn line_col_to_offset(&self, line: usize, col: usize) -> Option<usize> {
        if line >= self.rope.len_lines() {
            return None;
        }
        let line_start = self.rope.line_to_char(line);
        let line_len = self.rope.line(line).len_chars();
        if col > line_len {
            return None;
        }
        Some(line_start + col)
    }

    /// Convert a character offset to a (line, column) position.
    pub fn offset_to_line_col(&self, offset: usize) -> (usize, usize) {
        let line = self.rope.char_to_line(offset);
        let line_start = self.rope.line_to_char(line);
        (line, offset - line_start)
    }
}

/// A read-only snapshot of a buffer at a point in time.
/// Rope::clone() is O(1) copy-on-write, so snapshots are cheap.
pub struct BufferSnapshot {
    pub rope: Rope,
    pub version: u64,
}

impl BufferSnapshot {
    pub fn text(&self) -> String {
        self.rope.to_string()
    }

    pub fn line_count(&self) -> usize {
        self.rope.len_lines()
    }

    pub fn line(&self, idx: usize) -> Option<String> {
        if idx < self.rope.len_lines() {
            Some(self.rope.line(idx).to_string())
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_span_whose_ends_met_is_gone() {
        let mut buf = Buffer::from_text(BufferId(1), "one\ntwo\nthree\n");
        let (a, b) = (buf.anchor_at(4, Bias::Left), buf.anchor_at(7, Bias::Right));
        buf.insert(0, "zero\n");
        assert_eq!(buf.resolve_span(a, b), Some((9, 12)));
        // The whole text replaced (a reload, hot exit): gone, although the
        // right end would be pushed past the new text.
        let len = buf.len_chars();
        buf.delete(0, len);
        buf.insert(0, "one\ntwo\nthree\n");
        assert_eq!(buf.resolve_span(a, b), None);
    }

    #[test]
    fn test_buffer_insert_and_text() {
        let mut buf = Buffer::new(BufferId(1));
        buf.insert(0, "Hello, world!");
        assert_eq!(buf.text(), "Hello, world!");
        assert_eq!(buf.len_chars(), 13);
        assert!(buf.is_modified());
    }

    #[test]
    fn test_buffer_delete() {
        let mut buf = Buffer::from_text(BufferId(1), "Hello, world!");
        buf.delete(5, 7);
        assert_eq!(buf.text(), "Helloworld!");
    }

    #[test]
    fn test_buffer_undo_redo() {
        let mut buf = Buffer::new(BufferId(1));
        buf.insert(0, "Hello");
        buf.undo_boundary();
        buf.insert(5, " world");
        assert_eq!(buf.text(), "Hello world");

        buf.undo();
        assert_eq!(buf.text(), "Hello");

        buf.redo();
        assert_eq!(buf.text(), "Hello world");
    }

    #[test]
    fn typing_coalesces_into_one_undo_step() {
        let mut buf = Buffer::new(BufferId(1));
        for (i, c) in "hello".chars().enumerate() {
            buf.insert(i, &c.to_string());
            buf.selections.set_primary(selection::Selection::cursor(i + 1));
        }
        assert_eq!(buf.text(), "hello");
        assert!(buf.undo());
        assert_eq!(buf.text(), "", "one undo removes the whole typed run");
        assert_eq!(buf.selections.primary().head, 0);
        assert!(buf.redo());
        assert_eq!(buf.text(), "hello");
        assert_eq!(buf.selections.primary().head, 5, "redo puts the cursor back after the run");
    }

    #[test]
    fn newline_splits_undo_groups() {
        let mut buf = Buffer::new(BufferId(1));
        buf.insert(0, "a");
        buf.insert(1, "\n");
        buf.insert(2, "b");
        assert!(buf.undo());
        assert_eq!(buf.text(), "a\n");
        assert!(buf.undo());
        assert_eq!(buf.text(), "");
    }

    #[test]
    fn transaction_groups_replace() {
        let mut buf = Buffer::from_text(BufferId(1), "abc");
        buf.undo_boundary();
        buf.replace(0, 3, "xyz");
        assert_eq!(buf.text(), "xyz");
        assert!(buf.undo());
        assert_eq!(buf.text(), "abc");
        assert!(!buf.undo(), "replace was one step");
    }

    #[test]
    fn undo_restores_selection_before_edit() {
        let mut buf = Buffer::from_text(BufferId(1), "hello world");
        buf.selections.set_primary(selection::Selection::new(0, 5));
        buf.undo_boundary();
        buf.delete(0, 5);
        buf.selections.set_primary(selection::Selection::cursor(0));
        assert!(buf.undo());
        assert_eq!(buf.text(), "hello world");
        assert_eq!(*buf.selections.primary(), selection::Selection::new(0, 5));
    }

    #[test]
    fn test_buffer_snapshot() {
        let mut buf = Buffer::from_text(BufferId(1), "original");
        let snap = buf.snapshot();
        buf.insert(8, " modified");
        assert_eq!(snap.text(), "original");
        assert_eq!(buf.text(), "original modified");
    }

    #[test]
    fn test_line_col_conversion() {
        let buf = Buffer::from_text(BufferId(1), "line one\nline two\nline three");
        assert_eq!(buf.offset_to_line_col(0), (0, 0));
        assert_eq!(buf.offset_to_line_col(9), (1, 0));
        assert_eq!(buf.line_col_to_offset(1, 0), Some(9));
        assert_eq!(buf.line_col_to_offset(2, 5), Some(23));
    }

    #[test]
    fn anchor_survives_insert_before() {
        let mut buf = Buffer::from_text(BufferId(1), "hello world");
        let a = buf.anchor_at(6, Bias::Right); // points at 'w'
        buf.insert(0, "AAA");
        assert_eq!(buf.resolve(a), 9);
        // The char at the resolved offset should still be 'w'.
        assert_eq!(buf.rope().char(buf.resolve(a)), 'w');
    }

    #[test]
    fn anchor_survives_delete_before() {
        let mut buf = Buffer::from_text(BufferId(1), "AAA hello world");
        let a = buf.anchor_at(10, Bias::Right); // 'w'
        buf.delete(0, 4); // remove "AAA "
        assert_eq!(buf.resolve(a), 6);
        assert_eq!(buf.rope().char(buf.resolve(a)), 'w');
    }

    #[test]
    fn anchor_inside_deleted_range_collapses_to_start() {
        let mut buf = Buffer::from_text(BufferId(1), "abcdefghij");
        let a = buf.anchor_at(5, Bias::Right);
        buf.delete(3, 8); // removes "defgh"
        assert_eq!(buf.resolve(a), 3);
    }

    #[test]
    fn anchor_bias_left_vs_right_on_insert_at_offset() {
        let mut buf = Buffer::from_text(BufferId(1), "abcdef");
        let left = buf.anchor_at(3, Bias::Left);
        let right = buf.anchor_at(3, Bias::Right);
        buf.insert(3, "XX");
        assert_eq!(buf.resolve(left), 3);
        assert_eq!(buf.resolve(right), 5);
    }

    #[test]
    fn anchor_fuzz_100_edits_stays_on_marker_char() {
        // Track a single character through 100 random insert/delete edits.
        // The anchor must always resolve to the position of that character.
        //
        // Strategy: drop a unique marker char ('@') into the buffer, take an
        // anchor on it, perform random edits that never touch the marker,
        // and after each edit assert the rope char at the anchor's resolved
        // offset is still '@'.
        let mut seed: u64 = 0xDEADBEEF;
        let mut next_rand = || {
            // tiny LCG, deterministic — no rand dep needed
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as u32
        };

        let initial = "the quick brown @ jumps over the lazy dog";
        let mut buf = Buffer::from_text(BufferId(1), initial);
        let marker_pos = initial.find('@').unwrap();
        let anchor = buf.anchor_at(marker_pos, Bias::Right);

        for _ in 0..100 {
            let current_marker = buf.resolve(anchor);
            assert_eq!(
                buf.rope().char(current_marker),
                '@',
                "anchor drifted off the marker; offset={current_marker}, content={:?}",
                buf.text()
            );

            let len = buf.len_chars();
            let action = next_rand() % 3;
            match action {
                0 => {
                    // insert somewhere not at the marker
                    let mut at = (next_rand() as usize) % (len + 1);
                    if at == current_marker {
                        at = if at > 0 { at - 1 } else { at + 1 };
                    }
                    // also avoid inserting INSIDE the marker — its width is 1
                    // so just nudge if `at == current_marker`.
                    let chunk_len = 1 + (next_rand() % 4) as usize;
                    let chunk: String = (0..chunk_len).map(|_| 'x').collect();
                    buf.insert(at, &chunk);
                }
                1 => {
                    // delete a range that doesn't include the marker
                    if len < 2 {
                        continue;
                    }
                    let start = (next_rand() as usize) % len;
                    let end = (start + 1 + (next_rand() as usize) % 5).min(len);
                    if (start..end).contains(&current_marker) {
                        // would clobber the marker; skip this iteration
                        continue;
                    }
                    buf.delete(start, end);
                }
                _ => {
                    // replace a range with new content, avoiding the marker
                    if len < 2 {
                        continue;
                    }
                    let start = (next_rand() as usize) % len;
                    let end = (start + 1 + (next_rand() as usize) % 3).min(len);
                    if (start..end).contains(&current_marker) {
                        continue;
                    }
                    let s = format!("y{}", next_rand() % 10);
                    buf.replace(start, end, &s);
                }
            }
        }

        // Final assertion
        let final_pos = buf.resolve(anchor);
        assert_eq!(buf.rope().char(final_pos), '@');
        // Edit log isn't unboundedly large in this test — sanity check
        assert!(buf.edit_log_len() <= 200);
    }

    #[test]
    fn anchor_at_buffer_end_after_appends() {
        let mut buf = Buffer::from_text(BufferId(1), "hello");
        let end = buf.anchor_at(5, Bias::Right);
        buf.insert(5, " world");
        assert_eq!(buf.resolve(end), 11);
    }

    #[test]
    fn prune_edit_log_drops_old_entries() {
        let mut buf = Buffer::from_text(BufferId(1), "abc");
        buf.insert(3, "def"); // v1
        buf.insert(6, "ghi"); // v2
        assert_eq!(buf.edit_log_len(), 2);
        buf.prune_edit_log(1); // keep only entries with version > 1
        assert_eq!(buf.edit_log_len(), 1);
    }
}

#[cfg(test)]
mod modified_tests {
    use super::*;

    #[test]
    fn edits_that_cancel_out_leave_the_buffer_clean() {
        let mut b = Buffer::from_text(BufferId(1), "hello\n");
        assert!(!b.is_modified());
        b.insert(5, " world");
        assert!(b.is_modified());
        b.delete(5, 11);
        assert!(!b.is_modified(), "typed then deleted: same as on disk");
        b.insert(0, "x");
        b.mark_saved();
        assert!(!b.is_modified());
        b.delete(0, 1);
        assert!(b.is_modified(), "differs from the newly saved text");
    }

    #[test]
    fn disk_is_saved_ignores_unsaved_edits() {
        let mut b = Buffer::from_text(BufferId(1), "one\r\ntwo\r\n");
        b.insert(0, "dirty ");
        assert!(!b.matches_disk("one\r\ntwo\r\n"));
        assert!(b.disk_is_saved("one\r\ntwo\r\n"), "the file as loaded: not changed on disk");
        assert!(!b.disk_is_saved("one\ntwo\n"), "another line ending is a change");
        assert!(!b.disk_is_saved("one\r\nthree\r\n"));
        b.mark_saved();
        assert!(b.disk_is_saved("dirty one\r\ntwo\r\n"));
    }
}

#[cfg(test)]
mod line_ending_tests {
    use super::*;

    #[test]
    fn crlf_file_is_held_with_lf_and_written_with_crlf() {
        let mut b = Buffer::from_text(BufferId(1), "one\r\ntwo\r\n");
        assert_eq!(b.line_ending(), LineEnding::CrLf);
        assert_eq!(b.text(), "one\ntwo\n");
        assert!(!b.is_modified());
        // A typed line break is a plain `\n` in the buffer…
        b.insert(3, "\nnew");
        assert_eq!(b.text(), "one\nnew\ntwo\n");
        // …and CRLF on disk, like every other line.
        assert_eq!(b.text_for_save(), "one\r\nnew\r\ntwo\r\n");
        assert!(b.is_modified());
        b.delete(3, 7);
        assert!(!b.is_modified(), "edits that cancel out leave it clean");
    }

    #[test]
    fn stray_crlf_in_the_buffer_is_not_doubled() {
        assert_eq!(with_line_ending("a\r\nb\nc", LineEnding::CrLf), "a\r\nb\r\nc");
        assert_eq!(with_line_ending("a\nb", LineEnding::Lf), "a\nb");
        assert_eq!(normalize_line_endings("a\r\nb\rc\n"), "a\nb\rc\n");
    }

    #[test]
    fn detect_takes_the_first_line_break() {
        assert_eq!(LineEnding::detect("a\r\nb\n"), Some(LineEnding::CrLf));
        assert_eq!(LineEnding::detect("a\nb\r\n"), Some(LineEnding::Lf));
        assert_eq!(LineEnding::detect("\nx"), Some(LineEnding::Lf));
        assert_eq!(LineEnding::detect("no break"), None);
        // A mixed file is written with the first one throughout.
        let b = Buffer::from_text(BufferId(1), "a\r\nb\nc\r\n");
        assert_eq!(b.text_for_save(), "a\r\nb\r\nc\r\n");
    }

    #[test]
    fn changing_the_line_ending_is_an_unsaved_change() {
        let mut b = Buffer::from_text(BufferId(1), "a\nb\n");
        let lf_state = b.saved_state();
        b.set_line_ending(LineEnding::CrLf);
        assert!(b.is_modified());
        assert_eq!(b.text(), "a\nb\n");
        assert_eq!(b.text_for_save(), "a\r\nb\r\n");
        b.set_line_ending(LineEnding::Lf);
        assert!(!b.is_modified(), "set back: clean again");
        b.set_line_ending(LineEnding::CrLf);
        b.mark_saved();
        assert!(!b.is_modified());
        assert_ne!(b.saved_state(), lf_state, "the saved state carries the line ending");
        // A second view adopting the saved state agrees.
        let mut twin = Buffer::from_text(BufferId(2), "a\r\nb\r\n");
        twin.set_saved_state(b.saved_state());
        assert!(!twin.is_modified());
    }

    #[test]
    fn disk_comparison_and_reload_adopt_the_files_ending() {
        let mut b = Buffer::from_text(BufferId(1), "a\r\nb\r\n");
        assert!(b.matches_disk("a\r\nb\r\n"));
        assert!(!b.matches_disk("a\nb\n"), "converted on disk by another program");
        b.reload_from_disk("a\nb\nc\n");
        assert_eq!(b.line_ending(), LineEnding::Lf);
        assert_eq!(b.text(), "a\nb\nc\n");
        assert!(!b.is_modified());
        assert!(b.undo(), "the reload is one undo step");
        assert_eq!(b.text(), "a\nb\n");
        assert_eq!(b.disk_rope().to_string(), "a\nb\n");
        let c = Buffer::from_text(BufferId(3), "x\r\ny");
        assert_eq!(c.disk_rope().to_string(), "x\r\ny");
    }

    #[test]
    fn streamed_edits_squash_or_vanish() {
        let mut b = Buffer::from_text(BufferId(4), "one\ntwo\n");
        b.insert(0, "x");
        b.undo_boundary();
        let mark = b.undo_mark();
        for (i, s) in ["A", "B", "C"].iter().enumerate() {
            b.insert(4 + i, s);
            b.undo_boundary();
        }
        assert_eq!(b.text(), "xoneABC\ntwo\n");
        b.squash_undo_since(mark);
        assert!(b.undo());
        assert_eq!(b.text(), "xone\ntwo\n", "one undo takes the whole stream back");
        assert!(b.redo());
        // Rejected: text put back, the steps forgotten; the stream before
        // the mark is still the next undo.
        let mark = b.undo_mark();
        b.insert(8, "Q");
        b.undo_boundary();
        b.insert(9, "R");
        b.delete(8, 10);
        assert_eq!(b.text(), "xoneABC\ntwo\n");
        b.drop_undo_since(mark);
        assert_eq!(b.undo_mark(), mark);
        assert!(!b.can_redo());
        assert!(b.undo());
        assert_eq!(b.text(), "xone\ntwo\n");
    }
}
