//! Vim commands added on top of the core engine (`vim.rs`): window keys
//! (`ctrl-w`), folds (`z…`), diagnostic / git-change / language-server keys
//! (`]d` `]c` `gy` `gr`…), syntax-tree text objects and motions (`af` `ic`
//! `ia` `]m`), indent objects, `gq` / `gw` rewrap, `g?`, `gn`, per-buffer
//! and global marks, the change list (`g;` `g,`), insert-mode `ctrl-v` /
//! `ctrl-n`, and the ex commands that go with them (`:sp` `:only` `:cn`
//! `:&&` `:reflow` `:fold`…).
//!
//! Anything that lives outside the buffer is a [`HostCommand`] for the app.

use super::*;

// ---------------------------------------------------------------- parsing

/// Normal-mode keys handled here, or `None` to fall through to the core
/// parser. `i` is where the command starts (after register and count).
pub(super) fn parse_normal_more(keys: &[VimKey], i: usize, count: Option<usize>, register: Option<char>) -> Option<Parsed> {
    let done = |cmd: Cmd| Some(Parsed::Done { cmd, count, register });
    let host = |c: HostCommand| Some(Parsed::Done { cmd: Cmd::Host(c), count, register });
    let more = |m: More| Some(Parsed::Done { cmd: Cmd::More(m), count, register });
    let k = *keys.get(i)?;
    let next = keys.get(i + 1).copied();
    // An operator followed by `gn` / `gN` (`cgn`, `dgn`…).
    if let Some((op, used)) = parse_operator(keys, i) {
        if keys.get(i + used) == Some(&VimKey::Char('g')) {
            if let Some(VimKey::Char(c @ ('n' | 'N'))) = keys.get(i + used + 1) {
                let target = Target::Object { obj: TextObject::Match { forward: *c == 'n' }, around: false };
                return done(Cmd::Op { op, target });
            }
        }
    }
    match k {
        VimKey::Ctrl('w') => {
            let Some(n) = next else { return Some(Parsed::Incomplete) };
            let w = |x: Window| host(HostCommand::FocusWindow(x));
            let split = |vertical: bool, new_file: bool| host(HostCommand::Split { vertical, file: None, new_file });
            match n {
                VimKey::Char('h') | VimKey::Left | VimKey::Ctrl('h') | VimKey::Backspace => w(Window::Left),
                VimKey::Char('l') | VimKey::Right | VimKey::Ctrl('l') => w(Window::Right),
                VimKey::Char('j') | VimKey::Down | VimKey::Ctrl('j') => w(Window::Down),
                VimKey::Char('k') | VimKey::Up | VimKey::Ctrl('k') => w(Window::Up),
                VimKey::Char('w') | VimKey::Ctrl('w') => w(Window::Next),
                VimKey::Char('W') => w(Window::Prev),
                VimKey::Char('p') | VimKey::Ctrl('p') => w(Window::Previous),
                VimKey::Char('t') | VimKey::Ctrl('t') => w(Window::First),
                VimKey::Char('b') | VimKey::Ctrl('b') => w(Window::Last),
                VimKey::Char('s' | 'S') | VimKey::Ctrl('s') => split(false, false),
                VimKey::Char('v') | VimKey::Ctrl('v') => split(true, false),
                VimKey::Char('n') | VimKey::Ctrl('n') => split(false, true),
                VimKey::Char('c') => host(HostCommand::CloseWindow),
                VimKey::Char('q') | VimKey::Ctrl('q') => host(HostCommand::Quit { force: false }),
                VimKey::Char('o') | VimKey::Ctrl('o') => host(HostCommand::OnlyWindow),
                VimKey::Char('H') => host(HostCommand::MoveWindow(Window::Left)),
                VimKey::Char('J') => host(HostCommand::MoveWindow(Window::Down)),
                VimKey::Char('K') => host(HostCommand::MoveWindow(Window::Up)),
                VimKey::Char('L') => host(HostCommand::MoveWindow(Window::Right)),
                VimKey::Char('=') => host(HostCommand::EqualizeWindows),
                VimKey::Char('_' | '|') => host(HostCommand::MaximizeWindow),
                VimKey::Char(']' | 'd') | VimKey::Ctrl(']') | VimKey::Ctrl('d') => more(More::SplitDefinition),
                _ => Some(Parsed::Invalid),
            }
        }
        VimKey::Char(b @ (']' | '[')) => {
            let fwd = b == ']';
            let Some(n) = next else { return Some(Parsed::Incomplete) };
            match n {
                VimKey::Char('d') => host(if fwd { HostCommand::NextDiagnostic } else { HostCommand::PrevDiagnostic }),
                VimKey::Char('c') => host(if fwd { HostCommand::NextChange } else { HostCommand::PrevChange }),
                VimKey::Char('m') => more(More::MethodJump { forward: fwd, end: false }),
                VimKey::Char('M') => more(More::MethodJump { forward: fwd, end: true }),
                VimKey::Char(' ') => more(More::BlankLine { below: fwd }),
                _ => Some(Parsed::Invalid),
            }
        }
        VimKey::Char('z') => match next? {
            VimKey::Char(c @ ('a' | 'A' | 'o' | 'O' | 'v' | 'c' | 'C' | 'R' | 'M' | 'd' | 'D' | 'E' | 'j' | 'k' | 'F')) => more(More::Fold(c)),
            _ => None,
        },
        VimKey::Char('g') => match next? {
            VimKey::Char('D') => host(HostCommand::GoToDeclaration),
            VimKey::Char('y') => host(HostCommand::GoToTypeDefinition),
            VimKey::Char('I') => host(HostCommand::GoToImplementation),
            VimKey::Char('r' | 'A') => host(HostCommand::References),
            VimKey::Char('.') => host(HostCommand::CodeActions),
            VimKey::Char('s' | 'O') => host(HostCommand::GoToSymbol),
            VimKey::Char('x') => more(More::OpenUnderCursor { url: true }),
            VimKey::Char('f') => more(More::OpenUnderCursor { url: false }),
            VimKey::Char('n') => more(More::SelectMatch { forward: true }),
            VimKey::Char('N') => more(More::SelectMatch { forward: false }),
            VimKey::Char(';') => more(More::ChangeList { older: true }),
            VimKey::Char(',') => more(More::ChangeList { older: false }),
            VimKey::Char('&') => more(More::RepeatSubstitute { all: true }),
            VimKey::Char('t') if count.is_some() => host(HostCommand::GoToTab(count.unwrap_or(1))),
            _ => None,
        },
        VimKey::Char('&') => more(More::RepeatSubstitute { all: false }),
        VimKey::Char(o @ ('y' | 'd' | 'c')) => match next? {
            VimKey::Char('s') => super::surround::parse_surround(keys, i, o, count, register),
            VimKey::Char('d') if o == 'c' => host(HostCommand::Rename),
            _ => None,
        },
        VimKey::Ctrl(']') => host(HostCommand::GoToDefinition),
        VimKey::Ctrl('t') => host(HostCommand::NavBack),
        VimKey::Ctrl('^' | '6') => more(More::AlternateFile),
        _ => None,
    }
}

