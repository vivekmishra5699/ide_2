//! Editing model for the app's own text inputs: the Claude prompt, the
//! browser's URL bar, search / replace, the commit message, the palette,
//! rename, find.
//!
//! Each of those keeps its text in a plain `String`; a `FieldState` beside it
//! adds what a string can't hold — a caret and a selection — and `key` turns a
//! key press into an edit the way every native text field does (arrows, word
//! and line motion, Shift-selection, ⌘A/⌘C/⌘X/⌘V, word and line deletion).
//!
//! `key` also says what it did, so the owner knows when to submit, when to
//! close, and — crucially — that a key it didn't understand is still the
//! field's, not the code editor's.

use winit::keyboard::{Key, ModifiersState, NamedKey};

use crate::commands::KeyInput;

/// Caret and selection of one text field. Offsets are byte indices into the
/// field's `String`, always on character boundaries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FieldState {
    pub cursor: usize,
    /// The fixed end of the selection; `None` (or equal to `cursor`) means
    /// nothing is selected.
    pub anchor: Option<usize>,
}

impl Default for FieldState {
    /// Caret at the end of whatever text the field holds (`clamp` brings the
    /// offset down to it).
    fn default() -> Self {
        FieldState { cursor: usize::MAX, anchor: None }
    }
}

/// What a key press did to a field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldEvent {
    /// The text changed.
    Edited,
    /// Only the caret or selection moved (or the key was swallowed).
    Moved,
    /// Enter.
    Submit,
    /// Escape.
    Cancel,
    /// Not a text-editing key (Tab, ↑/↓ in a one-line field, function keys,
    /// ⌘ chords that aren't clipboard or selection). The owner may use it —
    /// list navigation, a global shortcut — but must not pass it on to the
    /// code editor.
    Ignored,
}

fn prev_boundary(text: &str, mut i: usize) -> usize {
    if i == 0 {
        return 0;
    }
    i -= 1;
    while i > 0 && !text.is_char_boundary(i) {
        i -= 1;
    }
    i
}

