//! Integrated terminal: a shell on a PTY, emulated by `alacritty_terminal`.
//!
//! `portable-pty` owns the PTY and the child shell; a reader thread feeds its
//! output through the VTE parser into an alacritty `Term`, which does the
//! real terminal emulation — scrollback, alternate screen, scroll regions,
//! 256/true colour, reflow on resize, selection. The renderer never touches
//! the `Term`: it gets a `Snapshot` of the visible grid each frame.

use std::io::{Read, Write};
use std::sync::Arc;

use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::{Config, TermMode};
use alacritty_terminal::vte::ansi::{Color as AnsiColor, CursorShape, NamedColor, Processor, Rgb};
use alacritty_terminal::Term;
use anyhow::{Context, Result};
use parking_lot::Mutex;
use portable_pty::{native_pty_system, CommandBuilder, MasterPty, PtySize};
use winit::event_loop::EventLoopProxy;

use crate::UserEvent;

/// Size a terminal starts at; it is resized to fit its panel on the first
/// frame.
pub const DEFAULT_TERM_ROWS: u16 = 16;
pub const DEFAULT_TERM_COLS: u16 = 100;
/// Lines of history kept above the screen.
const SCROLLBACK_LINES: usize = 10_000;

/// A cell colour, left symbolic so the renderer can resolve it against the
/// active theme.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum Color {
    /// The terminal's default foreground.
    Fg,
    /// The terminal's default background (nothing to paint).
    Bg,
    /// 256-colour palette entry (0–15 are the ANSI colours).
    Indexed(u8),
    Rgb(u8, u8, u8),
}

/// Cell attribute bits (`Cell::attrs`).
pub mod attr {
    pub const BOLD: u8 = 1;
    pub const ITALIC: u8 = 1 << 1;
    pub const UNDERLINE: u8 = 1 << 2;
    pub const DIM: u8 = 1 << 3;
    pub const STRIKE: u8 = 1 << 4;
    /// Inside the mouse selection.
    pub const SELECTED: u8 = 1 << 5;
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub struct Cell {
    pub ch: char,
    pub fg: Color,
    pub bg: Color,
    pub attrs: u8,
}

impl Default for Cell {
    fn default() -> Self {
        Cell { ch: ' ', fg: Color::Fg, bg: Color::Bg, attrs: 0 }
    }
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum CursorKind {
    Block,
    Beam,
    Underline,
}

/// The visible part of the terminal at one instant.
pub struct Snapshot {
    pub cols: u16,
    pub rows: u16,
    pub cells: Vec<Cell>,
    /// `(row, col, shape)` when the cursor is shown and on screen.
    pub cursor: Option<(u16, u16, CursorKind)>,
    /// Lines the view is scrolled back from the live screen.
    pub display_offset: usize,
    /// Lines of scrollback available.
    pub history: usize,
    /// Find matches and the ⌘-hovered link, drawn over the cells
    /// (filled in by the app after the snapshot is taken).
    pub marks: Vec<Mark>,
}

/// What a `Mark` shows.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum MarkKind {
    /// A find match.
    Match,
    /// The find match Enter / ↓ moved to.
    Current,
    /// The link under the pointer while ⌘ is held: underlined.
    Link,
}

/// Cells `c0..c1` of viewport row `row`.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub struct Mark {
    pub row: u16,
    pub c0: u16,
    pub c1: u16,
    pub kind: MarkKind,
}

impl Snapshot {
    pub fn cell(&self, row: u16, col: u16) -> Cell {
        let idx = row as usize * self.cols as usize + col as usize;
        self.cells.get(idx).copied().unwrap_or_default()
    }

    /// Mark the grid cells `start..=end` (grid points: line, column; lines
    /// above the screen are negative) where they are on screen.
    pub fn mark(&mut self, start: (i32, u16), end: (i32, u16), kind: MarkKind) {
        let off = self.display_offset as i32;
        for line in start.0..=end.0 {
            let row = line + off;
            if row < 0 || row >= self.rows as i32 {
                continue;
            }
            let c0 = if line == start.0 { start.1 } else { 0 };
            let c1 = if line == end.0 { end.1.saturating_add(1) } else { self.cols };
            if c1 > c0 {
                self.marks.push(Mark { row: row as u16, c0, c1: c1.min(self.cols), kind });
            }
        }
    }
}

/// One logical line of the grid: rows joined where the terminal wrapped a
/// long line.
#[derive(Clone, Debug, Default)]
pub struct GridLine {
    pub text: String,
    /// Grid point `(line, column)` of each char of `text`.
    pub pos: Vec<(i32, u16)>,
    /// The OSC 8 hyperlink of each char, when asked for.
    pub links: Vec<Option<String>>,
}

/// The logical line under a viewport cell, and which char the cell is.
pub struct LineAt {
    pub line: GridLine,
    pub idx: usize,
}