/// Visual-mode keys handled here (`S`, `gq` `gw` `g?`, `zf`, `]m`).
pub(super) fn parse_visual_more(keys: &[VimKey], i: usize, count: Option<usize>, register: Option<char>) -> Option<Parsed> {
    let done = |cmd: Cmd| Some(Parsed::Done { cmd, count, register });
    let k = *keys.get(i)?;
    let next = keys.get(i + 1).copied();
    match k {
        VimKey::Char('S') => match super::surround::parse_delim(keys, i + 1) {
            Err(()) => Some(Parsed::Invalid),
            Ok(None) => Some(Parsed::Incomplete),
            Ok(Some((delim, _))) => done(Cmd::Surround(Surround::Add { target: None, delim })),
        },
        VimKey::Char('g') => match next? {
            VimKey::Char('q') => done(Cmd::VisualOp(Operator::Rewrap { stay: false })),
            VimKey::Char('w') => done(Cmd::VisualOp(Operator::Rewrap { stay: true })),
            VimKey::Char('?') => done(Cmd::VisualOp(Operator::Rot13)),
            _ => None,
        },
        VimKey::Char('z') => match next? {
            VimKey::Char('f') => done(Cmd::VisualOp(Operator::Fold)),
            _ => None,
        },
        VimKey::Char(b @ (']' | '[')) => match next {
            None => Some(Parsed::Incomplete),
            Some(VimKey::Char('m')) => done(Cmd::More(More::MethodJump { forward: b == ']', end: false })),
            Some(VimKey::Char('M')) => done(Cmd::More(More::MethodJump { forward: b == ']', end: true })),
            Some(_) => Some(Parsed::Invalid),
        },
        _ => None,
    }
}

// ---------------------------------------------------------------- helpers

/// `j` / `k` with closed folds: a fold counts as one line.
pub(super) fn fold_vertical(ed: &Editor, line: usize, col: usize, n: usize, down: bool) -> Option<usize> {
    let total = ed.buffer.line_count() as u32;
    let mut l = line as u32;
    for _ in 0..n {
        let next = if down { ed.folds.next_visible(l, total) } else { ed.folds.prev_visible(l) };
        match next {
            Some(x) => l = x,
            None => break,
        }
    }
    (l as usize != line).then(|| offset_at(ed, l as usize, col))
}

fn indent_width(text: &str) -> usize {
    text.chars().take_while(|c| c.is_whitespace()).map(|c| if c == '\t' { 4 } else { 1 }).sum()
}

