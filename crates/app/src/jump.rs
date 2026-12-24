//! Jump labels (EasyMotion / leap / flash style): Go: Jump to Text (⌥⌘J;
//! `gz` in vim, also after an operator — `dgz`, `cgz`, `ygz` — and in
//! visual mode) waits for a character, then labels every place on screen
//! where it appears, in every visible pane. Labels are one or two letters,
//! home row first, the nearest places getting the short ones, and no label
//! is the start of another. Typing a label jumps there (⇧ + label extends
//! the selection); typing a second character instead narrows the places to
//! that pair (the label letters never include a character that follows a
//! place, so the two never clash; a single place left is jumped to at
//! once). Esc cancels.
//!
//! Drawing is `jump_view.rs` (labels over the text, the panes dimmed).

use crate::App;

/// Label letters, home row first.
const ALPHABET: &str = "asdfghjklqwertyuiopzxcvbnm";

/// One labelled place.
#[derive(Clone, Debug, PartialEq)]
pub struct JumpTarget {
    /// File (pane) index in `App::files`.
    pub file: usize,
    pub line: u32,
    pub col: u32,
    /// Char offset in the buffer.
    pub offset: usize,
    pub label: String,
}

/// What the renderer draws.
#[derive(Clone, Debug, Default)]
pub struct JumpView {
    pub targets: Vec<JumpTarget>,
    /// First letter of a two-letter label typed so far.
    pub prefix: Option<char>,
}

#[derive(Debug, Default)]
pub struct Jump {
    pub query: String,
    pub prefix: Option<char>,
    pub targets: Vec<JumpTarget>,
    /// Started by vim's `gz` (its motion / operator finishes the jump).
    pub vim: bool,
}

/// Labels for `n` places sorted nearest first, from `alphabet`: single
/// letters for the nearest, then two-letter labels whose first letters are
/// never used alone (so no label is a prefix of another). At most
/// `alphabet.len()²` places get one.
pub fn assign_labels(n: usize, alphabet: &[char]) -> Vec<String> {
    let a = alphabet.len();
    if a == 0 || n == 0 {
        return Vec::new();
    }
    if n <= a {
        return alphabet[..n].iter().map(|c| c.to_string()).collect();
    }
    // Fewest prefix letters p with (a - p) singles + p * a pairs >= n.
    let p = (1..=a).find(|&p| (a - p) + p * a >= n).unwrap_or(a);
    let mut out: Vec<String> = alphabet[..a - p].iter().map(|c| c.to_string()).collect();
    'outer: for &first in &alphabet[a - p..] {
        for &second in alphabet {
            if out.len() >= n {
                break 'outer;
            }
            out.push(format!("{first}{second}"));
        }
    }
    out
}

/// Where `query` occurs in `chars` (a line), case-insensitively unless the
/// query has a capital (smart case).
fn matches_at(chars: &[char], col: usize, query: &[char], smart_sensitive: bool) -> bool {
    if col + query.len() > chars.len() {
        return false;
    }
    query.iter().enumerate().all(|(i, q)| {
        let c = chars[col + i];
        if smart_sensitive { c == *q } else { c.to_lowercase().eq(q.to_lowercase()) }
    })
}

impl App {
    pub(crate) fn jump_active(&self) -> bool {
        self.jump.is_some()
    }

    /// Go: Jump to Text (and vim's `gz`).
    pub(crate) fn start_jump(&mut self, vim: bool) {
        if !self.active_file().is_doc() && self.active_file().diff.is_none() {
            if vim {
                if let Some(v) = self.vim.as_mut() {
                    v.cancel_jump();
                }
            }
            return;
        }
        // A hover or suggestion list would sit over the labels.
        self.hover = None;
        self.completion = None;
        self.jump = Some(Jump { vim, ..Default::default() });
        self.vim_message = Some(("Jump: type a character (Esc cancels)".into(), std::time::Instant::now() + std::time::Duration::from_secs(30)));
        self.jump_sync();
    }

    pub(crate) fn cancel_jump(&mut self) {
        if let Some(j) = self.jump.take() {
            if j.vim {
                if let Some(v) = self.vim.as_mut() {
                    v.cancel_jump();
                }
            }
        }
        self.vim_message = None;
        self.jump_sync();
    }

