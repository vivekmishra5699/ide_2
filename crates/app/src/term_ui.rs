//! Terminal features on top of the emulator (`terminal.rs`):
//!
//! - Links: while ⌘ is held, the URL or existing file location under the
//!   pointer is underlined; ⌘-click opens it — `localhost` pages in the
//!   browser panel, other URLs in the system browser (setting
//!   `terminal_link_browser`), files in the editor at the line and column.
//!   Detection is `term_links.rs`.
//! - Find: ⌘F while a terminal has focus opens a find bar over it that
//!   searches the whole scrollback (case / whole word / regex toggles,
//!   match count, next / previous). Drawing is `renderer/term_view.rs`.

use std::time::{Duration, Instant};

use winit::keyboard::{Key, NamedKey};

use crate::commands::{self, Command, KeyInput};
use crate::field::{FieldEvent, FieldState};
use crate::term_links::{self, Candidate, Target};
use crate::terminal::{MarkKind, Snapshot, TerminalSession};
use crate::{App, BottomTab};

/// Matches counted at most (the count then reads "5000+").
pub const MAX_MATCHES: usize = 5000;
/// A find over the scrollback slower than this (ms) makes the next
/// keystrokes wait for a pause in the typing (`TYPING_PAUSE`).
const SLOW_SEARCH_MS: f32 = 12.0;
const TYPING_PAUSE: Duration = Duration::from_millis(90);
/// While output streams in, the matches are refreshed at most this often.
const REFRESH_EVERY: Duration = Duration::from_millis(300);

#[derive(Default)]
pub struct TermUi {
    /// The link under the pointer while ⌘ is held.
    pub link: Option<LinkHover>,
    pub find: TermFind,
    /// The last link opened (for `dump`).
    pub last_opened: Option<String>,
    /// The Python environment the newest terminal activated.
    pub activated: Option<crate::term_shell::PyEnv>,
}

/// A link under the pointer, in grid coordinates of terminal `term`.
#[derive(Clone, Debug, PartialEq)]
pub struct LinkHover {
    pub term: u32,
    pub start: (i32, u16),
    pub end: (i32, u16),
    pub target: Target,
}

/// The find bar over the terminal.
#[derive(Default)]
pub struct TermFind {
    pub visible: bool,
    /// The bar's field has the keyboard (else the shell does).
    pub focused: bool,
    pub query: String,
    pub field: FieldState,
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub regex: bool,
    pub regex_error: bool,
    /// Inclusive grid ranges, top (oldest) to bottom.
    pub matches: Vec<((i32, u16), (i32, u16))>,
    pub current: usize,
    /// The terminal the matches are from.
    pub term: u32,
    /// Output arrived while the bar is open: search again at this time.
    due: Option<Instant>,
    last_run: Option<Instant>,
    /// How long the last search took (ms), for `dump`.
    last_ms: f32,
    /// The search waiting in `due` is for a new query (jump to its match).
    due_jump: bool,
}

/// Click targets on the terminal's find bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TermFindHit {
    Field,
    Case,
    Word,
    Regex,
    Prev,
    Next,
    Close,
}

impl TermFind {
    /// "3 of 12", "No results", "Bad regex" or nothing.
    pub fn count_label(&self) -> String {
        if self.query.is_empty() {
            String::new()
        } else if self.regex_error {
            "Bad regex".into()
        } else if self.matches.is_empty() {
            "No results".into()
        } else {
            let more = if self.matches.len() >= MAX_MATCHES { "+" } else { "" };
            format!("{} of {}{more}", self.current + 1, self.matches.len())
        }
    }

    /// The pattern the options describe, or `None` when it doesn't compile.
    fn pattern(&self) -> Option<regex::Regex> {
        let mut pat = if self.regex { self.query.clone() } else { regex::escape(&self.query) };
        if self.whole_word {
            pat = format!(r"\b(?:{pat})\b");
        }
        if !self.case_sensitive {
            pat = format!("(?i){pat}");
        }
        regex::Regex::new(&pat).ok()
    }
}

impl App {
    // ------------------------------------------------------------ links