/// `ii` / `ai` / `aI`: the block of lines indented at least as deep as the
/// cursor line (blank lines inside it included).
pub(super) fn indent_object(ed: &Editor, pos: usize, around: bool, below: bool) -> Option<(usize, usize, MotionKind)> {
    let (line, _) = ed.buffer.offset_to_line_col(pos);
    let last = last_content_line(ed);
    let blank = |l: usize| line_text(ed, l).trim().is_empty();
    // On a blank line, the block below it.
    let mut probe = line;
    while probe < last && blank(probe) {
        probe += 1;
    }
    if blank(probe) {
        return None;
    }
    let ind = indent_width(&line_text(ed, probe));
    let inside = |l: usize| blank(l) || indent_width(&line_text(ed, l)) >= ind;
    let mut sl = probe;
    while sl > 0 && inside(sl - 1) {
        sl -= 1;
    }
    let mut el = probe;
    while el < last && inside(el + 1) {
        el += 1;
    }
    // No blank lines at the edges.
    while sl < el && blank(sl) {
        sl += 1;
    }
    while el > sl && blank(el) {
        el -= 1;
    }
    if around && sl > 0 {
        sl -= 1;
    }
    if around && below && el < last {
        el += 1;
    }
    Some((line_range(ed, sl).0, line_range(ed, el).1, MotionKind::Linewise))
}

fn rot13(t: &str) -> String {
    t.chars()
        .map(|c| match c {
            'a'..='z' => (((c as u8 - b'a') + 13) % 26 + b'a') as char,
            'A'..='Z' => (((c as u8 - b'A') + 13) % 26 + b'A') as char,
            _ => c,
        })
        .collect()
}

/// Whole lines `[sl, el]` as the range of a linewise object, or the node
/// itself when it shares its lines with other code.
fn node_lines(ed: &Editor, s: usize, e: usize) -> (usize, usize, MotionKind) {
    let (sl, sc) = ed.buffer.offset_to_line_col(s);
    let (el, _) = ed.buffer.offset_to_line_col(e.saturating_sub(1).max(s));
    let lead = first_non_blank(ed, sl) - line_range(ed, sl).0;
    let tail_blank = {
        let (ls, _) = line_range(ed, el);
        let end_col = e.saturating_sub(ls);
        line_text(ed, el).chars().skip(end_col).all(|c| c.is_whitespace())
    };
    if sc <= lead && tail_blank {
        (line_range(ed, sl).0, line_range(ed, el).1, MotionKind::Linewise)
    } else {
        (s, e, MotionKind::Exclusive)
    }
}

// ---------------------------------------------------------------- state hooks

impl MoreState {
    pub(super) fn global_mark_here(&self, c: char) -> Option<(usize, usize)> {
        let (path, l, col) = self.global_marks.get(&c)?;
        (Some(path) == self.path.as_ref()).then_some((*l, *col))
    }
}

impl Vim {
    /// Before each key: swap in the active buffer's marks and change list,
    /// and note an edit made since the last key (insert-mode typing).
    pub(super) fn before_key(&mut self, ed: &Editor, host: &mut dyn VimHost) {
        let id = ed.buffer.id.0;
        if self.more.buffer != Some(id) {
            if let Some(old) = self.more.buffer {
                let marks = std::mem::take(&mut self.marks);
                let changes = std::mem::take(&mut self.more.changes);
                self.more.parked.insert(old, (marks, changes));
            }
            let (marks, changes) = self.more.parked.remove(&id).unwrap_or_default();
            self.marks = marks;
            self.more.changes = changes;
            self.more.change_idx = None;
            self.more.buffer = Some(id);
            self.more.seen_version = ed.buffer.version();
        } else if ed.buffer.version() != self.more.seen_version {
            self.note_change(ed);
        }
        let path = host.file_path();
        if path != self.more.path {
            if let Some(old) = self.more.path.take() {
                let (l, c) = self.more.last_pos;
                self.more.alternate = Some((old, l, c));
            }
            self.more.path = path;
        }
    }

    /// After each key: note an edit for `g;` and the `.` mark, and hand a
    /// jump to the app's history.
    pub(super) fn after_key(&mut self, ed: &Editor, host: &mut dyn VimHost) {
        if ed.buffer.version() != self.more.seen_version {
            self.note_change(ed);
        }
        self.more.last_pos = ed.buffer.offset_to_line_col(ed.buffer.selections.primary().head);
        if !self.replaying {
            if let Some((line, col)) = self.more.jump.take() {
                host.command(HostCommand::PushJump { line, col });
            }
        }
    }

    fn note_change(&mut self, ed: &Editor) {
        self.more.seen_version = ed.buffer.version();
        let head = ed.buffer.selections.primary().head;
        let (l, c) = ed.buffer.offset_to_line_col(head);
        self.marks.insert('.', (l, c));
        self.more.change_idx = None;
        let ch = &mut self.more.changes;
        // Changes on one line are one entry (insert-mode typing).
        if let Some(last) = ch.last_mut() {
            if last.0 == l {
                *last = (l, c);
                return;
            }
        }
        ch.push((l, c));
        if ch.len() > 100 {
            ch.remove(0);
        }
    }

