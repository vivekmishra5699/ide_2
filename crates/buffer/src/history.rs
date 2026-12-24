use std::time::{Duration, Instant};

use crate::edit::Edit;
use crate::selection::Selection;

/// Cap on the number of transactions kept per stack. Once reached, the oldest
/// entries are dropped — undo simply stops past that horizon.
const MAX_UNDO_ENTRIES: usize = 500;
/// Cap on total bytes held by text payloads across both stacks. Prevents a
/// single large paste+delete cycle from pinning gigabytes in memory.
const MAX_UNDO_BYTES: usize = 64 * 1024 * 1024;
/// Consecutive edits of the same kind (typing/typing, deleting/deleting)
/// closer together than this coalesce into one undo step, editor-style.
pub const GROUP_INTERVAL: Duration = Duration::from_millis(500);

fn edit_bytes(edit: &Edit) -> usize {
    match edit {
        Edit::Insert { text, .. } | Edit::Delete { text, .. } => text.len(),
    }
}

/// One undo step: a run of edits applied together, plus the selections to
/// restore when it is undone (`before`) or redone (`after`).
#[derive(Debug, Clone)]
pub struct Transaction {
    pub edits: Vec<Edit>,
    /// Selections as they were before the first edit of the transaction.
    pub before: Vec<Selection>,
    /// Selections after the last edit. Filled in when the group closes (next
    /// unrelated edit, explicit boundary, or undo).
    pub after: Option<Vec<Selection>>,
    /// Kind tag used for time-based coalescing: `true` for inserts.
    inserting: bool,
    last_edit: Instant,
    /// Made of typing groups (see `begin_typing_group`), which may keep
    /// absorbing the groups that follow.
    typing: bool,
}

impl Transaction {
    fn bytes(&self) -> usize {
        self.edits.iter().map(edit_bytes).sum()
    }
}

/// Manages undo/redo history for a buffer, grouped into transactions.
pub struct EditHistory {
    undo_stack: Vec<Transaction>,
    redo_stack: Vec<Transaction>,
    total_bytes: usize,
    /// > 0 while an explicit `begin_group` is open: every edit joins the top
    /// transaction regardless of timing.
    group_depth: u32,
    /// True when the next edit must start a fresh transaction even if it
    /// arrives inside the coalescing window (set by cursor moves, saves…).
    boundary: bool,
    /// The open group is a typing group, and whether it has recorded its
    /// first edit yet / contained a newline.
    typing_group: bool,
    typing_first: bool,
    typing_newline: bool,
}

impl EditHistory {
    pub fn new() -> Self {
        Self {
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            total_bytes: 0,
            group_depth: 0,
            boundary: true,
            typing_group: false,
            typing_first: false,
            typing_newline: false,
        }
    }

    /// Record a new edit. Clears the redo stack. `selections` are the
    /// buffer's selections at the time of the call — i.e. *before* this edit
    /// but *after* the previous one, so they double as the previous
    /// transaction's `after` state when a new one starts.
    pub fn push(&mut self, edit: Edit, selections: &[Selection]) {
        for t in self.redo_stack.drain(..) {
            self.total_bytes = self.total_bytes.saturating_sub(t.bytes());
        }
        let inserting = matches!(edit, Edit::Insert { .. });
        let now = Instant::now();
        // A newline ends a typing run so undo works line-by-line.
        let breaks_after = matches!(&edit, Edit::Insert { text, .. } if text.contains('\n'));
        let join = if self.group_depth > 0 && self.typing_group && self.typing_first {
            // First edit of a typing group: it continues the previous typing
            // step when that is the same kind and recent — so a word typed
            // at several cursors is one undo, like a word typed at one.
            !self.boundary
                && self.undo_stack.last().is_some_and(|t| t.typing && t.inserting == inserting && now.duration_since(t.last_edit) <= GROUP_INTERVAL)
        } else if self.group_depth > 0 {
            !self.undo_stack.is_empty() && !self.boundary
        } else if self.boundary {
            false
        } else {
            self.undo_stack.last().is_some_and(|t| {
                t.inserting == inserting && now.duration_since(t.last_edit) <= GROUP_INTERVAL
            })
        };
        self.total_bytes += edit_bytes(&edit);
        let typing = self.group_depth > 0 && self.typing_group;
        if typing {
            self.typing_first = false;
            self.typing_newline |= breaks_after;
        }
        if join {
            if let Some(t) = self.undo_stack.last_mut() {
                t.edits.push(edit);
                t.last_edit = now;
                self.boundary = breaks_after && self.group_depth == 0;
                self.trim();
                return;
            }
        }
        if let Some(t) = self.undo_stack.last_mut() {
            if t.after.is_none() {
                t.after = Some(selections.to_vec());
            }
        }
        self.undo_stack.push(Transaction {
            edits: vec![edit],
            before: selections.to_vec(),
            after: None,
            inserting,
            last_edit: now,
            typing,
        });
        // Inside an explicit group the first edit opens the transaction and
        // the rest must join it; outside, a newline closes the run.
        self.boundary = if self.group_depth > 0 { false } else { breaks_after };
        self.trim();
    }