    /// The link under `(x, y)` in the visible terminal, if any.
    fn term_link_at(&self, x: f32, y: f32) -> Option<LinkHover> {
        if !(self.terminal_visible && self.bottom_tab == BottomTab::Terminal) {
            return None;
        }
        let (row, col) = self.renderer.as_ref()?.terminal_cell_strict(x, y)?;
        let t = self.term()?;
        link_in(t, row, col, &self.workspace_root)
    }

    /// Pointer moved or ⌘ went down / up: underline the link under the
    /// pointer while ⌘ is held.
    pub(crate) fn term_link_update(&mut self) {
        let new = match self.mouse_pos {
            Some((x, y)) if self.modifiers.super_key() => self.term_link_at(x, y),
            _ => None,
        };
        if new != self.term_ui.link {
            self.term_ui.link = new;
            if let (Some(w), true) = (self.window.as_ref(), self.term_ui.link.is_some()) {
                w.set_cursor(winit::window::Cursor::Icon(winit::window::CursorIcon::Pointer));
            } else if let Some((x, y)) = self.mouse_pos {
                self.update_cursor_icon(x, y);
            }
            self.request_redraw();
        }
    }

    /// ⌘-click in the terminal: open the link there. False when there is
    /// none (the click then selects as usual).
    pub(crate) fn term_link_click(&mut self, x: f32, y: f32) -> bool {
        let Some(link) = self.term_link_at(x, y) else { return false };
        self.term_ui.link = None;
        self.term_open(link.target);
        true
    }

    /// Open a link's target.
    pub(crate) fn term_open(&mut self, target: Target) {
        match target {
            Target::Url(url) => {
                let web = url.starts_with("http://") || url.starts_with("https://");
                let panel = web
                    && match self.user_settings.terminal_link_browser.as_str() {
                        "panel" => true,
                        "system" => false,
                        _ => term_links::is_local_url(&url),
                    };
                if panel {
                    self.term_ui.last_opened = Some(format!("panel {url}"));
                    self.open_in_browser_panel(&url);
                } else {
                    self.term_ui.last_opened = Some(format!("system {url}"));
                    crate::open_in_browser(&url);
                }
            }
            Target::File { path, line, col } => {
                self.term_ui.last_opened = Some(format!("file {}:{}:{}", path.display(), line.unwrap_or(0), col.unwrap_or(0)));
                self.record_nav();
                // In the preview tab, like a go-to into another file (`tabs.rs`).
                self.open_preview(path.clone(), true);
                if self.active_file().path == path {
                    if let Some(l) = line {
                        self.goto_line_col(l.saturating_sub(1), col.unwrap_or(1).saturating_sub(1));
                    }
                    // The editor takes the keyboard, as after any jump.
                    self.terminal_focused = false;
                }
            }
        }
        self.request_redraw();
    }

    // ------------------------------------------------------------ drawing

    /// Find matches and the hovered link, onto the frame's snapshot.
    pub(crate) fn term_decorate(&self, snap: &mut Snapshot) {
        let Some(id) = self.term().map(|t| t.id) else { return };
        let f = &self.term_ui.find;
        if f.visible && f.term == id && !f.matches.is_empty() {
            // Only the matches on screen.
            let top = -(snap.display_offset as i32);
            let bottom = top + snap.rows as i32 - 1;
            let first = f.matches.partition_point(|m| m.1 .0 < top);
            for (i, m) in f.matches.iter().enumerate().skip(first) {
                if m.0 .0 > bottom {
                    break;
                }
                snap.mark(m.0, m.1, if i == f.current { MarkKind::Current } else { MarkKind::Match });
            }
        }
        if let Some(l) = self.term_ui.link.as_ref().filter(|l| l.term == id) {
            snap.mark(l.start, l.end, MarkKind::Link);
        }
    }

    // ------------------------------------------------------------ find