    /// Search matches to draw (none after `:noh`, until the next search).
    pub fn search_highlights(&self) -> &[(usize, usize)] {
        match &self.search {
            Some(s) if !self.more.search_hidden => &s.matches,
            _ => &[],
        }
    }

    pub(super) fn hide_search(&mut self) {
        self.more.search_hidden = true;
    }

    /// Report the cursor as a jump origin right away (before a command
    /// that switches files).
    fn jump_now(&mut self, ed: &Editor, host: &mut dyn VimHost) {
        self.push_jump(ed);
        if let Some((line, col)) = self.more.jump.take() {
            host.command(HostCommand::PushJump { line, col });
        }
    }

    /// `'A` … `'Z` set in another file: open it there. True when handled.
    pub(super) fn global_mark_elsewhere(&mut self, ed: &Editor, m: Motion, host: &mut dyn VimHost) -> bool {
        let Motion::Mark { ch, line } = m else { return false };
        if !ch.is_ascii_uppercase() || self.more.global_mark_here(ch).is_some() {
            return false;
        }
        let Some((path, l, c)) = self.more.global_marks.get(&ch).cloned() else { return false };
        self.jump_now(ed, host);
        host.command(HostCommand::OpenAt { path, line: l, col: if line { 0 } else { c } });
        true
    }

    /// Insert-mode keys handled here: `ctrl-v` / `ctrl-q` literal,
    /// `ctrl-n` / `ctrl-p` and `ctrl-x ctrl-o` completion.
    pub(super) fn insert_key_more(&mut self, ed: &mut Editor, key: VimKey, host: &mut dyn VimHost) -> Option<Outcome> {
        if self.more.literal {
            self.more.literal = false;
            self.record(key);
            let text: String = match key {
                VimKey::Char(c) => c.to_string(),
                VimKey::Tab => "\t".into(),
                VimKey::Enter => "\r".into(),
                VimKey::Esc => "\u{1b}".into(),
                VimKey::Ctrl(c) if c.is_ascii_alphabetic() || "@[\\]^_".contains(c) => (((c.to_ascii_uppercase() as u8) & 0x1f) as char).to_string(),
                _ => return Some(Outcome::Handled),
            };
            ed.buffer.selections.clear_secondary();
            ed.type_text(&text);
            return Some(Outcome::Handled);
        }
        if self.pending == [VimKey::Ctrl('x')] {
            self.pending.clear();
            if matches!(key, VimKey::Ctrl('o' | 'n')) {
                host.command(HostCommand::Completion { next: true });
            }
            return Some(Outcome::Handled);
        }
        match key {
            VimKey::Ctrl('v' | 'q') => {
                self.record(key);
                self.more.literal = true;
                Some(Outcome::Handled)
            }
            VimKey::Ctrl(c @ ('n' | 'p')) if !self.replaying => {
                host.command(HostCommand::Completion { next: c == 'n' });
                Some(Outcome::Handled)
            }
            VimKey::Ctrl('x') if !self.replaying => {
                self.pending = vec![VimKey::Ctrl('x')];
                Some(Outcome::Handled)
            }
            _ => None,
        }
    }

    /// `ia` `ic` `af`…: text objects from the host's syntax tree; the rest
    /// go to `object_range`.
    pub(super) fn object_range_more(&mut self, ed: &Editor, pos: usize, obj: TextObject, around: bool, count: usize, host: &mut dyn VimHost) -> Option<(usize, usize, MotionKind)> {
        match obj {
            TextObject::Syntax(kind) => {
                let text = ed.buffer.text();
                let nodes = host.syntax_nodes(&text, kind);
                if nodes.is_empty() {
                    self.message = Some("No syntax tree for this file".into());
                    return None;
                }
                match kind {
                    SyntaxKind::Argument => argument_object(&nodes, pos, around),
                    _ => definition_object(ed, &nodes, pos, around, count),
                }
            }
            _ => self.object_range(ed, pos, obj, around, count),
        }
    }

    /// `gn` as an operator target: the match under or after `pos`.
    pub(super) fn match_object(&self, ed: &Editor, pos: usize, forward: bool) -> Option<(usize, usize, MotionKind)> {
        // Fresh: `cgn` then `.` edits between two uses.
        let matches = search_matches(ed, &self.search.as_ref()?.pattern);
        let m = if forward {
            matches.iter().find(|(_, b)| *b > pos).or(matches.first())
        } else {
            matches.iter().rev().find(|(a, _)| *a <= pos).or(matches.last())
        };
        m.map(|&(a, b)| (a, b, MotionKind::Exclusive))
    }

