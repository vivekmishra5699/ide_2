//! The outline in the app (`outline.rs` is the model):
//!
//! * every open document's symbols, from tree-sitter on a worker (no
//!   server needed), from the language server's `documentSymbol` when one
//!   answers, merged when the server's answer is older than the text
//!   (`outline_for`);
//! * Go to Symbol (⇧⌘O) on that model: `@kind` filters, `:` grouping,
//!   the highlighted symbol previewed in the editor (Esc puts it back);
//! * clickable breadcrumbs: a drop-down of the segment's siblings (files
//!   of the folder, symbols of the level), right-click copies the path;
//! * the Outline side-bar view: the symbol tree following the caret,
//!   filter, sort, problem counts, a sticky parent row; its second tab is
//!   the call hierarchy (`callHierarchy/*`);
//! * next / previous symbol, select enclosing symbol, fold the functions,
//!   fold level N; the grammar's fold ranges handed to the editors.
//!
//! Drawing is `renderer/outline_view.rs`.

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use winit::event::{ElementState, MouseScrollDelta};
use winit::keyboard::{Key, NamedKey};

use crate::commands::{Command, KeyInput};
use crate::field::{FieldEvent, FieldState};
use crate::outline::{self, Outline, Source, Symbol};
use crate::{lsp, syntax, App, SidebarView, ToastKind, UserEvent};

/// Typing pauses this long before the outline is computed again.
const PARSE_DEBOUNCE: Duration = Duration::from_millis(150);
/// And this long before the server is asked again (panel or picker open).
const SERVER_DEBOUNCE: Duration = Duration::from_millis(450);
/// Two clicks on a row this close together are a double-click.
const DOUBLE_CLICK: Duration = Duration::from_millis(450);

/// Panel layout (shared with `outline_view.rs`): the header (tabs and
/// buttons) under the title bar, the filter box, then the rows.
pub const HEADER_TOP: f32 = 28.0;
pub const HEADER_H: f32 = 28.0;
pub const FILTER_H: f32 = 26.0;
pub const LIST_TOP: f32 = HEADER_TOP + HEADER_H + FILTER_H + 10.0;
pub const ROW_H: f32 = 22.0;
/// Most ancestors pinned over the rows.
pub const MAX_STICKY: usize = 3;

/// Answers from the worker and the servers (`UserEvent::Outline`).
#[derive(Debug, Clone)]
pub enum OutlineEvent {
    /// Tree-sitter's outline of a document version.
    Parsed(Outline),
    /// A server's `documentSymbol` answer for the document at `version`.
    Server { uri: String, version: u64, value: Option<Value> },
    /// `prepareCallHierarchy` for request `seq`.
    CallsPrepared { seq: u64, items: Option<Vec<Value>> },
    /// Incoming / outgoing calls of node `node` for request `seq`.
    Calls { seq: u64, node: usize, items: Option<Vec<Value>> },
    /// `foldingRange` for a document without a grammar.
    Folding { uri: String, version: u64, ranges: Vec<(u32, u32)> },
}

/// Click targets drawn by `outline_view.rs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutlineHit {
    /// The panel's background (takes the keyboard).
    Panel,
    /// Outline / Calls tabs.
    Tab(u8),
    Follow,
    Sort,
    CollapseAll,
    Filter,
    /// A row (index into the rows shown) and its disclosure triangle.
    Row(u32),
    Twisty(u32),
    /// Calls tab: direction toggle, rows, triangles.
    CallsDirection,
    CallRow(u32),
    CallTwisty(u32),
    /// Breadcrumbs: a path segment (component index of the file's path
    /// relative to the folder) or a symbol segment (scope index, its
    /// first line).
    CrumbPath(u16),
    CrumbSym(u16, u32),
    /// A row of the breadcrumb drop-down, and the area around it.
    CrumbItem(u16),
    CrumbBackdrop,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SortBy {
    #[default]
    Position,
    Name,
    Kind,
}

impl SortBy {
    pub fn label(self) -> &'static str {
        match self {
            SortBy::Position => "position",
            SortBy::Name => "name",
            SortBy::Kind => "kind",
        }
    }
}

/// One row of the panel.
#[derive(Debug, Clone, Copy)]
pub struct Row {
    pub sym: u32,
    pub depth: u16,
    pub has_children: bool,
    pub expanded: bool,
    /// Problems inside the symbol (its whole range).
    pub errors: u16,
    pub warnings: u16,
    /// The filter matched this one (not only a descendant).
    pub matched: bool,
}

/// The Outline view's state.
pub struct Panel {
    pub focused: bool,
    /// 0 outline, 1 call hierarchy.
    pub tab: u8,
    pub follow: bool,
    pub sort: SortBy,
    pub filter: String,
    pub filter_field: FieldState,
    /// First row shown.
    pub scroll: usize,
    /// The selected symbol (index in the outline).
    pub selected: Option<u32>,
    collapsed: HashSet<u64>,
    collapsed_gen: u64,
    /// Rows shown, and for each symbol its row (`u32::MAX`: hidden).
    pub rows: Vec<Row>,
    pub sym_row: Vec<u32>,
    rows_key: Option<(String, u64, Source, String, SortBy, u64, u64, usize)>,
    /// Where the caret was when the selection last followed it.
    follow_key: Option<(String, u64, u32)>,
    /// Scroll the selection into view at the next layout.
    reveal: bool,
    last_click: Option<(u32, Instant)>,
    /// Rows that fit (from the window height).
    pub visible: usize,
    /// When the rows were last rebuilt, and how long it took (`dump`).
    pub build_us: u128,
}

impl Default for Panel {
    fn default() -> Self {
        Panel {
            focused: false,
            tab: 0,
            follow: true,
            sort: SortBy::Position,
            filter: String::new(),
            filter_field: FieldState::default(),
            scroll: 0,
            selected: None,
            collapsed: HashSet::new(),
            collapsed_gen: 0,
            rows: Vec::new(),
            sym_row: Vec::new(),
            rows_key: None,
            follow_key: None,
            reveal: false,
            last_click: None,
            visible: 20,
            build_us: 0,
        }
    }
}

impl Panel {
    /// Row of the selected symbol.
    pub fn selected_row(&self) -> Option<usize> {
        let s = self.selected? as usize;
        let r = *self.sym_row.get(s)?;
        (r != u32::MAX).then_some(r as usize)
    }

    /// Ancestors of the first row shown that start above it: pinned over
    /// the list while scrolling (outermost first).
    pub fn sticky(&self, o: &Outline) -> Vec<u32> {
        let Some(first) = self.rows.get(self.scroll) else { return Vec::new() };
        let mut chain = Vec::new();
        let mut at = o.symbols.get(first.sym as usize).and_then(|s| s.parent);
        while let Some(p) = at {
            chain.push(p);
            at = o.symbols.get(p as usize).and_then(|s| s.parent);
        }
        chain.reverse();
        // Only those whose own row is scrolled off.
        chain.retain(|&p| self.sym_row.get(p as usize).is_some_and(|&r| r != u32::MAX && (r as usize) < self.scroll));
        chain.truncate(MAX_STICKY);
        chain
    }
}

/// One node of the call hierarchy.
#[derive(Debug, Clone)]
pub struct CallNode {
    pub name: String,
    pub detail: String,
    pub kind: u32,
    pub uri: String,
    pub line: u32,
    pub col: u32,
    /// The `CallHierarchyItem` as the server sent it.
    item: Value,
    pub depth: u16,
    /// `None` until asked.
    pub children: Option<Vec<usize>>,
    pub expanded: bool,
    pub loading: bool,
}

/// The call hierarchy (the panel's second tab).
#[derive(Default)]
pub struct CallTree {
    pub nodes: Vec<CallNode>,
    pub roots: Vec<usize>,
    /// Callees rather than callers (callers first, as VS Code).
    pub outgoing: bool,
    /// What the tab says instead of rows ("not supported…").
    pub status: String,
    seq: u64,
    server: Option<&'static str>,
    /// Nodes shown, in order.
    pub rows: Vec<usize>,
    pub scroll: usize,
    pub selected: Option<usize>,
}

impl CallTree {
    fn flatten(&mut self) {
        let mut out = Vec::new();
        fn walk(t: &CallTree, i: usize, out: &mut Vec<usize>) {
            out.push(i);
            if t.nodes[i].expanded {
                if let Some(ch) = &t.nodes[i].children {
                    for &c in ch {
                        walk(t, c, out);
                    }
                }
            }
        }
        for &r in &self.roots {
            walk(self, r, &mut out);
        }
        self.rows = out;
    }
}

/// An entry of the breadcrumb drop-down.
#[derive(Debug, Clone)]
pub struct CrumbItem {
    pub label: String,
    pub detail: String,
    /// Symbol kind, or 0 for a file and 1 for a folder.
    pub kind: u32,
    pub path: Option<PathBuf>,
    pub pos: Option<(u32, u32)>,
    /// The entry the segment stands for.
    pub current: bool,
}

/// The breadcrumb drop-down.
#[derive(Debug, Clone)]
pub struct CrumbMenu {
    pub x: f32,
    pub y: f32,
    pub items: Vec<CrumbItem>,
    pub selected: usize,
    pub scroll: usize,
    /// "symbols" or "files" (`dump`).
    pub what: &'static str,
}

pub const CRUMB_ROWS: usize = 14;

/// Go to Symbol on the outline: query parsing, grouping, preview.
#[derive(Debug, Default)]
pub struct PickerState {
    /// Where the editor was before previewing: file, selections, top line.
    restore: Option<(usize, Vec<ide_buffer::selection::Selection>, u32)>,
    pub grouped: bool,
    pub kinds: Option<&'static [u32]>,
    /// Match position → group label (`functions (3)`) for a group's first.
    pub groups: Vec<(usize, String)>,
    /// The outline the rows came from (version), to refresh in place.
    version: u64,
    source: Option<Source>,
}

impl PickerState {
    pub fn group_label(&self, m: usize) -> Option<&str> {
        self.groups.iter().find(|(i, _)| *i == m).map(|(_, l)| l.as_str())
    }
}

