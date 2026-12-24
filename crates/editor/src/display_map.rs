/// The display map handles the transformation from logical buffer
/// positions to visual screen positions, accounting for:
/// - Soft wrapping
/// - Code folding
/// - Inlay hints
/// - Tab expansion

use ropey::Rope;

/// A point in display coordinates (visual row/column on screen).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct DisplayPoint {
    pub row: u32,
    pub col: u32,
}

/// A point in buffer coordinates (logical line/column).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BufferPoint {
    pub line: u32,
    pub col: u32,
}

/// A folded region in the buffer (collapsed code).
#[derive(Debug, Clone, Copy)]
pub struct FoldRegion {
    /// Start line (inclusive, 0-based).
    pub start_line: u32,
    /// End line (inclusive, 0-based).
    pub end_line: u32,
}

/// Display map configuration and state.
pub struct DisplayMap {
    pub tab_size: u32,
    pub soft_wrap: bool,
    pub wrap_width: Option<u32>,
    /// Active fold regions, sorted by start_line.
    folds: Vec<FoldRegion>,
    /// Cached mapping: buffer line -> first display row for that line.
    /// Invalidated when buffer or settings change.
    line_to_display_row: Vec<u32>,
    /// Total display rows after wrapping + folding.
    total_display_rows: u32,
    /// Whether the cache is valid.
    cache_valid: bool,
}

impl DisplayMap {
    pub fn new() -> Self {
        Self {
            tab_size: 4,
            soft_wrap: false,
            wrap_width: None,
            folds: Vec::new(),
            line_to_display_row: Vec::new(),
            total_display_rows: 0,
            cache_valid: false,
        }
    }

    /// Invalidate the display map cache (call after buffer edits or setting changes).
    pub fn invalidate(&mut self) {
        self.cache_valid = false;
    }

    /// Add a fold region (collapse lines).
    pub fn fold(&mut self, start_line: u32, end_line: u32) {
        if start_line >= end_line {
            return;
        }
        self.folds.push(FoldRegion {
            start_line,
            end_line,
        });
        self.folds.sort_by_key(|f| f.start_line);
        self.invalidate();
    }

    /// Remove a fold region containing the given line.
    pub fn unfold(&mut self, line: u32) {
        self.folds.retain(|f| !(f.start_line <= line && line <= f.end_line));
        self.invalidate();
    }

    /// Check if a buffer line is folded away (hidden). `folds` is sorted by
    /// `start_line`, so we can binary-search the first fold whose start is
    /// strictly less than `line` and test only that candidate. Previously
    /// this scanned every fold, giving O(n_folds × n_lines) in `rebuild()`.
    pub fn is_line_folded(&self, line: u32) -> bool {
        // Find the largest fold index with start_line < line.
        let idx = match self.folds.binary_search_by(|f| f.start_line.cmp(&line)) {
            Ok(_) => return false, // start_line == line is the fold header, not folded
            Err(0) => return false, // nothing with start < line
            Err(i) => i - 1,
        };
        let f = &self.folds[idx];
        line > f.start_line && line <= f.end_line
    }

    /// Rebuild the display map cache from the rope.
    pub fn rebuild(&mut self, rope: &Rope) {
        let line_count = rope.len_lines();
        self.line_to_display_row.clear();
        self.line_to_display_row.reserve(line_count);

        let mut display_row: u32 = 0;

        for buffer_line in 0..line_count {
            self.line_to_display_row.push(display_row);

            // Skip folded lines (they don't occupy display rows)
            if self.is_line_folded(buffer_line as u32) {
                continue;
            }

            // Calculate visual width of this line (with tab expansion)
            let line_slice = rope.line(buffer_line);
            let visual_width = self.visual_line_width_from_slice(&line_slice);

            // Calculate how many display rows this line occupies
            let rows = if self.soft_wrap {
                if let Some(wrap_w) = self.wrap_width {
                    if wrap_w > 0 && visual_width > wrap_w {
                        ((visual_width + wrap_w - 1) / wrap_w).max(1)
                    } else {
                        1
                    }
                } else {
                    1
                }
            } else {
                1
            };

            display_row += rows;
        }

        self.total_display_rows = display_row;
        self.cache_valid = true;
    }