    pub(super) fn run_host_cmd(&mut self, ed: &mut Editor, c: HostCommand, count: Option<usize>, host: &mut dyn VimHost) {
        let repeats = matches!(
            c,
            HostCommand::NextDiagnostic | HostCommand::PrevDiagnostic | HostCommand::NextChange | HostCommand::PrevChange | HostCommand::NextProblem | HostCommand::PrevProblem
        );
        let n = if repeats { Self::count_n(count) } else { 1 };
        if self.mode.is_visual() && !matches!(c, HostCommand::NextDiagnostic | HostCommand::PrevDiagnostic | HostCommand::NextChange | HostCommand::PrevChange) {
            self.exit_visual(ed);
        }
        for _ in 0..n {
            host.command(c.clone());
        }
    }

    pub(super) fn run_more(&mut self, ed: &mut Editor, m: More, count: Option<usize>, keys: Vec<VimKey>, host: &mut dyn VimHost) {
        let n = Self::count_n(count);
        let head = ed.buffer.selections.primary().head;
        let (line, _) = ed.buffer.offset_to_line_col(head);
        match m {
            More::Fold(c) => self.fold_cmd(ed, c, line, n),
            More::MethodJump { forward, end } => {
                let text = ed.buffer.text();
                let nodes = host.syntax_nodes(&text, SyntaxKind::Function);
                let from = if self.mode.is_visual() { self.vis_head } else { head };
                let mut stops: Vec<usize> = nodes.iter().map(|nd| if end { nd.end.saturating_sub(1) } else { nd.start }).collect();
                stops.sort_unstable();
                stops.dedup();
                let mut p = from;
                for _ in 0..n {
                    let next = if forward { stops.iter().find(|&&s| s > p) } else { stops.iter().rev().find(|&&s| s < p) };
                    match next {
                        Some(&s) => p = s,
                        None => break,
                    }
                }
                if p != from {
                    if self.mode.is_visual() {
                        self.vis_head = p;
                        self.sync_visual(ed);
                    } else {
                        self.push_jump(ed);
                        ed.move_cursor_to(p);
                    }
                }
            }
            More::SelectMatch { forward } => {
                if let Some((a, b, _)) = self.match_object(ed, head, forward) {
                    if !self.mode.is_visual() {
                        self.mode = Mode::Visual;
                    }
                    self.vis_anchor = a;
                    self.vis_head = b.saturating_sub(1).max(a);
                    self.sync_visual(ed);
                } else {
                    self.message = Some("E486: Pattern not found".into());
                }
            }
            More::BlankLine { below } => {
                self.start_dot(&keys);
                let (ls, le) = line_range(ed, line);
                let nl = "\n".repeat(n);
                ed.buffer.begin_transaction();
                if below {
                    if le == ed.buffer.len_chars() && char_at(ed, le.saturating_sub(1)) != Some('\n') {
                        ed.buffer.insert(le, &nl);
                    } else {
                        ed.buffer.insert(le, &nl);
                    }
                    ed.move_cursor_to(head);
                } else {
                    ed.buffer.insert(ls, &nl);
                    ed.move_cursor_to(head + n);
                }
                ed.buffer.end_transaction();
                ed.undo_boundary();
                self.finish_dot();
            }
            More::OpenUnderCursor { url } => self.open_under_cursor(ed, head, url, host),
            More::ChangeList { older } => {
                let len = self.more.changes.len();
                if len == 0 {
                    self.message = Some("E664: Change list is empty".into());
                    return;
                }
                let cur = self.more.change_idx.unwrap_or(len);
                let idx = if older { cur.checked_sub(n) } else { Some(cur + n).filter(|&i| i < len) };
                match idx {
                    Some(i) => {
                        self.more.change_idx = Some(i);
                        let (l, c) = self.more.changes[i];
                        ed.move_cursor_to(offset_at(ed, l, c));
                    }
                    None => {
                        self.message = Some(if older { "E662: At start of changelist".into() } else { "E663: At end of changelist".into() });
                    }
                }
            }
            More::SplitDefinition => {
                host.command(HostCommand::Split { vertical: true, file: None, new_file: false });
                host.command(HostCommand::GoToDefinition);
            }
            More::AlternateFile => match self.more.alternate.clone() {
                Some((path, line, col)) => {
                    self.jump_now(ed, host);
                    host.command(HostCommand::OpenAt { path, line, col });
                }
                None => self.message = Some("E23: No alternate file".into()),
            },
            More::RepeatSubstitute { all } => {
                let range = if all { Some((0, ed.buffer.line_count().saturating_sub(1))) } else { None };
                self.repeat_substitute(ed, range, all, host);
            }
        }
    }