/// How a click-drag selects.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum SelectKind {
    /// Character by character.
    Simple,
    /// Whole words (double click).
    Word,
    /// Whole lines (triple click).
    Line,
}

struct TermSize {
    rows: usize,
    cols: usize,
}

impl Dimensions for TermSize {
    fn total_lines(&self) -> usize {
        self.rows
    }
    fn screen_lines(&self) -> usize {
        self.rows
    }
    fn columns(&self) -> usize {
        self.cols
    }
}

type PtyWriter = Arc<Mutex<Box<dyn Write + Send>>>;

/// Receives the emulator's side effects: replies the program asked for
/// (cursor position, colours, window size), clipboard writes, wake-ups.
#[derive(Clone)]
struct Listener {
    writer: PtyWriter,
    proxy: EventLoopProxy<UserEvent>,
    /// `(rows, cols)`, for size queries.
    size: Arc<Mutex<(u16, u16)>>,
    /// Window title the program set (OSC 0/2), shown on the terminal's tab.
    title: Arc<Mutex<Option<String>>>,
}

impl Listener {
    fn reply(&self, text: &str) {
        let mut w = self.writer.lock();
        let _ = w.write_all(text.as_bytes());
        let _ = w.flush();
    }
}

impl EventListener for Listener {
    fn send_event(&self, event: Event) {
        match event {
            Event::PtyWrite(text) => self.reply(&text),
            Event::ColorRequest(index, format) => {
                let c = default_rgb(index);
                self.reply(&format(c));
            }
            Event::TextAreaSizeRequest(format) => {
                let (rows, cols) = *self.size.lock();
                self.reply(&format(WindowSize { num_lines: rows, num_cols: cols, cell_width: 8, cell_height: 16 }));
            }
            Event::ClipboardStore(_, text) => {
                if let Ok(mut clip) = crate::clip::Clipboard::new() {
                    let _ = clip.set_text(text);
                }
            }
            Event::Title(t) => {
                let t = t.trim();
                *self.title.lock() = (!t.is_empty()).then(|| t.to_string());
                let _ = self.proxy.send_event(UserEvent::TerminalChanged);
            }
            Event::ResetTitle => {
                *self.title.lock() = None;
                let _ = self.proxy.send_event(UserEvent::TerminalChanged);
            }
            Event::Wakeup | Event::MouseCursorDirty | Event::CursorBlinkingChange => {
                let _ = self.proxy.send_event(UserEvent::TerminalChanged);
            }
            // Reading the clipboard on a program's request is declined.
            Event::ClipboardLoad(..) | Event::Bell | Event::Exit | Event::ChildExit(_) => {}
        }
    }
}

pub struct TerminalSession {
    /// Stable id (tabs come and go; events name the session by it).
    pub id: u32,
    term: Arc<Mutex<Term<Listener>>>,
    writer: PtyWriter,
    /// Master PTY. Held to keep the PTY alive; resized via `resize`.
    master: Box<dyn MasterPty + Send>,
    /// The shell; killed when the session is dropped (tab closed).
    child: Box<dyn portable_pty::Child + Send + Sync>,
    size: Arc<Mutex<(u16, u16)>>,
    /// Where the current mouse selection began (grid point).
    select_anchor: Mutex<Option<Point>>,
    title: Arc<Mutex<Option<String>>>,
    /// Shell name for the tab when the program sets no title (`zsh`).
    shell_name: String,
    /// The directory the shell last reported with OSC 7.
    osc7_cwd: Arc<Mutex<Option<std::path::PathBuf>>>,
    /// The directory the shell started in.
    start_cwd: std::path::PathBuf,
}

impl Drop for TerminalSession {
    fn drop(&mut self) {
        let _ = self.child.kill();
    }
}

impl TerminalSession {
    /// Start `launch` (the shell, its arguments and the Python environment
    /// to activate, `term_shell.rs`) in `cwd`.
    pub fn spawn(proxy: EventLoopProxy<UserEvent>, id: u32, rows: u16, cols: u16, cwd: std::path::PathBuf, launch: crate::term_shell::Launch) -> Result<Self> {
        let (rows, cols) = (rows.max(2), cols.max(2));
        let pty_system = native_pty_system();
        let pair = pty_system.openpty(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 }).context("openpty")?;

        let shell = launch.program.clone();
        let mut cmd = CommandBuilder::new(&shell);
        cmd.args(&launch.args);
        cmd.cwd(&cwd);
        // Inherit the environment (PATH, HOME, …), then say what we are.
        for (k, v) in std::env::vars_os() {
            cmd.env(k, v);
        }
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");
        cmd.env("TERM_PROGRAM", "ide2");
        // The Timeline learns each command and its exit status from marks
        // the shell prints (zsh: a small startup shim).
        crate::timeline::shell_env(&mut cmd, &shell, launch.zsh_activate.as_deref());
        for (k, v) in &launch.env {
            cmd.env(k, v);
        }

