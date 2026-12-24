//! vim-surround: `ys{motion}{delim}`, `yss{delim}`, `ds{delim}`,
//! `cs{old}{new}` and visual `S{delim}`.
//!
//! Delimiters: `( ) b`, `[ ] r`, `{ } B`, `< > a`, quotes, any other
//! punctuation as itself; the opening bracket (`(` `[` `{`) adds / removes a
//! space inside. `t` (and `<` when adding) is an HTML/XML tag: `ysiw<em>`,
//! `ysiwtem⏎`, `cst<p>`, `dst`.

use super::*;

/// `ys…` / `ds…` / `cs…` at `keys[i..]` (`keys[i + 1]` is `s`).
pub(super) fn parse_surround(keys: &[VimKey], i: usize, op: char, count: Option<usize>, register: Option<char>) -> Option<Parsed> {
    let done = |s: Surround, count: Option<usize>| Some(Parsed::Done { cmd: Cmd::Surround(s), count, register });
    let j = i + 2;
    match op {
        'd' => match keys.get(j) {
            None => Some(Parsed::Incomplete),
            Some(VimKey::Char(c)) => done(Surround::Delete { delim: *c }, count),
            Some(_) => Some(Parsed::Invalid),
        },
        'c' => match keys.get(j) {
            None => Some(Parsed::Incomplete),
            Some(VimKey::Char(old)) => match parse_delim(keys, j + 1) {
                Ok(None) => Some(Parsed::Incomplete),
                Ok(Some((new, _))) => done(Surround::Change { old: *old, new }, count),
                Err(()) => Some(Parsed::Invalid),
            },
            Some(_) => Some(Parsed::Invalid),
        },
        _ => {
            // `ys`: a target, then the delimiter.
            let (target, total, at) = match keys.get(j) {
                None => return Some(Parsed::Incomplete),
                Some(VimKey::Char('s')) => (Target::Line, count, j + 1),
                Some(_) => {
                    let mut jj = j;
                    let inner = parse_count(keys, &mut jj);
                    match keys.get(jj) {
                        None => return Some(Parsed::Incomplete),
                        Some(VimKey::Char('i' | 'a')) => match parse_object(keys, jj) {
                            Ok(None) => return Some(Parsed::Incomplete),
                            Ok(Some((obj, around, used))) => (Target::Object { obj, around }, mul_counts(count, inner), jj + used),
                            Err(()) => return Some(Parsed::Invalid),
                        },
                        Some(_) => match parse_motion(keys, j) {
                            Ok(None) => return Some(Parsed::Incomplete),
                            Ok(Some((m, mcount, used))) => (Target::Motion(m), mul_counts(count, mcount), j + used),
                            Err(()) => return Some(Parsed::Invalid),
                        },
                    }
                }
            };
            match parse_delim(keys, at) {
                Ok(None) => Some(Parsed::Incomplete),
                Ok(Some((delim, _))) => done(Surround::Add { target: Some(target), delim }, total),
                Err(()) => Some(Parsed::Invalid),
            }
        }
    }
}

/// A delimiter to add at `keys[j..]`: one character, or a tag typed after
/// `<` / `t` up to `>` (or Enter).
pub(super) fn parse_delim(keys: &[VimKey], j: usize) -> Result<Option<(String, usize)>, ()> {
    match keys.get(j) {
        None => Ok(None),
        Some(VimKey::Char(c @ ('<' | 't'))) => {
            let mut name = String::new();
            for (n, k) in keys[j + 1..].iter().enumerate() {
                match k {
                    VimKey::Char('>') | VimKey::Enter => {
                        let name = name.trim().to_string();
                        if name.is_empty() {
                            // `<>` / `t⏎`: plain angle brackets.
                            return if *c == '<' { Ok(Some(("<".into(), n + 2))) } else { Err(()) };
                        }
                        return Ok(Some((format!("<{name}>"), n + 2)));
                    }
                    VimKey::Char(ch) => name.push(*ch),
                    _ => return Err(()),
                }
            }
            Ok(None)
        }
        Some(VimKey::Char(c)) => Ok(Some((c.to_string(), 1))),
        Some(_) => Err(()),
    }
}

/// Opening and closing text for an added delimiter.
fn pair_for(delim: &str) -> (String, String) {
    let p = |a: &str, b: &str| (a.to_string(), b.to_string());
    match delim {
        "(" => p("( ", " )"),
        ")" | "b" => p("(", ")"),
        "{" => p("{ ", " }"),
        "}" | "B" => p("{", "}"),
        "[" => p("[ ", " ]"),
        "]" | "r" => p("[", "]"),
        "<" | ">" | "a" => p("<", ">"),
        t if t.starts_with('<') && t.len() > 2 => {
            let name: String = t[1..].chars().take_while(|c| !c.is_whitespace() && *c != '>' && *c != '/').collect();
            (t.to_string(), format!("</{name}>"))
        }
        c => p(c, c),
    }
}