    /// ⌘F in the terminal: show the bar (a one-line selection seeds it)
    /// and give it the keyboard.
    pub(crate) fn term_find_open(&mut self) {
        let Some(t) = self.term() else { return };
        let id = t.id;
        if let Some(sel) = t.selection_text().filter(|s| !s.contains('\n') && s.len() < 200) {
            self.term_ui.find.query = sel;
        }
        // One find bar at a time.
        self.find.visible = false;
        let f = &mut self.term_ui.find;
        f.visible = true;
        f.focused = true;
        f.term = id;
        f.field.select_all(&f.query);
        self.terminal_focused = true;
        self.term_find_run(true);
    }

    pub(crate) fn term_find_close(&mut self) {
        let f = &mut self.term_ui.find;
        f.visible = false;
        f.focused = false;
        f.matches.clear();
        f.due = None;
        // Esc hands the keyboard back to the shell.
        self.terminal_focused = true;
        self.request_redraw();
    }

    /// Search the active terminal again. `jump`: a new query — the current
    /// match becomes the last one (nearest the prompt) and is scrolled to.
    pub(crate) fn term_find_run(&mut self, jump: bool) {
        let Some(t) = self.term() else { return };
        let id = t.id;
        let t0 = Instant::now();
        let f = &self.term_ui.find;
        let (matches, error) = if f.query.is_empty() {
            (Vec::new(), false)
        } else {
            match f.pattern() {
                Some(re) => (t.search(&re, MAX_MATCHES), false),
                None => (Vec::new(), true),
            }
        };
        let f = &mut self.term_ui.find;
        let switched = f.term != id;
        f.term = id;
        f.regex_error = error;
        f.matches = matches;
        f.last_ms = t0.elapsed().as_secs_f32() * 1e3;
        f.last_run = Some(Instant::now());
        f.due = None;
        if jump || switched {
            f.current = f.matches.len().saturating_sub(1);
            self.term_find_reveal();
        } else {
            f.current = f.current.min(f.matches.len().saturating_sub(1));
        }
        self.request_redraw();
    }

    /// The query was typed into. A search that took long (a full
    /// scrollback in a slow build) waits for a pause in the typing, so keys
    /// are never held up by one search each.
    fn term_find_edited(&mut self) {
        let f = &mut self.term_ui.find;
        if f.last_ms > SLOW_SEARCH_MS && !f.query.is_empty() {
            f.due = Some(Instant::now() + TYPING_PAUSE);
            f.due_jump = true;
            self.request_redraw();
        } else {
            self.term_find_run(true);
        }
    }

    /// Scroll the terminal to the current match.
    fn term_find_reveal(&self) {
        let f = &self.term_ui.find;
        if let (Some(m), Some(t)) = (f.matches.get(f.current), self.term()) {
            t.reveal_line(m.0 .0);
        }
    }

    /// Next (`1`) or previous (`-1`) match, wrapping.
    pub(crate) fn term_find_step(&mut self, dir: i32) {
        let f = &mut self.term_ui.find;
        let n = f.matches.len();
        if n == 0 {
            return;
        }
        f.current = (f.current as i32 + dir).rem_euclid(n as i32) as usize;
        self.term_find_reveal();
        self.request_redraw();
    }

    /// Keys go to the find bar's field.
    pub(crate) fn term_find_wants_keys(&self) -> bool {
        let f = &self.term_ui.find;
        f.visible && f.focused && self.terminal_visible && self.terminal_focused && self.bottom_tab == BottomTab::Terminal && self.term().is_some()
    }

    pub(crate) fn term_find_key(&mut self, ev: &KeyInput) -> bool {
        // (⌥⌘C, Copy Path elsewhere, toggles case here: a context binding,
        // `terminalFindFocused`, `keymap.rs`.)
        let cmd = commands::lookup(ev, self.modifiers);
        match cmd {
            Some(Command::ToggleFindCase) => return self.term_find_toggle(TermFindHit::Case),
            Some(Command::ToggleFindWholeWord) => return self.term_find_toggle(TermFindHit::Word),
            Some(Command::ToggleFindRegex) => return self.term_find_toggle(TermFindHit::Regex),
            Some(Command::FindNext) => {
                self.term_find_step(1);
                return true;
            }
            Some(Command::FindPrev) => {
                self.term_find_step(-1);
                return true;
            }
            Some(Command::Find) => {
                let f = &mut self.term_ui.find;
                f.field.select_all(&f.query);
                self.request_redraw();
                return true;
            }
            _ => {}
        }
        if let Key::Named(NamedKey::Enter) = ev.logical_key {
            self.term_find_step(if self.modifiers.shift_key() { -1 } else { 1 });
            return true;
        }
        let f = &mut self.term_ui.find;
        match f.field.key(&mut f.query, ev, self.modifiers, false) {
            FieldEvent::Cancel => self.term_find_close(),
            FieldEvent::Edited => self.term_find_edited(),
            FieldEvent::Submit | FieldEvent::Moved => {}
            FieldEvent::Ignored => self.field_fallthrough(ev),
        }
        self.request_redraw();
        true
    }