        let child = pair.slave.spawn_command(cmd).context("spawn shell")?;
        // Drop the slave handle now that the child holds it.
        drop(pair.slave);

        let mut reader = pair.master.try_clone_reader().context("clone pty reader")?;
        let writer: PtyWriter = Arc::new(Mutex::new(pair.master.take_writer().context("take pty writer")?));
        let master = pair.master;

        let size = Arc::new(Mutex::new((rows, cols)));
        let title = Arc::new(Mutex::new(None));
        let listener = Listener { writer: writer.clone(), proxy: proxy.clone(), size: size.clone(), title: title.clone() };
        let config = Config { scrolling_history: SCROLLBACK_LINES, ..Config::default() };
        let term = Arc::new(Mutex::new(Term::new(config, &TermSize { rows: rows as usize, cols: cols as usize }, listener)));

        // Reader thread: PTY bytes → emulator → wake the UI.
        let term_for_reader = term.clone();
        let osc7_cwd = Arc::new(Mutex::new(None));
        let cwd_for_reader = osc7_cwd.clone();
        std::thread::Builder::new()
            .name("ide2-pty-reader".into())
            .spawn(move || {
                let mut parser: Processor = Processor::new();
                let mut marks = crate::timeline::ShellMarks::default();
                let mut osc7 = Osc7::default();
                let mut buf = [0u8; 16 * 1024];
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            for mark in marks.feed(&buf[..n]) {
                                let _ = proxy.send_event(UserEvent::Timeline(crate::timeline::TlEvent::Shell { term: id, mark }));
                            }
                            if let Some(dir) = osc7.feed(&buf[..n]) {
                                *cwd_for_reader.lock() = Some(dir);
                            }
                            parser.advance(&mut *term_for_reader.lock(), &buf[..n]);
                            let _ = proxy.send_event(UserEvent::TerminalChanged);
                        }
                        Err(e) => {
                            tracing::debug!("pty read ended: {e}");
                            break;
                        }
                    }
                }
                // The shell exited (`exit`, ⌃D): its tab closes.
                let _ = proxy.send_event(UserEvent::TerminalExited { id });
            })
            .context("spawn pty reader thread")?;

        let shell_name = std::path::Path::new(&shell).file_name().and_then(|n| n.to_str()).unwrap_or("shell").to_string();
        Ok(Self { id, term, writer, master, child, size, select_anchor: Mutex::new(None), title, shell_name, osc7_cwd, start_cwd: cwd })
    }

    /// What the tab shows: the program's title, else the shell's name.
    /// The shell's process id (Resource Meter: what runs in this terminal).
    pub fn pid(&self) -> Option<u32> {
        self.child.process_id()
    }

    pub fn label(&self) -> String {
        match self.title.lock().as_ref() {
            Some(t) => t.clone(),
            None => self.shell_name.clone(),
        }
    }

    /// Bytes from key input → PTY stdin. Typing jumps back to the live
    /// screen, like every terminal.
    pub fn write_input(&self, data: &[u8]) {
        self.term.lock().scroll_display(Scroll::Bottom);
        let mut w = self.writer.lock();
        if let Err(e) = w.write_all(data) {
            tracing::warn!("pty write: {e}");
        }
        let _ = w.flush();
    }

    /// Paste text, bracketed when the program asked for that (so a pasted
    /// newline doesn't run a half-typed command).
    pub fn paste(&self, text: &str) {
        let bracketed = self.term.lock().mode().contains(TermMode::BRACKETED_PASTE);
        if bracketed {
            // The end marker inside the payload would let it break out.
            let clean = text.replace("\x1b[201~", "");
            self.write_input(format!("\x1b[200~{clean}\x1b[201~").as_bytes());
        } else {
            // Terminals send CR for a newline.
            self.write_input(text.replace("\r\n", "\r").replace('\n', "\r").as_bytes());
        }
    }

    /// The program asked for application cursor keys (`ESC O A` arrows).
    pub fn app_cursor(&self) -> bool {
        self.term.lock().mode().contains(TermMode::APP_CURSOR)
    }

    /// Whether a command is running (the terminal's foreground process
    /// group is not the shell's); `None` when that can't be told.
    pub fn command_running(&self) -> Option<bool> {
        let leader = self.master.process_group_leader()?;
        let shell = self.child.process_id()? as i32;
        Some(leader != shell)
    }

    /// A full-screen program (vim, less, htop) owns the screen.
    pub fn alt_screen(&self) -> bool {
        self.term.lock().mode().contains(TermMode::ALT_SCREEN)
    }

    pub fn size(&self) -> (u16, u16) {
        *self.size.lock()
    }

    /// Resize to `rows` × `cols` cells. Content reflows; the shell is told.
    pub fn resize(&self, rows: u16, cols: u16) {
        let (rows, cols) = (rows.max(2), cols.max(2));
        {
            let mut size = self.size.lock();
            if *size == (rows, cols) {
                return;
            }
            *size = (rows, cols);
        }
        self.term.lock().resize(TermSize { rows: rows as usize, cols: cols as usize });
        let _ = self.master.resize(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 });
    }

    /// Scroll the view through history: positive = back (older output).
    pub fn scroll(&self, lines: i32) {
        self.term.lock().scroll_display(Scroll::Delta(lines));
    }

    /// Start a mouse selection at a viewport cell.
    pub fn select_start(&self, row: u16, col: u16, kind: SelectKind) {
        let mut term = self.term.lock();
        let point = viewport_point(&term, row, col);
        let ty = match kind {
            SelectKind::Simple => SelectionType::Simple,
            SelectKind::Word => SelectionType::Semantic,
            SelectKind::Line => SelectionType::Lines,
        };
        term.selection = Some(Selection::new(ty, point, Side::Left));
        *self.select_anchor.lock() = Some(point);
    }

    /// Extend the selection to a viewport cell (mouse drag).
    pub fn select_update(&self, row: u16, col: u16) {
        let mut term = self.term.lock();
        let point = viewport_point(&term, row, col);
        let anchor = *self.select_anchor.lock();
        // Dragging right includes the cell under the pointer; dragging left
        // stops before it.
        let side = if anchor.is_some_and(|a| point < a) { Side::Left } else { Side::Right };
        if let Some(sel) = term.selection.as_mut() {
            sel.update(point, side);
        }
    }

    pub fn clear_selection(&self) {
        self.term.lock().selection = None;
        *self.select_anchor.lock() = None;
    }

    /// The selected text, if there is a non-empty selection.
    pub fn selection_text(&self) -> Option<String> {
        self.term.lock().selection_to_string().filter(|s| !s.is_empty())
    }

    /// The last `n` lines of output (scrollback included), as text.
    pub fn recent_lines(&self, n: usize) -> Vec<String> {
        use alacritty_terminal::grid::Dimensions;
        use alacritty_terminal::index::{Column, Line};
        let term = self.term.lock();
        let grid = term.grid();
        let bottom = grid.bottommost_line().0;
        let top = grid.topmost_line().0.max(bottom - n as i32 + 1);
        let cols = grid.columns();
        let mut out = Vec::with_capacity(n);
        for l in top..=bottom {
            let row = &grid[Line(l)];
            let s: String = (0..cols).map(|c| row[Column(c)].c).collect();
            out.push(s.trim_end().to_string());
        }
        out
    }

    pub fn snapshot(&self) -> Snapshot {
        let term = self.term.lock();
        let content = term.renderable_content();
        let rows = term.screen_lines();
        let cols = term.columns();
        let offset = content.display_offset as i32;
        let mut cells = vec![Cell::default(); rows * cols];
        for indexed in content.display_iter {
            let row = indexed.point.line.0 + offset;
            let col = indexed.point.column.0;
            if row < 0 || row as usize >= rows || col >= cols {
                continue;
            }
            let c = indexed.cell;
            let flags = c.flags;
            // The second half of a wide character: its glyph was drawn from
            // the cell before.
            if flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
                continue;
            }
            let mut attrs = 0u8;
            let mut fg = resolve_color(c.fg, content.colors, true, &mut attrs);
            let mut bg = resolve_color(c.bg, content.colors, false, &mut attrs);
            if flags.contains(Flags::INVERSE) {
                std::mem::swap(&mut fg, &mut bg);
            }
            if flags.contains(Flags::BOLD) {
                attrs |= attr::BOLD;
            }
            if flags.contains(Flags::ITALIC) {
                attrs |= attr::ITALIC;
            }
            if flags.intersects(Flags::ALL_UNDERLINES) {
                attrs |= attr::UNDERLINE;
            }
            if flags.contains(Flags::DIM) {
                attrs |= attr::DIM;
            }
            if flags.contains(Flags::STRIKEOUT) {
                attrs |= attr::STRIKE;
            }
            if content.selection.is_some_and(|s| s.contains(indexed.point)) {
                attrs |= attr::SELECTED;
            }
            let ch = if flags.contains(Flags::HIDDEN) || c.c == '\0' { ' ' } else { c.c };
            cells[row as usize * cols + col] = Cell { ch, fg, bg, attrs };
        }
        let cursor = {
            let p = content.cursor.point;
            let row = p.line.0 + offset;
            let kind = match content.cursor.shape {
                CursorShape::Hidden => None,
                CursorShape::Beam => Some(CursorKind::Beam),
                CursorShape::Underline => Some(CursorKind::Underline),
                CursorShape::Block | CursorShape::HollowBlock => Some(CursorKind::Block),
            };
            match kind {
                Some(k) if row >= 0 && (row as usize) < rows && p.column.0 < cols => Some((row as u16, p.column.0 as u16, k)),
                _ => None,
            }
        };
        Snapshot {
            cols: cols as u16,
            rows: rows as u16,
            cells,
            cursor,
            display_offset: content.display_offset,
            history: term.grid().history_size(),
            marks: Vec::new(),
        }
    }

    /// The terminal's working directory: what the shell last reported
    /// (OSC 7), else the directory of the program in the foreground (or the
    /// shell), else where it started.
    pub fn cwd(&self) -> std::path::PathBuf {
        if let Some(d) = self.osc7_cwd.lock().clone() {
            return d;
        }
        let pid = self.master.process_group_leader().or_else(|| self.child.process_id().map(|p| p as i32));
        pid.and_then(process_cwd).unwrap_or_else(|| self.start_cwd.clone())
    }

    /// The logical line under viewport cell `(row, col)`, with hyperlinks.
    pub fn line_at(&self, row: u16, col: u16) -> Option<LineAt> {
        let term = self.term.lock();
        if row as usize >= term.screen_lines() || col as usize >= term.columns() {
            return None;
        }
        let point = viewport_point(&term, row, col);
        let line = logical_line(&*term, point.line.0, true);
        // The char at the cell, or the wide char whose second half it is.
        let idx = line.pos.iter().rposition(|&(l, c)| l == point.line.0 && c as usize <= point.column.0)?;
        Some(LineAt { line, idx })
    }

    /// Every match of `re` in the scrollback and on screen, as inclusive
    /// grid ranges, top to bottom (at most `limit`).
    pub fn search(&self, re: &regex::Regex, limit: usize) -> Vec<((i32, u16), (i32, u16))> {
        let term = self.term.lock();
        search_grid(&*term, re, limit)
    }

    /// Scroll the view so grid line `line` is on screen (a third of the
    /// way down when it has to move).
    pub fn reveal_line(&self, line: i32) {
        let mut term = self.term.lock();
        let rows = term.screen_lines() as i32;
        let off = term.grid().display_offset() as i32;
        let row = line + off;
        if row >= 0 && row < rows {
            return;
        }
        let history = term.grid().history_size() as i32;
        let want = (rows / 3 - line).clamp(0, history);
        term.scroll_display(Scroll::Delta(want - off));
    }
}