    fn fold_cmd(&mut self, ed: &mut Editor, c: char, line: usize, n: usize) {
        let l = line as u32;
        match c {
            'a' | 'A' => ed.toggle_fold(l),
            'o' | 'O' | 'v' => {
                ed.unfold_line(l);
            }
            'c' | 'C' => {
                if ed.folds.header_at(l).is_none() && !ed.fold_at(l) {
                    self.message = Some("E490: No fold found".into());
                }
            }
            'R' | 'E' => ed.unfold_all(),
            'M' => ed.fold_all(),
            'd' | 'D' => {
                if !ed.unfold_line(l) {
                    self.message = Some("E490: No fold found".into());
                }
            }
            'F' => {
                let last = (line + n.max(2) - 1).min(last_content_line(ed));
                ed.fold_lines(l, last as u32);
            }
            'j' => {
                let total = last_content_line(ed);
                let to = (line + 1..=total).find(|&x| crate::folds::indent_fold_range(&ed.buffer, x as u32).is_some());
                match to {
                    Some(x) => ed.move_cursor_to(first_non_blank(ed, x)),
                    None => self.message = Some("No fold below".into()),
                }
            }
            'k' => {
                // The end of the nearest region that ends above the cursor.
                let lo = line.saturating_sub(3000);
                let mut best: Option<u32> = None;
                for h in (lo..line).rev() {
                    if let Some((_, e)) = crate::folds::indent_fold_range(&ed.buffer, h as u32) {
                        if (e as usize) < line && best.is_none_or(|b| e > b) {
                            best = Some(e);
                        }
                    }
                }
                match best {
                    Some(e) => ed.move_cursor_to(first_non_blank(ed, e as usize)),
                    None => self.message = Some("No fold above".into()),
                }
            }
            _ => {}
        }
    }

    fn open_under_cursor(&mut self, ed: &Editor, head: usize, url: bool, host: &mut dyn VimHost) {
        let (line, col) = ed.buffer.offset_to_line_col(head);
        let text: Vec<char> = line_text(ed, line).chars().collect();
        let ok = |c: char| if url { !c.is_whitespace() && !"<>\"'`()[]{}".contains(c) } else { c.is_alphanumeric() || "_-./~:+@\\".contains(c) };
        if col >= text.len() || !ok(text[col]) {
            self.message = Some(if url { "No URL under the cursor".into() } else { "E446: No file name under cursor".into() });
            return;
        }
        let mut s = col;
        while s > 0 && ok(text[s - 1]) {
            s -= 1;
        }
        let mut e = col;
        while e < text.len() && ok(text[e]) {
            e += 1;
        }
        let word: String = text[s..e].iter().collect();
        let word = word.trim_end_matches(['.', ',', ';', ':']).to_string();
        if url {
            if word.contains("://") || word.starts_with("www.") || word.starts_with("mailto:") {
                host.command(HostCommand::OpenUrl(word));
            } else {
                self.message = Some("No URL under the cursor".into());
            }
            return;
        }
        // `path:line[:col]`
        let mut parts = word.splitn(3, ':');
        let path = parts.next().unwrap_or("").to_string();
        let l = parts.next().and_then(|x| x.parse::<usize>().ok()).map(|x| x.saturating_sub(1)).unwrap_or(0);
        let c = parts.next().and_then(|x| x.parse::<usize>().ok()).map(|x| x.saturating_sub(1)).unwrap_or(0);
        self.jump_now(ed, host);
        host.command(HostCommand::OpenAt { path, line: l, col: c });
    }

    /// `g?` `gq` `gw` `zf` once the range is known.
    pub(super) fn apply_operator_more(&mut self, ed: &mut Editor, op: Operator, start: usize, end: usize, kind: MotionKind, host: &mut dyn VimHost) {
        let (sl, _) = ed.buffer.offset_to_line_col(start);
        let (el, ec) = ed.buffer.offset_to_line_col(end);
        let el = if ec == 0 && el > sl { el - 1 } else { el };
        match op {
            Operator::Rot13 => {
                let text = ed.buffer.rope().slice(start..end).to_string();
                let out = rot13(&text);
                if out != text {
                    ed.buffer.replace(start, end, &out);
                }
                ed.move_cursor_to(if kind == MotionKind::Linewise { first_non_blank(ed, sl) } else { start });
            }
            Operator::Fold => {
                if el > sl {
                    ed.fold_lines(sl as u32, el as u32);
                    ed.move_cursor_to(first_non_blank(ed, sl));
                }
            }
            Operator::Rewrap { stay } => {
                let head = ed.buffer.selections.primary().head;
                let (hl, hc) = ed.buffer.offset_to_line_col(head);
                let width = if self.more.text_width > 0 { self.more.text_width } else { host.text_width() };
                let comment = host.line_comment_prefix();
                let new_last = crate::rewrap::rewrap_lines(ed, sl, el, width, &comment);
                if stay {
                    ed.move_cursor_to(offset_at(ed, hl, hc));
                } else {
                    ed.move_cursor_to(first_non_blank(ed, new_last));
                }
            }
            _ => {}
        }
    }