/// Per document: what each source said, and the merge.
#[derive(Default)]
struct Doc {
    ts: Option<Outline>,
    server: Option<(u64, Vec<Symbol>)>,
    merged: Option<Outline>,
    /// Version last sent to the worker / asked of the server (symbols,
    /// fold ranges).
    sent: Option<u64>,
    asked: Option<u64>,
    folds_asked: Option<u64>,
    /// Since when the job for the current version waits for the editor's
    /// highlighter to have its tree (`TREE_WAIT`).
    tree_wait: Option<Instant>,
}

/// A large document's outline is made from the tree the editor's
/// highlighter parsed (shared, not parsed and kept a second time: ~50
/// bytes per source byte, 33 MB for a 14,000-line Rust file). The active
/// document waits this long for it after an edit, and `TREE_WAIT_FIRST`
/// while the highlighter's first parse of it runs; then it parses itself.
const TREE_WAIT: Duration = Duration::from_millis(300);
const TREE_WAIT_FIRST: Duration = Duration::from_secs(3);
/// Below this size a second tree costs little: no waiting.
const SHARE_TREE_BYTES: usize = 64 << 10;

#[derive(Default)]
pub struct OutlineUi {
    worker: Option<outline::Worker>,
    docs: HashMap<String, Doc>,
    parse_due: Option<Instant>,
    server_due: Option<Instant>,
    folds_due: Option<Instant>,
    /// Documents someone wants an outline for besides the active one.
    wanted: HashSet<String>,
    files_seen: usize,
    pub panel: Panel,
    pub calls: CallTree,
    pub crumbs: Option<CrumbMenu>,
    /// Parses delivered (tests).
    parsed: u64,
}

/// What the renderer draws (`ViewExtras::outline`).
pub struct OutlineView<'a> {
    pub panel: &'a Panel,
    pub outline: Option<&'a Outline>,
    /// The active file has no outline at all (no grammar, no server).
    pub unsupported: bool,
    pub calls: &'a CallTree,
    pub crumbs: Option<&'a CrumbMenu>,
    /// The file's run marks and their states (`test_ui.rs`): a test or
    /// suite row shows the same state as its gutter mark. `None` when the
    /// file has no run marks (then `Symbol::test` decides).
    pub marks: Option<&'a crate::test_ui::PaneView>,
}

/// What `outline_view.rs` draws for the active file `f` (`marks`: its
/// run marks, when the tests view has them).
pub(crate) fn view<'a>(ui: &'a OutlineUi, f: &crate::OpenFile, marks: Option<&'a crate::test_ui::PaneView>) -> OutlineView<'a> {
    let o = ui.docs.get(&f.uri).and_then(|d| d.merged.as_ref());
    let unsupported = o.is_none() && (!f.is_doc() || syntax::Lang::from_path(&f.path).is_none());
    OutlineView {
        panel: &ui.panel,
        outline: o,
        unsupported,
        calls: &ui.calls,
        crumbs: ui.crumbs.as_ref(),
        marks,
    }
}

/// Case-insensitive subsequence match.
pub fn fuzzy(q: &str, name: &str) -> bool {
    if q.is_empty() {
        return true;
    }
    let mut it = name.chars().flat_map(|c| c.to_lowercase());
    q.chars().flat_map(|c| c.to_lowercase()).all(|qc| it.any(|c| c == qc))
}

fn key_of(uri: &str, o: &Outline, i: usize) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    uri.hash(&mut h);
    for n in o.name_path(i) {
        n.hash(&mut h);
    }
    h.finish()
}

/// The panel's rows for `o`: pre-order, children sorted by `sort`,
/// collapsed subtrees left out (all shown while filtering: matches and
/// their ancestors), problems counted per symbol.
pub fn build_rows(o: &Outline, uri: &str, filter: &str, sort: SortBy, collapsed: &HashSet<u64>, diags: &[(u32, u32)]) -> (Vec<Row>, Vec<u32>) {
    let n = o.symbols.len();
    // Problems: each one counts for the innermost symbol around it and
    // every ancestor.
    let mut errs = vec![0u16; n];
    let mut warns = vec![0u16; n];
    for &(line, sev) in diags {
        if sev > 2 {
            continue;
        }
        for i in o.path_at(line) {
            if sev == 1 {
                errs[i] = errs[i].saturating_add(1);
            } else {
                warns[i] = warns[i].saturating_add(1);
            }
        }
    }
    // Filter: matches and their ancestors.
    let filtering = !filter.trim().is_empty();
    let mut keep = vec![!filtering; n];
    let mut matched = vec![false; n];
    if filtering {
        let q = filter.trim();
        for i in 0..n {
            if fuzzy(q, &o.symbols[i].name) {
                matched[i] = true;
                let mut at = Some(i);
                while let Some(j) = at {
                    if keep[j] {
                        break;
                    }
                    keep[j] = true;
                    at = o.symbols[j].parent.map(|p| p as usize);
                }
            }
        }
    }
    let mut rows = Vec::new();
    let mut sym_row = vec![u32::MAX; n];
    fn walk(o: &Outline, uri: &str, parent: Option<usize>, depth: u16, cx: &mut (Vec<Row>, &mut Vec<u32>, &[bool], &[bool], &[u16], &[u16], SortBy, &HashSet<u64>, bool)) {
        let mut kids = o.children_of(parent);
        kids.retain(|&i| cx.2[i]);
        match cx.6 {
            SortBy::Position => {}
            SortBy::Name => kids.sort_by_cached_key(|&i| o.symbols[i].name.to_lowercase()),
            SortBy::Kind => kids.sort_by_cached_key(|&i| (outline::kind_group_rank(o.symbols[i].kind), o.symbols[i].kind, o.symbols[i].name.to_lowercase())),
        }
        for i in kids {
            let has_children = o.symbols[i].next as usize > i + 1 && o.children_of(Some(i)).iter().any(|&c| cx.2[c]);
            let expanded = has_children && (cx.8 || !cx.7.contains(&key_of(uri, o, i)));
            cx.1[i] = cx.0.len() as u32;
            cx.0.push(Row { sym: i as u32, depth, has_children, expanded, errors: cx.4[i], warnings: cx.5[i], matched: cx.3[i] });
            if expanded {
                walk(o, uri, Some(i), depth + 1, cx);
            }
        }
    }
    let mut cx = (std::mem::take(&mut rows), &mut sym_row, &keep[..], &matched[..], &errs[..], &warns[..], sort, collapsed, filtering);
    walk(o, uri, None, 0, &mut cx);
    let rows = cx.0;
    (rows, sym_row)
}

impl App {
    /// The outline of `files[file_idx]`: the server's symbols when it
    /// answered for this version, tree-sitter's otherwise (with the
    /// server's names and kinds where they match), `None` before the first
    /// parse. Check `version` against the buffer for freshness; `folds`
    /// are the grammar's fold ranges; test functions have `test` set.
    #[allow(dead_code)]
    pub(crate) fn outline_for(&self, file_idx: usize) -> Option<&Outline> {
        let f = self.files.get(file_idx)?;
        self.outline.docs.get(&f.uri)?.merged.as_ref()
    }

    /// Have `files[file_idx]` outlined too (it is not the active one).
    #[allow(dead_code)]
    pub(crate) fn outline_request(&mut self, file_idx: usize) {
        if let Some(f) = self.files.get(file_idx) {
            self.outline.wanted.insert(f.uri.clone());
        }
    }

    fn outline_worker(&mut self) -> Option<&outline::Worker> {
        if self.outline.worker.is_none() {
            let proxy = self.proxy.clone();
            self.outline.worker = outline::Worker::spawn(Box::new(move |o| {
                let _ = proxy.send_event(UserEvent::Outline(OutlineEvent::Parsed(o)));
            }));
        }
        self.outline.worker.as_ref()
    }

    /// The panel is on screen.
    pub(crate) fn outline_panel_shown(&self) -> bool {
        self.sidebar_visible && self.sidebar_view == SidebarView::Outline
    }

    fn outline_picker_open(&self) -> bool {
        self.symbols.as_ref().is_some_and(|s| s.outline.is_some())
    }