    pub(crate) fn term_find_toggle(&mut self, which: TermFindHit) -> bool {
        let f = &mut self.term_ui.find;
        match which {
            TermFindHit::Case => f.case_sensitive = !f.case_sensitive,
            TermFindHit::Word => f.whole_word = !f.whole_word,
            TermFindHit::Regex => f.regex = !f.regex,
            _ => return false,
        }
        self.term_find_run(true);
        true
    }

    pub(crate) fn term_find_click(&mut self, hit: TermFindHit) {
        match hit {
            TermFindHit::Field => {
                self.term_ui.find.focused = true;
                self.terminal_focused = true;
                self.chat.focused = false;
            }
            TermFindHit::Case | TermFindHit::Word | TermFindHit::Regex => {
                self.term_find_toggle(hit);
            }
            TermFindHit::Prev => self.term_find_step(-1),
            TermFindHit::Next => self.term_find_step(1),
            TermFindHit::Close => self.term_find_close(),
        }
        self.request_redraw();
    }

    /// New output in a terminal (`UserEvent::TerminalChanged`): the hovered
    /// link may have moved, the matches are refreshed soon.
    pub(crate) fn term_on_output(&mut self) {
        if self.term_ui.link.is_some() {
            self.term_link_update();
        }
        let f = &mut self.term_ui.find;
        if f.visible && f.due.is_none() {
            let next = f.last_run.map_or(Instant::now(), |t| t + REFRESH_EVERY);
            f.due = Some(next.max(Instant::now() + Duration::from_millis(30)));
        }
    }

    /// `about_to_wait`: refresh the matches when due; the next wake-up.
    pub(crate) fn term_tick(&mut self, now: Instant) -> Option<Instant> {
        match self.term_ui.find.due {
            Some(d) if now >= d => {
                self.term_ui.find.due = None;
                let jump = std::mem::take(&mut self.term_ui.find.due_jump);
                if self.term_ui.find.visible {
                    self.term_find_run(jump);
                }
                None
            }
            other => other,
        }
    }

    // ------------------------------------------------------------ tests

    /// `STATE term…` lines for `dump`.
    pub(crate) fn term_state_lines(&self) -> Vec<String> {
        let mut out = Vec::new();
        let f = &self.term_ui.find;
        if f.visible {
            let cur = f.matches.get(f.current).map(|m| format!("{}:{}", m.0 .0, m.0 .1));
            out.push(format!(
                "STATE termfind: visible=true focused={} query={:?} matches={} current={} at={} label={:?} case={} word={} regex={} error={} ms={:.1}",
                f.focused,
                f.query,
                f.matches.len(),
                f.current,
                cur.unwrap_or_default(),
                f.count_label(),
                f.case_sensitive,
                f.whole_word,
                f.regex,
                f.regex_error,
                f.last_ms
            ));
        }
        let link = self.term_ui.link.as_ref().map(|l| format!("{:?} {}:{}-{}:{}", l.target, l.start.0, l.start.1, l.end.0, l.end.1));
        let cwd = self.term().map(|t| t.cwd().display().to_string());
        out.push(format!("STATE termlink: hover={link:?} last_opened={:?} cwd={cwd:?} activated={:?}", self.term_ui.last_opened, self.term_ui.activated));
        out
    }