/// Whether grid line `line` continues on the next one (the terminal
/// wrapped it).
fn wraps<T>(term: &Term<T>, line: i32) -> bool {
    let cols = term.columns();
    cols > 0 && term.grid()[Line(line)][Column(cols - 1)].flags.contains(Flags::WRAPLINE)
}

/// Append grid line `line` to `out`.
fn push_row<T>(term: &Term<T>, line: i32, out: &mut GridLine, links: bool) {
    let row = &term.grid()[Line(line)];
    let cols = term.columns();
    // Trailing blanks of the last row are not part of the text.
    let mut end = cols;
    if !wraps(term, line) {
        while end > 0 && matches!(row[Column(end - 1)].c, ' ' | '\0') && row[Column(end - 1)].hyperlink().is_none() {
            end -= 1;
        }
    }
    for c in 0..end {
        let cell = &row[Column(c)];
        if cell.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
            continue;
        }
        out.text.push(if cell.c == '\0' { ' ' } else { cell.c });
        out.pos.push((line, c as u16));
        if links {
            out.links.push(cell.hyperlink().map(|h| h.uri().to_string()));
        }
    }
}

/// The logical line holding grid line `line` (at most 64 rows of it).
fn logical_line<T>(term: &Term<T>, line: i32, links: bool) -> GridLine {
    let top = term.grid().topmost_line().0;
    let bottom = term.grid().bottommost_line().0;
    let mut first = line;
    while first > top && line - first < 64 && wraps(term, first - 1) {
        first -= 1;
    }
    let mut last = line;
    while last < bottom && last - first < 64 && wraps(term, last) {
        last += 1;
    }
    let mut out = GridLine::default();
    for l in first..=last {
        push_row(term, l, &mut out, links);
    }
    out
}

