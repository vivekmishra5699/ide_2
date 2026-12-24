//! Language intelligence in the editor, beyond the basics in `main.rs`:
//!
//! * diagnostics where the error is — the hover over a squiggle (message,
//!   source and code, related information, copy), the message at the end of
//!   the line (setting `inline_diagnostics`) and in the status bar;
//! * go to type definition / implementation / declaration, and a picker
//!   when a "go to" finds several places (definition too); go to
//!   definition on the definition itself lists its references;
//! * symbols in the whole workspace (⌘T, `workspace/symbol`);
//! * document highlights (the symbol under the caret, written places
//!   tinted apart), else the same word;
//! * file renames in the explorer: `willRenameFiles` (imports updated),
//!   `didRenameFiles`;
//! * the language of a buffer chosen by hand, and `#!` detection;
//! * Save All formatting every file, one after the other.
//!
//! Drawing is `renderer/lsp_view.rs`.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::commands::Command;
use crate::lsp::{self, Diagnostic, Location};
use crate::{App, HoverPopup, PickKind, SymbolPanel, ToastKind, UserEvent};

/// Typing in the workspace symbol box pauses this long before servers are asked.
const WS_DEBOUNCE: Duration = Duration::from_millis(140);
/// The caret rests this long before its symbol's other places are asked for.
const HL_DEBOUNCE: Duration = Duration::from_millis(120);
/// Workspace symbols listed at most (all servers together).
const WS_MAX: usize = 300;

/// Which "go to" a location request is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavKind {
    Definition,
    TypeDefinition,
    Implementation,
    Declaration,
}

impl NavKind {
    pub fn method(self) -> &'static str {
        match self {
            NavKind::Definition => "textDocument/definition",
            NavKind::TypeDefinition => "textDocument/typeDefinition",
            NavKind::Implementation => "textDocument/implementation",
            NavKind::Declaration => "textDocument/declaration",
        }
    }

    fn noun(self) -> &'static str {
        match self {
            NavKind::Definition => "definition",
            NavKind::TypeDefinition => "type definition",
            NavKind::Implementation => "implementation",
            NavKind::Declaration => "declaration",
        }
    }

    fn command(self) -> Command {
        match self {
            NavKind::Definition => Command::GoToDefinition,
            NavKind::TypeDefinition => Command::GoToTypeDefinition,
            NavKind::Implementation => Command::GoToImplementation,
            NavKind::Declaration => Command::GoToDeclaration,
        }
    }
}

/// Answers from the servers (`UserEvent::LspUi`).
#[derive(Debug, Clone)]
pub enum LspUiEvent {
    /// A "go to" request's locations; `None` when the request failed.
    Locations { kind: NavKind, seq: u64, locations: Option<Vec<Location>> },
    /// One server's `workspace/symbol` answer to query generation `generation`.
    WsSymbols { generation: u64, server: &'static str, symbols: Vec<WsSymbol> },
    /// `documentHighlight` for request `seq` (`None`: no answer).
    Highlights { seq: u64, uri: String, version: u64, ranges: Option<Vec<(u32, u32, u32, u32, bool)>> },
    /// Edits a server wants made for a file rename (`willRenameFiles`).
    RenameEdits { edits: lsp::WorkspaceEdits, old: PathBuf, new: PathBuf },
    /// `prepareRename` for rename box `seq` (`None`: refused).
    PrepareRename { seq: u64, result: Option<Value> },
}

/// Click targets drawn by `lsp_view.rs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LspHit {
    /// Copy the hover's `n`-th problem.
    CopyDiagnostic(u8),
    /// Open the `.1`-th related location of the hover's `.0`-th problem.
    Related(u8, u8),
    /// The hover itself (a click there keeps it).
    HoverBody,
    /// Status bar: the language (opens the language picker).
    Language,
    /// Status bar: the problem at the caret (shows its hover).
    DiagnosticMessage,
}

/// A `workspace/symbol` result.
#[derive(Debug, Clone)]
pub struct WsSymbol {
    pub name: String,
    pub kind: u32,
    pub container: Option<String>,
    pub uri: String,
    /// LSP position (UTF-16 column).
    pub line: u32,
    pub col: u32,
}

/// The symbol under the caret, elsewhere in the file.
#[derive(Debug, Clone, Default)]
pub struct Highlights {
    pub uri: String,
    pub version: u64,
    /// `(line, start col, end col, written)` in characters, one line each.
    pub ranges: Vec<(u32, u32, u32, bool)>,
    /// No server answers: the word itself, matched as a whole word.
    pub word: Option<String>,
}

/// What the renderer needs (see `App::lsp_view`).
pub struct LspView<'a> {
    /// Inline diagnostics: 0 off, 1 errors, 2 all.
    pub inline: u8,
    /// Highlights for the active buffer as it is now.
    pub highlights: Option<&'a Highlights>,
}

#[derive(Default)]
pub struct LspUi {
    nav_seq: u64,
    /// The "go to" waiting for an answer: kind, sequence number, where it
    /// was asked (uri, line, char column).
    nav_pending: Option<(NavKind, u64)>,
    /// Rows of the open location picker.
    pub pick_locations: Vec<Location>,
    /// Rows of the open language picker (`None` = detect from the name).
    pick_languages: Vec<Option<&'static str>>,
    ws_gen: u64,
    ws_due: Option<Instant>,
    ws_query: String,
    ws_results: Vec<(&'static str, Vec<WsSymbol>)>,
    ws_waiting: usize,
    /// Enter was pressed before the answer for the query came: take the
    /// first result when it does.
    ws_accept_when_ready: bool,
    pub highlights: Highlights,
    hl_key: Option<(String, u64, usize)>,
    hl_due: Option<Instant>,
    hl_seq: u64,
    /// Save All: files still to save (one at a time: each may wait on its
    /// formatter), how many were saved, and whether it is running.
    save_queue: VecDeque<String>,
    save_count: usize,
    save_all: bool,
    /// The rename box's `prepareRename` request.
    rename_seq: u64,
}

/// Languages offered by the language picker: label, the file extension
/// that stands for it.
pub const LANGUAGES: &[(&str, &str)] = &[
    ("Plain Text", "txt"),
    ("Astro", "astro"),
    ("C", "c"),
    ("C++", "cpp"),
    ("CSS", "css"),
    ("Dart", "dart"),
    ("Go", "go"),
    ("HTML", "html"),
    ("JavaScript", "js"),
    ("JavaScript React", "jsx"),
    ("JSON", "json"),
    ("JSON with Comments", "jsonc"),
    ("Less", "less"),
    ("Lua", "lua"),
    ("Markdown", "md"),
    ("Python", "py"),
    ("Rust", "rs"),
    ("SCSS", "scss"),
    ("Shell Script", "sh"),
    ("Svelte", "svelte"),
    ("TOML", "toml"),
    ("TypeScript", "ts"),
    ("TypeScript React", "tsx"),
    ("Vue", "vue"),
    ("YAML", "yaml"),
];

/// The language a `#!` line names, as a file extension (`#!/usr/bin/env
/// python3` → `py`).
pub fn shebang_ext(first_line: &str) -> Option<&'static str> {
    let rest = first_line.strip_prefix("#!")?.trim();
    let mut words = rest.split_whitespace();
    let mut prog = words.next()?.rsplit('/').next()?;
    if prog == "env" {
        prog = words.find(|w| !w.starts_with('-') && !w.contains('='))?;
    }
    let base = prog.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
    Some(match base {
        "python" | "pypy" | "uv" => "py",
        "node" | "nodejs" | "bun" | "deno" | "zx" => "js",
        "ts-node" | "tsx" => "ts",
        "bash" | "sh" | "zsh" | "dash" | "ksh" | "fish" => "sh",
        "lua" | "luajit" => "lua",
        _ => return None,
    })
}

/// Whether `d` covers character column `col` of `line` (a zero-width
/// problem covers the character it sits on).
pub fn diag_covers(d: &Diagnostic, line: u32, col: u32) -> bool {
    if line < d.start_line || line > d.end_line {
        return false;
    }
    let start = if line == d.start_line { d.start_col } else { 0 };
    let end = if line == d.end_line { d.end_col.max(start + 1) } else { u32::MAX };
    col >= start && col <= end
}