    /// Script hooks (`cmd term:…`): `term:hover:X:Y` moves the pointer to
    /// `(X, Y)` with ⌘ held (and leaves ⌘ held for a `shot`);
    /// `term:mods:none` releases it; `term:links` prints every link on screen;
    /// `term:print:TEXT` writes TEXT (`\n` = newline) to the shell.
    pub(crate) fn term_test_hook(&mut self, rest: &str) {
        let (verb, arg) = rest.split_once(':').unwrap_or((rest, ""));
        match verb {
            "hover" => {
                let mut it = arg.split(':').filter_map(|v| v.trim().parse::<f32>().ok());
                if let (Some(x), Some(y)) = (it.next(), it.next()) {
                    self.modifiers = winit::keyboard::ModifiersState::SUPER;
                    self.on_cursor_moved(x, y);
                }
            }
            "hovertext" | "clicktext" => {
                // `term:hovertext:TEXT` / `term:clicktext:TEXT`: ⌘-hover or
                // ⌘-click (through the normal mouse path) the second
                // character of the first TEXT on screen.
                let at = self.term().and_then(|t| {
                    let snap = t.snapshot();
                    (0..snap.rows).find_map(|r| {
                        let line: String = (0..snap.cols).map(|c| snap.cell(r, c).ch).collect();
                        line.find(arg).map(|b| (r, (line[..b].chars().count() + 1) as u16))
                    })
                });
                let Some((r, c)) = at else {
                    eprintln!("SCRIPT ! {arg:?} is not on the terminal's screen");
                    return;
                };
                let Some((x, y)) = self.renderer.as_ref().and_then(|rd| rd.terminal_cell_center(r, c)) else { return };
                self.modifiers = winit::keyboard::ModifiersState::SUPER;
                self.on_cursor_moved(x, y);
                if verb == "clicktext" {
                    self.modifiers = winit::keyboard::ModifiersState::SUPER;
                    self.on_cursor_moved(x, y);
                    self.on_mouse_input(winit::event::ElementState::Pressed, winit::event::MouseButton::Left);
                    self.on_mouse_input(winit::event::ElementState::Released, winit::event::MouseButton::Left);
                    self.modifiers = winit::keyboard::ModifiersState::empty();
                    self.term_link_update();
                }
            }
            "mods" => {
                self.modifiers = winit::keyboard::ModifiersState::empty();
                self.term_link_update();
            }
            "links" => {
                let Some(t) = self.term() else { return };
                let (rows, cols) = t.size();
                let mut seen: Vec<(i32, u16)> = Vec::new();
                for r in 0..rows {
                    for c in 0..cols {
                        if let Some(l) = link_in(t, r, c, &self.workspace_root) {
                            if !seen.contains(&l.start) {
                                seen.push(l.start);
                                eprintln!("TERMLINK row={r} col={c} {:?}", l.target);
                            }
                        }
                    }
                }
            }
            "drop" => {
                // `term:drop:PATH`: what a file dropped over the terminal does.
                let ok = self.term_drop(std::path::Path::new(arg));
                eprintln!("TERMDROP {arg} -> {}", if ok { "typed in the terminal" } else { "not over the terminal" });
            }
            "print" => {
                if let Some(t) = self.term() {
                    t.write_input(arg.replace("\\n", "\n").as_bytes());
                }
            }
            "find" => {
                // `term:find:QUERY`
                self.term_find_open();
                self.term_ui.find.query = arg.to_string();
                self.term_find_run(true);
            }
            _ => eprintln!("SCRIPT ! unknown term hook {rest:?}"),
        }
        self.request_redraw();
    }
}

/// The link at viewport cell `(row, col)` of `t`: an OSC 8 hyperlink, a
/// URL, or a path naming a file that exists.
fn link_in(t: &TerminalSession, row: u16, col: u16, root: &std::path::Path) -> Option<LinkHover> {
    let at = t.line_at(row, col)?;
    let gl = &at.line;
    let cwd = t.cwd();
    if let Some(Some(uri)) = gl.links.get(at.idx) {
        let (mut s, mut e) = (at.idx, at.idx + 1);
        while s > 0 && gl.links[s - 1].as_deref() == Some(uri.as_str()) {
            s -= 1;
        }
        while e < gl.links.len() && gl.links[e].as_deref() == Some(uri.as_str()) {
            e += 1;
        }
        let target = term_links::resolve(&Candidate::Url(uri.clone()), &cwd, root)?;
        return Some(LinkHover { term: t.id, start: gl.pos[s], end: gl.pos[e - 1], target });
    }
    let found = term_links::candidate_at(&gl.text, at.idx)?;
    let target = term_links::resolve(&found.what, &cwd, root)?;
    Some(LinkHover { term: t.id, start: gl.pos[found.start], end: gl.pos[found.end - 1], target })
}