    /// `:s`, `:&`, `:&&`, `&`, `g&`: the last substitute again on `range`
    /// (the cursor line by default), with its flags when `keep_flags`.
    fn repeat_substitute(&mut self, ed: &mut Editor, range: Option<(usize, usize)>, keep_flags: bool, host: &mut dyn VimHost) {
        let Some((pat, rep, flags)) = self.more.last_sub.clone() else {
            let m = "E35: No previous regular expression".to_string();
            self.message = Some(m.clone());
            host.command(HostCommand::Error(m));
            return;
        };
        let esc = |t: &str| t.replace('\\', "\\\\").replace('/', "\\/");
        let flags = if keep_flags { flags } else { String::new() };
        let spec = format!("s/{}/{}/{}", esc(&pat).replace("\\\\", "\\"), esc(&rep).replace("\\\\", "\\"), flags);
        self.substitute(ed, range, &spec, host);
    }

    /// Ex commands handled here; false to fall through.
    pub(super) fn execute_more(&mut self, ed: &mut Editor, name: &str, arg: &str, bang: bool, range: Option<(usize, usize)>, host: &mut dyn VimHost) -> bool {
        let file = (!arg.is_empty()).then(|| arg.to_string());
        let times = arg.trim().parse::<usize>().unwrap_or(1).max(1);
        let cmd = match name {
            "clo" | "close" => HostCommand::CloseWindow,
            "bd" | "bdelete" | "bw" | "bwipeout" | "tabc" | "tabclose" => HostCommand::CloseBuffer { force: bang },
            "sp" | "split" | "new" => HostCommand::Split { vertical: false, file, new_file: name == "new" },
            "vs" | "vsplit" | "vsp" | "vne" | "vnew" => HostCommand::Split { vertical: true, file, new_file: name.starts_with("vne") },
            "on" | "only" => HostCommand::OnlyWindow,
            "tabo" | "tabonly" => HostCommand::CloseOtherTabs,
            "tabe" | "tabedit" | "tabnew" if !arg.is_empty() => HostCommand::Edit(arg.to_string()),
            "bf" | "bfirst" | "br" | "brewind" | "tabfir" | "tabfirst" | "tabr" | "tabrewind" => HostCommand::GoToTab(1),
            "bl" | "blast" | "tabl" | "tablast" => HostCommand::GoToTab(usize::MAX),
            "cn" | "cne" | "cnext" => {
                for _ in 1..times {
                    host.command(HostCommand::NextProblem);
                }
                HostCommand::NextProblem
            }
            "cp" | "cpr" | "cprevious" | "cN" | "cNext" => {
                for _ in 1..times {
                    host.command(HostCommand::PrevProblem);
                }
                HostCommand::PrevProblem
            }
            "cc" => HostCommand::GotoProblem(arg.trim().parse::<usize>().ok()),
            "cl" | "clist" | "cope" | "copen" | "cw" | "cwindow" => HostCommand::ShowProblems,
            "ln" | "lne" | "lnext" | "lnext!" => HostCommand::NextDiagnostic,
            "lp" | "lpr" | "lprevious" | "lN" | "lNext" => HostCommand::PrevDiagnostic,
            "s" | "substitute" | "&" => {
                // `:s` / `:&` repeat without flags, `:&&` / `:s&` with.
                let keep = arg.starts_with('&');
                self.repeat_substitute(ed, range, keep, host);
                return true;
            }
            "reflow" | "ref" => {
                let width = arg.trim().parse::<usize>().ok().filter(|w| *w > 0).unwrap_or(if self.more.text_width > 0 { self.more.text_width } else { host.text_width() });
                let (l, _) = ed.buffer.offset_to_line_col(ed.buffer.selections.primary().head);
                let (sl, el) = range.unwrap_or((l, l));
                let comment = host.line_comment_prefix();
                let last = crate::rewrap::rewrap_lines(ed, sl, el, width, &comment);
                ed.move_cursor_to(first_non_blank(ed, last));
                if self.mode.is_visual() {
                    self.exit_visual(ed);
                }
                return true;
            }
            "fo" | "fold" => {
                let (l, _) = ed.buffer.offset_to_line_col(ed.buffer.selections.primary().head);
                let (sl, el) = range.unwrap_or((l, l));
                if el > sl {
                    ed.fold_lines(sl as u32, el as u32);
                }
                if self.mode.is_visual() {
                    self.exit_visual(ed);
                }
                return true;
            }
            "foldo" | "foldopen" | "foldc" | "foldclose" => {
                let (l, _) = ed.buffer.offset_to_line_col(ed.buffer.selections.primary().head);
                let (sl, el) = range.unwrap_or((l, l));
                if self.mode.is_visual() {
                    self.exit_visual(ed);
                }
                if name.starts_with("foldo") {
                    for x in sl..=el {
                        ed.unfold_line(x as u32);
                    }
                } else {
                    ed.fold_at(sl as u32);
                }
                return true;
            }
            _ => return false,
        };
        if self.mode.is_visual() {
            self.exit_visual(ed);
        }
        host.command(cmd);
        true
    }