/// The text the copy button puts on the clipboard.
pub fn diag_copy_text(d: &Diagnostic) -> String {
    match diag_source_code(d) {
        Some(sc) => format!("{} ({sc})", d.message),
        None => d.message.clone(),
    }
}

/// `ts(2304)`, `eslint(no-unused-vars)`, `Pyright`.
pub fn diag_source_code(d: &Diagnostic) -> Option<String> {
    let source = d.source.as_deref().filter(|s| !s.is_empty());
    let code = d.code.as_deref().filter(|c| !c.is_empty());
    match (source, code) {
        (Some(s), Some(c)) => Some(format!("{s}({c})")),
        (Some(s), None) => Some(s.to_string()),
        (None, Some(c)) => Some(c.to_string()),
        (None, None) => None,
    }
}

/// A problem's related places: `(uri, LSP line, LSP column, message)`.
pub fn diag_related(d: &Diagnostic) -> Vec<(String, u32, u32, String)> {
    let Some(arr) = d.raw.get("relatedInformation").and_then(Value::as_array) else { return Vec::new() };
    arr.iter()
        .filter_map(|r| {
            let loc = r.get("location")?;
            let uri = lsp::normalize_uri(loc.get("uri")?.as_str()?);
            let start = loc.pointer("/range/start")?;
            let line = start.get("line")?.as_u64()? as u32;
            let col = start.get("character")?.as_u64()? as u32;
            Some((uri, line, col, r.get("message").and_then(Value::as_str).unwrap_or("").to_string()))
        })
        .collect()
}

/// `SymbolInformation[] | WorkspaceSymbol[]`.
pub fn parse_ws_symbols(v: &Value) -> Vec<WsSymbol> {
    let Some(arr) = v.as_array() else { return Vec::new() };
    arr.iter()
        .filter_map(|s| {
            let name = s.get("name")?.as_str()?.to_string();
            let loc = s.get("location")?;
            let uri = lsp::normalize_uri(loc.get("uri")?.as_str()?);
            // A `WorkspaceSymbol` may come without its range (resolved
            // later): the top of the file.
            let start = loc.pointer("/range/start");
            let line = start.and_then(|p| p.get("line")).and_then(Value::as_u64).unwrap_or(0) as u32;
            let col = start.and_then(|p| p.get("character")).and_then(Value::as_u64).unwrap_or(0) as u32;
            Some(WsSymbol {
                name,
                kind: s.get("kind").and_then(Value::as_u64).unwrap_or(0) as u32,
                container: s.get("containerName").and_then(Value::as_str).filter(|c| !c.is_empty()).map(str::to_string),
                uri,
                line,
                col,
            })
        })
        .collect()
}

/// `DocumentHighlight[]` as `(start line, start col, end line, end col,
/// written)` in LSP coordinates; `None` for `null`.
pub fn parse_highlights(v: &Value) -> Option<Vec<(u32, u32, u32, u32, bool)>> {
    let arr = v.as_array()?;
    Some(
        arr.iter()
            .filter_map(|h| {
                let r = h.get("range")?;
                let p = |k: &str| -> Option<(u32, u32)> { Some((r.pointer(&format!("/{k}/line"))?.as_u64()? as u32, r.pointer(&format!("/{k}/character"))?.as_u64()? as u32)) };
                let (s, e) = (p("start")?, p("end")?);
                Some((s.0, s.1, e.0, e.1, h.get("kind").and_then(Value::as_u64) == Some(3)))
            })
            .collect(),
    )
}

/// How well a symbol's name matches the query: lower is better.
fn ws_rank(query: &str, name: &str) -> u32 {
    let (q, n) = (query.to_lowercase(), name.to_lowercase());
    if n == q {
        0
    } else if n.starts_with(&q) {
        1
    } else if n.contains(&q) {
        2
    } else {
        3
    }
}

/// `text` (a file's bytes as read, any line endings) with LSP `edits`
/// applied, as on a file that isn't open. Everything outside the edits is
/// kept byte for byte (a CRLF or mixed file keeps its line breaks), and
/// line breaks in the new text take the file's own line ending.
pub fn apply_lsp_edits_to_text(text: &str, edits: &[lsp::TextEdit]) -> String {
    let le = ide_buffer::LineEnding::detect(text).unwrap_or(ide_buffer::LineEnding::Lf);
    let mut starts = vec![0usize];
    starts.extend(text.match_indices('\n').map(|(i, _)| i + 1));
    // (line, UTF-16 column) → byte offset; a column past the end of the
    // line is its end (as the protocol says), a line past the end is no
    // position at all.
    let at = |line: u32, col16: u32| -> Option<usize> {
        let s = *starts.get(line as usize)?;
        let e = starts.get(line as usize + 1).map_or(text.len(), |&n| n - 1);
        let content = text[s..e].strip_suffix('\r').unwrap_or(&text[s..e]);
        let chars = lsp::utf16_to_char_col(content, col16) as usize;
        Some(s + content.char_indices().nth(chars).map_or(content.len(), |(b, _)| b))
    };
    let mut resolved: Vec<(usize, usize, String, usize)> = edits
        .iter()
        .enumerate()
        .filter_map(|(i, e)| {
            let a = at(e.start_line, e.start_col)?;
            let b = at(e.end_line, e.end_col)?;
            let t = ide_buffer::with_line_ending(&ide_buffer::normalize_line_endings(&e.new_text), le).into_owned();
            (a <= b).then_some((a, b, t, i))
        })
        .collect();
    // Last first; edits at the same place in reverse order (an insert,
    // then a delete of what was there).
    resolved.sort_by(|a, b| b.0.cmp(&a.0).then(b.3.cmp(&a.3)));
    let mut out = text.to_string();
    for (a, b, t, _) in resolved {
        out.replace_range(a..b, &t);
    }
    out
}

impl App {
    // ------------------------------------------------------------------
    // Diagnostics where the error is

    /// The active file's problems covering `(line, char col)`, worst first.
    pub(crate) fn diagnostics_at(&self, line: u32, col: u32) -> Vec<Diagnostic> {
        let f = self.active_file();
        let mut out: Vec<Diagnostic> = f.diagnostics.iter().filter(|d| diag_covers(d, line, col)).cloned().collect();
        out.sort_by_key(|d| d.severity);
        out.truncate(4);
        out
    }

    /// Show the problems under `(line, char col)` as a hover right away;
    /// the servers' hover joins them when it comes. `will_request`: a hover
    /// request is about to be sent (it takes the next sequence number).
    pub(crate) fn hover_attach_diagnostics(&mut self, line: u32, col: u32, will_request: bool) -> bool {
        let diags = self.diagnostics_at(line, col);
        if diags.is_empty() {
            return false;
        }
        let seq = if will_request { self.hover_seq + 1 } else { u64::MAX };
        self.hover = Some(HoverPopup { line, col, contents: String::new(), seq, servers: Vec::new(), diags });
        self.request_redraw();
        true
    }

    /// The pointer rests on the code: problems under it, then the servers'
    /// hover. Returns true when it handled the request (a hover over a
    /// problem in a file without a hover server).
    pub(crate) fn hover_diagnostics_at_mouse(&mut self) -> bool {
        let Some((mx, my)) = self.mouse_pos else { return false };
        let idx = self.active_idx;
        let pos = self.renderer.as_mut().and_then(|r| r.pixel_to_buffer_pos(&self.files[idx].editor, &self.files[idx].inlays, mx, my));
        let Some((line, col)) = pos else { return false };
        let has_server = self.active_server_with("textDocument/hover").is_some();
        self.hover_attach_diagnostics(line, col, has_server) && !has_server
    }

    /// Whether the pointer is over the hover (or the word it is about): it
    /// stays while the pointer moves into it.
    pub(crate) fn pointer_in_hover(&self, x: f32, y: f32) -> bool {
        self.hover.is_some() && self.renderer.as_ref().is_some_and(|r| r.hover_contains(x, y))
    }