    /// Timers and follow-ups: parse the active document after edits, ask
    /// the server while the panel or the picker shows, keep the panel's
    /// selection on the caret.
    pub(crate) fn outline_tick(&mut self, now: Instant) -> Option<Instant> {
        let mut wake: Option<Instant> = None;
        let soon = |w: &mut Option<Instant>, d: Instant| *w = Some(w.map_or(d, |x| x.min(d)));
        // Closed documents: their outlines and trees go.
        if self.files.len() != self.outline.files_seen {
            self.outline.files_seen = self.files.len();
            let open: HashSet<&str> = self.files.iter().map(|f| f.uri.as_str()).collect();
            let gone: Vec<String> = self.outline.docs.keys().filter(|u| !open.contains(u.as_str())).cloned().collect();
            for u in gone {
                self.outline.docs.remove(&u);
                self.outline.wanted.remove(&u);
                if let Some(w) = self.outline.worker.as_ref() {
                    w.forget(&u);
                }
            }
        }
        // Tree-sitter: the active document, and any other asked for.
        let mut targets: Vec<usize> = Vec::new();
        if self.files.get(self.active_idx).is_some_and(|f| f.is_doc()) {
            targets.push(self.active_idx);
        }
        if !self.outline.wanted.is_empty() {
            for (i, f) in self.files.iter().enumerate() {
                if i != self.active_idx && f.is_doc() && self.outline.wanted.contains(&f.uri) {
                    targets.push(i);
                }
            }
        }
        let mut send: Vec<outline::Job> = Vec::new();
        let mut pending = false;
        for i in targets {
            let f = &self.files[i];
            let Some(lang) = syntax::Lang::from_path(&f.path) else { continue };
            let v = f.editor.buffer.version();
            let d = self.outline.docs.entry(f.uri.clone()).or_default();
            if d.sent == Some(v) {
                continue;
            }
            // A document seen for the first time goes at once.
            if d.sent.is_some() && d.ts.is_some() {
                match self.outline.parse_due {
                    Some(due) if now >= due => {}
                    Some(due) => {
                        pending = true;
                        soon(&mut wake, due);
                        continue;
                    }
                    None => {
                        let due = now + PARSE_DEBOUNCE;
                        self.outline.parse_due = Some(due);
                        pending = true;
                        soon(&mut wake, due);
                        continue;
                    }
                }
            }
            // The highlighter's tree when it has this version (the frame
            // after an edit), else wait for it a moment.
            let tree = self.renderer.as_ref().and_then(|r| r.syntax_tree_of(&f.uri, v));
            if tree.is_none() && i == self.active_idx && f.editor.buffer.rope().len_bytes() > SHARE_TREE_BYTES {
                let first = self.renderer.as_ref().is_some_and(|r| r.syntax_first_parse_pending(&f.uri));
                let since = *d.tree_wait.get_or_insert(now);
                if now.duration_since(since) < if first { TREE_WAIT_FIRST } else { TREE_WAIT } {
                    pending = true;
                    soon(&mut wake, now + Duration::from_millis(30));
                    continue;
                }
            }
            d.tree_wait = None;
            d.sent = Some(v);
            let file_name = f.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            send.push(outline::Job { uri: f.uri.clone(), lang, version: v, text: f.editor.buffer.rope().clone(), file_name, tree });
        }
        if !pending {
            self.outline.parse_due = None;
        }
        if !send.is_empty() {
            if let Some(w) = self.outline_worker() {
                for j in send {
                    w.request(j);
                }
            }
        }
        // The server, while its answer would be seen.
        if (self.outline_panel_shown() && self.outline.panel.tab == 0) || self.outline_picker_open() {
            let f = self.active_file();
            let v = f.editor.buffer.version();
            let asked = self.outline.docs.get(&f.uri).and_then(|d| d.asked);
            if f.is_doc() && asked != Some(v) && self.active_server_with("textDocument/documentSymbol").is_some() {
                let due = *self.outline.server_due.get_or_insert(now + if asked.is_none() { Duration::ZERO } else { SERVER_DEBOUNCE });
                if now >= due {
                    self.outline.server_due = None;
                    self.outline_ask_server();
                } else {
                    soon(&mut wake, due);
                }
            } else {
                self.outline.server_due = None;
            }
        } else {
            self.outline.server_due = None;
        }
        // No grammar: the server's fold ranges, when it has them.
        self.outline_server_folds(now, &mut wake);
        // Follow the caret.
        if self.outline_panel_shown() && self.outline.panel.follow && self.outline.panel.tab == 0 {
            self.outline_follow(false);
        }
        wake
    }