fn search_grid<T>(term: &Term<T>, re: &regex::Regex, limit: usize) -> Vec<((i32, u16), (i32, u16))> {
    // From the newest line up: past `limit` matches it is the oldest
    // output that goes unsearched, never what is next to the prompt.
    let top = term.grid().topmost_line().0;
    let mut out = Vec::new();
    let mut last = term.grid().bottommost_line().0;
    let mut gl = GridLine::default();
    let mut in_line = Vec::new();
    while last >= top && out.len() < limit {
        let mut first = last;
        while first > top && wraps(term, first - 1) {
            first -= 1;
        }
        gl.text.clear();
        gl.pos.clear();
        for l in first..=last {
            push_row(term, l, &mut gl, false);
        }
        last = first - 1;
        if gl.text.is_empty() {
            continue;
        }
        let ascii = gl.text.is_ascii();
        in_line.clear();
        for m in re.find_iter(&gl.text) {
            if m.end() == m.start() {
                continue;
            }
            let (s, e) = if ascii { (m.start(), m.end()) } else { (gl.text[..m.start()].chars().count(), gl.text[..m.end()].chars().count()) };
            in_line.push((gl.pos[s], gl.pos[e - 1]));
        }
        // Bottom up: this line's matches last to first.
        out.extend(in_line.drain(..).rev().take(limit - out.len()));
    }
    out.reverse();
    out
}