    /// ⌘K ⌘I / the status-bar message: the hover at the caret, problems
    /// included.
    pub(crate) fn show_hover_at_caret(&mut self) {
        let (line, col) = self.cursor_lc();
        let has_server = self.active_server_with("textDocument/hover").is_some();
        self.hover_attach_diagnostics(line, col, has_server);
        if has_server {
            let (l, c16) = self.cursor_lsp();
            self.request_hover_at(l, c16);
        }
    }

    pub(crate) fn lsp_click(&mut self, hit: LspHit) {
        match hit {
            LspHit::CopyDiagnostic(i) => {
                let text = self.hover.as_ref().and_then(|h| h.diags.get(i as usize)).map(diag_copy_text);
                if let Some(t) = text {
                    // A background test run must not touch the owner's clipboard.
                    if !crate::external_suppressed(format!("clipboard: {t}")) {
                        self.set_clipboard(&t);
                    }
                    self.toast(ToastKind::Info, "Copied the problem's message");
                }
            }
            LspHit::Related(i, j) => {
                let rel = self.hover.as_ref().and_then(|h| h.diags.get(i as usize)).map(diag_related).and_then(|r| r.into_iter().nth(j as usize));
                if let Some((uri, line, col, _)) = rel {
                    self.hover = None;
                    self.record_nav();
                    self.nav_jump(&Location { uri, line, col });
                }
            }
            LspHit::HoverBody => {}
            LspHit::Language => self.open_language_picker(),
            LspHit::DiagnosticMessage => self.show_hover_at_caret(),
        }
        self.request_redraw();
    }


    // ------------------------------------------------------------------
    // Go to definition / type definition / implementation / declaration

    /// A "go to" other than definition (which keeps `request_definition`
    /// and its retries for a just-woken server).
    pub(crate) fn goto_kind(&mut self, kind: NavKind) {
        let method = kind.method();
        let servers: Vec<&'static str> = self.active_servers().into_iter().filter(|b| b.provides(method)).map(|b| b.key()).collect();
        let Some(&key) = servers.first() else {
            let cmd = kind.command();
            if self.res_wake_for_active(crate::resources::Retry::Command(cmd)) || self.res_retry_when_up(cmd) {
                return;
            }
            let msg = if self.active_servers().is_empty() { "No language server for this file".to_string() } else { format!("The language server can't go to the {}", kind.noun()) };
            self.toast(ToastKind::Info, msg);
            return;
        };
        self.record_nav();
        self.lsp_ui.nav_seq += 1;
        let seq = self.lsp_ui.nav_seq;
        self.lsp_ui.nav_pending = Some((kind, seq));
        let (line, col) = self.cursor_lsp();
        let uri = self.active_file().uri.clone();
        let proxy = self.proxy.clone();
        if let Some(b) = self.lsps.get(key) {
            b.request_raw(method, json!({ "textDocument": { "uri": uri }, "position": { "line": line, "character": col } }), move |v| {
                let locations = v.map(|v| lsp::parse_locations(&v));
                let _ = proxy.send_event(UserEvent::LspUi(LspUiEvent::Locations { kind, seq, locations }));
            });
        }
    }

    /// Go to definition answered (after `res_lookup_answer` let it
    /// through): jump, list several, or — on the definition itself — find
    /// its references.
    pub(crate) fn definition_answer(&mut self, all: Vec<Location>) {
        let all = dedup_locations(all);
        if all.len() == 1 && self.on_own_definition(&all[0]) {
            tracing::info!("go to definition: on the definition itself, finding references");
            self.run_command(Command::FindReferences);
            return;
        }
        self.show_locations(NavKind::Definition, all);
    }

    /// Whether `loc` is where the caret already is: the start of the word
    /// under the caret.
    fn on_own_definition(&self, loc: &Location) -> bool {
        let f = self.active_file();
        if !lsp::same_uri(&f.uri, &loc.uri) {
            return false;
        }
        let buf = &f.editor.buffer;
        let (line, _) = buf.offset_to_line_col(buf.selections.primary().head);
        if line as u32 != loc.line {
            return false;
        }
        let (ws, _) = crate::word_bounds(buf, buf.selections.primary().head);
        let text = buf.line(line).unwrap_or_default();
        let col = lsp::utf16_to_char_col(text.trim_end_matches(['\n', '\r']), loc.col) as usize;
        buf.offset_to_line_col(ws).1 == col
    }

    /// One place: go there. Several: a picker of `file:line` with the
    /// line's text. None: say so.
    fn show_locations(&mut self, kind: NavKind, locs: Vec<Location>) {
        match locs.len() {
            0 => self.toast(ToastKind::Info, format!("No {} found", kind.noun())),
            1 => self.nav_jump(&locs[0]),
            n => {
                let mut cache: HashMap<String, Vec<String>> = HashMap::new();
                let mut items = Vec::with_capacity(n);
                let mut details = Vec::with_capacity(n);
                for l in &locs {
                    let path = lsp::file_uri_to_path(&l.uri).unwrap_or_default();
                    // Outside the project (a library's types): its last
                    // folders only.
                    let rel = match path.strip_prefix(&self.workspace_root) {
                        Ok(r) => r.to_string_lossy().to_string(),
                        Err(_) => {
                            let parts: Vec<String> = path.components().rev().take(3).map(|c| c.as_os_str().to_string_lossy().to_string()).collect();
                            format!("…/{}", parts.into_iter().rev().collect::<Vec<_>>().join("/"))
                        }
                    };
                    items.push(format!("{rel}:{}", l.line + 1));
                    let text = match self.files.iter().find(|f| f.is_doc() && lsp::same_uri(&f.uri, &l.uri)) {
                        Some(f) => f.editor.buffer.line(l.line as usize).unwrap_or_default(),
                        None => cache
                            .entry(l.uri.clone())
                            .or_insert_with(|| std::fs::read_to_string(&path).map(|t| t.lines().map(str::to_string).collect()).unwrap_or_default())
                            .get(l.line as usize)
                            .cloned()
                            .unwrap_or_default(),
                    };
                    details.push(text.trim().chars().take(160).collect());
                }
                self.lsp_ui.pick_locations = locs;
                let title = match kind {
                    NavKind::Implementation => format!("{n} implementations"),
                    _ => format!("{n} places for the {}", kind.noun()),
                };
                self.open_pick(PickKind::Location, &title, items, details, None);
            }
        }
    }

    /// Open `loc` (LSP position) in the editor.
    pub(crate) fn nav_jump(&mut self, loc: &Location) {
        // Open Definition to the Side (`panes_app.rs`).
        if self.nav_jump_side(loc) {
            return;
        }
        // In a split: this view first, then the one in the focused group.
        let g = self.focused_group();
        let here = |f: &crate::OpenFile| f.is_doc() && lsp::same_uri(&f.uri, &loc.uri);
        let open = if here(self.active_file()) {
            Some(self.active_idx)
        } else {
            self.files.iter().position(|f| here(f) && f.group == g).or_else(|| self.files.iter().position(here))
        };
        match open {
            // Open only in the other group: a view of it in this one, as
            // VS Code and Zed do (vim's `ctrl-w ]` jumps in its new split).
            Some(i) if self.group_count > 1 && self.files[i].group != g => {
                let twin = self.make_view_of(i, g);
                self.files.push(twin);
                self.active_idx = self.files.len() - 1;
                self.on_active_file_changed();
                self.normalize_groups();
                self.sync_viewport();
            }
            Some(i) => self.switch_tab(i),
            None => match lsp::file_uri_to_path(&loc.uri) {
                // Another file: in the preview tab (`tabs.rs`).
                Some(p) => self.open_preview(p, true),
                None => return,
            },
        }
        if !lsp::same_uri(&self.active_file().uri, &loc.uri) {
            return;
        }
        let text = self.active_file().editor.buffer.line(loc.line as usize).unwrap_or_default();
        let col = lsp::utf16_to_char_col(text.trim_end_matches(['\n', '\r']), loc.col);
        let f = self.active_file_mut();
        f.editor.goto_line_col(loc.line as usize, col as usize);
        f.editor.reveal_cursor();
        if let Some(v) = self.vim.as_mut() {
            v.on_buffer_switch(&mut self.files[self.active_idx].editor);
        }
        self.touched_input();
        self.request_redraw();
    }