    /// `:set` options kept by the engine; false to pass to the host.
    pub(super) fn set_option_more(&mut self, opt: &str) -> bool {
        if let Some((k, v)) = opt.split_once('=') {
            if matches!(k, "tw" | "textwidth") {
                self.more.text_width = v.parse().unwrap_or(0);
                return true;
            }
            return false;
        }
        match opt {
            "ic" | "ignorecase" => self.more.ignore_case = true,
            "noic" | "noignorecase" => self.more.ignore_case = false,
            "hls" | "hlsearch" => self.more.search_hidden = false,
            "nohls" | "nohlsearch" => self.more.search_hidden = true,
            "scs" | "smartcase" => self.more.smart_case = true,
            "noscs" | "nosmartcase" => self.more.smart_case = false,
            _ => return false,
        }
        true
    }
}

/// `af` / `if` / `ac` / `ic` from definition nodes.
fn definition_object(ed: &Editor, nodes: &[SyntaxNode], pos: usize, around: bool, count: usize) -> Option<(usize, usize, MotionKind)> {
    let mut containing: Vec<&SyntaxNode> = nodes.iter().filter(|n| n.start <= pos && pos < n.end).collect();
    containing.sort_by_key(|n| n.end - n.start);
    let node = match containing.get(count.max(1) - 1).or(containing.last()) {
        Some(n) => *n,
        // Not inside one: the next one after the cursor.
        None => nodes.iter().filter(|n| n.start > pos).min_by_key(|n| n.start)?,
    };
    if around {
        return Some(node_lines(ed, node.start, node.end));
    }
    let (bs, be) = node.body?;
    if char_at(ed, bs) == Some('{') && be > bs + 1 && char_at(ed, be - 1) == Some('}') {
        let (s, e) = (bs + 1, be - 1);
        let (ol, _) = ed.buffer.offset_to_line_col(bs);
        let (cl, _) = ed.buffer.offset_to_line_col(e);
        let rest_blank = line_text(ed, ol).chars().skip(bs + 1 - line_range(ed, ol).0).all(|c| c.is_whitespace());
        if cl > ol + 1 && rest_blank {
            // Multi-line body: its lines, linewise.
            return Some((line_range(ed, ol + 1).0, line_range(ed, cl - 1).1, MotionKind::Linewise));
        }
        // One line: the text between the braces, trimmed.
        let text: Vec<char> = ed.buffer.rope().slice(s..e).chars().collect();
        let lead = text.iter().take_while(|c| c.is_whitespace()).count();
        let trail = text.iter().rev().take_while(|c| c.is_whitespace()).count();
        if lead + trail >= text.len() {
            return Some((s, s, MotionKind::Exclusive));
        }
        return Some((s + lead, e - trail, MotionKind::Exclusive));
    }
    // A body without braces (Python's block, an arrow function's
    // expression): its lines when it starts a line, else itself.
    Some(node_lines(ed, bs, be))
}

/// `ia` / `aa`: the argument (or list item) at `pos`; `aa` takes one
/// separator with it.
fn argument_object(nodes: &[SyntaxNode], pos: usize, around: bool) -> Option<(usize, usize, MotionKind)> {
    let inner = nodes.iter().filter(|n| n.start <= pos && pos < n.end).min_by_key(|n| n.end - n.start);
    let node = match inner {
        Some(n) => *n,
        None => {
            // Between items (on a comma or a space): the innermost list
            // around `pos`, and its next item (or its last).
            let mut lists: HashMap<usize, (usize, usize)> = HashMap::new();
            for n in nodes {
                let e = lists.entry(n.list).or_insert((n.start, n.end));
                e.0 = e.0.min(n.start);
                e.1 = e.1.max(n.end);
            }
            let (&list, _) = lists.iter().filter(|(_, (s, e))| *s <= pos && pos <= *e).min_by_key(|(_, (s, e))| e - s)?;
            let items = nodes.iter().filter(|n| n.list == list);
            *items.clone().filter(|n| n.start >= pos).min_by_key(|n| n.start).or_else(|| items.max_by_key(|n| n.start))?
        }
    };
    if !around {
        return Some((node.start, node.end, MotionKind::Exclusive));
    }
    let mut sibs: Vec<&SyntaxNode> = nodes.iter().filter(|n| n.list == node.list).collect();
    sibs.sort_by_key(|n| n.start);
    let i = sibs.iter().position(|n| n.start == node.start && n.end == node.end)?;
    if let Some(next) = sibs.get(i + 1) {
        Some((node.start, next.start, MotionKind::Exclusive))
    } else if i > 0 {
        Some((sibs[i - 1].end, node.end, MotionKind::Exclusive))
    } else {
        Some((node.start, node.end, MotionKind::Exclusive))
    }
}

#[cfg(test)]
mod tests;