    /// Close the current undo step: the next edit begins a new one, and the
    /// given selections are remembered as where this step left the cursor.
    pub fn close(&mut self, selections: &[Selection]) {
        if self.group_depth > 0 {
            return;
        }
        self.boundary = true;
        if let Some(t) = self.undo_stack.last_mut() {
            if t.after.is_none() {
                t.after = Some(selections.to_vec());
            }
        }
    }

    /// Open an explicit group; every edit until the matching `end_group`
    /// joins one transaction. Nestable.
    pub fn begin_group(&mut self, selections: &[Selection]) {
        if self.group_depth == 0 {
            self.close(selections);
        }
        self.group_depth += 1;
    }

    /// Open a group for one keystroke applied at several cursors. Unlike
    /// `begin_group` it does not force a new undo step: consecutive typing
    /// groups of the same kind coalesce the way single-cursor typing does.
    pub fn begin_typing_group(&mut self, selections: &[Selection]) {
        if self.group_depth == 0 {
            self.typing_group = true;
            self.typing_first = true;
            self.typing_newline = false;
            // The step being continued ends where the cursors are now, in
            // case this group turns out not to join it.
            if let Some(t) = self.undo_stack.last_mut() {
                if t.after.is_none() {
                    t.after = Some(selections.to_vec());
                }
            }
        }
        self.group_depth += 1;
    }

    pub fn end_group(&mut self, selections: &[Selection]) {
        self.group_depth = self.group_depth.saturating_sub(1);
        if self.group_depth == 0 {
            if self.typing_group {
                self.typing_group = false;
                // Stays open for the next keystroke; a newline ends the run.
                if let Some(t) = self.undo_stack.last_mut() {
                    t.after = Some(selections.to_vec());
                    // Typing over selections is delete-then-insert: what
                    // follows continues the inserting, so the whole word
                    // (and the replaced text) is one undo.
                    if let Some(last) = t.edits.last() {
                        t.inserting = matches!(last, Edit::Insert { .. });
                    }
                }
                if self.typing_newline {
                    self.boundary = true;
                }
            } else {
                self.close(selections);
            }
        }
    }

    pub fn in_group(&self) -> bool {
        self.group_depth > 0
    }

    /// Pop the last transaction for undo. Returns the inverse edits, in the
    /// order they must be applied, plus the selections to restore.
    pub fn undo(&mut self, current: &[Selection]) -> Option<(Vec<Edit>, Vec<Selection>)> {
        self.group_depth = 0;
        self.close(current);
        let t = self.undo_stack.pop()?;
        let inverse: Vec<Edit> = t.edits.iter().rev().map(Edit::inverse).collect();
        let before = t.before.clone();
        self.redo_stack.push(t);
        Some((inverse, before))
    }

    /// Pop the last undone transaction for redo. Returns the edits to
    /// re-apply and the selections that followed them (if known).
    pub fn redo(&mut self) -> Option<(Vec<Edit>, Option<Vec<Selection>>)> {
        let t = self.redo_stack.pop()?;
        let edits = t.edits.clone();
        let after = t.after.clone();
        self.undo_stack.push(t);
        self.boundary = true;
        Some((edits, after))
    }

    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    /// Undo steps recorded so far: a mark for `squash_since` / `drop_since`.
    pub fn undo_len(&self) -> usize {
        self.undo_stack.len()
    }

    /// Merge every undo step recorded since `mark` into one (a streamed
    /// change accepted as a whole).
    pub fn squash_since(&mut self, mark: usize) {
        self.group_depth = 0;
        if self.undo_stack.len() > mark + 1 {
            let tail: Vec<Transaction> = self.undo_stack.drain(mark..).collect();
            let mut t = tail[0].clone();
            t.typing = false;
            for x in &tail[1..] {
                t.edits.extend(x.edits.iter().cloned());
                t.after = x.after.clone();
                t.inserting = x.inserting;
                t.last_edit = x.last_edit;
            }
            self.undo_stack.push(t);
        }
        self.boundary = true;
    }

    /// Forget every undo step recorded since `mark`, keeping their effect on
    /// the text (the caller has already put the text back as it was at the
    /// mark, so nothing of a rejected change is left to undo or redo).
    pub fn drop_since(&mut self, mark: usize) {
        self.group_depth = 0;
        while self.undo_stack.len() > mark {
            if let Some(t) = self.undo_stack.pop() {
                self.total_bytes = self.total_bytes.saturating_sub(t.bytes());
            }
        }
        self.boundary = true;
    }

    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    /// Drop oldest entries from the undo stack until both caps hold.
    fn trim(&mut self) {
        while self.undo_stack.len() > MAX_UNDO_ENTRIES {
            if let Some(t) = self.undo_stack.drain(..1).next() {
                self.total_bytes = self.total_bytes.saturating_sub(t.bytes());
            }
        }
        while self.total_bytes > MAX_UNDO_BYTES && self.undo_stack.len() > 1 {
            if let Some(t) = self.undo_stack.drain(..1).next() {
                self.total_bytes = self.total_bytes.saturating_sub(t.bytes());
            }
        }
    }
}