    /// Enter on a row of the location picker.
    pub(crate) fn location_pick_accept(&mut self, idx: usize) {
        if let Some(loc) = self.lsp_ui.pick_locations.get(idx).cloned() {
            self.nav_jump(&loc);
        }
    }

    // ------------------------------------------------------------------
    // Completion context, rename preparation

    /// No completion list opens for `ch` just typed inside a comment, nor
    /// for a word typed inside a string (trigger characters — `/` in an
    /// import path, `.` — still open one; Tailwind wants class names in
    /// strings). Read from the highlighting drawn last, and — since that
    /// lags when typing faster than the highlighter — from the text of the
    /// caret's line itself: a line comment before the caret blocks it.
    pub(crate) fn completion_blocked_here(&self, ch: char) -> bool {
        let f = self.active_file();
        if crate::syntax::Lang::from_path(&f.path).is_none() {
            return false;
        }
        let (line, col) = self.cursor_lc();
        let prefix = self.comment_prefix();
        if !prefix.is_empty() && !prefix.starts_with("<!--") && !prefix.starts_with("/*") {
            let text = f.editor.buffer.line(line as usize).unwrap_or_default();
            if line_comment_before(&text, col as usize, &prefix) {
                tracing::info!("completion: not opened in a comment (line text)");
                return true;
            }
        }
        let Some(spans) = self.renderer.as_ref().and_then(|r| r.shown_spans(line as usize)) else { return false };
        // The character before the one just typed (that one is not
        // highlighted yet).
        let Some(at) = col.checked_sub(2) else { return false };
        let kind = spans.iter().find(|s| s.0 <= at && at < s.1).map(|s| s.2 as usize);
        let name = kind.and_then(|k| crate::syntax::HIGHLIGHT_NAMES.get(k)).copied().unwrap_or("");
        let blocked = if name.starts_with("comment") {
            true
        } else if name.starts_with("string") {
            let opens_anyway = ch == '.' || ch == '/' || self.is_completion_trigger(ch) || self.active_servers().iter().any(|b| b.key() == "tailwindcss");
            self.completion.is_none() && !opens_anyway
        } else {
            false
        };
        if blocked {
            tracing::info!("completion: not opened in a {name}");
        }
        blocked
    }

    /// The rename box just opened: ask the server whether the symbol can be
    /// renamed and what exactly (`prepareRename`).
    pub(crate) fn prepare_rename_check(&mut self) {
        let Some(key) = self.active_servers().into_iter().find(|b| b.supports("textDocument/rename")).filter(|b| b.provides("textDocument/prepareRename")).map(|b| b.key()) else { return };
        let Some(rb) = self.rename_box.as_ref() else { return };
        let text = self.active_file().editor.buffer.line(rb.line as usize).unwrap_or_default();
        let (line, col) = (rb.line, lsp::char_to_utf16_col(&text, rb.col as usize));
        self.lsp_ui.rename_seq += 1;
        let seq = self.lsp_ui.rename_seq;
        let uri = self.active_file().uri.clone();
        let proxy = self.proxy.clone();
        if let Some(b) = self.lsps.get(key) {
            b.request_raw("textDocument/prepareRename", json!({ "textDocument": { "uri": uri }, "position": { "line": line, "character": col } }), move |v| {
                let _ = proxy.send_event(UserEvent::LspUi(LspUiEvent::PrepareRename { seq, result: v }));
            });
        }
    }

    fn prepare_rename_answer(&mut self, seq: u64, result: Option<Value>) {
        if seq != self.lsp_ui.rename_seq || self.rename_box.is_none() {
            return;
        }
        // `null` (or a refusal): nothing to rename here.
        let Some(v) = result.filter(|v| !v.is_null()) else {
            self.rename_box = None;
            self.toast(ToastKind::Info, "This can't be renamed");
            self.request_redraw();
            return;
        };
        // `Range`, `{ range, placeholder }` or `{ defaultBehavior }`.
        let range = v.get("range").unwrap_or(&v);
        let start = range.get("start").and_then(|p| Some((p.get("line")?.as_u64()? as u32, p.get("character")?.as_u64()? as u32)));
        let end = range.get("end").and_then(|p| Some((p.get("line")?.as_u64()? as u32, p.get("character")?.as_u64()? as u32)));
        let buf = &self.active_file().editor.buffer;
        let named = match (start, end) {
            (Some(s), Some(e)) if s.0 == e.0 => {
                let text = buf.line(s.0 as usize).unwrap_or_default();
                let text = text.trim_end_matches(['\n', '\r']);
                let (a, b) = (lsp::utf16_to_char_col(text, s.1) as usize, lsp::utf16_to_char_col(text, e.1) as usize);
                let name: String = text.chars().skip(a).take(b.saturating_sub(a)).collect();
                Some((s.0, a as u32, v.get("placeholder").and_then(Value::as_str).map(str::to_string).unwrap_or(name)))
            }
            _ => None,
        };
        let Some(rb) = self.rename_box.as_mut() else { return };
        if let Some((line, col, name)) = named {
            // Only while the box still holds what it opened with.
            let untouched = rb.field.anchor == Some(0) && rb.field.cursor == rb.text.chars().count();
            rb.line = line;
            rb.col = col;
            if untouched && !name.is_empty() && name != rb.text {
                rb.text = name;
                rb.field.select_all(&rb.text);
            }
        }
        self.request_redraw();
    }

    // ------------------------------------------------------------------
    // Workspace symbols

    pub(crate) fn open_workspace_symbols(&mut self) {
        self.dismiss_overlays();
        let mut sp = SymbolPanel::new();
        sp.workspace = true;
        sp.loading = false;
        // A selected word seeds the query.
        if let Some(sel) = self.active_file().editor.selected_text().filter(|s| !s.contains('\n') && s.len() < 80) {
            sp.query = sel;
            sp.field = crate::field::FieldState::at_end(&sp.query);
        }
        let seeded = !sp.query.is_empty();
        self.symbols = Some(sp);
        self.lsp_ui.ws_accept_when_ready = false;
        self.lsp_ui.ws_results.clear();
        self.lsp_ui.ws_query.clear();
        if seeded {
            self.lsp_ui.ws_due = Some(Instant::now());
        }
        self.request_redraw();
    }

    /// The query changed: ask again after a pause; meanwhile the old list
    /// is narrowed to what still matches.
    pub(crate) fn ws_symbols_edited(&mut self) {
        self.lsp_ui.ws_accept_when_ready = false;
        if let Some(sp) = self.symbols.as_mut() {
            sp.refilter();
            sp.loading = !sp.query.trim().is_empty();
        }
        self.lsp_ui.ws_due = Some(Instant::now() + WS_DEBOUNCE);
    }

    fn ws_symbols_send(&mut self) {
        let Some(query) = self.symbols.as_ref().filter(|s| s.workspace).map(|s| s.query.trim().to_string()) else { return };
        self.lsp_ui.ws_gen += 1;
        let generation = self.lsp_ui.ws_gen;
        self.lsp_ui.ws_query = query.clone();
        self.lsp_ui.ws_results.clear();
        if query.is_empty() {
            self.lsp_ui.ws_waiting = 0;
            self.ws_symbols_rebuild();
            return;
        }
        let mut sent = 0;
        let mut keys: Vec<&'static str> = self.lsps.keys().copied().collect();
        keys.sort();
        for key in keys {
            let Some(b) = self.lsps.get(key) else { continue };
            if !b.provides("workspace/symbol") {
                continue;
            }
            let proxy = self.proxy.clone();
            b.request_raw("workspace/symbol", json!({ "query": query }), move |v| {
                let symbols = v.map(|v| parse_ws_symbols(&v)).unwrap_or_default();
                let _ = proxy.send_event(UserEvent::LspUi(LspUiEvent::WsSymbols { generation, server: key, symbols }));
            });
            sent += 1;
        }
        self.lsp_ui.ws_waiting = sent;
        if sent == 0 {
            self.ws_symbols_rebuild();
        }
    }

