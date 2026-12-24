//! A buffer's indentation style (tabs, or N spaces), guessing it from a
//! file's text, and converting a buffer between the two.

use ide_buffer::ropey::Rope;

use crate::editor::Editor;

/// Where a buffer's indentation came from; a later source never overrides
/// an earlier one in this order: `Explicit` > `Detected` > `Settings`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum IndentSource {
    /// Not settled yet (a buffer just made, or the settings changed): the
    /// app decides before the next frame.
    #[default]
    Unresolved,
    Settings,
    Detected,
    /// Picked for this buffer in the status bar's indentation menu.
    Explicit,
}

/// How a buffer indents: Tab inserts a tab character (`hard_tabs`) or
/// `size` spaces; tab characters are drawn `size` cells wide either way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Indent {
    pub hard_tabs: bool,
    pub size: u32,
    pub source: IndentSource,
}

impl Default for Indent {
    fn default() -> Self {
        Self { hard_tabs: false, size: 4, source: IndentSource::Unresolved }
    }
}

impl Indent {
    /// One level of indentation as text.
    pub fn unit(&self) -> String {
        if self.hard_tabs { "\t".to_string() } else { " ".repeat(self.size.max(1) as usize) }
    }

    /// Status-bar label, as VS Code writes it: `Spaces: 4` / `Tab Size: 4`.
    pub fn label(&self) -> String {
        if self.hard_tabs { format!("Tab Size: {}", self.size) } else { format!("Spaces: {}", self.size) }
    }
}

/// Lines looked at when guessing (enough for any real file's habits).
const DETECT_LINES: usize = 2000;

/// Guess the indentation of `text`: `Some((hard_tabs, size))`, where `size`
/// is only meaningful for spaces, or `None` when nothing is indented. Lines
/// indented with tabs are counted against lines indented with spaces; for
/// spaces, the most common step between a line and the deeper one after it
/// is the size (a ` * ` doc-comment continuation's single space is ignored).
pub fn detect(rope: &Rope) -> Option<(bool, u32)> {
    let mut tab_lines = 0usize;
    let mut space_lines = 0usize;
    // Steps of 2..=8 spaces between consecutive non-blank lines.
    let mut steps = [0usize; 9];
    let mut prev_spaces = 0usize;
    for line in rope.lines().take(DETECT_LINES) {
        let mut chars = line.chars();
        let first = chars.next();
        let (mut spaces, mut tabs) = (0usize, 0usize);
        let mut rest_blank = true;
        let mut c = first;
        while let Some(ch) = c {
            match ch {
                ' ' => spaces += 1,
                '\t' => tabs += 1,
                '\n' | '\r' => break,
                _ => {
                    rest_blank = false;
                    break;
                }
            }
            c = chars.next();
        }
        if rest_blank {
            continue;
        }
        if first == Some('\t') {
            tab_lines += 1;
            prev_spaces = 0;
            continue;
        }
        if tabs > 0 {
            continue;
        }
        if spaces > 0 {
            space_lines += 1;
        }
        if spaces > prev_spaces {
            let d = spaces - prev_spaces;
            if (2..=8).contains(&d) {
                steps[d] += 1;
            }
        }
        prev_spaces = spaces;
    }
    if tab_lines == 0 && space_lines == 0 {
        return None;
    }
    if tab_lines > space_lines {
        return Some((true, 0));
    }
    // The most common step; ties go to 4, then 2, then the smaller.
    let mut best = 0usize;
    for d in [4usize, 2, 8, 3, 6, 5, 7] {
        if steps[d] > steps[best] {
            best = d;
        }
    }
    if best == 0 {
        // Indented, but never by a recognisable step (one deep block):
        // spaces, size unknown.
        return Some((false, 0));
    }
    Some((false, best as u32))
}

/// `line`'s leading whitespace rewritten as tabs (where they fit, spaces for
/// the remainder) or as spaces, measured with tab stops of `size`: the new
/// leading whitespace, or `None` when it is already that way.
pub fn convert_leading(line: &str, hard_tabs: bool, size: u32) -> Option<String> {
    let size = size.max(1) as usize;
    let lead: String = line.chars().take_while(|c| *c == ' ' || *c == '\t').collect();
    if lead.is_empty() {
        return None;
    }
    let mut width = 0usize;
    for c in lead.chars() {
        width = if c == '\t' { (width / size + 1) * size } else { width + 1 };
    }
    let new = if hard_tabs { format!("{}{}", "\t".repeat(width / size), " ".repeat(width % size)) } else { " ".repeat(width) };
    (new != lead).then_some(new)
}

impl Editor {
    /// One level of this buffer's indentation (`"\t"` or N spaces).
    pub fn indent_unit(&self) -> String {
        self.indent.unit()
    }