/// Finds OSC 7 (`ESC ] 7 ; file://host/dir BEL`) in a terminal's output
/// stream, where the shell says which directory it is in.
#[derive(Default)]
struct Osc7 {
    osc: Option<Vec<u8>>,
    esc: bool,
}

impl Osc7 {
    fn feed(&mut self, data: &[u8]) -> Option<std::path::PathBuf> {
        let mut found = None;
        for &b in data {
            if let Some(buf) = self.osc.as_mut() {
                if b == 0x07 || (self.esc && b == b'\\') {
                    let payload = std::mem::take(buf);
                    self.osc = None;
                    self.esc = false;
                    if let Some(rest) = payload.strip_prefix(b"7;") {
                        if let Some(p) = crate::term_links::osc7_path(&String::from_utf8_lossy(rest)) {
                            found = Some(p);
                        }
                    }
                } else if self.esc {
                    self.osc = None;
                    self.esc = b == 0x1b;
                } else if b == 0x1b {
                    self.esc = true;
                } else if buf.len() < 4096 {
                    buf.push(b);
                } else {
                    self.osc = None;
                }
            } else if self.esc {
                self.esc = b == 0x1b;
                if b == b']' {
                    self.osc = Some(Vec::new());
                }
            } else if b == 0x1b {
                self.esc = true;
            }
        }
        found
    }
}

/// The working directory of process `pid` (macOS: `proc_pidinfo`).
#[cfg(target_os = "macos")]
fn process_cwd(pid: i32) -> Option<std::path::PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    unsafe extern "C" {
        fn proc_pidinfo(pid: i32, flavor: i32, arg: u64, buffer: *mut std::ffi::c_void, buffersize: i32) -> i32;
    }
    // `struct proc_vnodepathinfo`: two `vnode_info_path`s (152 bytes of
    // `vnode_info`, then a 1024-byte path); the first is the cwd.
    const PROC_PIDVNODEPATHINFO: i32 = 9;
    const SIZE: usize = 2 * (152 + 1024);
    let mut buf = vec![0u64; SIZE / 8];
    // SAFETY: the buffer is SIZE bytes and outlives the call.
    let n = unsafe { proc_pidinfo(pid, PROC_PIDVNODEPATHINFO, 0, buf.as_mut_ptr().cast(), SIZE as i32) };
    if n as usize != SIZE {
        return None;
    }
    // SAFETY: plain bytes of the buffer we own.
    let bytes = unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), SIZE) };
    let path = &bytes[152..152 + 1024];
    let len = path.iter().position(|&b| b == 0)?;
    (len > 0).then(|| std::path::PathBuf::from(std::ffi::OsStr::from_bytes(&path[..len])))
}

#[cfg(not(target_os = "macos"))]
fn process_cwd(pid: i32) -> Option<std::path::PathBuf> {
    std::fs::read_link(format!("/proc/{pid}/cwd")).ok()
}

/// Viewport `(row, col)` → grid point (history lines are negative).
fn viewport_point(term: &Term<Listener>, row: u16, col: u16) -> Point {
    let offset = term.grid().display_offset() as i32;
    let line = (row as i32 - offset).min(term.screen_lines() as i32 - 1);
    Point::new(Line(line), Column((col as usize).min(term.columns().saturating_sub(1))))
}

/// Map an emulator colour to ours. A colour the program redefined (OSC 4 /
/// 10 / 11) comes back as RGB; the rest stay symbolic for the theme.
fn resolve_color(c: AnsiColor, overrides: &alacritty_terminal::term::color::Colors, is_fg: bool, attrs: &mut u8) -> Color {
    match c {
        AnsiColor::Spec(Rgb { r, g, b }) => Color::Rgb(r, g, b),
        AnsiColor::Indexed(i) => match overrides[i as usize] {
            Some(Rgb { r, g, b }) => Color::Rgb(r, g, b),
            None => Color::Indexed(i),
        },
        AnsiColor::Named(n) => {
            if let Some(Rgb { r, g, b }) = overrides[n] {
                return Color::Rgb(r, g, b);
            }
            let idx = n as usize;
            match n {
                _ if idx < 16 => Color::Indexed(idx as u8),
                NamedColor::Background => Color::Bg,
                NamedColor::DimBlack
                | NamedColor::DimRed
                | NamedColor::DimGreen
                | NamedColor::DimYellow
                | NamedColor::DimBlue
                | NamedColor::DimMagenta
                | NamedColor::DimCyan
                | NamedColor::DimWhite => {
                    *attrs |= attr::DIM;
                    Color::Indexed((idx - NamedColor::DimBlack as usize) as u8)
                }
                NamedColor::DimForeground => {
                    *attrs |= attr::DIM;
                    Color::Fg
                }
                _ => {
                    if is_fg { Color::Fg } else { Color::Bg }
                }
            }
        }
    }
}