    /// The panel's rows from every server's answer, best match first.
    fn ws_symbols_rebuild(&mut self) {
        let query = self.lsp_ui.ws_query.clone();
        let mut all: Vec<WsSymbol> = self.lsp_ui.ws_results.iter().flat_map(|(_, s)| s.iter().cloned()).collect();
        // The same symbol from two servers (TypeScript and the extension
        // host) once.
        all.sort_by(|a, b| (ws_rank(&query, &a.name), a.name.len(), &a.name, &a.uri, a.line).cmp(&(ws_rank(&query, &b.name), b.name.len(), &b.name, &b.uri, b.line)));
        all.dedup_by(|a, b| a.name == b.name && a.uri == b.uri && a.line == b.line);
        all.truncate(WS_MAX);
        let root = self.workspace_root.clone();
        let waiting = self.lsp_ui.ws_waiting > 0;
        let no_server = !self.lsps.values().any(|b| b.provides("workspace/symbol"));
        // Without a container name (typescript-language-server sends
        // none) the line's code tells same-named symbols apart; files are
        // read once each, for the first rows only.
        let mut lines_of: HashMap<String, Vec<String>> = HashMap::new();
        let mut details = Vec::with_capacity(all.len());
        for (i, s) in all.iter().enumerate() {
            let path = lsp::file_uri_to_path(&s.uri).unwrap_or_default();
            let rel = path.strip_prefix(&root).unwrap_or(&path).to_string_lossy().to_string();
            let ctx = match &s.container {
                Some(c) => Some(c.clone()),
                None if i < 40 => {
                    let text = match self.files.iter().find(|f| f.is_doc() && lsp::same_uri(&f.uri, &s.uri)) {
                        Some(f) => f.editor.buffer.line(s.line as usize).unwrap_or_default(),
                        None => lines_of
                            .entry(s.uri.clone())
                            .or_insert_with(|| {
                                let small = std::fs::metadata(&path).is_ok_and(|m| m.len() < 1 << 20);
                                if small { std::fs::read_to_string(&path).map(|t| t.lines().map(str::to_string).collect()).unwrap_or_default() } else { Vec::new() }
                            })
                            .get(s.line as usize)
                            .cloned()
                            .unwrap_or_default(),
                    };
                    let t = text.trim();
                    (!t.is_empty()).then(|| if t.chars().count() > 48 { t.chars().take(47).collect::<String>() + "…" } else { t.to_string() })
                }
                None => None,
            };
            details.push(match ctx {
                Some(c) => format!("{c}  ·  {rel}:{}", s.line + 1),
                None => format!("{rel}:{}", s.line + 1),
            });
        }
        let accept = self.lsp_ui.ws_accept_when_ready && !waiting && self.lsp_ui.ws_due.is_none();
        let Some(sp) = self.symbols.as_mut().filter(|s| s.workspace) else { return };
        sp.all = all
            .iter()
            .zip(details)
            .map(|(s, detail)| lsp::SymbolInfo { name: s.name.clone(), detail: Some(detail), kind: s.kind, line: s.line, col: s.col, depth: 0 })
            .collect();
        sp.uris = all.into_iter().map(|s| s.uri).collect();
        sp.loading = waiting;
        sp.no_server = no_server;
        // Servers match loosely (camel humps, fuzzy): keep their list as is.
        sp.matches = (0..sp.all.len()).collect();
        sp.selected = sp.selected.min(sp.matches.len().saturating_sub(1));
        if accept {
            self.lsp_ui.ws_accept_when_ready = false;
            self.ws_symbol_accept();
        }
        self.request_redraw();
    }

    /// Enter in the workspace symbol panel. Typed faster than the servers
    /// answer: the first result for what was typed, once it comes.
    pub(crate) fn ws_symbol_accept(&mut self) {
        let typed = self.symbols.as_ref().map(|s| s.query.trim().to_string()).unwrap_or_default();
        if !typed.is_empty() && (self.lsp_ui.ws_due.is_some() || self.lsp_ui.ws_waiting > 0 || typed != self.lsp_ui.ws_query) {
            self.lsp_ui.ws_accept_when_ready = true;
            if self.lsp_ui.ws_due.is_some() || typed != self.lsp_ui.ws_query {
                self.lsp_ui.ws_due = Some(Instant::now());
            }
            return;
        }
        let target = self.symbols.as_ref().and_then(|sp| {
            let &i = sp.matches.get(sp.selected)?;
            Some(Location { uri: sp.uris.get(i)?.clone(), line: sp.all.get(i)?.line, col: sp.all.get(i)?.col })
        });
        self.symbols = None;
        if let Some(loc) = target {
            self.record_nav();
            self.nav_jump(&loc);
        }
        self.request_redraw();
    }

    // ------------------------------------------------------------------
    // Document highlights

    fn highlight_tick(&mut self, now: Instant, wake: &mut Option<Instant>) {
        let f = self.active_file();
        let sel = *f.editor.buffer.selections.primary();
        if !self.user_settings.document_highlights || !f.is_doc() || !sel.is_empty() || self.symbols.is_some() || self.palette.is_some() {
            if self.lsp_ui.hl_key.take().is_some() {
                self.lsp_ui.highlights = Highlights::default();
                self.lsp_ui.hl_due = None;
                self.request_redraw();
            }
            return;
        }
        let version = f.editor.buffer.version();
        if self.lsp_ui.hl_key.as_ref().is_none_or(|(u, v, h)| *u != f.uri || *v != version || *h != sel.head) {
            let (line, col) = f.editor.buffer.offset_to_line_col(sel.head);
            let uri = f.uri.clone();
            let hl = &self.lsp_ui.highlights;
            // Still on one of the highlighted places: nothing changes.
            let inside = hl.uri == uri && hl.version == version && hl.ranges.iter().any(|r| r.0 == line as u32 && (r.1..=r.2).contains(&(col as u32)));
            let had = !hl.ranges.is_empty() || hl.word.is_some();
            let stale = hl.version != version || hl.uri != uri;
            self.lsp_ui.hl_key = Some((uri, version, sel.head));
            if !inside {
                // Edited: the old places are wrong now. Moved: they stay
                // until the new answer, so the tint doesn't blink.
                if stale {
                    self.lsp_ui.highlights = Highlights::default();
                    if had {
                        self.request_redraw();
                    }
                }
                self.lsp_ui.hl_due = Some(now + HL_DEBOUNCE);
            }
        }
        if let Some(d) = self.lsp_ui.hl_due {
            if now >= d {
                self.lsp_ui.hl_due = None;
                self.request_highlights();
            } else {
                *wake = Some(wake.map_or(d, |w| w.min(d)));
            }
        }
    }