    /// A document without a grammar folds by its server's `foldingRange`
    /// (asked after edits settle) instead of by indentation.
    fn outline_server_folds(&mut self, now: Instant, wake: &mut Option<Instant>) {
        let f = self.active_file();
        if !f.is_doc() || syntax::Lang::from_path(&f.path).is_some() {
            return;
        }
        let v = f.editor.buffer.version();
        let uri = f.uri.clone();
        if self.outline.docs.get(&uri).and_then(|d| d.folds_asked) == Some(v) {
            return;
        }
        if self.active_server_with("textDocument/foldingRange").is_none() {
            return;
        }
        // After an edit, a pause first (the same as the symbols').
        let first = self.outline.docs.get(&uri).and_then(|d| d.folds_asked).is_none();
        let due = *self.outline.folds_due.get_or_insert(if first { now } else { now + SERVER_DEBOUNCE });
        if now < due {
            *wake = Some(wake.map_or(due, |w| w.min(due)));
            return;
        }
        self.outline.folds_due = None;
        let proxy = self.proxy.clone();
        let u = uri.clone();
        let Some(lsp) = self.active_server_with("textDocument/foldingRange") else { return };
        lsp.request_raw("textDocument/foldingRange", json!({ "textDocument": { "uri": uri } }), move |value| {
            let mut ranges: Vec<(u32, u32)> = value
                .as_ref()
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|r| Some((r.get("startLine")?.as_u64()? as u32, r.get("endLine")?.as_u64()? as u32)))
                        .filter(|(s, e)| e > s)
                        .collect()
                })
                .unwrap_or_default();
            ranges.sort_unstable();
            ranges.dedup_by(|b, a| {
                if a.0 == b.0 {
                    a.1 = a.1.max(b.1);
                    true
                } else {
                    false
                }
            });
            let _ = proxy.send_event(UserEvent::Outline(OutlineEvent::Folding { uri: u, version: v, ranges }));
        });
        self.outline.docs.entry(uri).or_default().folds_asked = Some(v);
    }

    /// Ask the active document's server for its symbols now.
    fn outline_ask_server(&mut self) {
        let f = self.active_file();
        let (uri, v) = (f.uri.clone(), f.editor.buffer.version());
        let Some(lsp) = self.active_server_with("textDocument/documentSymbol") else { return };
        let proxy = self.proxy.clone();
        let u = uri.clone();
        lsp.request_raw("textDocument/documentSymbol", json!({ "textDocument": { "uri": uri } }), move |value| {
            let _ = proxy.send_event(UserEvent::Outline(OutlineEvent::Server { uri: u, version: v, value }));
        });
        self.outline.docs.entry(uri).or_default().asked = Some(v);
    }

    /// Put the panel's selection on the symbol around the caret.
    fn outline_follow(&mut self, force: bool) {
        let f = self.active_file();
        let v = f.editor.buffer.version();
        let (line, _) = f.editor.buffer.offset_to_line_col(f.editor.buffer.selections.primary().head);
        let key = (f.uri.clone(), v, line as u32);
        if !force && self.outline.panel.follow_key.as_ref() == Some(&key) {
            return;
        }
        let Some(o) = self.outline.docs.get(&f.uri).and_then(|d| d.merged.as_ref()) else { return };
        if o.version != v {
            // An older text's ranges (typing; the parse for this version is
            // on its way and follows with `force`): they would select the
            // symbol the caret's line held before the edit.
            return;
        }
        let path = o.path_at(line as u32);
        let uri = f.uri.clone();
        // Show it: its ancestors open.
        let mut opened = false;
        for &a in path.iter().take(path.len().saturating_sub(1)) {
            let k = key_of(&uri, o, a);
            if self.outline.panel.collapsed.remove(&k) {
                opened = true;
            }
        }
        let p = &mut self.outline.panel;
        if opened {
            p.collapsed_gen += 1;
        }
        let sel = path.last().map(|&i| i as u32);
        if sel != p.selected || force {
            p.selected = sel;
            p.reveal = true;
            self.request_redraw();
        }
        self.outline.panel.follow_key = Some(key);
    }

    /// Answers from the worker and servers.
    pub(crate) fn outline_event(&mut self, ev: OutlineEvent) {
        match ev {
            OutlineEvent::Parsed(o) => {
                self.outline.parsed += 1;
                let uri = o.uri.clone();
                // Fold ranges to every view of the document at that version.
                for f in self.files.iter_mut().filter(|f| f.uri == uri && f.editor.buffer.version() == o.version) {
                    f.editor.set_syntax_folds(o.version, o.folds.clone());
                }
                let Some(d) = self.outline.docs.get_mut(&uri) else { return };
                d.ts = Some(o);
                self.outline_remerge(&uri);
            }
            OutlineEvent::Server { uri, version, value } => {
                let Some(value) = value else { return };
                let Some(fi) = self.files.iter().position(|f| f.uri == uri) else { return };
                let buf = &self.files[fi].editor.buffer;
                let syms = outline::from_lsp(&value, &|l| buf.line(l as usize).map(|t| t.trim_end_matches(['\n', '\r']).to_string()));
                let Some(d) = self.outline.docs.get_mut(&uri) else { return };
                if syms.is_empty() && d.ts.as_ref().is_some_and(|t| !t.symbols.is_empty()) {
                    // A server with nothing to say (still loading) does not
                    // replace a real outline.
                    return;
                }
                d.server = Some((version, syms));
                self.outline_remerge(&uri);
            }
            OutlineEvent::CallsPrepared { seq, items } => self.calls_prepared(seq, items),
            OutlineEvent::Calls { seq, node, items } => self.calls_answer(seq, node, items),
            OutlineEvent::Folding { uri, version, ranges } => {
                for f in self.files.iter_mut().filter(|f| f.uri == uri && f.editor.buffer.version() == version) {
                    f.editor.set_syntax_folds(version, ranges.clone());
                }
            }
        }
    }

    /// Recompute the merged outline of `uri` after one source changed.
    fn outline_remerge(&mut self, uri: &str) {
        let cur = self.files.iter().find(|f| f.uri == uri).map(|f| f.editor.buffer.version());
        let Some(d) = self.outline.docs.get_mut(uri) else { return };
        let merged = match (&d.ts, &d.server) {
            // The server answered for this very text (or is all there is).
            (ts, Some((sv, syms))) if Some(*sv) == cur || ts.is_none() => Some(outline::server_with_ts(uri, *sv, syms.clone(), ts.as_ref().filter(|t| t.version == *sv))),
            // It answered for older text: tree-sitter's ranges, its names.
            (Some(ts), Some((_, syms))) => Some(outline::merge(ts, syms)),
            (Some(ts), None) => Some(ts.clone()),
            (None, _) => None,
        };
        d.merged = merged;
        let active = self.files.get(self.active_idx).is_some_and(|f| f.uri == uri);
        if !active {
            return;
        }
        if self.outline_picker_open() {
            self.outline_picker_refresh();
        }
        if self.outline_panel_shown() {
            if self.outline.panel.follow {
                self.outline_follow(true);
            }
            self.request_redraw();
        }
    }

    // ------------------------------------------------------------------
    // Go to Symbol (⇧⌘O)

    /// Open Go to Symbol on the outline (works with no server).
    pub(crate) fn outline_open_picker(&mut self) {
        self.dismiss_overlays();
        let mut sp = crate::SymbolPanel::new();
        sp.outline = Some(Box::default());
        self.symbols = Some(sp);
        self.outline_picker_refresh();
        // A fresher answer from the server, when there is one.
        if self.active_server_with("textDocument/documentSymbol").is_some() {
            self.outline_ask_server();
        }
        self.request_redraw();
    }

    /// Rows of the picker from the current outline, keeping the query and
    /// the highlighted symbol.
    fn outline_picker_refresh(&mut self) {
        let idx = self.active_idx;
        let f = &self.files[idx];
        let has_grammar = syntax::Lang::from_path(&f.path).is_some();
        let o = self.outline.docs.get(&f.uri).and_then(|d| d.merged.as_ref());
        let Some(sp) = self.symbols.as_mut().filter(|s| s.outline.is_some()) else { return };
        let Some(o) = o else {
            sp.loading = has_grammar;
            return;
        };
        let st = sp.outline.as_mut().expect("outline picker");
        if st.version == o.version && st.source == Some(o.source) && !sp.all.is_empty() {
            return;
        }
        st.version = o.version;
        st.source = Some(o.source);
        let keep = sp.matches.get(sp.selected).and_then(|&i| sp.all.get(i)).map(|s| (s.name.clone(), s.line));
        sp.all = o
            .symbols
            .iter()
            .map(|s| lsp::SymbolInfo { name: s.name.clone(), detail: (!s.detail.is_empty()).then(|| s.detail.clone()), kind: s.kind, line: s.sel.0, col: s.sel.1, depth: s.depth as u32 })
            .collect();
        sp.loading = false;
        picker_refilter(sp);
        if let Some((name, line)) = keep {
            if let Some(m) = sp.matches.iter().position(|&i| sp.all[i].name == name && sp.all[i].line.abs_diff(line) < 50) {
                sp.selected = m;
            }
        }
    }

    /// The highlighted symbol, shown in the editor (VS Code's preview).
    pub(crate) fn outline_picker_preview(&mut self) {
        let Some(sp) = self.symbols.as_ref().filter(|s| !s.workspace && s.outline.is_some()) else { return };
        let Some((line, col)) = sp.matches.get(sp.selected).and_then(|&i| sp.all.get(i)).map(|s| (s.line, s.col)) else { return };
        let idx = self.active_idx;
        let first = sp.outline.as_ref().is_some_and(|o| o.restore.is_none());
        if first {
            let f = &self.files[idx];
            let saved = (idx, f.editor.buffer.selections.all().to_vec(), f.editor.viewport.top_line);
            if let Some(st) = self.symbols.as_mut().and_then(|s| s.outline.as_mut()) {
                st.restore = Some(saved);
            }
        }
        let ed = &mut self.files[idx].editor;
        let rows = ed.viewport.height_rows.max(1);
        ed.goto_line_col(line as usize, col as usize);
        let top = ed.viewport.top_line;
        if line < top || line >= top + rows {
            ed.scroll_cursor(ide_editor::editor::ScrollTo::Center);
        }
        self.request_redraw();
    }

    /// Esc (or a click away): the editor goes back to where it was.
    pub(crate) fn outline_picker_closing(&mut self) {
        let restore = self.symbols.as_mut().and_then(|s| s.outline.as_mut()).and_then(|o| o.restore.take());
        if let Some((idx, sels, top)) = restore {
            if let Some(f) = self.files.get_mut(idx) {
                f.editor.set_selections(sels);
                f.editor.viewport.top_line = top;
            }
        }
    }

    /// Enter: put the editor back first so the jump is recorded from where
    /// the caret really was.
    pub(crate) fn outline_picker_accepting(&mut self) {
        if self.symbols.as_ref().is_some_and(|s| s.outline.is_some()) {
            self.outline_picker_closing();
            self.record_nav();
        }
    }

    // ------------------------------------------------------------------
    // Breadcrumbs

    /// A click on a breadcrumb segment: its siblings in a drop-down.
    fn crumb_open(&mut self, hit: OutlineHit) {
        let (x, my) = self.mouse_pos.unwrap_or((0.0, 0.0));
        // Under the strip of the pane whose breadcrumbs were clicked (the
        // click focused that pane first, `handle_left_click`).
        let y = self.renderer.as_ref().map_or(crate::renderer::EDITOR_TOP, |r| match r.pane_at(x, my) {
            Some(g) => r.pane_rect(g).1 + crate::renderer::TAB_H + crate::renderer::BREADCRUMB_H,
            None => r.ed_top(),
        });
        let f = self.active_file();
        let mut items: Vec<CrumbItem> = Vec::new();
        let what;
        match hit {
            OutlineHit::CrumbPath(i) => {
                what = "files";
                let rel = f.path.strip_prefix(&self.workspace_root).unwrap_or(&f.path).to_path_buf();
                let comps: Vec<_> = rel.components().collect();
                let i = (i as usize).min(comps.len().saturating_sub(1));
                let mut dir = self.workspace_root.clone();
                for c in &comps[..i] {
                    dir.push(c.as_os_str());
                }
                let current = dir.join(comps.get(i).map(|c| c.as_os_str()).unwrap_or_default());
                items = dir_items(&dir, &current);
            }
            OutlineHit::CrumbSym(_, start_line) => {
                what = "symbols";
                let Some(o) = self.outline.docs.get(&f.uri).and_then(|d| d.merged.as_ref()) else {
                    self.toast(ToastKind::Info, "No outline for this file yet");
                    return;
                };
                let (line, _) = f.editor.buffer.offset_to_line_col(f.editor.buffer.selections.primary().head);
                let path = o.path_at(line as u32);
                // The segment's symbol: the one on the caret's path that
                // starts on the segment's line.
                let at = path.iter().copied().find(|&i| o.symbols[i].start.0 == start_line || o.symbols[i].sel.0 == start_line).or_else(|| path.last().copied());
                let sibs = match at {
                    Some(i) => o.siblings(i),
                    None => o.roots(),
                };
                for s in sibs {
                    let sym = &o.symbols[s];
                    items.push(CrumbItem { label: sym.name.clone(), detail: sym.detail.clone(), kind: sym.kind, path: None, pos: Some(sym.sel), current: Some(s) == at });
                }
            }
            _ => return,
        }
        if items.is_empty() {
            return;
        }
        let selected = items.iter().position(|i| i.current).unwrap_or(0);
        let scroll = selected.saturating_sub(CRUMB_ROWS / 2).min(items.len().saturating_sub(CRUMB_ROWS));
        self.dismiss_overlays();
        self.outline.crumbs = Some(CrumbMenu { x: (x - 12.0).max(0.0), y, items, selected, scroll, what });
        self.request_redraw();
    }

    fn crumb_pick(&mut self, i: usize) {
        let Some(m) = self.outline.crumbs.as_mut() else { return };
        let Some(item) = m.items.get(i).cloned() else { return };
        if item.kind == 1 {
            // A folder: its entries, in place.
            if let Some(dir) = item.path {
                let parent = dir.parent().map(|p| p.to_path_buf());
                let mut items = Vec::new();
                if let Some(p) = parent.filter(|p| p.starts_with(&self.workspace_root) && *p != dir) {
                    items.push(CrumbItem { label: "..".into(), detail: String::new(), kind: 1, path: Some(p), pos: None, current: false });
                }
                items.extend(dir_items(&dir, &dir));
                m.items = items;
                m.selected = 0;
                m.scroll = 0;
            }
            self.request_redraw();
            return;
        }
        self.outline.crumbs = None;
        if let Some(p) = item.path {
            self.open_preview(p, true);
        } else if let Some((line, col)) = item.pos {
            self.record_nav();
            self.goto_line_col(line, col);
            self.touched_input();
        }
        self.request_redraw();
    }

    /// Right-click on the breadcrumbs: copy the path (a folder's or the
    /// file's; for a symbol, the file's path with the symbol's line).
    pub(crate) fn outline_crumb_right_click(&mut self, hit: OutlineHit) {
        let f = self.active_file();
        let text = match hit {
            OutlineHit::CrumbPath(i) => {
                let rel = f.path.strip_prefix(&self.workspace_root).unwrap_or(&f.path).to_path_buf();
                let mut p = self.workspace_root.clone();
                for c in rel.components().take(i as usize + 1) {
                    p.push(c.as_os_str());
                }
                p.display().to_string()
            }
            OutlineHit::CrumbSym(_, line) => format!("{}:{}", f.path.display(), line + 1),
            _ => return,
        };
        self.set_clipboard(&text);
        self.toast(ToastKind::Info, format!("Copied {text}"));
        eprintln!("STATE outline copied: {text}");
    }

    fn crumb_key(&mut self, ev: &KeyInput) -> bool {
        let Some(m) = self.outline.crumbs.as_mut() else { return false };
        if ev.state != ElementState::Pressed {
            return true;
        }
        let n = m.items.len();
        match &ev.logical_key {
            Key::Named(NamedKey::Escape) => self.outline.crumbs = None,
            Key::Named(NamedKey::ArrowDown) => m.selected = (m.selected + 1).min(n.saturating_sub(1)),
            Key::Named(NamedKey::ArrowUp) => m.selected = m.selected.saturating_sub(1),
            Key::Named(NamedKey::Enter) => {
                let s = m.selected;
                self.crumb_pick(s);
                return true;
            }
            _ => return true,
        }
        if let Some(m) = self.outline.crumbs.as_mut() {
            if m.selected < m.scroll {
                m.scroll = m.selected;
            } else if m.selected >= m.scroll + CRUMB_ROWS {
                m.scroll = m.selected + 1 - CRUMB_ROWS;
            }
        }
        self.request_redraw();
        true
    }

    // ------------------------------------------------------------------
    // The panel

    /// Show the Outline view and give it the keyboard.
    pub(crate) fn outline_focus_panel(&mut self) {
        self.show_sidebar_view(SidebarView::Outline);
        self.focus_editor();
        self.outline.panel.focused = true;
        self.outline_follow(true);
        self.request_redraw();
    }

    /// Bring the rows up to date before a frame (cheap when nothing
    /// changed: a key comparison).
    pub(crate) fn outline_prepare_view(&mut self) {
        if !self.outline_panel_shown() {
            return;
        }
        let h = self.renderer.as_ref().map(|r| r.window_dims().1).unwrap_or(800.0);
        let visible = (((h - crate::renderer::STATUS_BAR_H - LIST_TOP) / ROW_H).floor() as usize).max(1);
        self.outline.panel.visible = visible;
        if self.outline.panel.tab == 1 {
            let c = &mut self.outline.calls;
            c.scroll = c.scroll.min(c.rows.len().saturating_sub(visible));
            return;
        }
        let f = &self.files[self.active_idx.min(self.files.len().saturating_sub(1))];
        let Some(o) = self.outline.docs.get(&f.uri).and_then(|d| d.merged.as_ref()) else {
            self.outline.panel.rows.clear();
            self.outline.panel.sym_row.clear();
            self.outline.panel.rows_key = None;
            return;
        };
        let diag_key = {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            for d in &f.diagnostics {
                (d.start_line, d.severity).hash(&mut h);
            }
            h.finish()
        };
        let p = &mut self.outline.panel;
        let key = (f.uri.clone(), o.version, o.source, p.filter.clone(), p.sort, p.collapsed_gen, diag_key, o.symbols.len());
        if p.rows_key.as_ref() != Some(&key) {
            let t = Instant::now();
            let diags: Vec<(u32, u32)> = f.diagnostics.iter().map(|d| (d.start_line, d.severity)).collect();
            let (rows, sym_row) = build_rows(o, &f.uri, &p.filter, p.sort, &p.collapsed, &diags);
            p.rows = rows;
            p.sym_row = sym_row;
            p.rows_key = Some(key);
            p.build_us = t.elapsed().as_micros();
            if p.selected.is_some_and(|s| s as usize >= o.symbols.len()) {
                p.selected = None;
            }
        }
        let n = p.rows.len();
        if p.reveal {
            p.reveal = false;
            if let Some(r) = p.selected_row() {
                // Room for the pinned parents above it.
                let margin = MAX_STICKY.min(visible / 3);
                if r < p.scroll + margin || r >= p.scroll + visible {
                    p.scroll = r.saturating_sub(visible / 3);
                }
            }
        }
        p.scroll = p.scroll.min(n.saturating_sub(visible));
    }


    /// Jump to the symbol of row `r`; `focus` hands the keyboard to the
    /// editor (double-click, Enter).
    fn outline_reveal_row(&mut self, r: usize, focus: bool) {
        let f = self.active_file();
        let Some(o) = self.outline.docs.get(&f.uri).and_then(|d| d.merged.as_ref()) else { return };
        let Some(row) = self.outline.panel.rows.get(r).copied() else { return };
        let Some(s) = o.symbols.get(row.sym as usize) else { return };
        let (line, col) = s.sel;
        self.outline.panel.selected = Some(row.sym);
        self.record_nav();
        let ed = &mut self.active_file_mut().editor;
        let rows = ed.viewport.height_rows.max(1);
        ed.goto_line_col(line as usize, col as usize);
        if line < ed.viewport.top_line || line >= ed.viewport.top_line + rows {
            ed.scroll_cursor(ide_editor::editor::ScrollTo::Center);
        }
        // The selection was put there by hand: following the caret to the
        // same place changes nothing.
        let v = self.active_file().editor.buffer.version();
        self.outline.panel.follow_key = Some((self.active_file().uri.clone(), v, line));
        if focus {
            self.outline.panel.focused = false;
            self.focus_editor();
        }
        self.touched_input();
        self.request_redraw();
    }

    fn outline_toggle_row(&mut self, r: usize, open: Option<bool>) {
        let f = self.active_file();
        let Some(o) = self.outline.docs.get(&f.uri).and_then(|d| d.merged.as_ref()) else { return };
        let Some(row) = self.outline.panel.rows.get(r).copied() else { return };
        if !row.has_children {
            return;
        }
        let k = key_of(&f.uri, o, row.sym as usize);
        let p = &mut self.outline.panel;
        let want_open = open.unwrap_or(!row.expanded);
        let changed = if want_open { p.collapsed.remove(&k) } else { p.collapsed.insert(k) };
        if changed {
            p.collapsed_gen += 1;
        }
        self.request_redraw();
    }

    fn outline_collapse_all(&mut self) {
        let f = self.active_file();
        let Some(o) = self.outline.docs.get(&f.uri).and_then(|d| d.merged.as_ref()) else { return };
        let keys: Vec<u64> = (0..o.symbols.len()).filter(|&i| o.symbols[i].next as usize > i + 1).map(|i| key_of(&f.uri, o, i)).collect();
        let p = &mut self.outline.panel;
        p.collapsed.extend(keys);
        p.collapsed_gen += 1;
        p.scroll = 0;
        self.request_redraw();
    }

    /// Clicks on the outline's zones.
    pub(crate) fn outline_click(&mut self, hit: OutlineHit) {
        match hit {
            OutlineHit::CrumbPath(_) | OutlineHit::CrumbSym(..) => {
                self.crumb_open(hit);
                return;
            }
            OutlineHit::CrumbItem(i) => {
                self.crumb_pick(i as usize);
                return;
            }
            OutlineHit::CrumbBackdrop => {
                self.outline.crumbs = None;
                self.request_redraw();
                return;
            }
            _ => {}
        }
        self.focus_editor();
        self.outline.panel.focused = true;
        match hit {
            OutlineHit::Panel | OutlineHit::Filter => {}
            OutlineHit::Tab(t) => {
                self.outline.panel.tab = t;
                if t == 0 {
                    self.outline_follow(true);
                }
            }
            OutlineHit::Follow => {
                let p = &mut self.outline.panel;
                p.follow = !p.follow;
                if p.follow {
                    self.outline_follow(true);
                }
            }
            OutlineHit::Sort => {
                let p = &mut self.outline.panel;
                p.sort = match p.sort {
                    SortBy::Position => SortBy::Name,
                    SortBy::Name => SortBy::Kind,
                    SortBy::Kind => SortBy::Position,
                };
                p.reveal = true;
            }
            OutlineHit::CollapseAll => self.outline_collapse_all(),
            OutlineHit::Twisty(r) => self.outline_toggle_row(r as usize, None),
            OutlineHit::Row(r) => {
                let now = Instant::now();
                let double = self.outline.panel.last_click.is_some_and(|(lr, t)| lr == r && now.duration_since(t) < DOUBLE_CLICK);
                self.outline.panel.last_click = if double { None } else { Some((r, now)) };
                self.outline_reveal_row(r as usize, double);
            }
            OutlineHit::CallsDirection => {
                let c = &mut self.outline.calls;
                c.outgoing = !c.outgoing;
                self.calls_reroot();
            }
            OutlineHit::CallTwisty(r) => self.calls_toggle(r as usize),
            OutlineHit::CallRow(r) => {
                let now = Instant::now();
                let double = self.outline.panel.last_click.is_some_and(|(lr, t)| lr == r + 1_000_000 && now.duration_since(t) < DOUBLE_CLICK);
                self.outline.panel.last_click = if double { None } else { Some((r + 1_000_000, now)) };
                self.calls_open_row(r as usize, double);
            }
            _ => {}
        }
        self.request_redraw();
    }

    /// A click that is not on the outline: the panel lets go of the keys,
    /// the drop-down closes.
    pub(crate) fn outline_click_outside(&mut self, x: f32, hit: Option<crate::renderer::OverlayHit>) {
        let on_outline = matches!(hit, Some(crate::renderer::OverlayHit::Outline(_)));
        if on_outline {
            return;
        }
        if self.outline.crumbs.take().is_some() {
            self.request_redraw();
        }
        let in_panel = self.outline_panel_shown() && x >= crate::renderer::ACTIVITY_W && self.renderer.as_ref().is_some_and(|r| x < r.sidebar_w);
        if !in_panel {
            self.outline.panel.focused = false;
        }
    }

    /// Keys: the breadcrumb drop-down, then the panel while it has focus.
    pub(crate) fn outline_key(&mut self, ev: &KeyInput) -> bool {
        if self.outline.crumbs.is_some() {
            return self.crumb_key(ev);
        }
        if !(self.outline.panel.focused && self.outline_panel_shown()) {
            return false;
        }
        if ev.state != ElementState::Pressed {
            return true;
        }
        // Shortcuts (⌘P, ⇧⌘O…) still work from here; the editing ones are
        // the filter field's (or nothing): ⌘/ commented the file behind.
        if let Some(cmd) = crate::commands::lookup(ev, self.modifiers) {
            if !crate::keymap::edits_editor(cmd) {
                self.run_command(cmd);
                return true;
            }
        }
        if self.outline.panel.tab == 1 {
            return self.calls_key(ev);
        }
        let n = self.outline.panel.rows.len();
        let cur = self.outline.panel.selected_row();
        let visible = self.outline.panel.visible.max(1);
        let select = |me: &mut App, r: usize| {
            if let Some(row) = me.outline.panel.rows.get(r) {
                me.outline.panel.selected = Some(row.sym);
                me.outline.panel.reveal = true;
                // Reveal in the editor without taking the keys.
                me.outline_reveal_row(r, false);
            }
        };
        match &ev.logical_key {
            Key::Named(NamedKey::ArrowDown) if n > 0 => select(self, cur.map_or(0, |c| (c + 1).min(n - 1))),
            Key::Named(NamedKey::ArrowUp) if n > 0 => select(self, cur.map_or(0, |c| c.saturating_sub(1))),
            Key::Named(NamedKey::PageDown) if n > 0 => select(self, cur.map_or(0, |c| (c + visible).min(n - 1))),
            Key::Named(NamedKey::PageUp) if n > 0 => select(self, cur.map_or(0, |c| c.saturating_sub(visible))),
            Key::Named(NamedKey::Home) if n > 0 && self.outline.panel.filter.is_empty() => select(self, 0),
            Key::Named(NamedKey::End) if n > 0 && self.outline.panel.filter.is_empty() => select(self, n - 1),
            Key::Named(NamedKey::ArrowRight) => {
                if let Some(c) = cur {
                    let row = self.outline.panel.rows[c];
                    if row.has_children && !row.expanded {
                        self.outline_toggle_row(c, Some(true));
                    } else if row.has_children && c + 1 < n {
                        select(self, c + 1);
                    }
                }
            }
            Key::Named(NamedKey::ArrowLeft) => {
                if let Some(c) = cur {
                    let row = self.outline.panel.rows[c];
                    if row.has_children && row.expanded {
                        self.outline_toggle_row(c, Some(false));
                    } else {
                        // To the parent.
                        let parent = (0..c).rev().find(|&j| self.outline.panel.rows[j].depth < row.depth);
                        if let Some(p) = parent {
                            select(self, p);
                        }
                    }
                }
            }
            Key::Named(NamedKey::Enter) => {
                if let Some(c) = cur.or((n > 0).then_some(0)) {
                    self.outline_reveal_row(c, true);
                }
            }
            Key::Named(NamedKey::Space) if self.outline.panel.filter.is_empty() => {
                if let Some(c) = cur {
                    self.outline_reveal_row(c, false);
                }
            }
            Key::Named(NamedKey::Escape) => {
                if self.outline.panel.filter.is_empty() {
                    self.outline.panel.focused = false;
                } else {
                    self.outline.panel.filter.clear();
                    self.outline.panel.filter_field = FieldState::default();
                }
            }
            _ => {
                // Everything else edits the filter.
                let p = &mut self.outline.panel;
                match p.filter_field.key(&mut p.filter, ev, self.modifiers, false) {
                    FieldEvent::Edited => {
                        p.scroll = 0;
                        // The first match takes the selection.
                        p.rows_key = None;
                        self.outline_prepare_view();
                        let p = &mut self.outline.panel;
                        p.selected = p.rows.iter().find(|r| r.matched).or(p.rows.first()).map(|r| r.sym);
                        p.reveal = true;
                    }
                    FieldEvent::Cancel => self.outline.panel.focused = false,
                    _ => {}
                }
            }
        }
        self.request_redraw();
        true
    }

    /// The wheel over the panel scrolls its rows.
    pub(crate) fn outline_wheel(&mut self, delta: MouseScrollDelta) -> bool {
        let Some((mx, my)) = self.mouse_pos else { return false };
        let over = self.outline_panel_shown() && mx >= crate::renderer::ACTIVITY_W && self.renderer.as_ref().is_some_and(|r| mx < r.sidebar_w) && my >= LIST_TOP;
        if over {
            let rows = match delta {
                MouseScrollDelta::LineDelta(_, dy) => -(dy * 3.0).round() as i64,
                MouseScrollDelta::PixelDelta(p) if p.y.abs() < 4.0 => 0,
                MouseScrollDelta::PixelDelta(p) => -((p.y / ROW_H as f64).abs().ceil() * p.y.signum()) as i64,
            };
            let vis = self.outline.panel.visible;
            if self.outline.panel.tab == 1 {
                let c = &mut self.outline.calls;
                c.scroll = (c.scroll as i64 + rows).clamp(0, c.rows.len().saturating_sub(vis) as i64) as usize;
            } else {
                let p = &mut self.outline.panel;
                p.scroll = (p.scroll as i64 + rows).clamp(0, p.rows.len().saturating_sub(vis) as i64) as usize;
            }
            self.request_redraw();
            return true;
        }
        // The drop-down scrolls too.
        if let Some(m) = self.outline.crumbs.as_mut() {
            let rows = match delta {
                MouseScrollDelta::LineDelta(_, dy) => -(dy * 3.0).round() as i64,
                MouseScrollDelta::PixelDelta(p) => -(p.y / 24.0).round() as i64,
            };
            m.scroll = (m.scroll as i64 + rows).clamp(0, m.items.len().saturating_sub(CRUMB_ROWS) as i64) as usize;
            self.request_redraw();
            return true;
        }
        false
    }

    // ------------------------------------------------------------------
    // Commands

    pub(crate) fn outline_command(&mut self, cmd: Command) {
        match cmd {
            Command::FocusOutline => self.outline_focus_panel(),
            Command::NextSymbol | Command::PrevSymbol => self.symbol_step(cmd == Command::NextSymbol),
            Command::SelectEnclosingSymbol => self.select_enclosing_symbol(),
            Command::FoldFunctions => self.fold_functions(),
            Command::FoldLevel(n) => self.fold_level(n as u32),
            Command::ShowCallHierarchy => self.show_call_hierarchy(),
            _ => {}
        }
        self.request_redraw();
    }

    /// The current outline of the active file, if it matches the text.
    fn fresh_outline(&self) -> Option<&Outline> {
        let f = self.active_file();
        self.outline.docs.get(&f.uri).and_then(|d| d.merged.as_ref()).filter(|o| o.version == f.editor.buffer.version())
    }

    fn symbol_step(&mut self, forward: bool) {
        let (line, _) = self.cursor_lc();
        let target = {
            let f = self.active_file();
            let Some(o) = self.outline.docs.get(&f.uri).and_then(|d| d.merged.as_ref()) else {
                self.toast(ToastKind::Info, "No symbols in this file");
                return;
            };
            o.neighbour(line, forward).map(|i| o.symbols[i].sel)
        };
        match target {
            Some((l, c)) => {
                self.record_nav();
                self.goto_line_col(l, c);
                self.touched_input();
            }
            None => self.toast(ToastKind::Info, if forward { "No symbol below" } else { "No symbol above" }),
        }
    }

    /// Select the whole symbol around the selection; again: its parent.
    fn select_enclosing_symbol(&mut self) {
        let f = self.active_file();
        let buf = &f.editor.buffer;
        let sel = *buf.selections.primary();
        let (a, b) = (sel.anchor.min(sel.head), sel.anchor.max(sel.head));
        let Some(o) = self.fresh_outline().or_else(|| self.outline.docs.get(&f.uri).and_then(|d| d.merged.as_ref())) else {
            self.toast(ToastKind::Info, "No symbols in this file");
            return;
        };
        let (line, _) = buf.offset_to_line_col(a);
        let path = o.path_at(line as u32);
        let to_off = |p: (u32, u32)| buf.line_col_to_offset(p.0 as usize, p.1 as usize);
        let mut pick = None;
        for &i in path.iter().rev() {
            let s = &o.symbols[i];
            let (Some(s0), Some(s1)) = (to_off(s.start), to_off(s.end).or(Some(buf.len_chars()))) else { continue };
            if s0 <= a && s1 >= b && (s0 < a || s1 > b) {
                pick = Some((s0, s1));
                break;
            }
        }
        match pick {
            Some((s0, s1)) => {
                let ed = &mut self.active_file_mut().editor;
                ed.set_selection(ide_buffer::selection::Selection::new(s0, s1));
                ed.reveal_cursor();
            }
            None => self.toast(ToastKind::Info, "No enclosing symbol"),
        }
    }

    /// Fold every function and method body.
    fn fold_functions(&mut self) {
        let ranges: Vec<(u32, u32)> = {
            let Some(o) = self.fresh_outline() else {
                self.toast(ToastKind::Info, "The outline is not ready yet");
                return;
            };
            let f = self.active_file();
            let syn = f.editor.folds.syntax_ranges(f.editor.buffer.version());
            o.symbols
                .iter()
                .filter(|s| s.is_callable() && s.end.0 > s.sel.0)
                .filter_map(|s| {
                    // The grammar's range from the signature's line (its
                    // body folds, the signature stays).
                    let h = s.sel.0;
                    let from_syntax = syn.and_then(|r| r.binary_search_by_key(&h, |&(x, _)| x).ok().map(|i| r[i]));
                    from_syntax.or_else(|| {
                        let last = s.end.0;
                        let t = f.editor.buffer.line(last as usize).unwrap_or_default();
                        let closes = t.trim_start().starts_with(['}', ')', ']']);
                        let last = if closes { last - 1 } else { last };
                        (last > h).then_some((h, last))
                    })
                })
                .collect()
        };
        if ranges.is_empty() {
            self.toast(ToastKind::Info, "No function bodies to fold");
            return;
        }
        self.active_file_mut().editor.fold_ranges(&ranges);
    }

    /// Fold every region at nesting level `n` (1 = outermost).
    fn fold_level(&mut self, n: u32) {
        let ed = &self.active_file().editor;
        let all = ed.fold_candidates();
        let levels = outline::fold_levels(&all);
        let pick: Vec<(u32, u32)> = all.iter().zip(levels).filter(|(_, l)| *l == n).map(|(r, _)| *r).collect();
        if pick.is_empty() {
            self.toast(ToastKind::Info, format!("Nothing to fold at level {n}"));
            return;
        }
        self.active_file_mut().editor.fold_ranges(&pick);
    }

    // ------------------------------------------------------------------
    // Call hierarchy

    fn show_call_hierarchy(&mut self) {
        let doc = self.active_file().is_doc();
        let c = &mut self.outline.calls;
        c.seq += 1;
        c.nodes.clear();
        c.roots.clear();
        c.rows.clear();
        c.scroll = 0;
        c.selected = None;
        if !doc {
            c.status = "Open a file to see its call hierarchy".into();
        }
        self.outline.panel.tab = 1;
        self.show_sidebar_view(SidebarView::Outline);
        let Some(lsp) = self.active_server_with("textDocument/prepareCallHierarchy") else {
            let any = !self.active_servers().is_empty();
            self.outline.calls.status = if any { "Call hierarchy is not supported by this language server".into() } else { "Call hierarchy needs a language server (none is running for this file)".into() };
            self.outline.calls.server = None;
            self.request_redraw();
            return;
        };
        let key = lsp.key();
        let (line, col16) = self.cursor_lsp();
        let uri = self.active_file().uri.clone();
        let proxy = self.proxy.clone();
        let seq = self.outline.calls.seq;
        lsp.request_raw("textDocument/prepareCallHierarchy", json!({ "textDocument": { "uri": uri }, "position": { "line": line, "character": col16 } }), move |v| {
            let items = v.and_then(|v| v.as_array().cloned());
            let _ = proxy.send_event(UserEvent::Outline(OutlineEvent::CallsPrepared { seq, items }));
        });
        let c = &mut self.outline.calls;
        c.server = Some(key);
        c.status = "Loading…".into();
        self.request_redraw();
    }

    fn call_node(v: &Value, depth: u16) -> Option<CallNode> {
        let name = v.get("name")?.as_str()?.to_string();
        let uri = v.get("uri")?.as_str()?.to_string();
        let sel = v.get("selectionRange").or_else(|| v.get("range"))?;
        let line = sel.pointer("/start/line")?.as_u64()? as u32;
        let col = sel.pointer("/start/character")?.as_u64()? as u32;
        let file = uri.rsplit('/').next().unwrap_or("").to_string();
        let detail = v.get("detail").and_then(Value::as_str).filter(|d| !d.is_empty()).map(|d| format!("{d} · {file}:{}", line + 1)).unwrap_or_else(|| format!("{file}:{}", line + 1));
        Some(CallNode { name, detail, kind: v.get("kind").and_then(Value::as_u64).unwrap_or(12) as u32, uri, line, col, item: v.clone(), depth, children: None, expanded: false, loading: false })
    }

    fn calls_prepared(&mut self, seq: u64, items: Option<Vec<Value>>) {
        let c = &mut self.outline.calls;
        if seq != c.seq {
            return;
        }
        let items = items.unwrap_or_default();
        c.nodes = items.iter().filter_map(|v| Self::call_node(v, 0)).collect();
        c.roots = (0..c.nodes.len()).collect();
        if c.nodes.is_empty() {
            c.status = "No call hierarchy at the caret (put it on a function's name)".into();
            c.rows.clear();
            self.request_redraw();
            return;
        }
        c.status.clear();
        c.selected = Some(0);
        self.calls_reroot();
    }

    /// Ask for the roots' calls again (direction changed or just prepared).
    fn calls_reroot(&mut self) {
        let roots = self.outline.calls.roots.clone();
        // Keep only the roots: the children were for the other direction.
        let c = &mut self.outline.calls;
        let keep: Vec<CallNode> = roots.iter().filter_map(|&r| c.nodes.get(r).cloned()).collect();
        c.nodes = keep
            .into_iter()
            .map(|mut n| {
                n.children = None;
                n.expanded = false;
                n
            })
            .collect();
        c.roots = (0..c.nodes.len()).collect();
        c.seq += 1;
        for r in c.roots.clone() {
            self.calls_expand(r);
        }
        self.outline.calls.flatten();
        self.request_redraw();
    }

    fn calls_expand(&mut self, node: usize) {
        let c = &mut self.outline.calls;
        let Some(n) = c.nodes.get_mut(node) else { return };
        n.expanded = true;
        if n.children.is_some() || n.loading {
            c.flatten();
            return;
        }
        n.loading = true;
        let item = n.item.clone();
        let method = if c.outgoing { "callHierarchy/outgoingCalls" } else { "callHierarchy/incomingCalls" };
        let seq = c.seq;
        let Some(lsp) = c.server.and_then(|k| self.lsps.get(k)) else {
            if let Some(n) = self.outline.calls.nodes.get_mut(node) {
                n.loading = false;
                n.children = Some(Vec::new());
            }
            return;
        };
        let proxy = self.proxy.clone();
        lsp.request_raw(method, json!({ "item": item }), move |v| {
            let items = v.and_then(|v| v.as_array().cloned());
            let _ = proxy.send_event(UserEvent::Outline(OutlineEvent::Calls { seq, node, items }));
        });
        c.flatten();
    }

    fn calls_answer(&mut self, seq: u64, node: usize, items: Option<Vec<Value>>) {
        let c = &mut self.outline.calls;
        if seq != c.seq || node >= c.nodes.len() {
            return;
        }
        let depth = c.nodes[node].depth + 1;
        let key = if c.outgoing { "to" } else { "from" };
        let mut kids = Vec::new();
        for v in items.unwrap_or_default() {
            let Some(item) = v.get(key) else { continue };
            if let Some(mut n) = Self::call_node(item, depth) {
                let calls = v.get("fromRanges").and_then(Value::as_array).map_or(0, |a| a.len());
                if calls > 1 {
                    n.detail = format!("{} · {calls} calls", n.detail);
                }
                kids.push(c.nodes.len());
                c.nodes.push(n);
            }
        }
        let n = &mut c.nodes[node];
        n.loading = false;
        n.children = Some(kids);
        c.flatten();
        self.request_redraw();
    }

    fn calls_toggle(&mut self, r: usize) {
        let Some(&node) = self.outline.calls.rows.get(r) else { return };
        if self.outline.calls.nodes[node].expanded {
            self.outline.calls.nodes[node].expanded = false;
            self.outline.calls.flatten();
        } else {
            self.calls_expand(node);
        }
        self.request_redraw();
    }

    fn calls_open_row(&mut self, r: usize, focus: bool) {
        let Some(&node) = self.outline.calls.rows.get(r) else { return };
        self.outline.calls.selected = Some(node);
        let n = self.outline.calls.nodes[node].clone();
        self.record_nav();
        self.nav_jump(&lsp::Location { uri: n.uri, line: n.line, col: n.col });
        if focus {
            self.outline.panel.focused = false;
            self.focus_editor();
        }
    }

    fn calls_key(&mut self, ev: &KeyInput) -> bool {
        let c = &self.outline.calls;
        let n = c.rows.len();
        let cur = c.selected.and_then(|s| c.rows.iter().position(|&x| x == s));
        let set = |me: &mut App, r: usize| {
            let c = &mut me.outline.calls;
            c.selected = c.rows.get(r).copied();
            let vis = me.outline.panel.visible.max(1);
            if r < c.scroll {
                c.scroll = r;
            } else if r >= c.scroll + vis {
                c.scroll = r + 1 - vis;
            }
        };
        match &ev.logical_key {
            Key::Named(NamedKey::ArrowDown) if n > 0 => set(self, cur.map_or(0, |c| (c + 1).min(n - 1))),
            Key::Named(NamedKey::ArrowUp) if n > 0 => set(self, cur.map_or(0, |c| c.saturating_sub(1))),
            Key::Named(NamedKey::ArrowRight) => {
                if let Some(r) = cur {
                    let node = self.outline.calls.rows[r];
                    if !self.outline.calls.nodes[node].expanded {
                        self.calls_expand(node);
                    }
                }
            }
            Key::Named(NamedKey::ArrowLeft) => {
                if let Some(r) = cur {
                    let node = self.outline.calls.rows[r];
                    if self.outline.calls.nodes[node].expanded {
                        self.outline.calls.nodes[node].expanded = false;
                        self.outline.calls.flatten();
                    }
                }
            }
            Key::Named(NamedKey::Enter) => {
                if let Some(r) = cur {
                    self.calls_open_row(r, true);
                }
            }
            Key::Named(NamedKey::Escape) => self.outline.panel.focused = false,
            _ => {}
        }
        self.request_redraw();
        true
    }

    // ------------------------------------------------------------------
    // Tests

    /// `dump` lines.
    pub(crate) fn outline_state_lines(&self) -> Vec<String> {
        let mut out = Vec::new();
        let f = self.active_file();
        let name = f.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if let Some(d) = self.outline.docs.get(&f.uri) {
            if let Some(o) = d.merged.as_ref() {
                out.push(format!(
                    "STATE outline: file={name} source={} version={}/{} symbols={} tests={} folds={} parsed={} worker_ms={:.1} tree=[{}]",
                    o.source.label(),
                    o.version,
                    f.editor.buffer.version(),
                    o.symbols.len(),
                    o.symbols.iter().filter(|s| s.test).count(),
                    o.folds.len(),
                    self.outline.parsed,
                    d.ts.as_ref().map_or(0.0, |t| t.took_us as f64 / 1000.0),
                    o.describe(80)
                ));
            }
        }
        let p = &self.outline.panel;
        if self.outline_panel_shown() {
            let o = self.outline.docs.get(&f.uri).and_then(|d| d.merged.as_ref());
            let label = |sym: u32| o.and_then(|o| o.symbols.get(sym as usize)).map(|s| format!("{}@{}", s.name, s.sel.0 + 1)).unwrap_or_default();
            let shown: Vec<String> = p
                .rows
                .iter()
                .skip(p.scroll)
                .take(p.visible.min(40))
                .map(|r| format!("{}{}{}{}", "  ".repeat(r.depth as usize), if r.has_children { if r.expanded { "v " } else { "> " } } else { "" }, label(r.sym), if r.errors + r.warnings > 0 { format!(" [{}e{}w]", r.errors, r.warnings) } else { String::new() }))
                .collect();
            let sticky: Vec<String> = o.map(|o| p.sticky(o).into_iter().map(label).collect()).unwrap_or_default();
            out.push(format!(
                "STATE outline_panel: tab={} focused={} follow={} sort={} filter={:?} rows={} scroll={} visible={} selected={:?} sticky={:?} build_us={} shown={:?}",
                p.tab,
                p.focused,
                p.follow,
                p.sort.label(),
                p.filter,
                p.rows.len(),
                p.scroll,
                p.visible,
                p.selected.map(label),
                sticky,
                p.build_us,
                shown
            ));
            // The run state each test / suite row shows (its gutter mark's).
            if let (Some(o), Some(pv)) = (o, self.tests.view.for_path(&f.path)) {
                let marks: Vec<String> = o
                    .symbols
                    .iter()
                    .filter_map(|s| {
                        let m = pv.marks.iter().find(|m| (m.line == s.start.0 || m.line == s.sel.0) && m.kind != crate::runnables::RKind::Main)?;
                        Some(format!("{}@{}={}", s.name, s.sel.0 + 1, m.state.label()))
                    })
                    .collect();
                out.push(format!("STATE outline_marks: {marks:?}"));
            }
            if p.tab == 1 {
                let c = &self.outline.calls;
                let rows: Vec<String> = c.rows.iter().map(|&i| {
                    let n = &c.nodes[i];
                    format!("{}{}{} ({})", "  ".repeat(n.depth as usize), if n.loading { "… " } else { "" }, n.name, n.detail)
                }).collect();
                out.push(format!("STATE calls: incoming={} status={:?} selected={:?} rows={rows:?}", !c.outgoing, c.status, c.selected.and_then(|s| c.nodes.get(s)).map(|n| n.name.clone())));
            }
        }
        if let Some(m) = &self.outline.crumbs {
            let items: Vec<String> = m.items.iter().map(|i| format!("{}{}", if i.current { "*" } else { "" }, i.label)).collect();
            out.push(format!("STATE crumbs: what={} selected={} items={items:?}", m.what, m.selected));
        }
        if let Some(sp) = self.symbols.as_ref().filter(|s| s.outline.is_some()) {
            let st = sp.outline.as_ref().expect("outline");
            let rows: Vec<String> = sp
                .matches
                .iter()
                .enumerate()
                .take(16)
                .map(|(m, &i)| format!("{}{}@{}", st.group_label(m).map(|g| format!("[{g}] ")).unwrap_or_default(), sp.all[i].name, sp.all[i].line + 1))
                .collect();
            let (cl, _) = self.cursor_lc();
            out.push(format!("STATE symbols_picker: query={:?} grouped={} kinds={} count={} selected={} caret_line={} previewing={} rows={rows:?}", sp.query, st.grouped, st.kinds.is_some(), sp.matches.len(), sp.selected, cl + 1, st.restore.is_some()));
        }
        let ed = &f.editor;
        out.push(format!(
            "STATE syntax_folds: file={name} fresh={} count={}",
            ed.folds.syntax_ranges(ed.buffer.version()).is_some(),
            ed.folds.syntax_ranges(ed.buffer.version()).map_or(0, |r| r.len())
        ));
        out
    }

    /// `cmd outline:…`: `filter:TEXT`, `follow:on|off`, `sort:name|kind|position`,
    /// `row:N` (click row N of the shown rows), `crumb:path:N`, `crumb:sym:N`.
    pub(crate) fn outline_hook(&mut self, rest: &str) {
        let (verb, arg) = rest.split_once(':').unwrap_or((rest, ""));
        match verb {
            "filter" => {
                self.outline.panel.filter = arg.to_string();
                self.outline.panel.scroll = 0;
            }
            "follow" => self.outline.panel.follow = arg != "off",
            "sort" => {
                self.outline.panel.sort = match arg {
                    "name" => SortBy::Name,
                    "kind" => SortBy::Kind,
                    _ => SortBy::Position,
                }
            }
            "row" => {
                if let Ok(n) = arg.parse::<usize>() {
                    let r = self.outline.panel.scroll + n;
                    self.outline_reveal_row(r, false);
                }
            }
            "scroll" => {
                if let Ok(n) = arg.parse::<usize>() {
                    self.outline.panel.scroll = n;
                }
            }
            _ => eprintln!("SCRIPT ! unknown outline hook {rest:?}"),
        }
        self.request_redraw();
    }
}