/// What we tell a program that asks for a colour's RGB value.
fn default_rgb(index: usize) -> Rgb {
    let c = match index {
        256 => [0.84, 0.85, 0.88, 1.0],
        257 => [0.09, 0.10, 0.12, 1.0],
        i if i < 256 => palette(i as u8),
        _ => [0.84, 0.85, 0.88, 1.0],
    };
    Rgb { r: (c[0] * 255.0) as u8, g: (c[1] * 255.0) as u8, b: (c[2] * 255.0) as u8 }
}

/// xterm 256-colour palette entry as sRGB. The first 16 are tuned for a dark
/// background; `palette_light` darkens them for light themes.
pub fn palette(idx: u8) -> [f32; 4] {
    let (r, g, b) = match idx {
        0 => (0x3a, 0x3f, 0x4b),
        1 => (0xe0, 0x6c, 0x75),
        2 => (0x98, 0xc3, 0x79),
        3 => (0xe5, 0xc0, 0x7b),
        4 => (0x61, 0xaf, 0xef),
        5 => (0xc6, 0x78, 0xdd),
        6 => (0x56, 0xb6, 0xc2),
        7 => (0xc8, 0xcc, 0xd4),
        8 => (0x6b, 0x72, 0x80),
        9 => (0xf0, 0x80, 0x88),
        10 => (0xa9, 0xd6, 0x8a),
        11 => (0xf2, 0xd0, 0x8c),
        12 => (0x7c, 0xc0, 0xf8),
        13 => (0xd8, 0x92, 0xec),
        14 => (0x6c, 0xcc, 0xd8),
        15 => (0xf0, 0xf2, 0xf5),
        16..=231 => {
            // 6×6×6 colour cube.
            let i = idx - 16;
            let level = |v: u8| if v == 0 { 0u8 } else { 55 + v * 40 };
            (level(i / 36), level((i / 6) % 6), level(i % 6))
        }
        _ => {
            // 24-step grey ramp.
            let v = 8 + (idx - 232) * 10;
            (v, v, v)
        }
    };
    [r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0, 1.0]
}

/// ANSI colours for a light background: the bright pastel set is unreadable
/// on white, so the 16 base colours get darker, more saturated values.
pub fn palette_light(idx: u8) -> [f32; 4] {
    let (r, g, b) = match idx {
        0 => (0x24, 0x28, 0x2f),
        1 => (0xc9, 0x1b, 0x1b),
        2 => (0x1f, 0x7f, 0x34),
        3 => (0x9a, 0x67, 0x00),
        4 => (0x0b, 0x5f, 0xc4),
        5 => (0x8a, 0x2f, 0xb5),
        6 => (0x0e, 0x7a, 0x87),
        7 => (0x6a, 0x72, 0x7d),
        8 => (0x57, 0x5e, 0x69),
        9 => (0xd9, 0x3a, 0x3a),
        10 => (0x2d, 0x8a, 0x3e),
        11 => (0xb1, 0x74, 0x00),
        12 => (0x1a, 0x6f, 0xc4),
        13 => (0xa6, 0x26, 0xa4),
        14 => (0x01, 0x84, 0xbc),
        15 => (0x8c, 0x93, 0x9d),
        _ => return palette(idx),
    };
    [r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0, 1.0]
}

#[cfg(test)]
mod tests {
    use super::*;
    use alacritty_terminal::event::VoidListener;

    fn term(rows: usize, cols: usize) -> (Term<VoidListener>, Processor) {
        (Term::new(Config::default(), &TermSize { rows, cols }, VoidListener), Processor::new())
    }

    fn row_text(t: &Term<VoidListener>, row: i32) -> String {
        let cols = t.columns();
        (0..cols).map(|c| t.grid()[Line(row)][Column(c)].c).collect::<String>().trim_end().to_string()
    }