    /// Tab characters' width in cells.
    pub fn tab_size(&self) -> u32 {
        self.indent.size.max(1)
    }

    /// Set the indentation style; soft wrap and every column follow the new
    /// tab size.
    pub fn set_indent(&mut self, indent: Indent) {
        let indent = Indent { size: indent.size.clamp(1, 16), ..indent };
        if indent == self.indent {
            return;
        }
        self.indent = indent;
        let width = self.wrap_width();
        self.set_soft_wrap(width, indent.size);
    }

    /// Rewrite every line's leading whitespace to tabs or to spaces (one
    /// undo step), keeping each line's visual indent. Returns the number of
    /// lines changed.
    pub fn convert_indentation(&mut self, hard_tabs: bool) -> usize {
        let size = self.tab_size();
        let n = self.buffer.line_count();
        let mut edits: Vec<(usize, usize, String)> = Vec::new();
        for line in 0..n {
            let text = self.buffer.line(line).unwrap_or_default();
            if let Some(new) = convert_leading(&text, hard_tabs, size) {
                let start = self.buffer.rope().line_to_char(line);
                let old_len = text.chars().take_while(|c| *c == ' ' || *c == '\t').count();
                edits.push((start, start + old_len, new));
            }
        }
        if edits.is_empty() {
            return 0;
        }
        let head = self.buffer.selections.primary().head;
        let (hl, hc) = self.buffer.offset_to_line_col(head);
        let hl_text = self.buffer.line(hl).unwrap_or_default();
        let lead_cells = crate::cells::cell_of_col(hl_text.trim_end_matches(['\n', '\r']), hc, size);
        self.buffer.undo_boundary();
        self.buffer.begin_transaction();
        for (a, b, t) in edits.iter().rev() {
            self.buffer.replace(*a, *b, t);
        }
        self.buffer.end_transaction();
        // The caret stays on its line, at the same place on screen.
        let new_line = self.buffer.line(hl).unwrap_or_default();
        let col = crate::cells::col_at_cells(new_line.trim_end_matches(['\n', '\r']), lead_cells as f32, size);
        let off = self.buffer.line_col_to_offset(hl, col).unwrap_or(0);
        self.move_cursor_to(off);
        edits.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn det(s: &str) -> Option<(bool, u32)> {
        detect(&Rope::from_str(s))
    }

    #[test]
    fn detects_tabs_and_space_sizes() {
        assert_eq!(det("a\n\tb\n\t\tc\n\td\n"), Some((true, 0)));
        assert_eq!(det("function f() {\n  if (x) {\n    y();\n  }\n}\n"), Some((false, 2)));
        assert_eq!(det("def f():\n    if x:\n        return 1\n    return 2\n"), Some((false, 4)));
        assert_eq!(det("a\nb\n"), None);
        assert_eq!(det(""), None);
        // A doc comment's single-space continuation doesn't count.
        assert_eq!(det("/**\n * doc\n * more\n */\nfn x() {\n    a;\n    b;\n}\n"), Some((false, 4)));
        // Go: tabs, with a few space-aligned lines.
        assert_eq!(det("func f() {\n\tx := 1\n\ty := 2\n\tif x {\n\t\tz()\n\t}\n}\n// a\n//    b\n"), Some((true, 0)));
    }

    #[test]
    fn converts_leading_whitespace_both_ways() {
        assert_eq!(convert_leading("        x", true, 4).as_deref(), Some("\t\t"));
        assert_eq!(convert_leading("      x", true, 4).as_deref(), Some("\t  "));
        assert_eq!(convert_leading("\t\tx", false, 4).as_deref(), Some("        "));
        assert_eq!(convert_leading("  \tx", false, 4).as_deref(), Some("    "));
        assert_eq!(convert_leading("\tx", true, 4), None);
        assert_eq!(convert_leading("x", false, 4), None);
    }

    #[test]
    fn convert_indentation_is_one_undo_step() {
        let mut e = Editor::new(ide_buffer::Buffer::from_text(ide_buffer::BufferId(1), "a {\n    b\n        c\n}\n"));
        e.move_cursor_to(e.buffer.line_col_to_offset(2, 8).unwrap());
        assert_eq!(e.convert_indentation(true), 2);
        assert_eq!(e.buffer.text(), "a {\n\tb\n\t\tc\n}\n");
        let (l, c) = e.buffer.offset_to_line_col(e.buffer.selections.primary().head);
        assert_eq!((l, c), (2, 2), "caret kept before `c`");
        assert!(e.undo());
        assert_eq!(e.buffer.text(), "a {\n    b\n        c\n}\n");
    }
}