fn next_boundary(text: &str, mut i: usize) -> usize {
    if i >= text.len() {
        return text.len();
    }
    i += 1;
    while i < text.len() && !text.is_char_boundary(i) {
        i += 1;
    }
    i
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Start of the word before `i` (skipping any separators first).
fn word_left(text: &str, i: usize) -> usize {
    let mut pos = i;
    let mut seen_word = false;
    for (idx, c) in text[..i].char_indices().rev() {
        if is_word(c) {
            seen_word = true;
        } else if seen_word {
            break;
        }
        pos = idx;
    }
    pos
}

/// End of the word after `i` (skipping any separators first).
fn word_right(text: &str, i: usize) -> usize {
    let mut seen_word = false;
    for (idx, c) in text[i..].char_indices() {
        if is_word(c) {
            seen_word = true;
        } else if seen_word {
            return i + idx;
        }
    }
    text.len()
}

fn line_start(text: &str, i: usize) -> usize {
    text[..i].rfind('\n').map(|p| p + 1).unwrap_or(0)
}

fn line_end(text: &str, i: usize) -> usize {
    text[i..].find('\n').map(|p| i + p).unwrap_or(text.len())
}

impl FieldState {
    /// A caret at the end of `text`, nothing selected.
    pub fn at_end(text: &str) -> Self {
        FieldState { cursor: text.len(), anchor: None }
    }

    /// Bring the offsets back inside `text` and onto character boundaries.
    /// The text can be replaced behind the field's back (cleared after a
    /// send, set from history), so this runs before every use.
    pub fn clamp(&mut self, text: &str) {
        let fix = |mut i: usize| {
            i = i.min(text.len());
            while i > 0 && !text.is_char_boundary(i) {
                i -= 1;
            }
            i
        };
        self.cursor = fix(self.cursor);
        self.anchor = self.anchor.map(fix).filter(|a| *a != self.cursor);
    }

    /// The selected byte range, if any.
    pub fn selection(&self, text: &str) -> Option<(usize, usize)> {
        let mut me = *self;
        me.clamp(text);
        me.anchor.map(|a| (a.min(me.cursor), a.max(me.cursor)))
    }

    pub fn select_all(&mut self, text: &str) {
        self.anchor = if text.is_empty() { None } else { Some(0) };
        self.cursor = text.len();
    }

    pub fn to_end(&mut self, text: &str) {
        self.cursor = text.len();
        self.anchor = None;
    }

    fn move_to(&mut self, pos: usize, extend: bool) {
        if extend {
            if self.anchor.is_none() {
                self.anchor = Some(self.cursor);
            }
        } else {
            self.anchor = None;
        }
        self.cursor = pos;
        if self.anchor == Some(self.cursor) {
            self.anchor = None;
        }
    }

    /// Remove the selection, if any. Returns whether something was removed.
    fn delete_selection(&mut self, text: &mut String) -> bool {
        match self.selection(text) {
            Some((a, b)) => {
                text.replace_range(a..b, "");
                self.cursor = a;
                self.anchor = None;
                true
            }
            None => false,
        }
    }

    /// Type or paste `s` at the caret, replacing the selection.
    pub fn insert(&mut self, text: &mut String, s: &str) {
        self.clamp(text);
        self.delete_selection(text);
        text.insert_str(self.cursor, s);
        self.cursor += s.len();
    }

    fn delete_range(&mut self, text: &mut String, a: usize, b: usize) -> FieldEvent {
        if a >= b {
            return FieldEvent::Moved;
        }
        text.replace_range(a..b, "");
        self.cursor = a;
        self.anchor = None;
        FieldEvent::Edited
    }

    /// Caret up or down one line in a multi-line field, keeping its column.
    fn vertical(&self, text: &str, down: bool) -> usize {
        let start = line_start(text, self.cursor);
        let col = text[start..self.cursor].chars().count();
        let target_start = if down {
            let end = line_end(text, self.cursor);
            if end >= text.len() {
                return text.len();
            }
            end + 1
        } else {
            if start == 0 {
                return 0;
            }
            line_start(text, start - 1)
        };
        let target_end = line_end(text, target_start);
        text[target_start..target_end].char_indices().nth(col).map(|(i, _)| target_start + i).unwrap_or(target_end)
    }

    /// Apply a key press. `multiline` fields take Shift+Enter as a newline
    /// and move by line with ↑/↓; one-line fields leave ↑/↓ to their owner
    /// and turn pasted newlines into spaces.
    pub fn key(&mut self, text: &mut String, ev: &KeyInput, mods: ModifiersState, multiline: bool) -> FieldEvent {
        self.clamp(text);
        let primary = if cfg!(target_os = "macos") { mods.super_key() } else { mods.control_key() };
        // Word motion: Option on macOS, Ctrl elsewhere.
        let word = if cfg!(target_os = "macos") { mods.alt_key() } else { mods.control_key() };
        let shift = mods.shift_key();

        if let Key::Named(named) = &ev.logical_key {
            return match named {
                NamedKey::Escape => FieldEvent::Cancel,
                NamedKey::Enter => {
                    if multiline && (shift || mods.alt_key()) {
                        self.insert(text, "\n");
                        FieldEvent::Edited
                    } else {
                        FieldEvent::Submit
                    }
                }
                NamedKey::ArrowLeft => {
                    let pos = if primary && cfg!(target_os = "macos") {
                        line_start(text, self.cursor)
                    } else if word {
                        word_left(text, self.cursor)
                    } else if !shift && self.anchor.is_some() {
                        // Collapsing a selection lands on its left edge.
                        self.selection(text).map(|(a, _)| a).unwrap_or(self.cursor)
                    } else {
                        prev_boundary(text, self.cursor)
                    };
                    self.move_to(pos, shift);
                    FieldEvent::Moved
                }
                NamedKey::ArrowRight => {
                    let pos = if primary && cfg!(target_os = "macos") {
                        line_end(text, self.cursor)
                    } else if word {
                        word_right(text, self.cursor)
                    } else if !shift && self.anchor.is_some() {
                        self.selection(text).map(|(_, b)| b).unwrap_or(self.cursor)
                    } else {
                        next_boundary(text, self.cursor)
                    };
                    self.move_to(pos, shift);
                    FieldEvent::Moved
                }
                NamedKey::ArrowUp | NamedKey::ArrowDown => {
                    let down = *named == NamedKey::ArrowDown;
                    if primary {
                        self.move_to(if down { text.len() } else { 0 }, shift);
                        FieldEvent::Moved
                    } else if multiline && text.contains('\n') {
                        let pos = self.vertical(text, down);
                        self.move_to(pos, shift);
                        FieldEvent::Moved
                    } else {
                        FieldEvent::Ignored
                    }
                }
                NamedKey::Home => {
                    let pos = if primary { 0 } else { line_start(text, self.cursor) };
                    self.move_to(pos, shift);
                    FieldEvent::Moved
                }
                NamedKey::End => {
                    let pos = if primary { text.len() } else { line_end(text, self.cursor) };
                    self.move_to(pos, shift);
                    FieldEvent::Moved
                }
                NamedKey::Backspace => {
                    if self.delete_selection(text) {
                        return FieldEvent::Edited;
                    }
                    let from = if primary {
                        line_start(text, self.cursor)
                    } else if word {
                        word_left(text, self.cursor)
                    } else {
                        prev_boundary(text, self.cursor)
                    };
                    self.delete_range(text, from, self.cursor)
                }
                NamedKey::Delete => {
                    if self.delete_selection(text) {
                        return FieldEvent::Edited;
                    }
                    let to = if primary {
                        line_end(text, self.cursor)
                    } else if word {
                        word_right(text, self.cursor)
                    } else {
                        next_boundary(text, self.cursor)
                    };
                    self.delete_range(text, self.cursor, to)
                }
                NamedKey::Space if !primary && !mods.control_key() => {
                    self.insert(text, " ");
                    FieldEvent::Edited
                }
                _ => FieldEvent::Ignored,
            };
        }

        if primary {
            let Key::Character(c) = &ev.base else { return FieldEvent::Ignored };
            return match c.as_str() {
                "a" => {
                    self.select_all(text);
                    FieldEvent::Moved
                }
                // ⌘⇧C is not Copy: it falls through (Inspect Element).
                "c" | "x" if !mods.shift_key() => {
                    if let Some((a, b)) = self.selection(text) {
                        if let Ok(mut clip) = crate::clip::Clipboard::new() {
                            let _ = clip.set_text(text[a..b].to_string());
                        }
                        if c.as_str() == "x" {
                            self.delete_selection(text);
                            return FieldEvent::Edited;
                        }
                    }
                    FieldEvent::Moved
                }
                "v" => match crate::clip::Clipboard::new().and_then(|mut clip| clip.get_text()) {
                    Ok(pasted) if !pasted.is_empty() => {
                        let pasted = if multiline {
                            pasted.replace("\r\n", "\n")
                        } else {
                            pasted.trim_matches(['\n', '\r']).replace(['\n', '\r'], " ")
                        };
                        self.insert(text, &pasted);
                        FieldEvent::Edited
                    }
                    _ => FieldEvent::Moved,
                },
                // No undo history in a field; the chord must still not reach
                // the code editor's undo.
                "z" | "y" => FieldEvent::Moved,
                _ => FieldEvent::Ignored,
            };
        }
        if mods.control_key() || mods.super_key() {
            return FieldEvent::Ignored;
        }
        match &ev.text {
            Some(t) => {
                let typed: String = t.chars().filter(|c| !c.is_control()).collect();
                if typed.is_empty() {
                    FieldEvent::Ignored
                } else {
                    self.insert(text, &typed);
                    FieldEvent::Edited
                }
            }
            None => FieldEvent::Ignored,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(st: &mut FieldState, text: &mut String, spec: &str, multiline: bool) -> FieldEvent {
        let (ev, mods) = KeyInput::parse(spec).expect(spec);
        st.key(text, &ev, mods, multiline)
    }

    fn type_str(st: &mut FieldState, text: &mut String, s: &str) {
        for ch in s.chars() {
            let spec = if ch == ' ' { "space".to_string() } else { ch.to_string() };
            assert_eq!(press(st, text, &spec, false), FieldEvent::Edited);
        }
    }

    #[test]
    fn typing_inserts_at_the_caret_not_the_end() {
        let (mut st, mut text) = (FieldState::default(), String::new());
        type_str(&mut st, &mut text, "abc def");
        assert_eq!(text, "abc def");
        press(&mut st, &mut text, "left", false);
        press(&mut st, &mut text, "left", false);
        type_str(&mut st, &mut text, "X");
        assert_eq!(text, "abc dXef");
        press(&mut st, &mut text, "home", false);
        press(&mut st, &mut text, "delete", false);
        assert_eq!(text, "bc dXef");
    }

    #[test]
    fn word_and_line_deletion_stay_in_the_field() {
        let (mut st, mut text) = (FieldState::default(), String::from("one two three"));
        st.to_end(&text);
        assert_eq!(press(&mut st, &mut text, "alt+backspace", false), FieldEvent::Edited);
        assert_eq!(text, "one two ");
        assert_eq!(press(&mut st, &mut text, "cmd+backspace", false), FieldEvent::Edited);
        assert_eq!(text, "");
        // Nothing left to delete: still handled, never "ignored".
        assert_eq!(press(&mut st, &mut text, "cmd+backspace", false), FieldEvent::Moved);
        assert_eq!(press(&mut st, &mut text, "cmd+z", false), FieldEvent::Moved);
    }

    #[test]
    fn select_all_then_type_replaces() {
        let (mut st, mut text) = (FieldState::default(), String::from("http://localhost:3000"));
        st.to_end(&text);
        assert_eq!(press(&mut st, &mut text, "cmd+a", false), FieldEvent::Moved);
        assert_eq!(st.selection(&text), Some((0, 21)));
        type_str(&mut st, &mut text, "x");
        assert_eq!(text, "x");
    }

    #[test]
    fn shift_arrows_select_and_collapse() {
        let (mut st, mut text) = (FieldState::default(), String::from("hello"));
        st.to_end(&text);
        press(&mut st, &mut text, "shift+left", false);
        press(&mut st, &mut text, "shift+left", false);
        assert_eq!(st.selection(&text), Some((3, 5)));
        // Plain arrow collapses to the edge without moving further.
        press(&mut st, &mut text, "left", false);
        assert_eq!((st.cursor, st.anchor), (3, None));
        press(&mut st, &mut text, "shift+alt+left", false);
        assert_eq!(st.selection(&text), Some((0, 3)));
        press(&mut st, &mut text, "backspace", false);
        assert_eq!(text, "lo");
    }

    #[test]
    fn multiline_enter_and_vertical_motion() {
        let (mut st, mut text) = (FieldState::default(), String::new());
        type_str(&mut st, &mut text, "first");
        assert_eq!(press(&mut st, &mut text, "shift+enter", true), FieldEvent::Edited);
        type_str(&mut st, &mut text, "ab");
        assert_eq!(text, "first\nab");
        assert_eq!(press(&mut st, &mut text, "up", true), FieldEvent::Moved);
        assert_eq!(st.cursor, 2);
        assert_eq!(press(&mut st, &mut text, "down", true), FieldEvent::Moved);
        assert_eq!(st.cursor, 8);
        assert_eq!(press(&mut st, &mut text, "enter", true), FieldEvent::Submit);
        // One-line fields hand ↑/↓ and Tab to their owner.
        let mut one = String::from("x");
        let mut s1 = FieldState::at_end(&one);
        assert_eq!(press(&mut s1, &mut one, "down", false), FieldEvent::Ignored);
        assert_eq!(press(&mut s1, &mut one, "tab", false), FieldEvent::Ignored);
        assert_eq!(press(&mut s1, &mut one, "escape", false), FieldEvent::Cancel);
        assert_eq!(press(&mut s1, &mut one, "cmd+s", false), FieldEvent::Ignored);
    }

    #[test]
    fn offsets_survive_text_replaced_behind_the_field() {
        let mut st = FieldState { cursor: 40, anchor: Some(12) };
        let mut text = String::from("héllo");
        st.clamp(&text);
        assert_eq!(st.cursor, text.len());
        // Backspace removes the whole multi-byte character.
        st.cursor = 3;
        st.anchor = None;
        press(&mut st, &mut text, "backspace", false);
        assert_eq!(text, "hllo");
    }
}