    fn request_highlights(&mut self) {
        let f = self.active_file();
        let buf = &f.editor.buffer;
        let head = buf.selections.primary().head;
        let (ws, we) = crate::word_bounds(buf, head);
        let word: String = buf.rope().slice(ws..we).to_string();
        let (uri, version) = (f.uri.clone(), buf.version());
        if word.is_empty() || !word.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '$') || word.chars().all(|c| c.is_ascii_digit()) {
            if !self.lsp_ui.highlights.ranges.is_empty() || self.lsp_ui.highlights.word.is_some() {
                self.lsp_ui.highlights = Highlights::default();
                self.request_redraw();
            }
            return;
        }
        let server = self.active_servers().into_iter().find(|b| b.key() != crate::exthost::KEY && b.supports("textDocument/documentHighlight")).map(|b| b.key());
        let Some(key) = server else {
            self.lsp_ui.highlights = Highlights { uri, version, ranges: Vec::new(), word: Some(word) };
            self.request_redraw();
            return;
        };
        self.lsp_ui.hl_seq += 1;
        let seq = self.lsp_ui.hl_seq;
        let (line, col) = self.cursor_lsp();
        let proxy = self.proxy.clone();
        if let Some(b) = self.lsps.get(key) {
            let asked = uri.clone();
            b.request_raw("textDocument/documentHighlight", json!({ "textDocument": { "uri": uri }, "position": { "line": line, "character": col } }), move |v| {
                let ranges = v.as_ref().and_then(parse_highlights);
                let _ = proxy.send_event(UserEvent::LspUi(LspUiEvent::Highlights { seq, uri: asked, version, ranges }));
            });
        }
    }

    // ------------------------------------------------------------------
    // File renames

    /// The servers that hear about renaming `old` to `new`: a file's own
    /// kind, a folder's every one.
    fn rename_servers(&self, old: &Path, new: &Path, is_dir: bool) -> Vec<&'static str> {
        let mut keys: Vec<&'static str> = if is_dir { self.lsps.keys().copied().collect() } else { self.lsp_keys_for(new).into_iter().chain(self.lsp_keys_for(old)).collect() };
        keys.sort();
        keys.dedup();
        keys
    }

    /// A file or folder is about to be renamed / moved from `old` to `new`
    /// (call before the rename on disk): ask the servers for the edits that
    /// go with it — imports of it — applied when they come, if the rename
    /// happened (`willRenameFiles`).
    pub(crate) fn lsp_will_rename_files(&mut self, old: &Path, new: &Path) {
        let files = json!({ "files": [{ "oldUri": lsp::path_to_file_uri(old), "newUri": lsp::path_to_file_uri(new) }] });
        for key in self.rename_servers(old, new, old.is_dir()) {
            let Some(b) = self.lsps.get(key).filter(|b| b.provides("workspace/willRenameFiles")) else { continue };
            let proxy = self.proxy.clone();
            let (o, n) = (old.to_path_buf(), new.to_path_buf());
            tracing::info!("willRenameFiles → {key}");
            b.request_raw("workspace/willRenameFiles", files.clone(), move |v| {
                let edits = v.map(|v| lsp::parse_workspace_edit(&v)).unwrap_or_default();
                let _ = proxy.send_event(UserEvent::LspUi(LspUiEvent::RenameEdits { edits, old: o, new: n }));
            });
        }
    }

    /// `old` was renamed / moved to `new` on disk: tell the servers
    /// (`didRenameFiles`). Call before the open documents follow it.
    pub(crate) fn lsp_did_rename_files(&mut self, old: &Path, new: &Path) {
        let files = json!({ "files": [{ "oldUri": lsp::path_to_file_uri(old), "newUri": lsp::path_to_file_uri(new) }] });
        for key in self.rename_servers(old, new, new.is_dir()) {
            if let Some(b) = self.lsps.get(key).filter(|b| b.provides("workspace/didRenameFiles")) {
                b.notify("workspace/didRenameFiles", files.clone());
            }
        }
    }

    fn apply_rename_edits(&mut self, edits: lsp::WorkspaceEdits, old: &Path, new: &Path) {
        // The rename didn't happen (it failed on disk): nothing to update.
        if !new.exists() {
            return;
        }
        // Edits to the moved file itself name it by its old path.
        let edits: lsp::WorkspaceEdits = edits
            .into_iter()
            .filter(|(_, list)| !list.is_empty())
            .map(|(uri, list)| {
                let uri = match lsp::file_uri_to_path(&uri) {
                    Some(p) if p.starts_with(old) => lsp::path_to_file_uri(&crate::explorer::moved_path(&p, old, new)),
                    _ => uri,
                };
                (uri, list)
            })
            .collect();
        let n: usize = edits.iter().map(|(_, l)| l.len()).sum();
        eprintln!("STATE lsp_ui rename-edits: {n} edits in {} files", edits.len());
        if edits.is_empty() {
            return;
        }
        let name = new.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        self.apply_workspace_edits(&edits, &format!("Updated imports for {name}"));
        self.sync_lsp_after_edit();
        self.request_redraw();
    }

    // ------------------------------------------------------------------
    // Language of a buffer

    pub(crate) fn open_language_picker(&mut self) {
        let f = self.active_file();
        if !f.is_doc() {
            return;
        }
        let current = ide_lsp_client::registry::language_override(&f.path);
        let mut items = vec!["Auto Detect".to_string()];
        let mut details = vec![String::new()];
        let mut langs: Vec<Option<&'static str>> = vec![None];
        for (label, ext) in LANGUAGES {
            items.push(label.to_string());
            details.push(format!(".{ext}"));
            langs.push(Some(ext));
        }
        let cur = match current {
            Some(ext) => LANGUAGES.iter().find(|(_, e)| *e == ext).map(|(l, _)| l.to_string()),
            None => Some("Auto Detect".to_string()),
        };
        self.lsp_ui.pick_languages = langs;
        self.open_pick(PickKind::Language, "Select the language of this file…", items, details, cur);
    }

    pub(crate) fn language_pick_accept(&mut self, idx: usize) {
        if let Some(choice) = self.lsp_ui.pick_languages.get(idx).copied() {
            self.set_language(choice);
        }
    }

    /// Set (or, with `None`, clear) the active buffer's language: it is
    /// highlighted again and handed to the servers of that language.
    pub(crate) fn set_language(&mut self, ext: Option<&'static str>) {
        let idx = self.active_idx;
        let path = self.files[idx].path.clone();
        if !self.files[idx].is_doc() || ide_lsp_client::registry::language_override(&path) == ext {
            return;
        }
        // The old servers let go of it.
        let uri = self.files[idx].uri.clone();
        for b in self.servers_for(&path) {
            b.notify_did_close(uri.clone());
        }
        ide_lsp_client::registry::set_language_override(&path, ext);
        let f = &mut self.files[idx];
        f.diagnostics.clear();
        f.inlays.clear();
        f.colors.clear();
        f.colors_version = None;
        // Problems the old servers reported go from the Problems panel too.
        self.project_diags.remove(&uri);
        self.diag_gen += 1;
        if let Some(r) = self.renderer.as_mut() {
            r.invalidate_highlights();
        }
        self.ensure_lsp_for(&path);
        self.open_in_servers(idx);
        let label = match ext {
            Some(e) => LANGUAGES.iter().find(|(_, x)| *x == e).map(|(l, _)| *l).unwrap_or(e),
            None => "detected from the file name",
        };
        self.toast(ToastKind::Info, format!("Language: {label}"));
        self.request_redraw();
    }

    /// A file without a known extension: its `#!` line may name the
    /// language. Called before its servers are looked for.
    pub(crate) fn detect_language_from_content(&self, path: &Path, buffer: &ide_buffer::Buffer) {
        // Only a name without an extension (`x.rb` is Ruby whatever it
        // starts with); known dotfiles (`.zshrc`) have their language.
        if path.extension().is_some() || crate::syntax::Lang::from_path(path).is_some() || ide_lsp_client::registry::language_override(path).is_some() {
            return;
        }
        let first = buffer.line(0).unwrap_or_default();
        if let Some(ext) = shebang_ext(first.trim_end()) {
            tracing::info!("{}: language from #! line: {ext}", path.display());
            ide_lsp_client::registry::set_language_override(path, Some(ext));
        }
    }

    // ------------------------------------------------------------------
    // Save All

    /// Save every modified file; each one's formatter (format on save)
    /// runs before the next file is started.
    pub(crate) fn save_all_files(&mut self) {
        let queue: VecDeque<String> = self.files.iter().filter(|f| f.is_doc() && !f.untitled && f.editor.buffer.is_modified()).map(|f| f.uri.clone()).collect();
        self.lsp_ui.save_queue = queue;
        self.lsp_ui.save_count = 0;
        self.lsp_ui.save_all = true;
        self.save_all_step();
    }

    /// Save All (or a single save) is still waiting on a formatter or has
    /// files left to write.
    pub(crate) fn saving_all(&self) -> bool {
        !self.lsp_ui.save_queue.is_empty() || self.save_after_format.is_some()
    }

    /// The same, under the name the run / debug code asks by.
    pub(crate) fn save_all_in_progress(&self) -> bool {
        self.saving_all()
    }

    /// Save the next files, until one waits on its formatter.
    fn save_all_step(&mut self) {
        while self.save_after_format.is_none() {
            let Some(uri) = self.lsp_ui.save_queue.pop_front() else {
                if std::mem::take(&mut self.lsp_ui.save_all) && self.lsp_ui.save_count > 1 {
                    let n = self.lsp_ui.save_count;
                    self.toast(ToastKind::Info, format!("Saved {n} files"));
                }
                return;
            };
            let Some(i) = self.files.iter().position(|f| f.uri == uri && f.is_doc()) else { continue };
            if !self.files[i].editor.buffer.is_modified() {
                continue;
            }
            let prev = self.active_idx;
            self.active_idx = i;
            if self.save_active_file() {
                self.lsp_ui.save_count += 1;
            }
            self.active_idx = prev.min(self.files.len().saturating_sub(1));
        }
    }

    // ------------------------------------------------------------------
    // Events, timers, hooks

    pub(crate) fn lsp_ui_event(&mut self, ev: LspUiEvent) {
        match ev {
            LspUiEvent::Locations { kind, seq, locations } => {
                if self.lsp_ui.nav_pending != Some((kind, seq)) {
                    return;
                }
                self.lsp_ui.nav_pending = None;
                match locations {
                    Some(l) => self.show_locations(kind, dedup_locations(l)),
                    None => self.toast(ToastKind::Info, format!("Go to {} failed", kind.noun())),
                }
            }
            LspUiEvent::WsSymbols { generation, server, symbols } => {
                if generation != self.lsp_ui.ws_gen || !self.symbols.as_ref().is_some_and(|s| s.workspace) {
                    return;
                }
                self.lsp_ui.ws_waiting = self.lsp_ui.ws_waiting.saturating_sub(1);
                self.lsp_ui.ws_results.retain(|(k, _)| *k != server);
                self.lsp_ui.ws_results.push((server, symbols));
                self.ws_symbols_rebuild();
            }
            LspUiEvent::Highlights { seq, uri, version, ranges } => {
                if seq != self.lsp_ui.hl_seq || self.active_file().uri != uri || self.active_file().editor.buffer.version() != version {
                    return;
                }
                let buf = &self.active_file().editor.buffer;
                let word = match &ranges {
                    None => {
                        let head = buf.selections.primary().head;
                        let (ws, we) = crate::word_bounds(buf, head);
                        Some(buf.rope().slice(ws..we).to_string())
                    }
                    Some(_) => None,
                };
                let mut out = Vec::new();
                for (sl, sc, el, ec, write) in ranges.unwrap_or_default() {
                    for line in sl..=el {
                        let text = buf.line(line as usize).unwrap_or_default();
                        let text = text.trim_end_matches(['\n', '\r']);
                        let a = if line == sl { lsp::utf16_to_char_col(text, sc) } else { 0 };
                        let b = if line == el { lsp::utf16_to_char_col(text, ec) } else { text.chars().count() as u32 };
                        if b > a {
                            out.push((line, a, b, write));
                        }
                    }
                }
                self.lsp_ui.highlights = Highlights { uri, version, ranges: out, word };
                self.request_redraw();
            }
            LspUiEvent::RenameEdits { edits, old, new } => self.apply_rename_edits(edits, &old, &new),
            LspUiEvent::PrepareRename { seq, result } => self.prepare_rename_answer(seq, result),
        }
    }

    /// Timers: Save All going on, the symbol query, the highlights.
    pub(crate) fn lsp_ui_tick(&mut self, now: Instant) -> Option<Instant> {
        if !self.lsp_ui.save_queue.is_empty() && self.save_after_format.is_none() {
            self.save_all_step();
        }
        // A run / debug start that waited for Save All (`debug_ui.rs`).
        self.run_after_save_tick();
        let mut wake = None;
        if let Some(d) = self.lsp_ui.ws_due {
            if now >= d {
                self.lsp_ui.ws_due = None;
                self.ws_symbols_send();
            } else {
                wake = Some(d);
            }
        }
        self.highlight_tick(now, &mut wake);
        wake
    }

    /// Test hooks (`cmd lsp:…`): `hover:L:C` (the pointer resting on line
    /// L, 1-based, character column C), `lang:EXT|auto`, `inline:off|errors|all`.
    pub(crate) fn lsp_ui_hook(&mut self, rest: &str) {
        let (verb, arg) = rest.split_once(':').unwrap_or((rest, ""));
        match verb {
            "hover" => {
                let mut it = arg.split(':').map(|x| x.parse::<u32>().unwrap_or(0));
                let (l, c) = (it.next().unwrap_or(1).saturating_sub(1), it.next().unwrap_or(0));
                let has_server = self.active_server_with("textDocument/hover").is_some();
                self.hover_attach_diagnostics(l, c, has_server);
                if has_server {
                    let text = self.active_file().editor.buffer.line(l as usize).unwrap_or_default();
                    self.request_hover_at(l, lsp::char_to_utf16_col(&text, c as usize));
                }
            }
            "lang" => {
                let ext = LANGUAGES.iter().map(|(_, e)| *e).find(|e| *e == arg);
                self.set_language(ext);
            }
            "inline" => self.user_settings.inline_diagnostics = arg.to_string(),
            _ => eprintln!("SCRIPT ! unknown lsp hook {rest:?}"),
        }
        self.request_redraw();
    }

    pub(crate) fn lsp_ui_state_lines(&self) -> Vec<String> {
        let mut out = Vec::new();
        let f = self.active_file();
        if let Some(h) = &self.hover {
            for d in &h.diags {
                out.push(format!(
                    "STATE lsp_ui hover-diag: sev={} {:?} source={:?} related={}",
                    d.severity,
                    d.message.replace('\n', " ⏎ "),
                    diag_source_code(d),
                    diag_related(d).iter().map(|(u, l, _, m)| format!("{}:{} {m}", u.rsplit('/').next().unwrap_or(""), l + 1)).collect::<Vec<_>>().join(" | ")
                ));
            }
        }
        if let Some(r) = self.renderer.as_ref() {
            let (inline, status) = r.lsp_drawn();
            out.push(format!("STATE lsp_ui inline: mode={} drawn={inline:?}", self.user_settings.inline_diagnostics));
            out.push(format!("STATE lsp_ui status-diag: {status:?}"));
        }
        let hl = &self.lsp_ui.highlights;
        if hl.uri == f.uri {
            out.push(format!(
                "STATE lsp_ui highlights: ranges={:?} word={:?}",
                hl.ranges.iter().map(|r| format!("{}:{}-{}{}", r.0 + 1, r.1, r.2, if r.3 { "w" } else { "" })).collect::<Vec<_>>(),
                hl.word
            ));
        }
        if let Some(sp) = self.symbols.as_ref().filter(|s| s.workspace) {
            let rows: Vec<String> = sp.matches.iter().take(8).filter_map(|&i| sp.all.get(i)).map(|s| format!("{} [{}] {}", s.name, s.kind, s.detail.as_deref().unwrap_or(""))).collect();
            out.push(format!("STATE lsp_ui ws-symbols: query={:?} sent={:?} loading={} count={} rows={rows:?}", sp.query, self.lsp_ui.ws_query, sp.loading, sp.matches.len()));
        }
        if let Some(p) = self.palette.as_ref().filter(|p| matches!(p.pick, Some(PickKind::Location | PickKind::Language))) {
            let rows: Vec<String> = p.matches.iter().take(10).filter_map(|&i| Some(format!("{} — {}", p.items.get(i)?, p.details.get(i).map(String::as_str).unwrap_or("")))).collect();
            out.push(format!("STATE lsp_ui picker: {:?} {:?} rows={rows:?}", p.pick, p.placeholder));
        }
        if let Some(rb) = &self.rename_box {
            out.push(format!("STATE lsp_ui rename-box: line={} col={} text={:?}", rb.line + 1, rb.col, rb.text));
        }
        out.push(format!(
            "STATE lsp_ui language: override={:?} save_queue={}",
            ide_lsp_client::registry::language_override(&f.path),
            self.lsp_ui.save_queue.len()
        ));
        out
    }
}