    /// Hand the renderer what to draw.
    fn jump_sync(&mut self) {
        let view = self.jump.as_ref().map(|j| JumpView { targets: j.targets.clone(), prefix: j.prefix });
        if let Some(r) = self.renderer.as_mut() {
            r.jump = view;
        }
        self.request_redraw();
    }

    /// Every place on screen where `query` starts, nearest to its pane's
    /// caret first (the focused pane before the others). A vim operator
    /// only looks in the focused pane.
    fn jump_places(&self, query: &str, only_active: bool) -> Vec<(usize, u32, u32, usize)> {
        let q: Vec<char> = query.chars().collect();
        if q.is_empty() {
            return Vec::new();
        }
        let sensitive = q.iter().any(|c| c.is_uppercase());
        let mut found: Vec<(u64, usize, u32, u32, usize)> = Vec::new();
        let panes = if only_active { vec![self.active_idx] } else { self.visible_editor_idxs() };
        for (pane_rank, idx) in panes.into_iter().enumerate() {
            let Some(f) = self.files.get(idx) else { continue };
            if f.image.is_some() || f.webview.is_some() {
                continue;
            }
            let e = &f.editor;
            let buf = &e.buffer;
            // A diff tab drawn by `diff_tab_view.rs`: its own rows (fillers,
            // the old side) — only the new side's text can be jumped to.
            let diff_rows = self.diff_tab_new_rows(idx);
            let rows: Vec<ide_editor::wrap::DisplayRow> = match &diff_rows {
                Some(d) => d.iter().map(|&(line, start, end)| ide_editor::wrap::DisplayRow { line, seg: 0, start, end, last: end == u32::MAX, indent: 0 }).collect(),
                None => {
                    let rows = e.display_rows(e.viewport.height_rows as usize);
                    rows[..rows.len().min(e.viewport.height_rows as usize)].to_vec()
                }
            };
            let rows = &rows[..];
            let head = buf.selections.primary().head;
            let (cl, cc) = buf.offset_to_line_col(head);
            let caret_row = rows.iter().position(|r| r.line as usize == cl).unwrap_or(0) as i64;
            // (A diff tab's sideways scroll is checked where labels are drawn.)
            let wrap = e.soft_wrap() || diff_rows.is_some();
            let (left, width) = (e.viewport.left_column as usize, e.viewport.width_cols.max(1) as usize);
            let mut lay = Vec::new();
            let mut cached: Option<(u32, Vec<char>)> = None;
            for (k, r) in rows.iter().enumerate() {
                if cached.as_ref().map(|(l, _)| *l) != Some(r.line) {
                    let t = buf.line(r.line as usize).unwrap_or_default();
                    let t = t.trim_end_matches(['\n', '\r']);
                    lay.clear();
                    ide_editor::cells::layout(t, e.tab_size().max(1), &mut lay);
                    cached = Some((r.line, t.chars().collect()));
                }
                let chars = &cached.as_ref().unwrap().1;
                let end = if r.last { chars.len() } else { (r.end as usize).min(chars.len()) };
                for col in (r.start as usize)..end {
                    if !matches_at(chars, col, &q, sensitive) {
                        continue;
                    }
                    if !wrap {
                        let cell = lay.get(col).copied().unwrap_or(0) as usize;
                        if cell < left || cell >= left + width {
                            continue;
                        }
                    }
                    let Some(off) = buf.line_col_to_offset(r.line as usize, col) else { continue };
                    let dr = (k as i64 - caret_row).unsigned_abs();
                    let dc = (col as i64 - if r.line as usize == cl { cc as i64 } else { 0 }).unsigned_abs();
                    let dist = pane_rank as u64 * 10_000_000 + dr * 1000 + dc.min(999);
                    found.push((dist, idx, r.line, col as u32, off));
                }
            }
        }
        found.sort_by_key(|f| f.0);
        found.into_iter().map(|(_, i, l, c, o)| (i, l, c, o)).collect()
    }