impl App {
    /// How a new terminal starts its shell (`term_shell.rs`).
    pub(crate) fn term_launch(&mut self) -> crate::term_shell::Launch {
        let s = &self.user_settings;
        let l = crate::term_shell::launch(&s.terminal_shell, &[], &self.workspace_root, s.terminal_activate_env, &crate::settings::config_dir());
        self.term_ui.activated = l.activated.clone();
        l
    }
}

/// Bytes for the shell-friendly keys: ⌘← / ⌘→ to the start / end of the
/// line (readline's ⌃A / ⌃E), ⌘⌫ deletes to the start of the line (⌃U),
/// and with `option_as_meta` ⌥+key sends ESC and the key (Meta), instead of
/// the character macOS would type (⌥F → ESC f rather than ƒ).
pub fn shell_key_bytes(ev: &KeyInput, mods: winit::keyboard::ModifiersState, option_as_meta: bool) -> Option<Vec<u8>> {
    let (cmd, alt, ctrl, shift) = (mods.super_key(), mods.alt_key(), mods.control_key(), mods.shift_key());
    if cmd && !alt && !ctrl && !shift {
        return match ev.logical_key {
            Key::Named(NamedKey::ArrowLeft) => Some(vec![0x01]),
            Key::Named(NamedKey::ArrowRight) => Some(vec![0x05]),
            Key::Named(NamedKey::Backspace) => Some(vec![0x15]),
            _ => None,
        };
    }
    if option_as_meta && alt && !cmd && !ctrl {
        if let Key::Character(base) = &ev.base {
            let c = base.chars().next()?;
            let c = if shift { c.to_ascii_uppercase() } else { c };
            if c.is_ascii_graphic() {
                return Some(vec![0x1b, c as u8]);
            }
        }
    }
    None
}

/// ⌃ + a letter (or ⌃-, ⌃[, ⌃], ⌃\, ⌃/, ⌃Space, ⌃⌫) with no other
/// modifier: in a focused terminal it is the shell's key (⌃R history
/// search, ⌃K kill, ⌃L clear, ⌃T transpose, ⌃J newline, ⌃G abort…), never
/// the editor command bound to it. ⌃` and ⌃Tab stay the app's.
pub fn ctrl_key_for_shell(ev: &KeyInput, mods: winit::keyboard::ModifiersState) -> bool {
    if !mods.control_key() || mods.super_key() || mods.alt_key() || mods.shift_key() {
        return false;
    }
    match &ev.base {
        Key::Character(s) => s.chars().next().is_some_and(|c| c.is_ascii_alphabetic() || "-[]\\/@^_".contains(c)),
        Key::Named(NamedKey::Space | NamedKey::Backspace) => true,
        _ => false,
    }
}

impl App {
    /// The terminal's shell-friendly keys (`shell_key_bytes`), before the
    /// app's own shortcuts see them.
    pub(crate) fn term_shell_key(&mut self, ev: &KeyInput) -> bool {
        if ev.state != winit::event::ElementState::Pressed {
            return false;
        }
        let Some(bytes) = shell_key_bytes(ev, self.modifiers, self.user_settings.terminal_option_as_meta) else { return false };
        if let Some(t) = self.term() {
            t.clear_selection();
            t.write_input(&bytes);
        }
        self.request_redraw();
        true
    }