/// What the renderer needs, borrowing only `ui` (the frame borrows the
/// rest of the app mutably).
pub fn view<'a>(ui: &'a LspUi, settings: &crate::settings::Settings, f: &crate::OpenFile) -> LspView<'a> {
    let inline = match settings.inline_diagnostics.as_str() {
        "off" => 0,
        "all" => 2,
        _ => 1,
    };
    let hl = &ui.highlights;
    let current = settings.document_highlights && hl.uri == f.uri && hl.version == f.editor.buffer.version() && (!hl.ranges.is_empty() || hl.word.is_some());
    LspView { inline, highlights: current.then_some(hl) }
}

/// The line the ⌘T panel shows instead of rows, if any.
pub fn ws_panel_status(sp: &SymbolPanel) -> Option<&'static str> {
    if sp.query.trim().is_empty() {
        Some("Type to search the symbols of every file in the workspace")
    } else if sp.no_server && sp.all.is_empty() {
        Some("No running language server searches the workspace")
    } else if sp.matches.is_empty() && sp.loading {
        Some("Searching…")
    } else if sp.matches.is_empty() {
        Some("No matching symbols")
    } else {
        None
    }
}

/// The same place once (servers can list a symbol's place twice).
fn dedup_locations(mut v: Vec<Location>) -> Vec<Location> {
    let mut seen: Vec<(String, u32)> = Vec::new();
    v.retain(|l| {
        let k = (lsp::normalize_uri(&l.uri), l.line);
        if seen.contains(&k) {
            false
        } else {
            seen.push(k);
            true
        }
    });
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edit(sl: u32, sc: u32, el: u32, ec: u32, t: &str) -> lsp::TextEdit {
        lsp::TextEdit { start_line: sl, start_col: sc, end_line: el, end_col: ec, new_text: t.to_string() }
    }

    #[test]
    fn edits_to_unopened_files_use_utf16_columns() {
        // `oldName` after an emoji (2 UTF-16 units, 1 char) and CJK (1 unit
        // each): LSP columns 12..19 on line 0, 7..14 on line 1.
        let text = "let s = \"😀\"; oldName();\nconst 日本 = oldName;\n";
        let l0 = "let s = \"😀\"; ".encode_utf16().count() as u32;
        let l1 = "const 日本 = ".encode_utf16().count() as u32;
        let edits = vec![edit(0, l0, 0, l0 + 7, "newName"), edit(1, l1, 1, l1 + 7, "newName")];
        assert_eq!(apply_lsp_edits_to_text(text, &edits), "let s = \"😀\"; newName();\nconst 日本 = newName;\n");
        // Plain ASCII and an insert + delete at one place keep working.
        let edits = vec![edit(0, 0, 0, 0, "// head\n"), edit(0, 0, 0, 3, "var")];
        assert_eq!(apply_lsp_edits_to_text("let x;\n", &edits), "// head\nvar x;\n");
        // Out of range: left out.
        assert_eq!(apply_lsp_edits_to_text("a\n", &[edit(9, 0, 9, 1, "z")]), "a\n");
        // A CRLF file keeps its CRLF, also for line breaks in the new text.
        let edits = vec![edit(0, 8, 0, 14, "./money"), edit(1, 0, 1, 0, "// a\r\n// b\n")];
        assert_eq!(apply_lsp_edits_to_text("import \"./util\";\r\nx();\r\n", &edits), "import \"./money\";\r\n// a\r\n// b\r\nx();\r\n");
    }

    #[test]
    fn edits_to_unopened_files_keep_their_line_endings() {
        // A CRLF file: untouched lines keep `\r\n`, and so do lines the
        // edit adds (whatever the server wrote).
        let text = "let a = oldName;\r\nlet b = 2;\r\nlet c = oldName;\r\n";
        let edits = vec![edit(0, 8, 0, 15, "newName"), edit(2, 8, 2, 15, "newName"), edit(1, 0, 1, 0, "// one\n// two\r\n")];
        assert_eq!(apply_lsp_edits_to_text(text, &edits), "let a = newName;\r\n// one\r\n// two\r\nlet b = 2;\r\nlet c = newName;\r\n");
        // A column past the end of a CRLF line is its end, before the `\r`.
        assert_eq!(apply_lsp_edits_to_text("ab\r\ncd\r\n", &[edit(0, 9, 0, 9, "!")]), "ab!\r\ncd\r\n");
        // A mixed file is not rewritten: only the edited bytes change.
        let mixed = "one\r\ntwo\nthree\r\n";
        assert_eq!(apply_lsp_edits_to_text(mixed, &[edit(1, 0, 1, 3, "TWO")]), "one\r\nTWO\nthree\r\n");
        // An edit spanning a line break replaces the `\r\n` as one.
        assert_eq!(apply_lsp_edits_to_text("a\r\nb\r\n", &[edit(0, 1, 1, 0, " ")]), "a b\r\n");
    }

    #[test]
    fn shebangs_name_languages() {
        assert_eq!(shebang_ext("#!/usr/bin/env python3"), Some("py"));
        assert_eq!(shebang_ext("#!/usr/bin/python3.12"), Some("py"));
        assert_eq!(shebang_ext("#!/bin/bash -e"), Some("sh"));
        assert_eq!(shebang_ext("#!/usr/bin/env -S node --no-warnings"), Some("js"));
        assert_eq!(shebang_ext("#!/usr/bin/env ruby"), None);
        assert_eq!(shebang_ext("print('x')"), None);
    }

    #[test]
    fn diagnostics_cover_their_range() {
        let d = Diagnostic { start_line: 2, start_col: 4, end_line: 2, end_col: 9, severity: 1, message: "m".into(), server: "t", source: Some("ts".into()), code: Some("2304".into()), unnecessary: false, raw: std::sync::Arc::new(json!({})) };
        assert!(diag_covers(&d, 2, 4) && diag_covers(&d, 2, 9) && !diag_covers(&d, 2, 3) && !diag_covers(&d, 1, 5));
        assert_eq!(diag_copy_text(&d), "m (ts(2304))");
        let zero = Diagnostic { end_col: 4, ..d.clone() };
        assert!(diag_covers(&zero, 2, 5));
        let multi = Diagnostic { end_line: 4, end_col: 1, ..d };
        assert!(diag_covers(&multi, 3, 100) && diag_covers(&multi, 4, 0) && !diag_covers(&multi, 4, 3));
    }

    #[test]
    fn workspace_symbols_and_highlights_parse() {
        let v = json!([
            { "name": "formatPrice", "kind": 12, "containerName": "utils", "location": { "uri": "file:///p/a.ts", "range": { "start": { "line": 3, "character": 16 }, "end": { "line": 3, "character": 27 } } } },
            { "name": "Cart", "kind": 5, "location": { "uri": "file:///p/b.ts" } }
        ]);
        let s = parse_ws_symbols(&v);
        assert_eq!(s.len(), 2);
        assert_eq!((s[0].line, s[0].col, s[0].container.as_deref()), (3, 16, Some("utils")));
        assert_eq!((s[1].line, s[1].kind), (0, 5));
        let h = json!([{ "range": { "start": { "line": 1, "character": 2 }, "end": { "line": 1, "character": 5 } }, "kind": 3 }, { "range": { "start": { "line": 4, "character": 0 }, "end": { "line": 4, "character": 3 } } }]);
        assert_eq!(parse_highlights(&h), Some(vec![(1, 2, 1, 5, true), (4, 0, 4, 3, false)]));
        assert_eq!(parse_highlights(&Value::Null), None);
        assert!(ws_rank("cart", "Cart") < ws_rank("cart", "CartItem") && ws_rank("cart", "CartItem") < ws_rank("cart", "useCart"));
    }
}