    /// Find and label the places for the query typed so far.
    fn jump_relabel(&mut self) {
        let Some(j) = self.jump.as_ref() else { return };
        let query = j.query.clone();
        let only_active = j.vim && self.vim.as_ref().is_some_and(|v| v.jump_pending());
        let places = self.jump_places(&query, only_active);
        // With one character typed, a letter that follows any place could
        // be the second character: it is not a label.
        let mut alphabet: Vec<char> = ALPHABET.chars().collect();
        if query.chars().count() == 1 {
            let mut next: Vec<char> = Vec::new();
            for &(i, l, c, _) in &places {
                if let Some(t) = self.files.get(i).and_then(|f| f.editor.buffer.line(l as usize)) {
                    if let Some(ch) = t.chars().nth(c as usize + 1) {
                        next.extend(ch.to_lowercase());
                    }
                }
            }
            alphabet.retain(|c| !next.contains(c));
        }
        let labels = if alphabet.len() >= 2 { assign_labels(places.len(), &alphabet) } else { Vec::new() };
        let targets: Vec<JumpTarget> = places
            .into_iter()
            .zip(labels)
            .map(|((file, line, col, offset), label)| JumpTarget { file, line, col, offset, label })
            .collect();
        if let Some(j) = self.jump.as_mut() {
            j.targets = targets;
            j.prefix = None;
        }
    }

    /// A key while jump labels are up: true when used.
    pub(crate) fn jump_key(&mut self, ev: &crate::commands::KeyInput) -> bool {
        use winit::keyboard::{Key, NamedKey};
        if self.jump.is_none() || ev.state != winit::event::ElementState::Pressed {
            return false;
        }
        match &ev.logical_key {
            Key::Named(NamedKey::Escape) => {
                self.cancel_jump();
                return true;
            }
            Key::Named(NamedKey::Backspace) => {
                let j = self.jump.as_mut().unwrap();
                if j.prefix.take().is_none() {
                    j.query.pop();
                    if j.query.is_empty() {
                        j.targets.clear();
                    } else {
                        self.jump_relabel();
                    }
                }
                self.jump_sync();
                return true;
            }
            Key::Named(NamedKey::Shift) | Key::Named(NamedKey::Alt) => return true,
            _ => {}
        }
        if self.modifiers.super_key() || self.modifiers.control_key() {
            self.cancel_jump();
            return false;
        }
        let Some(c) = ev.text.as_ref().and_then(|t| t.chars().next()).filter(|c| !c.is_control()) else {
            // An arrow, Tab…: give up and let the key do its job.
            self.cancel_jump();
            return false;
        };
        let lc = c.to_lowercase().next().unwrap_or(c);
        let extend = c.is_uppercase();
        let (query_len, prefix) = {
            let j = self.jump.as_ref().unwrap();
            (j.query.chars().count(), j.prefix)
        };
        if query_len == 0 {
            self.jump.as_mut().unwrap().query.push(c);
            self.jump_relabel();
            self.jump_after_query();
            return true;
        }
        let targets = self.jump.as_ref().unwrap().targets.clone();
        let label = match prefix {
            Some(p) => format!("{p}{lc}"),
            None => lc.to_string(),
        };
        if let Some(t) = targets.iter().find(|t| t.label == label) {
            self.jump_to(t.clone(), extend);
        } else if prefix.is_none() && targets.iter().any(|t| t.label.starts_with(lc) && t.label.len() > 1) {
            self.jump.as_mut().unwrap().prefix = Some(lc);
            self.jump_sync();
        } else if prefix.is_none() && query_len == 1 {
            self.jump.as_mut().unwrap().query.push(c);
            self.jump_relabel();
            self.jump_after_query();
        }
        // Otherwise nothing: a letter that is no label.
        true
    }

    /// After the query grew: nothing found ends it, a single place is
    /// jumped to, else the labels show.
    fn jump_after_query(&mut self) {
        let targets = self.jump.as_ref().map(|j| j.targets.clone()).unwrap_or_default();
        let query = self.jump.as_ref().map(|j| j.query.clone()).unwrap_or_default();
        match targets.len() {
            0 => {
                self.cancel_jump();
                self.vim_message = Some((format!("Jump: no {query:?} on screen"), std::time::Instant::now() + std::time::Duration::from_secs(3)));
            }
            1 if query.chars().count() == 2 => self.jump_to(targets[0].clone(), false),
            _ => {
                self.vim_message = Some((format!("Jump: {query} — type a label"), std::time::Instant::now() + std::time::Duration::from_secs(30)));
                self.jump_sync();
            }
        }
    }