    /// Compute the visual width of a line slice (expanding tabs).
    fn visual_line_width_from_slice(&self, line: &ropey::RopeSlice) -> u32 {
        let mut col: u32 = 0;
        for ch in line.chars() {
            match ch {
                '\t' => {
                    col = col + self.tab_size - (col % self.tab_size);
                }
                '\n' | '\r' => {}
                _ => {
                    col += 1;
                }
            }
        }
        col
    }

    /// Get the total number of display rows.
    pub fn total_display_rows(&self) -> u32 {
        self.total_display_rows
    }

    /// Convert a buffer point to a display point.
    pub fn buffer_to_display(&self, point: BufferPoint) -> DisplayPoint {
        if !self.cache_valid || (point.line as usize) >= self.line_to_display_row.len() {
            return DisplayPoint {
                row: point.line,
                col: point.col,
            };
        }
        let base_row = self.line_to_display_row[point.line as usize];
        // Tab expansion for column
        // (For simplicity, without the actual line content we pass through)
        DisplayPoint {
            row: base_row,
            col: point.col,
        }
    }

    /// Convert a buffer point to a display point with tab expansion.
    pub fn buffer_to_display_with_rope(
        &self,
        point: BufferPoint,
        rope: &Rope,
    ) -> DisplayPoint {
        if !self.cache_valid || (point.line as usize) >= self.line_to_display_row.len() {
            return DisplayPoint {
                row: point.line,
                col: point.col,
            };
        }

        let base_row = self.line_to_display_row[point.line as usize];

        // Compute visual column by expanding tabs
        let line_idx = point.line as usize;
        if line_idx >= rope.len_lines() {
            return DisplayPoint {
                row: base_row,
                col: point.col,
            };
        }

        let line = rope.line(line_idx);
        let mut visual_col: u32 = 0;
        let mut char_col: u32 = 0;

        for ch in line.chars() {
            if char_col >= point.col {
                break;
            }
            match ch {
                '\t' => {
                    visual_col = visual_col + self.tab_size - (visual_col % self.tab_size);
                }
                '\n' | '\r' => {}
                _ => {
                    visual_col += 1;
                }
            }
            char_col += 1;
        }

        // Handle soft wrap: if visual_col exceeds wrap_width, add rows
        let mut extra_rows = 0u32;
        if self.soft_wrap {
            if let Some(wrap_w) = self.wrap_width {
                if wrap_w > 0 && visual_col >= wrap_w {
                    extra_rows = visual_col / wrap_w;
                    visual_col %= wrap_w;
                }
            }
        }

        DisplayPoint {
            row: base_row + extra_rows,
            col: visual_col,
        }
    }

    /// Convert a display point back to a buffer point. Column is approximate
    /// for tabbed lines; use `display_to_buffer_with_rope` when correctness
    /// matters (click-to-cursor on lines containing tabs).
    pub fn display_to_buffer(&self, point: DisplayPoint) -> BufferPoint {
        if !self.cache_valid || self.line_to_display_row.is_empty() {
            return BufferPoint {
                line: point.row,
                col: point.col,
            };
        }

        // Binary search for the buffer line whose display row <= point.row
        let mut lo = 0usize;
        let mut hi = self.line_to_display_row.len();

        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if self.line_to_display_row[mid] <= point.row {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }

        let buffer_line = if lo > 0 { lo - 1 } else { 0 };

        BufferPoint {
            line: buffer_line as u32,
            col: point.col, // approximate (doesn't reverse tab expansion)
        }
    }

    /// Like `display_to_buffer` but reverses tab expansion using the rope.
    /// Walks the line until the accumulated visual column meets or exceeds
    /// the requested display column, returning the buffer char column at
    /// that point.
    pub fn display_to_buffer_with_rope(
        &self,
        point: DisplayPoint,
        rope: &Rope,
    ) -> BufferPoint {
        let line_only = self.display_to_buffer(point);
        let line_idx = line_only.line as usize;
        if line_idx >= rope.len_lines() {
            return line_only;
        }
        let line = rope.line(line_idx);
        let mut visual_col: u32 = 0;
        let mut char_col: u32 = 0;
        for ch in line.chars() {
            if visual_col >= point.col {
                break;
            }
            match ch {
                '\t' => {
                    visual_col = visual_col + self.tab_size - (visual_col % self.tab_size);
                }
                '\n' | '\r' => break,
                _ => {
                    visual_col += 1;
                }
            }
            char_col += 1;
        }
        BufferPoint {
            line: line_only.line,
            col: char_col,
        }
    }