impl Vim {
    /// The delimiters `old` around `pos`: (opening range, closing range).
    /// An opening bracket (`(`) takes the spaces inside with it.
    fn surround_pair(&self, ed: &Editor, pos: usize, old: char) -> Option<((usize, usize), (usize, usize))> {
        let brackets = match old {
            '(' | ')' | 'b' => Some(('(', ')')),
            '[' | ']' | 'r' => Some(('[', ']')),
            '{' | '}' | 'B' => Some(('{', '}')),
            '<' | '>' | 'a' => Some(('<', '>')),
            _ => None,
        };
        if let Some((o, c)) = brackets {
            let (a, b) = enclosing(ed, pos, o, c)?;
            let (mut oe, mut cs) = (a + 1, b);
            if matches!(old, '(' | '[' | '{') {
                while oe < cs && char_at(ed, oe) == Some(' ') {
                    oe += 1;
                }
                while cs > oe && char_at(ed, cs - 1) == Some(' ') {
                    cs -= 1;
                }
            }
            return Some(((a, oe), (cs, b + 1)));
        }
        if old == 't' {
            return tag_range(ed, pos);
        }
        let (a, b) = quote_range(ed, pos, old)?;
        Some(((a, a + 1), (b, b + 1)))
    }

    pub(super) fn run_surround(&mut self, ed: &mut Editor, s: Surround, count: Option<usize>, register: Option<char>, keys: Vec<VimKey>, host: &mut dyn VimHost) {
        let _ = register;
        let head = ed.buffer.selections.primary().head;
        let visual = self.mode.is_visual();
        if !visual {
            self.start_dot(&keys);
        }
        let ok = match s {
            Surround::Delete { delim } => match self.surround_pair(ed, head, delim) {
                Some(((os, oe), (cs, ce))) => {
                    ed.buffer.begin_transaction();
                    ed.buffer.delete(cs, ce);
                    ed.buffer.delete(os, oe);
                    ed.buffer.end_transaction();
                    ed.undo_boundary();
                    ed.move_cursor_to(os);
                    true
                }
                None => false,
            },
            Surround::Change { old, new } => match self.surround_pair(ed, head, old) {
                Some(((os, oe), (cs, ce))) => {
                    let (open, close) = pair_for(&new);
                    ed.buffer.begin_transaction();
                    ed.buffer.replace(cs, ce, &close);
                    ed.buffer.replace(os, oe, &open);
                    ed.buffer.end_transaction();
                    ed.undo_boundary();
                    ed.move_cursor_to(os);
                    true
                }
                None => false,
            },
            Surround::Add { target, delim } => {
                let range = match target {
                    None => {
                        let (a, b) = self.visual_bounds(ed);
                        let kind = if self.mode == Mode::VisualLine { MotionKind::Linewise } else { MotionKind::Exclusive };
                        self.exit_visual(ed);
                        Some((a, b, kind))
                    }
                    Some(Target::Line) => {
                        let (line, _) = ed.buffer.offset_to_line_col(head);
                        let s = first_non_blank(ed, line);
                        let e = offset_at(ed, line, usize::MAX);
                        // `yss` is the line's text, never its own lines.
                        Some((s, e.max(s), MotionKind::Exclusive))
                    }
                    Some(Target::Motion(m)) => self.motion_range(ed, head, m, count, Operator::Yank),
                    Some(Target::Object { obj, around }) => self.object_range_more(ed, head, obj, around, Self::count_n(count), host),
                };
                match range {
                    Some((s, e, kind)) if e > s || kind == MotionKind::Linewise => {
                        self.add_surround(ed, s, e, kind, &delim);
                        true
                    }
                    _ => false,
                }
            }
        };
        if ok {
            if !visual {
                self.finish_dot();
            }
        } else {
            self.dot_recording = None;
            self.message = Some("E: No surrounding pair here".into());
        }
    }

    fn add_surround(&mut self, ed: &mut Editor, s: usize, e: usize, kind: MotionKind, delim: &str) {
        let (open, close) = pair_for(delim);
        ed.buffer.begin_transaction();
        if kind == MotionKind::Linewise {
            // Whole lines: the delimiters go on lines of their own, indented
            // like the first line.
            let (sl, _) = ed.buffer.offset_to_line_col(s);
            let (el, _) = ed.buffer.offset_to_line_col(e.saturating_sub(1).max(s));
            let indent: String = line_text(ed, sl).chars().take_while(|c| c.is_whitespace()).collect();
            let end = offset_at(ed, el, usize::MAX);
            ed.buffer.insert(end, &format!("\n{indent}{}", close.trim()));
            let start = line_range(ed, sl).0;
            ed.buffer.insert(start, &format!("{indent}{}\n", open.trim()));
            ed.move_cursor_to(start + indent.chars().count());
        } else {
            // Leave surrounding blanks (`aw`'s trailing space) outside.
            let text: Vec<char> = ed.buffer.rope().slice(s..e).chars().collect();
            let lead = text.iter().take_while(|c| c.is_whitespace()).count();
            let trail = text.iter().rev().take_while(|c| c.is_whitespace()).count();
            let (s, e) = if lead + trail < text.len() { (s + lead, e - trail) } else { (s, e) };
            ed.buffer.insert(e, &close);
            ed.buffer.insert(s, &open);
            ed.move_cursor_to(s);
        }
        ed.buffer.end_transaction();
        ed.undo_boundary();
    }
}