    #[test]
    fn output_scrolls_into_history_and_back() {
        let (mut t, mut p) = term(4, 20);
        for i in 0..10 {
            p.advance(&mut t, format!("line {i}\r\n").as_bytes());
        }
        // The screen shows the tail; the head is in scrollback.
        assert_eq!(row_text(&t, 2), "line 9");
        assert!(t.grid().history_size() >= 6);
        t.scroll_display(Scroll::Delta(3));
        assert_eq!(t.grid().display_offset(), 3);
        t.scroll_display(Scroll::Bottom);
        assert_eq!(t.grid().display_offset(), 0);
    }

    #[test]
    fn colours_and_attributes_resolve() {
        let (mut t, mut p) = term(4, 20);
        p.advance(&mut t, b"\x1b[1;31mE\x1b[0m\x1b[38;5;208mO\x1b[38;2;1;2;3mT\x1b[0m\x1b[7mI");
        let colors = t.renderable_content().colors;
        let cell = |c: usize| t.grid()[Line(0)][Column(c)].clone();
        let mut a = 0u8;
        assert_eq!(resolve_color(cell(0).fg, colors, true, &mut a), Color::Indexed(1));
        assert!(cell(0).flags.contains(Flags::BOLD));
        assert_eq!(resolve_color(cell(1).fg, colors, true, &mut a), Color::Indexed(208));
        assert_eq!(resolve_color(cell(2).fg, colors, true, &mut a), Color::Rgb(1, 2, 3));
        assert!(cell(3).flags.contains(Flags::INVERSE));
        assert_eq!(resolve_color(cell(3).bg, colors, false, &mut a), Color::Bg);
    }

    #[test]
    fn search_spans_scrollback_and_wrapped_lines() {
        let (mut t, mut p) = term(4, 10);
        for i in 0..20 {
            p.advance(&mut t, format!("row {i} x\r\n").as_bytes());
        }
        // 14 columns of text in a 10-column terminal: wrapped onto two rows.
        p.advance(&mut t, b"abcdefghTARGETZ\r\n");
        let re = regex::Regex::new("row 1\\d").unwrap();
        let m = search_grid(&t, &re, 100);
        assert_eq!(m.len(), 10, "rows 10-19, most of them in the scrollback");
        assert!(m[0].0 .0 < 0, "the first is above the screen");
        let re = regex::Regex::new("hTARG").unwrap();
        let m = search_grid(&t, &re, 100);
        assert_eq!(m.len(), 1, "found across the wrap");
        let ((l0, c0), (l1, c1)) = m[0];
        assert_eq!((c0, l1 - l0, c1), (7, 1, 1));
        let gl = logical_line(&t, l1, false);
        assert_eq!(gl.text, "abcdefghTARGETZ");
        let m = search_grid(&t, &regex::Regex::new("row").unwrap(), 3);
        assert_eq!(m.len(), 3, "limit");
        // Capped: the newest rows (17, 18, 19), oldest first.
        let text = |l: i32| logical_line(&t, l, false).text;
        assert!(text(m[0].0 .0).starts_with("row 17") && text(m[2].0 .0).starts_with("row 19"), "{:?}", m.iter().map(|x| text(x.0 .0)).collect::<Vec<_>>());
        assert!(m[0].0 < m[1].0 && m[1].0 < m[2].0);
    }

    #[test]
    fn osc8_hyperlinks_reach_the_line() {
        let (mut t, mut p) = term(4, 40);
        p.advance(&mut t, b"see \x1b]8;;http://localhost:3000/\x1b\\here\x1b]8;;\x1b\\ now");
        let gl = logical_line(&t, 0, true);
        assert_eq!(gl.text, "see here now");
        assert_eq!(gl.links[4].as_deref(), Some("http://localhost:3000/"));
        assert_eq!(gl.links[3], None);
        assert_eq!(gl.links[8], None);
    }

    #[test]
    fn osc7_reports_the_directory_across_reads() {
        let mut o = Osc7::default();
        assert_eq!(o.feed(b"prompt \x1b]7;file://host/Users/me/My%20"), None);
        assert_eq!(o.feed(b"Proj\x07$ "), Some(std::path::PathBuf::from("/Users/me/My Proj")));
        assert_eq!(o.feed(b"\x1b]0;title\x07"), None);
        assert_eq!(o.feed(b"\x1b]7;file:///tmp\x1b\\"), Some(std::path::PathBuf::from("/tmp")));
    }

    #[test]
    fn process_cwd_of_this_process() {
        let me = std::process::id() as i32;
        let cwd = std::env::current_dir().unwrap();
        assert_eq!(process_cwd(me).map(|p| p.canonicalize().unwrap()), Some(cwd.canonicalize().unwrap()));
    }

    #[test]
    fn palette_covers_cube_and_greys() {
        assert_eq!(palette(16), [0.0, 0.0, 0.0, 1.0]);
        assert_eq!(palette(231), [1.0, 1.0, 1.0, 1.0]);
        let g = palette(244);
        assert!(g[0] == g[1] && g[1] == g[2] && g[0] > 0.4 && g[0] < 0.6);
    }
}