    /// Expand tabs in a line string, returning the visual representation.
    pub fn expand_tabs(&self, line: &str) -> String {
        let mut result = String::with_capacity(line.len() * 2);
        let mut col: u32 = 0;

        for ch in line.chars() {
            match ch {
                '\t' => {
                    let spaces = self.tab_size - (col % self.tab_size);
                    for _ in 0..spaces {
                        result.push(' ');
                    }
                    col += spaces;
                }
                '\n' | '\r' => {
                    result.push(ch);
                    col = 0;
                }
                _ => {
                    result.push(ch);
                    col += 1;
                }
            }
        }

        result
    }

    /// Get visible buffer lines for a display viewport.
    /// Returns (buffer_line_index, display_row) pairs for all lines visible
    /// between display rows `start_row..end_row`.
    pub fn visible_buffer_lines(
        &self,
        start_row: u32,
        end_row: u32,
    ) -> Vec<(usize, u32)> {
        if !self.cache_valid {
            return (start_row as usize..end_row as usize)
                .map(|i| (i, i as u32))
                .collect();
        }

        let mut result = Vec::new();
        for (line_idx, &disp_row) in self.line_to_display_row.iter().enumerate() {
            if disp_row >= end_row {
                break;
            }
            // Check if this line's display rows overlap with the viewport
            let next_row = if line_idx + 1 < self.line_to_display_row.len() {
                self.line_to_display_row[line_idx + 1]
            } else {
                self.total_display_rows
            };

            if next_row > start_row && disp_row < end_row {
                if !self.is_line_folded(line_idx as u32) {
                    result.push((line_idx, disp_row));
                }
            }
        }

        result
    }

    /// Get the list of fold regions.
    pub fn folds(&self) -> &[FoldRegion] {
        &self.folds
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_tab_expansion() {
        let dm = DisplayMap::new(); // tab_size = 4
        assert_eq!(dm.expand_tabs("\thello"), "    hello");
        assert_eq!(dm.expand_tabs("ab\tcd"), "ab  cd");
        assert_eq!(dm.expand_tabs("abcd\te"), "abcd    e");
    }

    #[test]
    fn test_display_map_no_wrap() {
        let mut dm = DisplayMap::new();
        let rope = Rope::from_str("line one\nline two\nline three\n");
        dm.rebuild(&rope);

        assert_eq!(dm.total_display_rows(), 4); // 3 lines + trailing empty
        assert_eq!(
            dm.buffer_to_display(BufferPoint { line: 0, col: 0 }),
            DisplayPoint { row: 0, col: 0 }
        );
        assert_eq!(
            dm.buffer_to_display(BufferPoint { line: 2, col: 0 }),
            DisplayPoint { row: 2, col: 0 }
        );
    }

    #[test]
    fn test_display_map_with_fold() {
        let mut dm = DisplayMap::new();
        dm.fold(1, 2); // fold lines 1-2 (line 1 is the fold start, visible but collapsed; lines >1 and <=2 are hidden)
        let rope = Rope::from_str("line 0\nline 1\nline 2\nline 3\n");
        dm.rebuild(&rope);

        // Rope has 5 lines: 0="line 0", 1="line 1" (fold start, visible), 2="line 2" (folded), 3="line 3", 4="" (trailing)
        // Visible: line 0, line 1 (fold header), line 3, trailing empty = 4 rows
        assert_eq!(dm.total_display_rows(), 4);
    }

    #[test]
    fn test_soft_wrap() {
        let mut dm = DisplayMap::new();
        dm.soft_wrap = true;
        dm.wrap_width = Some(10);

        let rope = Rope::from_str("short\nthis is a very long line that wraps\n");
        dm.rebuild(&rope);

        // "short" = 5 chars -> 1 row
        // "this is a very long line that wraps" = 35 chars -> ceil(35/10) = 4 rows
        // trailing empty -> 1 row
        assert_eq!(dm.total_display_rows(), 6);
    }
}
