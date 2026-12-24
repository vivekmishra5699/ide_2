use serde::{Deserialize, Serialize};

/// A position in the buffer as (line, column), both 0-based.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Position {
    pub line: usize,
    pub col: usize,
}

impl Position {
    pub fn new(line: usize, col: usize) -> Self {
        Self { line, col }
    }
}

/// A selection in the buffer with anchor (start) and head (cursor).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Selection {
    /// The fixed end of the selection.
    pub anchor: usize,
    /// The moving end (cursor position).
    pub head: usize,
}

impl Selection {
    pub fn cursor(offset: usize) -> Self {
        Self {
            anchor: offset,
            head: offset,
        }
    }

    pub fn new(anchor: usize, head: usize) -> Self {
        Self { anchor, head }
    }

    pub fn is_empty(&self) -> bool {
        self.anchor == self.head
    }

    pub fn start(&self) -> usize {
        self.anchor.min(self.head)
    }

    pub fn end(&self) -> usize {
        self.anchor.max(self.head)
    }
}

/// Manages multiple selections/cursors.
pub struct SelectionSet {
    selections: Vec<Selection>,
}

impl SelectionSet {
    pub fn new() -> Self {
        Self {
            selections: vec![Selection::cursor(0)],
        }
    }

    pub fn primary(&self) -> &Selection {
        self.selections.last().expect("at least one selection")
    }

    pub fn primary_mut(&mut self) -> &mut Selection {
        self.selections.last_mut().expect("at least one selection")
    }

    pub fn all(&self) -> &[Selection] {
        &self.selections
    }

    pub fn set_primary(&mut self, sel: Selection) {
        if let Some(last) = self.selections.last_mut() {
            *last = sel;
        }
    }

    pub fn add(&mut self, sel: Selection) {
        self.selections.push(sel);
    }

    pub fn clear_secondary(&mut self) {
        let primary = *self.primary();
        self.selections.clear();
        self.selections.push(primary);
    }

    pub fn len(&self) -> usize {
        self.selections.len()
    }

    pub fn is_multi(&self) -> bool {
        self.selections.len() > 1
    }

    /// Replace the whole set. The last element becomes primary. An empty
    /// input leaves a single cursor at 0 so the invariant holds.
    pub fn set_all(&mut self, sels: Vec<Selection>) {
        if sels.is_empty() {
            self.selections = vec![Selection::cursor(0)];
        } else {
            self.selections = sels;
        }
    }

    pub fn all_mut(&mut self) -> &mut [Selection] {
        &mut self.selections
    }

    /// Drop duplicate cursors and merge overlapping ranges. Keeps the primary
    /// (last) selection's identity where possible: if it merges with another,
    /// the merged range stays primary.
    pub fn merge_overlapping(&mut self) {
        if self.selections.len() < 2 {
            return;
        }
        let primary_idx = self.selections.len() - 1;
        // Sort by start, remembering which one was primary.
        let mut tagged: Vec<(Selection, bool)> = self
            .selections
            .iter()
            .enumerate()
            .map(|(i, s)| (*s, i == primary_idx))
            .collect();
        tagged.sort_by_key(|(s, _)| (s.start(), s.end()));
        let mut merged: Vec<(Selection, bool)> = Vec::with_capacity(tagged.len());
        for (s, is_p) in tagged {
            if let Some((last, last_p)) = merged.last_mut() {
                let overlaps = if s.is_empty() && last.is_empty() {
                    s.head == last.head
                } else if s.is_empty() || last.is_empty() {
                    // A cursor sitting strictly inside a range is swallowed;
                    // one at its boundary survives.
                    s.start() > last.start() && s.start() < last.end()
                        || last.start() > s.start() && last.start() < s.end()
                } else {
                    s.start() < last.end()
                };
                if overlaps {
                    let start = last.start().min(s.start());
                    let end = last.end().max(s.end());
                    // Preserve direction of whichever is primary, else last.
                    let forward = if is_p { s.head >= s.anchor } else { last.head >= last.anchor };
                    *last = if forward {
                        Selection::new(start, end)
                    } else {
                        Selection::new(end, start)
                    };
                    *last_p = *last_p || is_p;
                    continue;
                }
            }
            merged.push((s, is_p));
        }
        // Rotate so the primary is last.
        if let Some(pi) = merged.iter().position(|(_, p)| *p) {
            let p = merged.remove(pi);
            merged.push(p);
        }
        self.selections = merged.into_iter().map(|(s, _)| s).collect();
    }
}
