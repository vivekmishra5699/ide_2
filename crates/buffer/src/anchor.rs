//! Anchors are positions in a buffer that stay valid across edits.
//!
//! An anchor stores a char offset and the buffer version it was taken at.
//! Resolving an anchor walks the buffer's edit log forward from that version
//! and adjusts the offset for each intervening insert/delete.
//!
//! This is NOT a CRDT — it only works for single-replica edits, which is what
//! a local IDE does. The trade-off is much simpler than Zed's CRDT anchors
//! and zero per-anchor cost on each edit (translation happens lazily at
//! `resolve()` time).

use serde::{Deserialize, Serialize};

/// Whether the anchor stays before or after an insertion at its position.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Bias {
    /// On insertion at the anchor's offset, the anchor stays at the original
    /// offset (so an insert pushes content to its right).
    Left,
    /// On insertion at the anchor's offset, the anchor moves right past the
    /// inserted content.
    Right,
}

/// A position in a buffer that survives edits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Anchor {
    /// Char offset at the time this anchor was created.
    pub(crate) char_offset: u64,
    /// Buffer `version` at the time this anchor was created.
    pub(crate) version: u64,
    pub bias: Bias,
}

impl Anchor {
    /// Public constructor used by `Buffer::anchor_at`. Direct callers usually
    /// shouldn't build anchors by hand because they need to match the buffer's
    /// current version.
    pub(crate) fn new(char_offset: usize, version: u64, bias: Bias) -> Self {
        Self {
            char_offset: char_offset as u64,
            version,
            bias,
        }
    }

    pub fn raw_offset(&self) -> usize {
        self.char_offset as usize
    }

    pub fn version(&self) -> u64 {
        self.version
    }
}

/// One entry in a buffer's edit log. We don't store the inserted/deleted text
/// — only the offsets and lengths needed to translate an anchor forward.
#[derive(Debug, Clone, Copy)]
pub(crate) struct AnchorEdit {
    /// Buffer version AFTER this edit was applied.
    pub version: u64,
    /// Char offset where the edit began.
    pub start: u64,
    /// Number of chars deleted (before insertion).
    pub deleted: u64,
    /// Number of chars inserted.
    pub inserted: u64,
}

impl AnchorEdit {
    /// Adjust a char offset to account for this edit. Bias decides what
    /// happens when the offset coincides with the edit start.
    pub fn translate(self, offset: u64, bias: Bias) -> u64 {
        // Region affected: [start, start + deleted) in the pre-edit buffer.
        let edit_end = self.start + self.deleted;

        if offset < self.start {
            // Entirely before the edit — no change.
            offset
        } else if offset == self.start {
            // At the start. Right-biased anchors get pushed past the insert;
            // left-biased anchors stay at the original char (which becomes
            // the boundary between deletion and insertion).
            match bias {
                Bias::Left => self.start,
                Bias::Right => self.start + self.inserted,
            }
        } else if offset < edit_end {
            // Inside the deleted region — collapse to the edit start. Both
            // biases land at the same point; the deleted chars are gone.
            self.start
        } else if offset == edit_end {
            // Right at the end of the deleted region. Left-biased anchors
            // stay at the seam (start + inserted); right-biased anchors do
            // the same here. Just shift by the delta.
            self.start + self.inserted
        } else {
            // After the affected region — shift by net delta.
            // `deleted` chars were removed; `inserted` chars were added.
            offset + self.inserted - self.deleted
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edit(start: u64, deleted: u64, inserted: u64) -> AnchorEdit {
        AnchorEdit {
            version: 1,
            start,
            deleted,
            inserted,
        }
    }

    #[test]
    fn translate_offset_before_edit_unchanged() {
        let e = edit(10, 3, 5);
        assert_eq!(e.translate(5, Bias::Left), 5);
        assert_eq!(e.translate(5, Bias::Right), 5);
    }

    #[test]
    fn translate_offset_after_edit_shifts_by_delta() {
        let e = edit(10, 3, 5);
        assert_eq!(e.translate(20, Bias::Left), 22);
        assert_eq!(e.translate(20, Bias::Right), 22);
    }

    #[test]
    fn translate_at_edit_start_respects_bias() {
        let e = edit(10, 0, 5); // pure insert at 10
        assert_eq!(e.translate(10, Bias::Left), 10);
        assert_eq!(e.translate(10, Bias::Right), 15);
    }

    #[test]
    fn translate_inside_deleted_region_collapses_to_start() {
        let e = edit(10, 5, 0); // pure delete of 5 chars at 10
        assert_eq!(e.translate(12, Bias::Left), 10);
        assert_eq!(e.translate(12, Bias::Right), 10);
    }
}