/// Whether `prefix` (a line-comment token) starts before char column `col`
/// of `line`, outside a string: the caret is in a line comment.
pub(crate) fn line_comment_before(line: &str, col: usize, prefix: &str) -> bool {
    let chars: Vec<char> = line.chars().take(col).collect();
    let pre: Vec<char> = prefix.chars().collect();
    let mut quote: Option<char> = None;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        match quote {
            Some(q) => {
                if c == '\\' {
                    i += 1;
                } else if c == q {
                    quote = None;
                }
            }
            None => {
                if c == '"' || c == '\'' || c == '`' {
                    quote = Some(c);
                } else if chars[i..].starts_with(&pre) {
                    return true;
                }
            }
        }
        i += 1;
    }
    false
}

#[cfg(test)]
mod comment_tests {
    use super::line_comment_before;

    #[test]
    fn line_comments_found_from_the_text() {
        assert!(line_comment_before("let x = 1; // some wor", 22, "//"));
        assert!(!line_comment_before("let x = 1; // some wor", 8, "//"));
        assert!(!line_comment_before("let u = \"http://x\"; fo", 23, "//"));
        assert!(line_comment_before("x = 1  # pri", 12, "#"));
        assert!(!line_comment_before("s = '#' + pri", 13, "#"));
    }
}