/// Entries of folder `dir` for the breadcrumb drop-down: folders first,
/// then files, by name (hidden and ignored-looking ones left out).
fn dir_items(dir: &std::path::Path, current: &std::path::Path) -> Vec<CrumbItem> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut v: Vec<(bool, String, PathBuf)> = rd
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') || matches!(name.as_str(), "node_modules" | "target" | "__pycache__") {
                return None;
            }
            let is_dir = e.file_type().ok()?.is_dir();
            Some((!is_dir, name, e.path()))
        })
        .collect();
    v.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.to_lowercase().cmp(&b.1.to_lowercase())));
    v.truncate(500);
    v.into_iter().map(|(is_file, name, path)| CrumbItem { current: path == current, label: name, detail: String::new(), kind: if is_file { 0 } else { 1 }, path: Some(path), pos: None }).collect()
}

/// Go to Symbol's matches for its query: `@kind` filters by kind, a
/// leading `:` (or `@:`) groups by kind, the rest matches names.
pub(crate) fn picker_refilter(sp: &mut crate::SymbolPanel) {
    let Some(st) = sp.outline.as_mut() else { return };
    let mut q = sp.query.trim_start();
    q = q.strip_prefix('@').unwrap_or(q);
    let grouped = q.starts_with(':');
    q = q.trim_start_matches(':').trim_start();
    let mut kinds = None;
    if let Some(word) = sp.query.trim_start().strip_prefix('@').map(|r| r.trim_start_matches(':')) {
        let first = word.split_whitespace().next().unwrap_or("");
        if let Some(k) = outline::kinds_for_filter(first) {
            kinds = Some(k);
            q = word[first.len()..].trim_start();
        }
    }
    let ql = q.to_lowercase();
    let mut matches: Vec<usize> = sp
        .all
        .iter()
        .enumerate()
        .filter(|(_, s)| kinds.is_none_or(|k: &[u32]| k.contains(&s.kind)))
        .filter(|(_, s)| fuzzy(&ql, &s.name))
        .map(|(i, _)| i)
        .collect();
    st.groups.clear();
    if grouped {
        matches.sort_by_key(|&i| (outline::kind_group_rank(sp.all[i].kind), sp.all[i].kind));
        let mut m = 0;
        while m < matches.len() {
            let k = sp.all[matches[m]].kind;
            let rank = outline::kind_group_rank(k);
            let n = matches[m..].iter().take_while(|&&i| outline::kind_group_rank(sp.all[i].kind) == rank && sp.all[i].kind == k).count();
            st.groups.push((m, format!("{} ({n})", outline::kind_group_label(k))));
            m += n.max(1);
        }
    }
    st.grouped = grouped;
    st.kinds = kinds;
    sp.matches = matches;
    sp.selected = 0;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_follow_filter_sort_collapse_and_problems() {
        let o = outline::outline_of(syntax::Lang::Rust, "struct B {\n    x: i32,\n}\nimpl B {\n    fn zed() {}\n    fn alpha() {\n        let y = 1;\n    }\n}\nfn main() {}\n", "a.rs");
        let none = HashSet::new();
        let (rows, map) = build_rows(&o, "u", "", SortBy::Position, &none, &[(6, 1), (1, 2)]);
        let names: Vec<&str> = rows.iter().map(|r| o.symbols[r.sym as usize].name.as_str()).collect();
        assert_eq!(names, ["B", "x", "impl B", "zed", "alpha", "main"]);
        // The error in `alpha` counts for it and for the impl.
        let alpha = rows.iter().find(|r| o.symbols[r.sym as usize].name == "alpha").unwrap();
        assert_eq!((alpha.errors, alpha.warnings), (1, 0));
        assert_eq!(rows[2].errors, 1);
        assert_eq!(rows[0].warnings, 1);
        assert_eq!(map.iter().filter(|&&r| r != u32::MAX).count(), 6);
        // Sorted by name within each level.
        let (rows, _) = build_rows(&o, "u", "", SortBy::Name, &none, &[]);
        let names: Vec<&str> = rows.iter().map(|r| o.symbols[r.sym as usize].name.as_str()).collect();
        assert_eq!(names, ["B", "x", "impl B", "alpha", "zed", "main"]);
        // Filter: matches and their ancestors.
        let (rows, _) = build_rows(&o, "u", "alp", SortBy::Position, &none, &[]);
        let names: Vec<&str> = rows.iter().map(|r| o.symbols[r.sym as usize].name.as_str()).collect();
        assert_eq!(names, ["impl B", "alpha"]);
        assert!(!rows[0].matched && rows[1].matched);
        // Collapsed: the impl's children hidden.
        let impl_i = o.symbols.iter().position(|s| s.name == "impl B").unwrap();
        let mut c = HashSet::new();
        c.insert(key_of("u", &o, impl_i));
        let (rows, map) = build_rows(&o, "u", "", SortBy::Position, &c, &[]);
        assert_eq!(rows.len(), 4);
        assert_eq!(map[impl_i + 1], u32::MAX);
    }

    #[test]
    fn picker_query_kinds_and_groups() {
        let o = outline::outline_of(syntax::Lang::Ts, "const A = 1;\nclass K {\n  m() {}\n}\nfunction f() {}\nfunction g() {}\n", "a.ts");
        let mut sp = crate::SymbolPanel::new();
        sp.outline = Some(Box::default());
        sp.all = o.symbols.iter().map(|s| lsp::SymbolInfo { name: s.name.clone(), detail: None, kind: s.kind, line: s.sel.0, col: s.sel.1, depth: s.depth as u32 }).collect();
        sp.query = "@fn".into();
        picker_refilter(&mut sp);
        let names: Vec<&str> = sp.matches.iter().map(|&i| sp.all[i].name.as_str()).collect();
        assert_eq!(names, ["m", "f", "g"]);
        sp.query = "@fn g".into();
        picker_refilter(&mut sp);
        assert_eq!(sp.matches.len(), 1);
        sp.query = ":".into();
        picker_refilter(&mut sp);
        let st = sp.outline.as_ref().unwrap();
        assert!(st.grouped);
        let labels: Vec<&str> = st.groups.iter().map(|(_, l)| l.as_str()).collect();
        assert_eq!(labels, ["classes (1)", "methods (1)", "functions (2)", "constants (1)"]);
        sp.query = "@:".into();
        picker_refilter(&mut sp);
        assert!(sp.outline.as_ref().unwrap().grouped);
        sp.query = "fg".into();
        picker_refilter(&mut sp);
        assert_eq!(sp.matches.len(), 0);
        sp.query = "g".into();
        picker_refilter(&mut sp);
        assert_eq!(sp.matches.len(), 1);
    }
}