    /// Go to a labelled place (`extend`: from the selection's anchor).
    fn jump_to(&mut self, t: JumpTarget, extend: bool) {
        let Some(j) = self.jump.take() else { return };
        self.vim_message = None;
        if t.file != self.active_idx {
            if let Some(g) = (0..self.group_count).find(|&g| self.group_active_idx(g) == Some(t.file)) {
                self.focus_group(g);
            }
        }
        if t.file != self.active_idx {
            self.jump_sync();
            return;
        }
        if j.vim && self.vim.as_ref().is_some_and(|v| v.jump_pending()) {
            self.vim_finish_jump(t.offset);
        } else {
            self.record_nav();
            let f = &mut self.files[t.file];
            if extend {
                let anchor = f.editor.buffer.selections.primary().anchor;
                f.editor.set_selection(ide_buffer::selection::Selection::new(anchor, t.offset));
            } else {
                f.editor.move_cursor_to(t.offset);
            }
            if let Some(v) = self.vim.as_mut() {
                v.cancel_jump();
                v.on_mouse(&mut self.files[t.file].editor);
            }
        }
        self.jump_sync();
    }

    /// vim's `gz` (with or without an operator) lands on `to`.
    fn vim_finish_jump(&mut self, to: usize) {
        let Some(mut vim) = self.vim.take() else { return };
        let mut host = crate::AppVimHost {
            comment: self.comment_prefix(),
            tab: self.active_file().editor.indent_unit(),
            cmds: Vec::new(),
            lang: crate::syntax::Lang::from_path(&self.active_file().path),
            path: (!self.active_file().untitled).then(|| self.active_file().path.display().to_string()),
            width: self.active_settings().preferred_line_length.max(10) as usize,
        };
        let idx = self.active_idx.min(self.files.len().saturating_sub(1));
        let before = self.files[idx].editor.buffer.version();
        vim.finish_jump(&mut self.files[idx].editor, to, &mut host);
        self.vim = Some(vim);
        for cmd in host.cmds {
            self.run_host_command(cmd);
        }
        if self.files[idx].editor.buffer.version() != before {
            self.after_buffer_edit();
            self.sync_lsp_after_edit();
        }
    }

    /// `STATE jump: …` for `dump`.
    pub(crate) fn jump_state_line(&self) -> String {
        match &self.jump {
            None => "STATE jump: off".into(),
            Some(j) => {
                let list: Vec<String> = j.targets.iter().take(40).map(|t| format!("{}@{}:{}:{}", t.label, t.file, t.line + 1, t.col + 1)).collect();
                format!("STATE jump: query={:?} prefix={:?} targets={} [{}]", j.query, j.prefix, j.targets.len(), list.join(" "))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn alpha() -> Vec<char> {
        ALPHABET.chars().collect()
    }

    #[test]
    fn few_places_get_single_letters_home_row_first() {
        assert_eq!(assign_labels(4, &alpha()), vec!["a", "s", "d", "f"]);
    }

    #[test]
    fn many_places_no_label_is_a_prefix_of_another() {
        for n in [27, 50, 100, 300, 650] {
            let labels = assign_labels(n, &alpha());
            assert_eq!(labels.len(), n);
            for a in &labels {
                for b in &labels {
                    assert!(a == b || !b.starts_with(a.as_str()), "{a} is a prefix of {b} (n={n})");
                }
            }
            // The nearest get the short labels.
            assert_eq!(labels[0].len(), 1, "n={n}");
            let mut lens: Vec<usize> = labels.iter().map(|l| l.len()).collect();
            let sorted = {
                let mut s = lens.clone();
                s.sort();
                s
            };
            assert_eq!(lens, sorted);
            lens.dedup();
        }
        // More than the alphabet squared: the rest get none.
        assert_eq!(assign_labels(1000, &alpha()).len(), 676);
    }

    #[test]
    fn smart_case() {
        let line: Vec<char> = "Foo foo".chars().collect();
        let q: Vec<char> = "fo".chars().collect();
        assert!(matches_at(&line, 0, &q, false));
        assert!(matches_at(&line, 4, &q, false));
        let q: Vec<char> = "Fo".chars().collect();
        assert!(matches_at(&line, 0, &q, true));
        assert!(!matches_at(&line, 4, &q, true));
    }
}