    /// A file dropped from Finder (or the explorer) over the terminal: its
    /// path, quoted for the shell, is typed at the prompt.
    pub(crate) fn term_drop(&mut self, path: &std::path::Path) -> bool {
        let over = self.terminal_visible
            && self.bottom_tab == BottomTab::Terminal
            && match self.mouse_pos {
                Some((x, y)) => self.is_in_terminal_panel(x, y),
                None => self.terminal_focused,
            };
        let Some(t) = self.term().filter(|_| over) else { return false };
        t.paste(&format!("{} ", crate::tools::shell_quote(&path.to_string_lossy())));
        self.terminal_focused = true;
        self.request_redraw();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use winit::keyboard::{ModifiersState, SmolStr};

    fn key(k: Key, base: Key) -> KeyInput {
        KeyInput { logical_key: k, text: None, state: winit::event::ElementState::Pressed, base }
    }

    #[test]
    fn shell_friendly_keys() {
        let named = |n| key(Key::Named(n), Key::Named(n));
        assert_eq!(shell_key_bytes(&named(NamedKey::ArrowLeft), ModifiersState::SUPER, false), Some(vec![1]));
        assert_eq!(shell_key_bytes(&named(NamedKey::ArrowRight), ModifiersState::SUPER, false), Some(vec![5]));
        assert_eq!(shell_key_bytes(&named(NamedKey::Backspace), ModifiersState::SUPER, false), Some(vec![0x15]));
        assert_eq!(shell_key_bytes(&named(NamedKey::ArrowLeft), ModifiersState::empty(), false), None);
        // ⌥F types ƒ unless Option is Meta.
        let f = key(Key::Character(SmolStr::new("ƒ")), Key::Character(SmolStr::new("f")));
        assert_eq!(shell_key_bytes(&f, ModifiersState::ALT, false), None);
        assert_eq!(shell_key_bytes(&f, ModifiersState::ALT, true), Some(vec![0x1b, b'f']));
        assert_eq!(shell_key_bytes(&f, ModifiersState::ALT | ModifiersState::SHIFT, true), Some(vec![0x1b, b'F']));
        // ⌘C stays a shortcut.
        let c = key(Key::Character(SmolStr::new("c")), Key::Character(SmolStr::new("c")));
        assert_eq!(shell_key_bytes(&c, ModifiersState::SUPER, true), None);
    }

    #[test]
    fn control_letters_belong_to_the_shell() {
        let ch = |s: &str| key(Key::Character(SmolStr::new(s)), Key::Character(SmolStr::new(s)));
        for c in ["r", "k", "l", "t", "j", "g", "-"] {
            assert!(ctrl_key_for_shell(&ch(c), ModifiersState::CONTROL), "⌃{c}");
        }
        // ⌃` toggles the panel; ⌃⇧T, ⌘K, ⌃⌥K are not plain control keys.
        assert!(!ctrl_key_for_shell(&ch("`"), ModifiersState::CONTROL));
        assert!(!ctrl_key_for_shell(&ch("t"), ModifiersState::CONTROL | ModifiersState::SHIFT));
        assert!(!ctrl_key_for_shell(&ch("k"), ModifiersState::SUPER));
        assert!(!ctrl_key_for_shell(&ch("k"), ModifiersState::CONTROL | ModifiersState::ALT));
        let tab = key(Key::Named(NamedKey::Tab), Key::Named(NamedKey::Tab));
        assert!(!ctrl_key_for_shell(&tab, ModifiersState::CONTROL), "⌃Tab cycles terminals");
    }

    #[test]
    fn find_options_build_the_pattern() {
        let mut f = TermFind { query: "a.b".into(), ..Default::default() };
        assert!(f.pattern().unwrap().is_match("xA.Bx"));
        assert!(!f.pattern().unwrap().is_match("axb"), "not a regex");
        f.case_sensitive = true;
        assert!(!f.pattern().unwrap().is_match("A.B"));
        f.regex = true;
        assert!(f.pattern().unwrap().is_match("axb"));
        f.whole_word = true;
        assert!(!f.pattern().unwrap().is_match("zaxb"));
        f.query = "(".into();
        assert!(f.pattern().is_none());
        f.query = "x".into();
        f.matches = vec![((0, 0), (0, 0)); 3];
        f.current = 1;
        assert_eq!(f.count_label(), "2 of 3");
    }
}
