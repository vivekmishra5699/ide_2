//! The debugger for the person at the keyboard: breakpoints with
//! conditions, hit counts and log messages (gutter menu, inline field,
//! Breakpoints list, saved per workspace, following edits), exception
//! filters, watches, hover values, Run to Cursor, Evaluate Selection,
//! copy / set value, Pause and the toolbar, `launch.json` configurations,
//! attach, and Rust's build before F5. Drawing is `debug_view.rs`; the
//! adapter side is `dap.rs`.
//!
//! Breakpoints live in `DebugUi::bps` (every file, open or not, by path);
//! an open file's `OpenFile::breakpoints` mirrors its lines because the
//! gutter, Claude's tools and F9 work on that set. Whoever changes that set
//! calls `sync_breakpoints` → `dbg_pull`, and changes made here go the
//! other way through `dbg_lines_changed`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use ide_buffer::ropey::Rope;
use ide_dap_client::types::{Breakpoint, ExceptionBreakpointsFilter, Variable};
use serde::{Deserialize, Serialize};
use winit::event::{ElementState, MouseScrollDelta};
use winit::keyboard::{Key, NamedKey};

use crate::commands::{Command, KeyInput};
use crate::dap::{self, BpOpts, DebugState, VarNode};
use crate::field::{FieldEvent, FieldState};
use crate::launch;
use crate::{App, CtxAction, CtxMenu, DebugTarget, PickKind, SidebarView, ToastKind, UserEvent};

/// Sections of the Run and Debug view.
pub const SEC_VARS: u8 = 0;
pub const SEC_WATCH: u8 = 1;
pub const SEC_STACK: u8 = 2;
pub const SEC_BPS: u8 = 3;

/// Click targets of the debugger's own UI (`OverlayHit::Dbg`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DbgHit {
    /// Toolbar: 0 continue / pause, 1 step over, 2 step into, 3 step out,
    /// 4 restart, 5 stop.
    Tool(u8),
    /// A section header: fold / unfold it.
    Section(u8),
    WatchAdd,
    BpsToggleAll,
    BpsRemoveAll,
    /// A row of Variables / Watch / Call Stack / Breakpoints (flat index).
    Var(u32),
    Watch(u32),
    WatchRemove(u32),
    Frame(u32),
    Bp(u32),
    BpCheck(u32),
    BpRemove(u32),
    /// An exception filter's checkbox.
    Exc(u8),
    /// The breakpoint editor: its kind chips (condition / hit count / log
    /// message) and its body.
    EditKind(u8),
    EditBody,
    /// A row of the hover popup.
    Hover(u32),
    /// Not debugging: start, pick a configuration, add one.
    Start,
    PickConfig,
    AddConfig,
    /// The thread chip.
    Thread,
}

/// Right-click menu entries of the debugger (`CtxAction::Dbg`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DbgAct {
    AddBp,
    AddCond,
    AddLog,
    AddHit,
    EditBp,
    EnableBp,
    DisableBp,
    RemoveBp,
    RunToCursor,
    EvalSelection,
    WatchSelection,
    CopyValue,
    SetValue,
    AddWatchVar,
    EditWatch,
    RemoveWatch,
    RemoveAllBps,
    DisableAll,
    EnableAll,
}

impl DbgAct {
    pub fn label(self) -> &'static str {
        match self {
            DbgAct::AddBp => "Add Breakpoint",
            DbgAct::AddCond => "Add Conditional Breakpoint…",
            DbgAct::AddLog => "Add Logpoint…",
            DbgAct::AddHit => "Add Hit Count Breakpoint…",
            DbgAct::EditBp => "Edit Breakpoint…",
            DbgAct::EnableBp => "Enable Breakpoint",
            DbgAct::DisableBp => "Disable Breakpoint",
            DbgAct::RemoveBp => "Remove Breakpoint",
            DbgAct::RunToCursor => "Run to Cursor",
            DbgAct::EvalSelection => "Evaluate in Debug Console",
            DbgAct::WatchSelection => "Add to Watch",
            DbgAct::CopyValue => "Copy Value",
            DbgAct::SetValue => "Set Value…",
            DbgAct::AddWatchVar => "Add to Watch",
            DbgAct::EditWatch => "Edit Expression…",
            DbgAct::RemoveWatch => "Remove Expression",
            DbgAct::RemoveAllBps => "Remove All Breakpoints",
            DbgAct::DisableAll => "Disable All Breakpoints",
            DbgAct::EnableAll => "Enable All Breakpoints",
        }
    }

    pub fn shortcut(self) -> Option<&'static str> {
        match self {
            DbgAct::AddBp | DbgAct::RemoveBp => crate::keymap::shortcut_static(crate::commands::Command::ToggleBreakpoint),
            _ => None,
        }
    }
}

/// One breakpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bp {
    pub opts: BpOpts,
    pub enabled: bool,
}

impl Default for Bp {
    fn default() -> Self {
        Bp { opts: BpOpts::default(), enabled: true }
    }
}

/// How the gutter draws a breakpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BpGlyph {
    Plain,
    Conditional,
    Log,
    Disabled,
    /// The adapter could not place it (no code there, script not loaded).
    Unverified,
}

/// A watch expression and its last value.
#[derive(Debug, Clone)]
pub struct Watch {
    pub expr: String,
    /// The value as a tree (`name` = the expression).
    pub node: Option<VarNode>,
    pub error: Option<String>,
}

/// What the inline field edits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditTarget {
    /// A breakpoint's condition / hit count / log message.
    Bp { path: PathBuf, line: u32 },
    /// A watch (`None`: a new one).
    Watch(Option<usize>),
    /// A variable's value (flat row of Variables).
    SetVar(u32),
}

/// The inline field.
#[derive(Debug, Clone)]
pub struct Edit {
    pub target: EditTarget,
    /// For a breakpoint: 0 condition, 1 hit count, 2 log message.
    pub kind: u8,
    pub text: String,
    pub field: FieldState,
    /// The other two kinds' text while switching between them.
    pub others: [String; 3],
}

/// A value shown while hovering code.
#[derive(Debug, Clone)]
pub struct DbgHover {
    /// The editor group (pane) it is over: any pane, focused or not.
    pub group: usize,
    pub line: u32,
    pub col: u32,
    pub expr: String,
    pub node: Option<VarNode>,
}

/// What a right-click in the debugger's areas was on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CtxTarget {
    Line { path: PathBuf, line: u32 },
    Var(u32),
    Watch(usize),
    BpRow(usize),
}

/// Answers coming back from the adapter.
#[derive(Debug, Clone)]
pub enum DbgEvent {
    /// The adapter's answer to `setBreakpoints` for `lines` of `path`.
    BpVerified { path: PathBuf, lines: Vec<u32>, result: Result<Vec<Breakpoint>, String> },
    /// A breakpoint changed later (`breakpoint` event).
    BpChanged(Breakpoint),
    Watch { epoch: u64, idx: usize, result: Result<(String, u32, Option<String>), String> },
    /// Children of a node: `tree` 1 watch, 2 hover; `path` into it.
    Children { tree: u8, epoch: u64, path: Vec<usize>, result: Result<Vec<Variable>, String> },
    Hover { seq: u64, line: u32, col: u32, expr: String, result: Result<(String, u32, Option<String>), String> },
    SetVar { result: Result<String, String> },
    Threads(Vec<(u32, String)>),
    /// The session is configured and the program runs.
    Started,
    /// A `preLaunchTask` finished.
    PreLaunch { resolved: Box<launch::Resolved>, task: String, output: String, ok: bool },
}

/// What ⌘R / F5 / a build start once every file is written.
#[derive(Debug, Clone)]
pub enum AfterSave {
    Task(crate::tasks::Task),
    Cargo(String),
    Debug(DebugTarget),
    BuildDebug(DebugTarget),
    Profile(PathBuf),
}

/// Everything here.
#[derive(Default)]
pub struct DebugUi {
    pub bps: BTreeMap<PathBuf, BTreeMap<u32, Bp>>,
    /// The adapter's verdict per breakpoint: `None` placed, `Some(why)` not.
    pub verified: HashMap<(PathBuf, u32), Option<String>>,
    bp_ids: HashMap<u32, (PathBuf, u32)>,
    pub all_disabled: bool,
    /// Exception filters per adapter (as it listed them), and the ones on.
    pub exc_known: HashMap<String, Vec<ExceptionBreakpointsFilter>>,
    pub exc_on: HashMap<String, Vec<String>>,
    /// The adapter the view shows filters for.
    pub exc_adapter: String,
    pub watches: Vec<Watch>,
    pub hover: Option<DbgHover>,
    pub hover_seq: u64,
    /// The pane the pending hover request is for.
    pub hover_group: usize,
    pub edit: Option<Edit>,
    pub collapsed: [bool; 4],
    pub scroll: f32,
    /// How tall the view's content was when last drawn (for scrolling).
    pub content_h: std::cell::Cell<f32>,
    pub view_h: std::cell::Cell<f32>,
    pub ctx: Option<CtxTarget>,
    /// Text of each file with breakpoints as last seen, to move them with edits.
    track: HashMap<PathBuf, (u64, Rope)>,
    /// Buffers whose breakpoints were loaded from the store.
    adopted: HashSet<u64>,
    loaded_for: Option<PathBuf>,
    pub root: PathBuf,
    /// `launch.json` configuration F5 runs (`Some("")`: the detected default).
    pub last_config: Option<String>,
    /// Configurations listed first in the open picker.
    pub pick_configs: Vec<String>,
    /// Processes the attach picker lists.
    pub pick_pids: Vec<(u32, String)>,
    /// The configuration waiting for a process to be picked (`None`: plain attach).
    pending_attach: Option<launch::Config>,
    /// Run to Cursor's breakpoint, taken out again at the next stop.
    temp_bp: Option<PathBuf>,
    /// A run / debug start waiting for Save All to write every file
    /// (`run_after_save`).
    pub after_save: Option<AfterSave>,
    /// Bumped when a new frame's values arrive; older answers are dropped.
    pub epoch: u64,
    pub threads: Vec<(u32, String)>,
    /// Test seam: lldb / Delve launches are recorded, not started.
    pub dry_run: bool,
    pub launch_log: Vec<String>,
    /// Inline values were drawn for these files (to clear them).
    inline_paths: Vec<PathBuf>,
    /// What Copy Value copied last (a background test run records it
    /// instead of touching the clipboard).
    pub last_copy: Option<String>,
}

impl DebugUi {
    /// Breakpoints in list order: by file, then line.
    pub fn bp_rows(&self) -> Vec<(&Path, u32, &Bp)> {
        self.bps.iter().flat_map(|(p, m)| m.iter().map(move |(l, b)| (p.as_path(), *l, b))).collect()
    }

    pub fn bp(&self, path: &Path, line: u32) -> Option<&Bp> {
        self.bps.get(path).and_then(|m| m.get(&line))
    }

    /// The gutter glyph for `line` of `path` (a breakpoint is there).
    pub fn glyph(&self, path: &Path, line: u32) -> BpGlyph {
        let Some(b) = self.bp(path, line) else { return BpGlyph::Plain };
        if !b.enabled || self.all_disabled {
            return BpGlyph::Disabled;
        }
        if matches!(self.verified.get(&(path.to_path_buf(), line)), Some(Some(_))) {
            return BpGlyph::Unverified;
        }
        if b.opts.log.is_some() {
            BpGlyph::Log
        } else if b.opts.condition.is_some() || b.opts.hit.is_some() {
            BpGlyph::Conditional
        } else {
            BpGlyph::Plain
        }
    }

    /// The exception filters the view shows: `(filter, on)`.
    pub fn exc_rows(&self) -> Vec<(&ExceptionBreakpointsFilter, bool)> {
        let on = self.exc_chosen(&self.exc_adapter);
        self.exc_known.get(&self.exc_adapter).into_iter().flatten().map(|f| (f, on.contains(&f.filter))).collect()
    }

    /// The filters on for `adapter`: the user's choice, else its defaults.
    pub fn exc_chosen(&self, adapter: &str) -> Vec<String> {
        match self.exc_on.get(adapter) {
            Some(v) => v.clone(),
            None => self.exc_known.get(adapter).into_iter().flatten().filter(|f| f.default == Some(true)).map(|f| f.filter.clone()).collect(),
        }
    }

    /// Watch rows: `(watch index, depth, path into its tree, name, value,
    /// expandable, expanded)`.
    pub fn watch_rows(&self) -> Vec<(usize, usize, Vec<usize>, String, String, bool, bool)> {
        let mut out = Vec::new();
        for (i, w) in self.watches.iter().enumerate() {
            match &w.node {
                Some(n) => {
                    out.push((i, 0, Vec::new(), w.expr.clone(), n.value.clone(), n.variables_reference > 0, n.expanded));
                    if n.expanded {
                        if let Some(kids) = &n.children {
                            for (p, d, k) in dap::flatten_var_tree(kids) {
                                out.push((i, d + 1, p, k.name.clone(), k.value.clone(), k.variables_reference > 0, k.expanded));
                            }
                        }
                    }
                }
                None => out.push((i, 0, Vec::new(), w.expr.clone(), w.error.clone().unwrap_or_default(), false, false)),
            }
        }
        out
    }

    /// Hover popup rows: `(depth, path, node)`; the root first.
    pub fn hover_rows(&self) -> Vec<(usize, Vec<usize>, &VarNode)> {
        let Some(n) = self.hover.as_ref().and_then(|h| h.node.as_ref()) else { return Vec::new() };
        let mut out = vec![(0, Vec::new(), n)];
        if n.expanded {
            if let Some(kids) = &n.children {
                out.extend(dap::flatten_var_tree(kids).into_iter().map(|(p, d, k)| (d + 1, p, k)));
            }
        }
        out
    }
}

/// Where a breakpoint on each of `lines` of `old` is after the edit that
/// made `new`: `(old line, new line)`. A breakpoint stays with its line's
/// start: typing in or after it leaves it, a line break inserted before it
/// moves it down, joining it to the line above moves it up, and deleting
/// it drops it onto the line where the deletion closed.
pub fn shift_lines(lines: &[u32], old: &Rope, new: &Rope) -> Vec<(u32, u32)> {
    let Some((start, old_end, new_end)) = ide_buffer::rope::diff_chars(old, new) else {
        return lines.iter().map(|&l| (l, l)).collect();
    };
    let delta = new_end as i64 - old_end as i64;
    let last_new = new.len_lines().saturating_sub(1) as u32;
    lines
        .iter()
        .map(|&l| {
            if l as usize >= old.len_lines() {
                return (l, l.min(last_new));
            }
            let anchor = old.line_to_char(l as usize);
            let nl = if anchor < start {
                l as usize
            } else if anchor >= old_end {
                new.char_to_line(((anchor as i64 + delta).max(0) as usize).min(new.len_chars()))
            } else {
                new.char_to_line(start.min(new.len_chars()))
            };
            (l, (nl as u32).min(last_new))
        })
        .collect()
}

/// The expression under `col` of `text`: the identifier there, with the
/// `a.b.` before it (`inv.lines` when pointing at `lines`).
pub fn expression_at(text: &str, col: usize) -> Option<(usize, usize, String)> {
    let chars: Vec<char> = text.chars().collect();
    let is_id = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
    if col >= chars.len() || !is_id(chars[col]) {
        return None;
    }
    let mut end = col;
    while end < chars.len() && is_id(chars[end]) {
        end += 1;
    }
    let mut start = col;
    while start > 0 && (is_id(chars[start - 1]) || chars[start - 1] == '.') {
        start -= 1;
    }
    while start < col && chars[start] == '.' {
        start += 1;
    }
    let expr: String = chars[start..end].iter().collect();
    if expr.is_empty() || expr.starts_with(|c: char| c.is_ascii_digit()) || expr.contains("..") {
        return None;
    }
    const KEYWORDS: &[&str] = &[
        "def", "class", "return", "if", "else", "elif", "for", "while", "in", "and", "or", "not", "import", "from", "as", "with", "try", "except", "finally", "raise", "pass", "lambda", "yield", "function", "const", "let", "var", "new",
        "typeof", "await", "async", "of", "fn", "pub", "use", "mut", "impl", "struct", "match", "break", "continue", "print", "True", "False", "None", "null", "undefined", "true", "false",
    ];
    if KEYWORDS.contains(&expr.as_str()) {
        return None;
    }
    Some((start, end, expr))
}

/// A Rust binary's name from its `Cargo.toml` (`[[bin]] name`, else the
/// package's name when it has `src/main.rs`).
pub fn cargo_bin_name(dir: &Path) -> Option<String> {
    let text = std::fs::read_to_string(dir.join("Cargo.toml")).ok()?;
    let mut section = String::new();
    let mut package = None;
    let mut bin = None;
    for line in text.lines() {
        let l = line.trim();
        if l.starts_with('[') {
            section = l.trim_matches(|c| c == '[' || c == ']').trim().to_string();
            continue;
        }
        let Some((k, v)) = l.split_once('=') else { continue };
        let v = v.trim().trim_matches('"').to_string();
        match (section.as_str(), k.trim()) {
            ("package", "name") => package = Some(v),
            ("bin", "name") if bin.is_none() => bin = Some(v),
            _ => {}
        }
    }
    bin.or_else(|| package.filter(|_| dir.join("src/main.rs").exists()))
}

/// The cargo workspace `dir` belongs to (where `target/` is).
fn cargo_workspace(dir: &Path) -> PathBuf {
    let mut best = dir.to_path_buf();
    for d in dir.ancestors() {
        if std::fs::read_to_string(d.join("Cargo.toml")).is_ok_and(|t| t.lines().any(|l| l.trim() == "[workspace]")) {
            best = d.to_path_buf();
        }
    }
    best
}

// ---------------------------------------------------------------- saving

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct SavedBp {
    path: PathBuf,
    line: u32,
    #[serde(flatten)]
    opts: BpOpts,
    #[serde(default = "yes")]
    enabled: bool,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Saved {
    #[serde(default)]
    breakpoints: Vec<SavedBp>,
    #[serde(default)]
    watches: Vec<String>,
    #[serde(default)]
    exceptions: HashMap<String, Vec<String>>,
    #[serde(default)]
    exception_filters: HashMap<String, Vec<ExceptionBreakpointsFilter>>,
    #[serde(default)]
    last_adapter: String,
    #[serde(default)]
    last_config: Option<String>,
    #[serde(default)]
    all_disabled: bool,
}

fn store_path() -> PathBuf {
    crate::settings::config_dir().join("debug-state.json")
}

fn load_store() -> HashMap<String, Saved> {
    std::fs::read_to_string(store_path()).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

// ---------------------------------------------------------------- App

impl App {
    /// Load the workspace's saved debugger state (once per workspace).
    fn dbg_ensure_loaded(&mut self) {
        if self.dbg.loaded_for.as_deref() == Some(self.workspace_root.as_path()) {
            return;
        }
        let root = self.workspace_root.clone();
        let saved = load_store().remove(&root.to_string_lossy().to_string()).unwrap_or_default();
        let ui = &mut self.dbg;
        ui.bps.clear();
        ui.verified.clear();
        ui.adopted.clear();
        ui.track.clear();
        for b in saved.breakpoints {
            ui.bps.entry(b.path).or_default().insert(b.line, Bp { opts: b.opts, enabled: b.enabled });
        }
        ui.watches = saved.watches.into_iter().map(|expr| Watch { expr, node: None, error: None }).collect();
        ui.exc_on = saved.exceptions;
        ui.exc_known = saved.exception_filters;
        ui.exc_adapter = saved.last_adapter;
        ui.last_config = saved.last_config;
        ui.all_disabled = saved.all_disabled;
        ui.root = root.clone();
        ui.loaded_for = Some(root);
    }

    fn dbg_save(&self) {
        let ui = &self.dbg;
        if ui.loaded_for.is_none() {
            return;
        }
        let saved = Saved {
            breakpoints: ui.bp_rows().into_iter().map(|(p, l, b)| SavedBp { path: p.to_path_buf(), line: l, opts: b.opts.clone(), enabled: b.enabled }).collect(),
            watches: ui.watches.iter().map(|w| w.expr.clone()).collect(),
            exceptions: ui.exc_on.clone(),
            exception_filters: ui.exc_known.clone(),
            last_adapter: ui.exc_adapter.clone(),
            last_config: ui.last_config.clone(),
            all_disabled: ui.all_disabled,
        };
        let mut store = load_store();
        let key = self.workspace_root.to_string_lossy().to_string();
        let empty = saved.breakpoints.is_empty() && saved.watches.is_empty() && saved.exceptions.is_empty() && saved.last_config.is_none() && !saved.all_disabled;
        if empty {
            if store.remove(&key).is_none() {
                return;
            }
        } else {
            store.insert(key, saved);
        }
        let p = store_path();
        if let Some(d) = p.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        if let Ok(json) = serde_json::to_string_pretty(&store) {
            if let Err(e) = std::fs::write(&p, json) {
                tracing::warn!("debug state not saved: {e}");
            }
        }
    }

    /// Give every newly opened file its saved breakpoints. Cheap; called
    /// before each frame and whenever the active file changes.
    pub(crate) fn dbg_adopt_files(&mut self) {
        self.dbg_ensure_loaded();
        // An inline field that is no longer on screen must not keep the
        // keyboard: another file came to the front, or the side bar changed.
        let gone = match self.dbg.edit.as_ref().map(|e| &e.target) {
            Some(EditTarget::Bp { path, .. }) => self.files.get(self.active_idx).is_none_or(|f| &f.path != path),
            Some(_) => !self.sidebar_visible || self.sidebar_view != SidebarView::Debug,
            None => false,
        };
        if gone {
            self.dbg.edit = None;
        }
        for i in 0..self.files.len() {
            if !self.dbg.adopted.contains(&self.files[i].editor.buffer.id.0) {
                self.dbg_adopt(i);
            }
        }
    }

    pub(crate) fn dbg_adopt(&mut self, idx: usize) {
        self.dbg_ensure_loaded();
        let Some(f) = self.files.get_mut(idx) else { return };
        if !self.dbg.adopted.insert(f.editor.buffer.id.0) || !f.is_doc() || f.untitled {
            return;
        }
        let path = f.path.clone();
        let stored: Vec<u32> = self.dbg.bps.get(&path).map(|m| m.keys().copied().collect()).unwrap_or_default();
        let extra: Vec<u32> = f.breakpoints.iter().copied().filter(|l| !stored.contains(l)).collect();
        f.breakpoints.extend(stored.iter().copied());
        if !f.breakpoints.is_empty() {
            self.dbg.track.insert(path.clone(), (f.editor.buffer.version(), f.editor.buffer.rope().clone()));
        }
        if !extra.is_empty() {
            let m = self.dbg.bps.entry(path).or_default();
            for l in extra {
                m.entry(l).or_default();
            }
            self.dbg_save();
        }
    }

    /// A file or folder was renamed / moved from `old` to `new`
    /// (`App::rename_path`): its breakpoints go with it — in the store, the
    /// saved state and the running session (which forgets the old path).
    pub(crate) fn dbg_path_moved(&mut self, old: &Path, new: &Path) {
        self.dbg_ensure_loaded();
        let moved: Vec<PathBuf> = self.dbg.bps.keys().filter(|p| p.starts_with(old)).cloned().collect();
        for p in moved {
            let to = crate::explorer::moved_path(&p, old, new);
            if let Some(m) = self.dbg.bps.remove(&p) {
                self.dbg.bps.entry(to.clone()).or_default().extend(m);
            }
            if let Some(t) = self.dbg.track.remove(&p) {
                self.dbg.track.insert(to.clone(), t);
            }
            self.dbg.verified.retain(|(q, _), _| *q != p);
            self.dbg_send(&p);
            self.dbg_send(&to);
        }
        self.dbg_save();
        self.request_redraw();
    }

    /// `files[idx]`'s breakpoint lines were changed by someone else (F9,
    /// a gutter click, Claude): bring the store in line and tell the adapter.
    pub(crate) fn dbg_pull(&mut self, idx: usize) {
        self.dbg_adopt(idx);
        let Some(f) = self.files.get(idx) else { return };
        if !f.is_doc() || f.untitled {
            return;
        }
        let path = f.path.clone();
        let lines = f.breakpoints.clone();
        let m = self.dbg.bps.entry(path.clone()).or_default();
        m.retain(|l, _| lines.contains(l));
        for l in lines {
            m.entry(l).or_default();
        }
        self.dbg_lines_changed(&path);
    }

    /// The store changed for `path`: mirror the lines into its open views,
    /// keep following its edits, save, and send them to the session.
    fn dbg_lines_changed(&mut self, path: &Path) {
        if self.dbg.bps.get(path).is_some_and(|m| m.is_empty()) {
            self.dbg.bps.remove(path);
        }
        let lines: std::collections::BTreeSet<u32> = self.dbg.bps.get(path).map(|m| m.keys().copied().collect()).unwrap_or_default();
        let mut tracked = None;
        for f in self.files.iter_mut().filter(|f| f.path == path && f.is_doc()) {
            f.breakpoints = lines.clone();
            if tracked.is_none() {
                tracked = Some((f.editor.buffer.version(), f.editor.buffer.rope().clone()));
            }
        }
        match tracked {
            Some(t) if !lines.is_empty() => {
                self.dbg.track.insert(path.to_path_buf(), t);
            }
            _ => {
                self.dbg.track.remove(path);
            }
        }
        self.dbg.verified.retain(|(p, l), _| p != path || lines.contains(l));
        self.dbg_save();
        self.dbg_send(path);
        self.request_redraw();
    }

    /// Breakpoint options for the adapter (file URI → line → options).
    pub(crate) fn dbg_bp_options(&self) -> dap::BpExtras {
        let mut out = dap::BpExtras::new();
        for (p, m) in &self.dbg.bps {
            let opts: HashMap<u32, BpOpts> = m.iter().filter(|(_, b)| !b.opts.is_plain()).map(|(l, b)| (*l, b.opts.clone())).collect();
            if !opts.is_empty() {
                out.insert(crate::lsp::path_to_file_uri(p), opts);
            }
        }
        out
    }

    fn dbg_enabled_lines(&self, path: &Path) -> Vec<u32> {
        if self.dbg.all_disabled {
            return Vec::new();
        }
        self.dbg.bps.get(path).map(|m| m.iter().filter(|(_, b)| b.enabled).map(|(l, _)| *l).collect()).unwrap_or_default()
    }

    /// Every enabled breakpoint, for a launch (file URI → 0-based lines).
    pub(crate) fn dbg_launch_breakpoints(&self) -> HashMap<String, Vec<u32>> {
        let mut out = HashMap::new();
        for p in self.dbg.bps.keys() {
            let lines = self.dbg_enabled_lines(p);
            if !lines.is_empty() {
                out.insert(crate::lsp::path_to_file_uri(p), lines);
            }
        }
        out
    }

    /// Send `path`'s breakpoints to the session, if there is one.
    fn dbg_send(&self, path: &Path) {
        let (Some(bridge), Some(_)) = (self.dap.as_ref(), self.debug.as_ref()) else { return };
        bridge.set_breakpoint_extras(self.dbg_bp_options());
        let lines = self.dbg_enabled_lines(path);
        let proxy = self.proxy.clone();
        let (p, sent) = (path.to_path_buf(), lines.clone());
        bridge.update_breakpoints_then(crate::lsp::path_to_file_uri(path), lines, move |result| {
            let _ = proxy.send_event(UserEvent::DebugUi(DbgEvent::BpVerified { path: p, lines: sent, result }));
        });
    }

    fn dbg_send_all(&self) {
        let paths: Vec<PathBuf> = self.dbg.bps.keys().cloned().collect();
        for p in paths {
            self.dbg_send(&p);
        }
    }

    /// A new adapter is up: hand it the breakpoint options and the
    /// exception filters (and remember the filters it offers).
    pub(crate) fn dbg_bridge_ready(&mut self, bridge: &dap::DapBridge) {
        self.dbg_ensure_loaded();
        bridge.set_breakpoint_extras(self.dbg_bp_options());
        let adapter = bridge.adapter_name().to_string();
        if let Some(f) = bridge.caps().exception_breakpoint_filters.filter(|f| !f.is_empty()) {
            self.dbg.exc_known.insert(adapter.clone(), f);
        }
        self.dbg.exc_adapter = adapter.clone();
        bridge.set_exception_filters(self.dbg.exc_chosen(&adapter));
        self.dbg.verified.clear();
        self.dbg.bp_ids.clear();
        self.dbg.temp_bp = None;
        self.dbg.threads.clear();
        for w in &mut self.dbg.watches {
            w.node = None;
            w.error = None;
        }
        self.dbg_save();
    }

    /// Follow `files[idx]`'s latest edit with its breakpoints.
    pub(crate) fn dbg_follow_edits(&mut self, idx: usize) {
        let Some(f) = self.files.get(idx) else { return };
        if !f.is_doc() {
            return;
        }
        let path = f.path.clone();
        let v = f.editor.buffer.version();
        let Some((seen, old)) = self.dbg.track.get(&path) else { return };
        if *seen == v {
            return;
        }
        let new = f.editor.buffer.rope().clone();
        let old = old.clone();
        self.dbg.track.insert(path.clone(), (v, new.clone()));
        let Some(m) = self.dbg.bps.get(&path) else { return };
        let lines: Vec<u32> = m.keys().copied().collect();
        let moves = shift_lines(&lines, &old, &new);
        if moves.iter().all(|(a, b)| a == b) {
            return;
        }
        let old_map = self.dbg.bps.remove(&path).unwrap_or_default();
        let mut m = BTreeMap::new();
        for (a, b) in moves {
            if let Some(bp) = old_map.get(&a) {
                m.entry(b).or_insert_with(|| bp.clone());
            }
        }
        self.dbg.bps.insert(path.clone(), m);
        self.dbg.verified.retain(|(p, _), _| p != &path);
        self.dbg_lines_changed(&path);
    }

    /// `files[idx]`'s whole text was put back from the last session (hot
    /// exit): the saved breakpoint lines already belong to that text, so
    /// the change is not an edit to move them by (they moved 2 lines down
    /// for 2 unsaved lines at the top).
    pub(crate) fn dbg_text_restored(&mut self, idx: usize) {
        let Some(f) = self.files.get(idx) else { return };
        if self.dbg.track.contains_key(&f.path) {
            let t = (f.editor.buffer.version(), f.editor.buffer.rope().clone());
            self.dbg.track.insert(f.path.clone(), t);
        }
    }

    /// Claude set `lines` of `files[idx]` (already in its line set) with
    /// a condition / log message.
    pub(crate) fn dbg_claude_set(&mut self, idx: usize, lines: &[u32], condition: Option<String>, log: Option<String>) {
        self.dbg_adopt(idx);
        let Some(path) = self.files.get(idx).map(|f| f.path.clone()) else { return };
        let set = self.files[idx].breakpoints.clone();
        let m = self.dbg.bps.entry(path.clone()).or_default();
        m.retain(|l, _| set.contains(l));
        for l in &set {
            m.entry(*l).or_default();
        }
        for l in lines {
            if let Some(b) = m.get_mut(l) {
                b.opts = BpOpts { condition: condition.clone(), hit: None, log: log.clone() };
                b.enabled = true;
            }
        }
        self.dbg_lines_changed(&path);
    }

    // ---- editing breakpoints

    /// Add (or replace) the breakpoint on `line` of `path`.
    fn dbg_set_bp(&mut self, path: &Path, line: u32, bp: Bp) {
        self.dbg.bps.entry(path.to_path_buf()).or_default().insert(line, bp);
        self.dbg_lines_changed(path);
    }

    fn dbg_remove_bp(&mut self, path: &Path, line: u32) {
        if let Some(m) = self.dbg.bps.get_mut(path) {
            m.remove(&line);
        }
        self.dbg_lines_changed(path);
    }

    fn dbg_set_enabled(&mut self, path: &Path, line: u32, on: bool) {
        if let Some(b) = self.dbg.bps.get_mut(path).and_then(|m| m.get_mut(&line)) {
            b.enabled = on;
        }
        self.dbg_lines_changed(path);
    }

    /// Open the inline field on `line` of `path` (`kind` 0 condition,
    /// 1 hit count, 2 log message), adding the breakpoint if needed.
    pub(crate) fn dbg_edit_bp(&mut self, path: &Path, line: u32, kind: Option<u8>) {
        let b = self.dbg.bp(path, line).cloned();
        let others = [
            b.as_ref().and_then(|b| b.opts.condition.clone()).unwrap_or_default(),
            b.as_ref().and_then(|b| b.opts.hit.clone()).unwrap_or_default(),
            b.as_ref().and_then(|b| b.opts.log.clone()).unwrap_or_default(),
        ];
        let kind = kind.unwrap_or_else(|| if !others[2].is_empty() { 2 } else if !others[1].is_empty() && others[0].is_empty() { 1 } else { 0 });
        let text = others[kind as usize].clone();
        self.dbg.edit = Some(Edit { target: EditTarget::Bp { path: path.to_path_buf(), line }, kind, field: FieldState::at_end(&text), text, others });
        // Show the line (opening the file if needed).
        match self.files.iter().position(|f| f.path == path && f.is_doc()) {
            Some(i) if self.active_idx != i => self.switch_tab(i),
            Some(_) => {}
            None => self.open_file(path.to_path_buf()),
        }
        if self.active_file().path == path {
            self.goto_line_col(line, 0);
        }
        self.request_redraw();
    }

    /// The breakpoint editor's text is final.
    fn dbg_commit_edit(&mut self) {
        let Some(e) = self.dbg.edit.take() else { return };
        let text = e.text.trim().to_string();
        match e.target {
            EditTarget::Bp { path, line } => {
                let mut texts = e.others.clone();
                texts[e.kind as usize] = text;
                let v = |s: &String| Some(s.trim().to_string()).filter(|s| !s.is_empty());
                let mut b = self.dbg.bp(&path, line).cloned().unwrap_or_default();
                b.opts = BpOpts { condition: v(&texts[0]), hit: v(&texts[1]), log: v(&texts[2]) };
                b.enabled = true;
                self.dbg_set_bp(&path, line, b);
            }
            EditTarget::Watch(i) => {
                match (i, text.is_empty()) {
                    (Some(i), true) => {
                        if i < self.dbg.watches.len() {
                            self.dbg.watches.remove(i);
                        }
                    }
                    (Some(i), false) => {
                        if let Some(w) = self.dbg.watches.get_mut(i) {
                            *w = Watch { expr: text, node: None, error: None };
                        }
                    }
                    (None, false) => self.dbg.watches.push(Watch { expr: text, node: None, error: None }),
                    (None, true) => {}
                }
                self.dbg_save();
                self.dbg_refresh_watches();
            }
            EditTarget::SetVar(flat) => self.dbg_set_value(flat, text),
        }
        self.request_redraw();
    }

    /// Keys while the inline field is open. Returns whether they were used.
    pub(crate) fn dbg_field_key(&mut self, ev: &KeyInput) -> bool {
        if self.dbg.edit.is_none() || ev.state != ElementState::Pressed {
            return false;
        }
        // Global shortcuts (F5, F10, ⇧F5…) still work from the field.
        if let Some(cmd) = crate::commands::lookup(ev, self.modifiers).filter(|c| c.allowed_while_typing()) {
            self.run_command(cmd);
            return true;
        }
        // Tab cycles a breakpoint's kind.
        if matches!(ev.logical_key, Key::Named(NamedKey::Tab)) {
            if let Some(e) = self.dbg.edit.as_mut().filter(|e| matches!(e.target, EditTarget::Bp { .. })) {
                let k = (e.kind + if self.modifiers.shift_key() { 2 } else { 1 }) % 3;
                Self::dbg_switch_kind(e, k);
            }
            self.request_redraw();
            return true;
        }
        let mods = self.modifiers;
        let Some(e) = self.dbg.edit.as_mut() else { return false };
        match e.field.key(&mut e.text, ev, mods, false) {
            FieldEvent::Submit => self.dbg_commit_edit(),
            FieldEvent::Cancel => self.dbg.edit = None,
            _ => {}
        }
        self.request_redraw();
        true
    }

    fn dbg_switch_kind(e: &mut Edit, k: u8) {
        e.others[e.kind as usize] = e.text.clone();
        e.kind = k;
        e.text = e.others[k as usize].clone();
        e.field = FieldState::at_end(&e.text);
    }

    /// A click somewhere: an open inline field that was not clicked keeps
    /// what was typed and closes.
    pub(crate) fn dbg_click_outside(&mut self, hit: Option<crate::renderer::OverlayHit>) {
        if self.dbg.edit.is_some() && !matches!(hit, Some(crate::renderer::OverlayHit::Dbg(DbgHit::EditBody | DbgHit::EditKind(_)))) {
            self.dbg_commit_edit();
        }
    }

    // ---- the gutter and editor menus

    /// A right-click on the gutter: the breakpoint menu for that line.
    /// Returns false when `(x, y)` is not on the gutter.
    pub(crate) fn dbg_gutter_menu(&mut self, x: f32, y: f32) -> bool {
        let Some(r) = self.renderer.as_mut() else { return false };
        let (ed_x, gw) = (r.ed().0, r.gutter_w());
        if x < ed_x || x >= ed_x + gw || y < r.ed_top() {
            return false;
        }
        let f = &self.files[self.active_idx];
        if !f.is_doc() || f.untitled {
            return false;
        }
        let Some((line, _)) = r.pixel_to_buffer_pos(&f.editor, &f.inlays, ed_x + gw + 4.0, y) else { return false };
        let path = f.path.clone();
        let items = match self.dbg.bp(&path, line) {
            None => vec![DbgAct::AddBp, DbgAct::AddCond, DbgAct::AddLog, DbgAct::AddHit],
            Some(b) => vec![DbgAct::EditBp, if b.enabled { DbgAct::DisableBp } else { DbgAct::EnableBp }, DbgAct::RemoveBp],
        };
        let mut items: Vec<CtxAction> = items.into_iter().map(CtxAction::Dbg).collect();
        if self.debug.as_ref().is_some_and(|d| d.state == DebugState::Stopped) {
            items.extend([CtxAction::Separator, CtxAction::Dbg(DbgAct::RunToCursor)]);
        }
        self.dbg.ctx = Some(CtxTarget::Line { path, line });
        self.ctx_menu = Some(CtxMenu { x, y, items, path: None });
        self.request_redraw();
        true
    }

    /// Debugger entries for the editor's right-click menu at `line`.
    pub(crate) fn dbg_editor_items(&mut self, items: &mut Vec<CtxAction>) {
        let stopped = self.debug.as_ref().is_some_and(|d| d.state == DebugState::Stopped);
        if !stopped {
            return;
        }
        let f = self.active_file();
        let line = f.editor.buffer.offset_to_line_col(f.editor.buffer.selections.primary().head).0 as u32;
        self.dbg.ctx = Some(CtxTarget::Line { path: f.path.clone(), line });
        items.extend([CtxAction::Separator, CtxAction::Dbg(DbgAct::RunToCursor), CtxAction::Dbg(DbgAct::EvalSelection), CtxAction::Dbg(DbgAct::WatchSelection)]);
    }

    /// A right-click in the Run and Debug view.
    pub(crate) fn dbg_view_menu(&mut self, x: f32, y: f32) -> bool {
        let hit = match self.renderer.as_ref().and_then(|r| r.hit_test_overlay(x, y)) {
            Some(crate::renderer::OverlayHit::Dbg(h)) => h,
            _ => return false,
        };
        let (target, items) = match hit {
            DbgHit::Var(i) => {
                let mut v = vec![DbgAct::CopyValue, DbgAct::AddWatchVar];
                if self.dap.as_ref().is_some_and(|d| d.caps().supports_set_variable == Some(true)) {
                    v.insert(1, DbgAct::SetValue);
                }
                (CtxTarget::Var(i), v)
            }
            DbgHit::Watch(i) | DbgHit::WatchRemove(i) => {
                let rows = self.dbg.watch_rows();
                let Some(w) = rows.get(i as usize).map(|r| r.0) else { return false };
                (CtxTarget::Watch(w), vec![DbgAct::EditWatch, DbgAct::RemoveWatch])
            }
            DbgHit::Bp(i) | DbgHit::BpCheck(i) | DbgHit::BpRemove(i) => {
                let rows = self.dbg.bp_rows();
                let Some((_, _, b)) = rows.get(i as usize) else { return false };
                let toggle = if b.enabled { DbgAct::DisableBp } else { DbgAct::EnableBp };
                (CtxTarget::BpRow(i as usize), vec![DbgAct::EditBp, toggle, DbgAct::RemoveBp, DbgAct::RemoveAllBps, if self.dbg.all_disabled { DbgAct::EnableAll } else { DbgAct::DisableAll }])
            }
            _ => return false,
        };
        self.dbg.ctx = Some(target);
        self.ctx_menu = Some(CtxMenu { x, y, items: items.into_iter().map(CtxAction::Dbg).collect(), path: None });
        self.request_redraw();
        true
    }

    /// The line a menu entry is about (gutter / editor / Breakpoints row).
    fn dbg_ctx_line(&self) -> Option<(PathBuf, u32)> {
        match self.dbg.ctx.as_ref()? {
            CtxTarget::Line { path, line } => Some((path.clone(), *line)),
            CtxTarget::BpRow(i) => self.dbg.bp_rows().get(*i).map(|(p, l, _)| (p.to_path_buf(), *l)),
            _ => None,
        }
    }

    pub(crate) fn dbg_ctx_action(&mut self, a: DbgAct) {
        self.ctx_menu = None;
        let line = self.dbg_ctx_line();
        match a {
            DbgAct::AddBp => {
                if let Some((p, l)) = line {
                    self.dbg_set_bp(&p, l, Bp::default());
                }
            }
            DbgAct::AddCond | DbgAct::AddHit | DbgAct::AddLog | DbgAct::EditBp => {
                if let Some((p, l)) = line {
                    let kind = match a {
                        DbgAct::AddCond => Some(0),
                        DbgAct::AddHit => Some(1),
                        DbgAct::AddLog => Some(2),
                        _ => None,
                    };
                    self.dbg_edit_bp(&p, l, kind);
                }
            }
            DbgAct::EnableBp | DbgAct::DisableBp => {
                if let Some((p, l)) = line {
                    self.dbg_set_enabled(&p, l, a == DbgAct::EnableBp);
                }
            }
            DbgAct::RemoveBp => {
                if let Some((p, l)) = line {
                    self.dbg_remove_bp(&p, l);
                }
            }
            DbgAct::RunToCursor => self.dbg_run_to_cursor(line),
            DbgAct::EvalSelection => self.dbg_eval_selection(),
            DbgAct::WatchSelection => {
                if let Some(e) = self.dbg_selection_expr() {
                    self.dbg_add_watch(e);
                }
            }
            DbgAct::CopyValue => {
                if let Some(CtxTarget::Var(i)) = self.dbg.ctx.clone() {
                    if let Some(v) = self.dbg_var_at(i).map(|n| n.value.clone()) {
                        // A test run in the background leaves the owner's clipboard alone.
                        if !crate::background_launch() {
                            self.set_clipboard(&v);
                        }
                        self.dbg.last_copy = Some(v);
                        self.toast(ToastKind::Info, "Value copied");
                    }
                }
            }
            DbgAct::SetValue => {
                if let Some(CtxTarget::Var(i)) = self.dbg.ctx.clone() {
                    self.dbg_start_set_value(i);
                }
            }
            DbgAct::AddWatchVar => {
                if let Some(CtxTarget::Var(i)) = self.dbg.ctx.clone() {
                    if let Some(e) = self.dbg_var_expr(i) {
                        self.dbg_add_watch(e);
                    }
                }
            }
            DbgAct::EditWatch => {
                if let Some(CtxTarget::Watch(w)) = self.dbg.ctx.clone() {
                    let text = self.dbg.watches.get(w).map(|w| w.expr.clone()).unwrap_or_default();
                    self.dbg.edit = Some(Edit { target: EditTarget::Watch(Some(w)), kind: 0, field: FieldState::at_end(&text), text, others: Default::default() });
                }
            }
            DbgAct::RemoveWatch => {
                if let Some(CtxTarget::Watch(w)) = self.dbg.ctx.clone() {
                    if w < self.dbg.watches.len() {
                        self.dbg.watches.remove(w);
                        self.dbg_save();
                    }
                }
            }
            DbgAct::RemoveAllBps => self.dbg_remove_all(),
            DbgAct::DisableAll | DbgAct::EnableAll => self.dbg_set_all_disabled(a == DbgAct::DisableAll),
        }
        self.request_redraw();
    }

    pub(crate) fn dbg_remove_all(&mut self) {
        let paths: Vec<PathBuf> = self.dbg.bps.keys().cloned().collect();
        self.dbg.bps.clear();
        for p in paths {
            self.dbg_lines_changed(&p);
        }
        self.dbg_save();
    }

    pub(crate) fn dbg_set_all_disabled(&mut self, off: bool) {
        self.dbg.all_disabled = off;
        self.dbg_save();
        self.dbg_send_all();
        self.request_redraw();
    }

    // ---- running

    /// F6: pause the running program.
    pub(crate) fn dbg_pause(&mut self) {
        match (self.dap.as_ref(), self.debug.as_ref()) {
            (Some(dap), Some(s)) if s.state != DebugState::Stopped => dap.pause(s.thread_id),
            (Some(_), Some(_)) => {}
            _ => self.toast(ToastKind::Info, "Nothing is being debugged (F5 starts a session)"),
        }
    }

    /// A toolbar button.
    fn dbg_tool(&mut self, k: u8) {
        let stopped = self.debug.as_ref().is_some_and(|d| d.state == DebugState::Stopped);
        match k {
            0 if stopped => self.run_command(Command::DebugStart),
            0 => self.dbg_pause(),
            1 => self.run_command(Command::DebugStepOver),
            2 => self.run_command(Command::DebugStepInto),
            3 => self.run_command(Command::DebugStepOut),
            4 => self.run_command(Command::DebugRestart),
            _ => self.run_command(Command::DebugStop),
        }
    }

    /// Run until `line` (default: the caret's): a breakpoint there for one stop.
    pub(crate) fn dbg_run_to_cursor(&mut self, at: Option<(PathBuf, u32)>) {
        let at = at.or_else(|| {
            let f = self.active_file();
            f.is_doc().then(|| (f.path.clone(), f.editor.buffer.offset_to_line_col(f.editor.buffer.selections.primary().head).0 as u32))
        });
        let (Some((path, line)), Some(bridge), Some(sess)) = (at, self.dap.as_ref(), self.debug.as_ref()) else { return };
        if sess.state != DebugState::Stopped {
            return;
        }
        let mut lines = self.dbg_enabled_lines(&path);
        if !lines.contains(&line) {
            lines.push(line);
            lines.sort_unstable();
            bridge.set_breakpoint_extras(self.dbg_bp_options());
            bridge.update_breakpoints(crate::lsp::path_to_file_uri(&path), lines);
            self.dbg.temp_bp = Some(path);
        }
        // `continue` after the breakpoint is set (same queue, in order).
        self.run_command(Command::DebugStart);
    }

    /// The selection, else the expression under the caret.
    fn dbg_selection_expr(&self) -> Option<String> {
        let f = self.active_file();
        if let Some(t) = f.editor.selected_text().filter(|t| !t.trim().is_empty()) {
            return Some(t.trim().to_string());
        }
        let (l, c) = f.editor.buffer.offset_to_line_col(f.editor.buffer.selections.primary().head);
        let text = f.editor.buffer.line(l).unwrap_or_default();
        expression_at(&text, c).or_else(|| expression_at(&text, c.saturating_sub(1))).map(|(_, _, e)| e)
    }

    /// Evaluate the selection in the Debug Console.
    pub(crate) fn dbg_eval_selection(&mut self) {
        let Some(expr) = self.dbg_selection_expr() else {
            self.toast(ToastKind::Info, "Select an expression to evaluate");
            return;
        };
        let (Some(bridge), Some(sess)) = (self.dap.as_ref(), self.debug.as_ref()) else {
            self.toast(ToastKind::Info, "Nothing is being debugged (F5 starts a session)");
            return;
        };
        let frame = sess.frame_id.or_else(|| sess.stack_frames.first().map(|f| f.id));
        bridge.evaluate(self.proxy.clone(), expr.clone(), frame);
        self.debug_console.push(dap::ConsoleKind::Input, &format!("{expr}\n"));
        self.show_debug_console(false);
    }

    pub(crate) fn dbg_add_watch(&mut self, expr: String) {
        if expr.trim().is_empty() {
            return;
        }
        self.dbg.watches.push(Watch { expr: expr.trim().to_string(), node: None, error: None });
        self.dbg.collapsed[SEC_WATCH as usize] = false;
        self.dbg_save();
        self.dbg_refresh_watches();
        self.request_redraw();
    }

    /// The variable on flat row `i` of the Variables tree.
    fn dbg_var_at(&self, i: u32) -> Option<&VarNode> {
        let s = self.debug.as_ref()?;
        dap::flatten_var_tree(&s.variables).get(i as usize).map(|t| t.2)
    }

    /// An expression for row `i` (`inv.lines[0]` style is beyond us: the
    /// names joined with dots, indexes in brackets).
    fn dbg_var_expr(&self, i: u32) -> Option<String> {
        let s = self.debug.as_ref()?;
        let flat = dap::flatten_var_tree(&s.variables);
        let (path, _, _) = flat.get(i as usize)?;
        let mut nodes = &s.variables;
        let mut out = String::new();
        for (k, &ix) in path.iter().enumerate() {
            let n = nodes.get(ix)?;
            let name = n.name.trim();
            if k == 0 {
                out.push_str(name);
            } else if name.parse::<i64>().is_ok() {
                out.push_str(&format!("[{name}]"));
            } else if name.starts_with('[') || name.contains(' ') {
                return None;
            } else {
                out.push('.');
                out.push_str(name);
            }
            nodes = n.children.as_ref().map(|v| v as &Vec<VarNode>).unwrap_or(nodes);
        }
        Some(out)
    }

    fn dbg_start_set_value(&mut self, i: u32) {
        let Some(v) = self.dbg_var_at(i).map(|n| n.value.clone()) else { return };
        self.dbg.edit = Some(Edit { target: EditTarget::SetVar(i), kind: 0, field: FieldState::at_end(&v), text: v, others: Default::default() });
        self.request_redraw();
    }

    fn dbg_set_value(&mut self, i: u32, value: String) {
        let (Some(bridge), Some(sess)) = (self.dap.as_ref(), self.debug.as_ref()) else { return };
        let flat = dap::flatten_var_tree(&sess.variables);
        let Some((path, _, node)) = flat.get(i as usize) else { return };
        let container = if path.len() > 1 {
            let mut n = sess.variables.get(path[0]);
            for &ix in &path[1..path.len() - 1] {
                n = n.and_then(|n| n.children.as_ref()).and_then(|c| c.get(ix));
            }
            n.map(|n| n.variables_reference)
        } else {
            sess.frame_id.and_then(|f| bridge.scope_ref(f))
        };
        let Some(container) = container else {
            self.toast(ToastKind::Error, "Could not find the variable's scope");
            return;
        };
        let proxy = self.proxy.clone();
        bridge.set_variable_then(container, node.name.clone(), value, move |result| {
            let _ = proxy.send_event(UserEvent::DebugUi(DbgEvent::SetVar { result }));
        });
    }

    // ---- values at a stop

    /// Evaluate every watch in the current frame.
    pub(crate) fn dbg_refresh_watches(&mut self) {
        let (Some(bridge), Some(sess)) = (self.dap.as_ref(), self.debug.as_ref()) else { return };
        if sess.state != DebugState::Stopped {
            return;
        }
        let frame = sess.frame_id.or_else(|| sess.stack_frames.first().map(|f| f.id));
        let epoch = self.dbg.epoch;
        for (idx, w) in self.dbg.watches.iter().enumerate() {
            if w.node.as_ref().is_some_and(|_| false) {
                continue;
            }
            let proxy = self.proxy.clone();
            bridge.evaluate_then(w.expr.clone(), frame, "watch", move |result| {
                let _ = proxy.send_event(UserEvent::DebugUi(DbgEvent::Watch { epoch, idx, result }));
            });
        }
    }

    /// The frame's variables arrived (a stop, or another frame picked).
    pub(crate) fn dbg_on_frame(&mut self) {
        self.dbg.epoch += 1;
        // A Run to Cursor breakpoint is done once anything stops.
        if let Some(p) = self.dbg.temp_bp.take() {
            self.dbg_send(&p);
        }
        self.dbg_refresh_watches();
        self.dbg_inline_values();
    }

    /// The program runs again: values are stale.
    pub(crate) fn dbg_on_continued(&mut self) {
        self.dbg.hover = None;
        self.dbg_clear_inline_values();
    }

    /// The session ended.
    pub(crate) fn dbg_on_ended(&mut self) {
        self.dbg.hover = None;
        for w in &mut self.dbg.watches {
            w.node = None;
            w.error = None;
        }
        self.dbg.temp_bp = None;
        self.dbg.verified.clear();
        self.dbg.threads.clear();
        if matches!(self.dbg.edit.as_ref().map(|e| &e.target), Some(EditTarget::SetVar(_))) {
            self.dbg.edit = None;
        }
        self.dbg_clear_inline_values();
    }

    /// Values of the stopped frame's variables after the lines that name
    /// them (`line_notes.rs`).
    fn dbg_inline_values(&mut self) {
        self.dbg_clear_inline_values();
        let Some(sess) = self.debug.as_ref().filter(|s| s.state == DebugState::Stopped) else { return };
        let Some(top) = sess.stack_frames.iter().find(|f| Some(f.id) == sess.frame_id).or_else(|| sess.stack_frames.first()) else { return };
        let Some(path) = top.source.as_ref().and_then(|s| s.path.clone()).map(PathBuf::from) else { return };
        let Some(fidx) = self.files.iter().position(|f| f.path == path && f.is_doc()) else { return };
        let f = &self.files[fidx];
        // Values worth seeing: not modules, functions or classes.
        let vals: HashMap<&str, &str> = sess
            .variables
            .iter()
            .filter(|v| !v.name.contains(' ') && !v.value.is_empty() && v.var_type.as_deref() != Some("scope") && !v.value.starts_with("<module") && !v.value.starts_with("<function") && !v.value.starts_with("<class") && !v.value.starts_with("ƒ") && !v.value.starts_with("class "))
            .map(|v| (v.name.as_str(), v.value.as_str()))
            .collect();
        if vals.is_empty() {
            return;
        }
        let stop = top.line.saturating_sub(1);
        // The function's lines up to the stop (not another function's
        // `total` with this frame's value).
        let first = self.dbg_scope_start(fidx, stop);
        let buf = &f.editor.buffer;
        let mut notes = Vec::new();
        for l in first..=stop {
            let Some(text) = buf.line(l as usize) else { continue };
            let mut seen: Vec<&str> = Vec::new();
            let mut word = String::new();
            let mut prev_dot = false;
            for c in text.chars().chain(std::iter::once(' ')) {
                if c.is_alphanumeric() || c == '_' || c == '$' {
                    word.push(c);
                    continue;
                }
                if !word.is_empty() && !prev_dot {
                    if let Some((k, _)) = vals.get_key_value(word.as_str()) {
                        if !seen.contains(k) {
                            seen.push(k);
                        }
                    }
                }
                prev_dot = c == '.';
                word.clear();
            }
            if seen.is_empty() {
                continue;
            }
            let text: Vec<String> = seen.iter().map(|k| format!("{k} = {}", one_line(vals[k], 40))).collect();
            notes.push(crate::line_notes::LineNote::new(l, text.join(", "), crate::line_notes::NoteKind::Muted));
        }
        if !notes.is_empty() {
            self.line_notes.set_notes(crate::line_notes::NoteSource::Debugger, &path, notes, None);
            self.dbg.inline_paths.push(path);
        }
    }

    /// The first line of the function the program stopped in (`stop`,
    /// 0-based): the outline's innermost function / method around it when
    /// the outline is for this text (`outline_ui.rs`), else the nearest
    /// less indented `def` / `function` / `fn` / `func` line above, else 30
    /// lines up.
    fn dbg_scope_start(&self, fidx: usize, stop: u32) -> u32 {
        let f = &self.files[fidx];
        if let Some(o) = self.outline_for(fidx).filter(|o| o.version == f.editor.buffer.version()) {
            if let Some(&i) = o.path_at(stop).iter().rev().find(|&&i| o.symbols[i].is_callable()) {
                return o.symbols[i].start.0;
            }
        }
        let buf = &f.editor.buffer;
        let indent = |t: &str| t.len() - t.trim_start().len();
        let si = indent(&buf.line(stop as usize).unwrap_or_default());
        const DEFS: &[&str] = &["def ", "async def ", "function", "async function", "fn ", "pub fn ", "pub(crate) fn ", "async fn ", "pub async fn ", "func "];
        for l in (stop.saturating_sub(300)..stop).rev() {
            let t = buf.line(l as usize).unwrap_or_default();
            let ti = t.trim_start();
            if !ti.is_empty() && indent(&t) < si && DEFS.iter().any(|k| ti.starts_with(k)) {
                return l;
            }
        }
        stop.saturating_sub(30)
    }

    fn dbg_clear_inline_values(&mut self) {
        for p in std::mem::take(&mut self.dbg.inline_paths) {
            self.line_notes.set_notes(crate::line_notes::NoteSource::Debugger, &p, Vec::new(), None);
        }
    }

    // ---- hover

    /// The pointer rested on code while the program is paused: show the
    /// value under it. Returns false when that is not the case (the
    /// language server's hover goes ahead).
    pub(crate) fn dbg_hover_at_mouse(&mut self) -> bool {
        let Some(sess) = self.debug.as_ref().filter(|s| s.state == DebugState::Stopped) else { return false };
        let frame = sess.frame_id.or_else(|| sess.stack_frames.first().map(|f| f.id));
        let Some((mx, my)) = self.mouse_pos else { return false };
        if self.dbg.hover.is_some() {
            // Keep a popup the pointer is on.
            if matches!(self.renderer.as_ref().and_then(|r| r.hit_test_overlay(mx, my)), Some(crate::renderer::OverlayHit::Dbg(DbgHit::Hover(_)))) {
                return true;
            }
        }
        // Any pane's text: the one under the pointer, focused or not.
        let Some((idx, group, line, col)) = self.dbg_pos_at(mx, my) else { return false };
        let text = self.files[idx].editor.buffer.line(line as usize).unwrap_or_default();
        // The pointer past the end of the text is not on a word.
        let Some((start, _, expr)) = expression_at(&text, col as usize) else {
            if self.dbg.hover.take().is_some() {
                self.request_redraw();
            }
            return true;
        };
        if self.dbg.hover.as_ref().is_some_and(|h| h.group == group && h.line == line && h.col == start as u32 && h.expr == expr) {
            return true;
        }
        let Some(bridge) = self.dap.as_ref() else { return false };
        self.dbg.hover_group = group;
        self.dbg.hover_seq += 1;
        let seq = self.dbg.hover_seq;
        let proxy = self.proxy.clone();
        let col = start as u32;
        bridge.evaluate_then(expr.clone(), frame, "hover", move |result| {
            let _ = proxy.send_event(UserEvent::DebugUi(DbgEvent::Hover { seq, line, col, expr, result }));
        });
        true
    }

    /// The text under window point `(x, y)` in any pane (the focused one,
    /// or another, measured with that pane's geometry): the file index,
    /// its group, line and column. `None` off the text.
    fn dbg_pos_at(&mut self, x: f32, y: f32) -> Option<(usize, usize, u32, u32)> {
        let focused = self.focused_group();
        let g = self.renderer.as_ref()?.pane_at(x, y).unwrap_or(focused);
        let idx = if g == focused { self.active_idx } else { self.group_active_idx(g)? };
        let f = self.files.get(idx)?;
        let sub = f.scroll.draw_sub_px();
        let r = self.renderer.as_mut()?;
        r.with_pane(g, sub, |r| {
            let (x0, x1) = r.ed();
            if x < x0 + r.gutter_w() || x >= x1 || y < r.ed_top() || y >= r.editor_bottom(r.window_dims().1) {
                return None;
            }
            r.pixel_to_buffer_pos(&f.editor, &f.inlays, x, y)
        })
        .map(|(l, c)| (idx, g, l, c))
    }

    /// Save every file, then `what`. With format on save Save All writes
    /// one file after another as each formatter answers: until the last is
    /// written the start waits (`run_after_save_tick`), so the program never
    /// runs the text on disk from before. True when it waits (the caller
    /// returns and is called again later).
    pub(crate) fn run_after_save(&mut self, what: AfterSave) -> bool {
        self.save_all_files();
        if !self.save_all_in_progress() {
            return false;
        }
        tracing::info!("run: waiting for Save All before {what:?}");
        self.dbg.after_save = Some(what);
        true
    }

    /// `about_to_wait`: Save All is done — start what waited for it.
    pub(crate) fn run_after_save_tick(&mut self) {
        if self.dbg.after_save.is_none() || self.save_all_in_progress() {
            return;
        }
        match self.dbg.after_save.take() {
            Some(AfterSave::Task(t)) => self.run_task(t),
            Some(AfterSave::Cargo(sub)) => self.run_cargo(&sub),
            Some(AfterSave::Debug(t)) => self.start_debug_session(t),
            Some(AfterSave::BuildDebug(t)) => self.build_then_debug(t),
            Some(AfterSave::Profile(f)) => self.profile_run_file(f),
            None => {}
        }
        self.request_redraw();
    }

    /// The program stopped at `line` (1-based) of `p`: bring its tab to the
    /// front, or open the file in the preview tab when it is not open (a
    /// step into another module), with the caret on the line; the editor
    /// takes the keyboard from the side bar (VS Code's
    /// `debug.focusEditorOnBreak`) — not from the terminal, the Debug
    /// Console or the Claude prompt.
    pub(crate) fn dbg_reveal_stop(&mut self, p: &str, line: u32) {
        let idx = match self.find_open_file_by_path(p) {
            Some(i) => {
                self.switch_tab(i);
                Some(i)
            }
            None if Path::new(p).is_file() => {
                self.open_preview(PathBuf::from(p), true);
                (self.active_file().path == Path::new(p)).then_some(self.active_idx)
            }
            None => None,
        };
        let Some(idx) = idx else { return };
        let bidx = line.saturating_sub(1) as usize;
        if let Some(off) = self.files[idx].editor.buffer.line_col_to_offset(bidx, 0) {
            self.files[idx].editor.move_cursor_to(off);
            self.files[idx].editor.reveal_cursor();
        }
        if !self.terminal_focused && !self.chat.focused {
            self.focus_editor();
        }
    }

    /// The pointer moved: a hover popup it left goes away.
    pub(crate) fn dbg_pointer_moved(&mut self, x: f32, y: f32) {
        if self.dbg.hover.is_none() {
            return;
        }
        let on_popup = matches!(self.renderer.as_ref().and_then(|r| r.hit_test_overlay(x, y)), Some(crate::renderer::OverlayHit::Dbg(DbgHit::Hover(_))));
        if !on_popup {
            // Still over the same word: keep it (the next rest decides).
            let same = (|| {
                let (idx, group, line, col) = self.dbg_pos_at(x, y)?;
                let h = self.dbg.hover.as_ref()?;
                let text = self.files[idx].editor.buffer.line(line as usize).unwrap_or_default();
                let (s, _, e) = expression_at(&text, col as usize)?;
                Some(group == h.group && line == h.line && s as u32 == h.col && e == h.expr)
            })()
            .unwrap_or(false);
            if !same {
                self.dbg.hover = None;
                self.request_redraw();
            }
        }
    }

    // ---- clicks and the wheel

    pub(crate) fn dbg_click(&mut self, hit: DbgHit) {
        match hit {
            DbgHit::Tool(k) => self.dbg_tool(k),
            DbgHit::Section(s) => {
                let c = &mut self.dbg.collapsed[s as usize % 4];
                *c = !*c;
            }
            DbgHit::WatchAdd => {
                self.dbg.collapsed[SEC_WATCH as usize] = false;
                self.dbg.edit = Some(Edit { target: EditTarget::Watch(None), kind: 0, text: String::new(), field: FieldState::default(), others: Default::default() });
            }
            DbgHit::BpsToggleAll => {
                let off = !self.dbg.all_disabled;
                self.dbg_set_all_disabled(off);
            }
            DbgHit::BpsRemoveAll => self.dbg_remove_all(),
            DbgHit::Var(i) => self.dbg_toggle_var(i),
            DbgHit::Watch(i) => self.dbg_toggle_watch(i),
            DbgHit::WatchRemove(i) => {
                if let Some(w) = self.dbg.watch_rows().get(i as usize).map(|r| r.0) {
                    self.dbg.watches.remove(w);
                    self.dbg_save();
                }
            }
            DbgHit::Frame(i) => self.dbg_select_frame(i as usize),
            DbgHit::Bp(i) => {
                if let Some((p, l)) = self.dbg.bp_rows().get(i as usize).map(|(p, l, _)| (p.to_path_buf(), *l)) {
                    self.open_file(p);
                    self.goto_line_col(l, 0);
                    self.focus_editor();
                }
            }
            DbgHit::BpCheck(i) => {
                if let Some((p, l, on)) = self.dbg.bp_rows().get(i as usize).map(|(p, l, b)| (p.to_path_buf(), *l, b.enabled)) {
                    self.dbg_set_enabled(&p, l, !on);
                }
            }
            DbgHit::BpRemove(i) => {
                if let Some((p, l)) = self.dbg.bp_rows().get(i as usize).map(|(p, l, _)| (p.to_path_buf(), *l)) {
                    self.dbg_remove_bp(&p, l);
                }
            }
            DbgHit::Exc(i) => self.dbg_toggle_exception(i as usize),
            DbgHit::EditKind(k) => {
                if let Some(e) = self.dbg.edit.as_mut() {
                    Self::dbg_switch_kind(e, k.min(2));
                }
            }
            DbgHit::EditBody => {}
            DbgHit::Hover(i) => self.dbg_toggle_hover(i as usize),
            DbgHit::Start => self.run_command(Command::DebugStart),
            DbgHit::PickConfig => self.run_command(Command::DebugSelect),
            DbgHit::AddConfig => self.dbg_add_configuration(),
            DbgHit::Thread => self.dbg_pick_thread(),
        }
        self.request_redraw();
    }

    fn dbg_toggle_var(&mut self, i: u32) {
        let Some(sess) = self.debug.as_mut() else { return };
        let flat = dap::flatten_var_tree(&sess.variables);
        let Some(path) = flat.get(i as usize).map(|t| t.0.clone()) else { return };
        let Some(node) = crate::find_var_node_mut(&mut sess.variables, &path) else { return };
        if node.variables_reference == 0 {
            return;
        }
        if node.expanded {
            node.expanded = false;
        } else if node.children.is_some() {
            node.expanded = true;
        } else if let Some(dap) = self.dap.as_ref() {
            dap.request_variable_children(self.proxy.clone(), node.variables_reference, path);
        }
    }

    fn dbg_toggle_watch(&mut self, i: u32) {
        let rows = self.dbg.watch_rows();
        let Some((w, _, path, ..)) = rows.get(i as usize).cloned() else { return };
        let Some(root) = self.dbg.watches.get_mut(w).and_then(|w| w.node.as_mut()) else { return };
        let node = if path.is_empty() { Some(root) } else { root.children.as_mut().and_then(|c| crate::find_var_node_mut(c, &path)) };
        let Some(node) = node else { return };
        if node.variables_reference == 0 {
            return;
        }
        if node.expanded || node.children.is_some() {
            node.expanded = !node.expanded;
            return;
        }
        let vref = node.variables_reference;
        let mut full = vec![w];
        full.extend(path);
        self.dbg_fetch_children(1, vref, full);
    }

    fn dbg_toggle_hover(&mut self, i: usize) {
        let rows = self.dbg.hover_rows();
        let Some((_, path, _)) = rows.get(i).map(|(d, p, n)| (*d, p.clone(), n.variables_reference)) else { return };
        let Some(root) = self.dbg.hover.as_mut().and_then(|h| h.node.as_mut()) else { return };
        let node = if path.is_empty() { Some(root) } else { root.children.as_mut().and_then(|c| crate::find_var_node_mut(c, &path)) };
        let Some(node) = node else { return };
        if node.variables_reference == 0 {
            return;
        }
        if node.expanded || node.children.is_some() {
            node.expanded = !node.expanded;
            return;
        }
        let vref = node.variables_reference;
        let mut full = vec![0];
        full.extend(path);
        self.dbg_fetch_children(2, vref, full);
    }

    fn dbg_fetch_children(&self, tree: u8, vref: u32, path: Vec<usize>) {
        let Some(bridge) = self.dap.as_ref() else { return };
        let proxy = self.proxy.clone();
        let epoch = self.dbg.epoch;
        bridge.variables_then(vref, move |result| {
            let _ = proxy.send_event(UserEvent::DebugUi(DbgEvent::Children { tree, epoch, path, result }));
        });
    }

    fn dbg_select_frame(&mut self, i: usize) {
        let (Some(dap), Some(sess)) = (self.dap.as_ref(), self.debug.as_ref()) else { return };
        let Some(frame) = sess.stack_frames.get(i) else { return };
        dap.request_variables_for_frame(self.proxy.clone(), frame.id);
        let path = frame.source.as_ref().and_then(|s| s.path.clone());
        let line = frame.line.saturating_sub(1);
        if let Some(p) = path.filter(|p| Path::new(p).is_file()) {
            self.open_file(PathBuf::from(p));
            self.goto_line_col(line, 0);
        }
    }

    fn dbg_toggle_exception(&mut self, i: usize) {
        let adapter = self.dbg.exc_adapter.clone();
        let Some(filter) = self.dbg.exc_known.get(&adapter).and_then(|v| v.get(i)).map(|f| f.filter.clone()) else { return };
        let mut on = self.dbg.exc_chosen(&adapter);
        if let Some(p) = on.iter().position(|f| *f == filter) {
            on.remove(p);
        } else {
            on.push(filter);
        }
        self.dbg.exc_on.insert(adapter.clone(), on.clone());
        self.dbg_save();
        if let Some(b) = self.dap.as_ref().filter(|b| b.adapter_name() == adapter) {
            b.update_exception_filters(on);
        }
    }

    pub(crate) fn dbg_wheel(&mut self, delta: MouseScrollDelta) -> bool {
        let over = self.sidebar_visible
            && self.sidebar_view == SidebarView::Debug
            && match (self.mouse_pos, self.renderer.as_ref()) {
                (Some((mx, my)), Some(r)) => mx >= crate::renderer::ACTIVITY_W && mx < r.sidebar_w && my > crate::renderer::EDITOR_TOP - 30.0,
                _ => false,
            };
        if !over {
            return false;
        }
        let dy = match delta {
            MouseScrollDelta::LineDelta(_, dy) => -dy * 44.0,
            MouseScrollDelta::PixelDelta(p) => -p.y as f32,
        };
        let max = (self.dbg.content_h.get() - self.dbg.view_h.get()).max(0.0);
        self.dbg.scroll = (self.dbg.scroll + dy).clamp(0.0, max);
        self.request_redraw();
        true
    }

    fn dbg_pick_thread(&mut self) {
        let Some(b) = self.dap.as_ref() else { return };
        let proxy = self.proxy.clone();
        b.threads_then(move |r| {
            if let Ok(t) = r {
                let _ = proxy.send_event(UserEvent::DebugUi(DbgEvent::Threads(t.into_iter().map(|t| (t.id, t.name)).collect())));
            }
        });
    }

    // ---- answers

    pub(crate) fn dbg_event(&mut self, ev: DbgEvent) {
        match ev {
            DbgEvent::BpVerified { path, lines, result } => {
                match result {
                    Ok(bps) => {
                        for (i, l) in lines.iter().enumerate() {
                            let Some(b) = bps.get(i) else { continue };
                            let why = if b.verified { None } else { Some(b.message.clone().unwrap_or_else(|| "The debugger could not place this breakpoint".into())) };
                            self.dbg.verified.insert((path.clone(), *l), why);
                            if let Some(id) = b.id {
                                self.dbg.bp_ids.insert(id, (path.clone(), *l));
                            }
                        }
                    }
                    Err(e) => {
                        for l in &lines {
                            self.dbg.verified.insert((path.clone(), *l), Some(e.clone()));
                        }
                    }
                }
            }
            DbgEvent::BpChanged(b) => {
                if let Some(key) = b.id.and_then(|id| self.dbg.bp_ids.get(&id).cloned()) {
                    let why = if b.verified { None } else { Some(b.message.clone().unwrap_or_else(|| "Not placed yet".into())) };
                    self.dbg.verified.insert(key, why);
                }
            }
            DbgEvent::Watch { epoch, idx, result } => {
                if epoch != self.dbg.epoch {
                    return;
                }
                if let Some(w) = self.dbg.watches.get_mut(idx) {
                    match result {
                        Ok((value, vref, ty)) => {
                            let keep = w.node.as_ref().filter(|n| n.value == value && n.variables_reference == vref).map(|n| n.expanded).unwrap_or(false);
                            w.node = Some(VarNode { name: w.expr.clone(), value, var_type: ty, variables_reference: vref, expanded: false, children: None });
                            w.error = None;
                            if keep && vref > 0 {
                                self.dbg_fetch_children(1, vref, vec![idx]);
                            }
                        }
                        Err(e) => {
                            w.node = None;
                            let e = short_error(&e);
                            w.error = Some(if e.trim().is_empty() { "not available".into() } else { e });
                        }
                    }
                }
            }
            DbgEvent::Children { tree, epoch, path, result } => {
                let Ok(vars) = result else { return };
                let kids: Vec<VarNode> = vars.into_iter().map(VarNode::from).collect();
                let root = match tree {
                    1 if epoch == self.dbg.epoch => self.dbg.watches.get_mut(path[0]).and_then(|w| w.node.as_mut()),
                    2 => self.dbg.hover.as_mut().and_then(|h| h.node.as_mut()),
                    _ => None,
                };
                let Some(root) = root else { return };
                let node = if path.len() == 1 { Some(root) } else { root.children.as_mut().and_then(|c| crate::find_var_node_mut(c, &path[1..])) };
                if let Some(n) = node {
                    n.children = Some(kids);
                    n.expanded = true;
                }
            }
            DbgEvent::Hover { seq, line, col, expr, result } => {
                if seq != self.dbg.hover_seq || !self.debug.as_ref().is_some_and(|d| d.state == DebugState::Stopped) {
                    return;
                }
                self.dbg.hover = match result {
                    Ok((value, vref, ty)) => Some(DbgHover { group: self.dbg.hover_group, line, col, expr: expr.clone(), node: Some(VarNode { name: expr, value, var_type: ty, variables_reference: vref, expanded: false, children: None }) }),
                    Err(_) => None,
                };
                // Nothing the debugger can show (an undefined name, a
                // keyword): the problems there and the language server's
                // hover, as when not paused.
                if self.dbg.hover.is_none() {
                    self.send_hover_request_at_mouse();
                }
            }
            DbgEvent::SetVar { result } => match result {
                Ok(_) => {
                    if let (Some(b), Some(f)) = (self.dap.as_ref(), self.debug.as_ref().and_then(|s| s.frame_id)) {
                        b.request_variables_for_frame(self.proxy.clone(), f);
                    }
                }
                Err(e) => self.toast(ToastKind::Error, format!("Could not set the value: {}", short_error(&e))),
            },
            DbgEvent::Started => {
                if let Some(s) = self.debug.as_mut().filter(|s| s.state == DebugState::Launching) {
                    s.state = DebugState::Running;
                }
            }
            DbgEvent::Threads(t) => {
                self.dbg.threads = t;
                let items: Vec<String> = self.dbg.threads.iter().map(|(id, n)| format!("{n}  #{id}")).collect();
                if !items.is_empty() {
                    let cur = self.debug.as_ref().and_then(|d| d.thread_id).and_then(|id| self.dbg.threads.iter().find(|t| t.0 == id)).map(|(id, n)| format!("{n}  #{id}"));
                    self.open_pick(PickKind::Debug(1), "Switch to thread…", items, Vec::new(), cur);
                }
            }
            DbgEvent::PreLaunch { resolved, task, output, ok } => {
                self.debug_console.push(dap::ConsoleKind::Out, &output);
                if ok {
                    // Starting clears the console: keep the task's lines on top.
                    let kept = std::mem::take(&mut self.debug_console.lines);
                    self.start_debug_session(DebugTarget::Config(resolved));
                    let mut lines = kept;
                    lines.append(&mut self.debug_console.lines);
                    self.debug_console.lines = lines;
                } else {
                    self.debug_console.push(dap::ConsoleKind::Err, &format!("preLaunchTask “{task}” failed; not starting the debugger.\n"));
                    self.show_debug_console(false);
                    self.toast(ToastKind::Error, format!("preLaunchTask “{task}” failed"));
                }
            }
        }
        self.request_redraw();
    }

    /// The pick lists of this module.
    pub(crate) fn dbg_picked(&mut self, which: u8, idx: usize) {
        match which {
            0 => {
                let Some((pid, cmd)) = self.dbg.pick_pids.get(idx).cloned() else { return };
                self.dbg_attach(pid, &cmd);
            }
            _ => {
                let Some((id, _)) = self.dbg.threads.get(idx).cloned() else { return };
                if let (Some(b), Some(s)) = (self.dap.as_ref(), self.debug.as_mut()) {
                    s.thread_id = Some(id);
                    if s.state == DebugState::Stopped {
                        b.resolve_stopped_location(self.proxy.clone(), id);
                    }
                }
            }
        }
    }

    // ---- launch configurations

    /// What F5 starts when nothing runs: the configuration used last, else
    /// the first in `launch.json`; `None`: the detected default.
    pub(crate) fn dbg_f5(&mut self) -> bool {
        self.dbg_ensure_loaded();
        let configs = match launch::read(&self.workspace_root) {
            Ok(c) => c,
            Err(e) => {
                self.toast(ToastKind::Error, e);
                return false;
            }
        };
        let name = match self.dbg.last_config.as_deref() {
            Some("") => return false,
            Some(n) if configs.iter().any(|c| c.name == n) => n.to_string(),
            _ => match configs.first() {
                Some(c) => c.name.clone(),
                None => return false,
            },
        };
        self.dbg_start_config(&name);
        true
    }

    /// The open picker's configuration rows: `(items, details)`.
    pub(crate) fn dbg_config_pick_items(&mut self) -> (Vec<String>, Vec<String>) {
        let configs = launch::read(&self.workspace_root).unwrap_or_default();
        self.dbg.pick_configs = configs.iter().map(|c| c.name.clone()).collect();
        let items = configs.iter().map(|c| c.name.clone()).collect();
        let details = configs.iter().map(|c| format!("launch.json · {} · {}", c.request, c.kind.adapter())).collect();
        (items, details)
    }

    /// A detected target was picked: F5 goes back to the default.
    pub(crate) fn dbg_note_target_pick(&mut self) {
        self.dbg.last_config = Some(String::new());
        self.dbg_save();
    }

    /// Start `launch.json`'s configuration `name`.
    pub(crate) fn dbg_start_config(&mut self, name: &str) {
        let configs = match launch::read(&self.workspace_root) {
            Ok(c) => c,
            Err(e) => return self.toast(ToastKind::Error, e),
        };
        let Some(c) = configs.into_iter().find(|c| c.name == name) else {
            return self.toast(ToastKind::Error, format!("launch.json has no configuration “{name}”"));
        };
        self.dbg.last_config = Some(name.to_string());
        self.dbg_save();
        if c.needs_process() {
            self.dbg_attach_picker(Some(c));
            return;
        }
        self.dbg_launch_config(&c, None);
    }

    fn dbg_launch_config(&mut self, c: &launch::Config, pid: Option<u32>) {
        let active = self.active_path();
        let ctx = self.editor_ctx();
        let mut resolved = match launch::resolve(c, &launch::Vars { root: &self.workspace_root, file: active.as_deref(), pid, ctx: Some(&ctx) }) {
            Ok(r) => r,
            Err(e) => return self.toast(ToastKind::Error, e),
        };
        // Attaching to a Node process by id: ask it to open its inspector
        // (SIGUSR1, as VS Code does) and connect to that port.
        if resolved.kind == launch::Kind::Node && resolved.request == "attach" {
            if let Some(pid) = resolved.cfg.get("processId").and_then(|p| p.as_u64()) {
                let _ = std::process::Command::new("/bin/kill").args(["-USR1", &pid.to_string()]).status();
                if let Some(o) = resolved.cfg.as_object_mut() {
                    o.remove("processId");
                    o.entry("port").or_insert(serde_json::json!(9229));
                }
            }
        }
        let Some(task) = resolved.pre_launch_task.clone() else {
            self.start_debug_session(DebugTarget::Config(Box::new(resolved)));
            return;
        };
        // The task first; the session starts when it succeeds.
        let tasks = crate::tasks::detect(&self.workspace_root, active.as_deref());
        let Some(t) = tasks.into_iter().find(|t| t.label == task) else {
            self.debug_console.push(dap::ConsoleKind::Err, &format!("preLaunchTask “{task}” is not a task here (.vscode/tasks.json or a detected one)\n"));
            self.show_debug_console(false);
            return self.toast(ToastKind::Error, format!("No task “{task}” (preLaunchTask)"));
        };
        self.debug_console.clear();
        self.debug_console.push(dap::ConsoleKind::Input, &format!("{}\n", t.command));
        self.show_debug_console(false);
        self.toast(ToastKind::Info, format!("Running {task} before debugging…"));
        let proxy = self.proxy.clone();
        let resolved = Box::new(resolved);
        std::thread::spawn(move || {
            let out = std::process::Command::new("/bin/sh").arg("-c").arg(&t.command).current_dir(&t.cwd).stdin(std::process::Stdio::null()).output();
            let (output, ok) = match out {
                Ok(o) => (String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr), o.status.success()),
                Err(e) => (format!("{e}\n"), false),
            };
            let _ = proxy.send_event(UserEvent::DebugUi(DbgEvent::PreLaunch { resolved, task, output, ok }));
        });
    }

    /// The adapter for a configuration (`None`: it is being installed and
    /// the session starts afterwards).
    pub(crate) fn dbg_adapter_spec(&mut self, target: &DebugTarget) -> Option<dap::AdapterSpec> {
        let DebugTarget::Config(r) = target else { return None };
        match r.kind {
            // Attaching to `debugpy --listen HOST:PORT`: the program runs its
            // own adapter there.
            launch::Kind::Python if r.request == "attach" && r.cfg.get("connect").is_some() => {
                let c = &r.cfg["connect"];
                let host = c.get("host").and_then(|h| h.as_str()).filter(|h| !h.is_empty() && *h != "localhost").unwrap_or("127.0.0.1");
                let port = c.get("port").and_then(|p| p.as_u64().or_else(|| p.as_str().and_then(|s| s.parse().ok())))?;
                Some(dap::AdapterSpec::Connect { id: "debugpy".into(), addr: format!("{host}:{port}") })
            }
            launch::Kind::Python => match crate::tools::debugpy_python() {
                Some(py) => Some(dap::AdapterSpec::Stdio { id: "debugpy".into(), command: py.to_string_lossy().to_string(), args: vec!["-m".into(), "debugpy.adapter".into()] }),
                None => {
                    self.install_then_debug(target.clone(), "debugpy", || crate::tools::install_debugpy().map(|_| ()));
                    None
                }
            },
            launch::Kind::Node => match crate::tools::js_debug_server() {
                Some(server_js) => Some(dap::AdapterSpec::NodeServer { server_js }),
                None => {
                    self.install_then_debug(target.clone(), "the JavaScript debugger (vscode-js-debug)", || crate::tools::install_js_debug().map(|_| ()));
                    None
                }
            },
            launch::Kind::Lldb => match dap::DapBridge::lldb_spec() {
                Some(s) => Some(s),
                None => {
                    self.toast(ToastKind::Info, "No debug adapter found — install Xcode's command line tools (lldb-dap) or codelldb");
                    None
                }
            },
            launch::Kind::Go => match crate::tools::dlv() {
                Some(dlv) => {
                    let cwd = r.cfg.get("cwd").and_then(|c| c.as_str()).map(PathBuf::from);
                    Some(dap::AdapterSpec::TcpServer { id: "go".into(), command: dlv.to_string_lossy().to_string(), args: vec!["dap".into(), "--listen".into(), "127.0.0.1:{port}".into()], cwd })
                }
                None => {
                    self.install_then_debug(target.clone(), "the Go debugger (Delve)", || crate::tools::install_dlv().map(|_| ()));
                    None
                }
            },
            launch::Kind::Dart => match crate::tools::dart_tool("dart") {
                Some(bin) => Some(dap::AdapterSpec::Stdio { id: "dart".into(), command: bin.to_string_lossy().to_string(), args: vec!["debug_adapter".into()] }),
                None => {
                    self.toast(ToastKind::Error, "dart not found — install the Dart SDK");
                    None
                }
            },
        }
    }

    /// Test seam: under `dbg:dryrun` (or `IDE2_DEBUG_DRYRUN=1`) a launch that would start lldb or
    /// Delve (they bring up a macOS password prompt) is only recorded.
    pub(crate) fn dbg_dry_run(&mut self, target: &DebugTarget) -> bool {
        if !self.dbg.dry_run && std::env::var_os("IDE2_DEBUG_DRYRUN").is_none() {
            return false;
        }
        let what = match target {
            DebugTarget::Native { program } => format!("lldb program={}", program.display()),
            DebugTarget::Go { package, .. } => format!("dlv package={}", package.display()),
            DebugTarget::Config(r) if matches!(r.kind, launch::Kind::Lldb | launch::Kind::Go) => format!("{} {} {}", r.kind.adapter(), r.request, r.cfg),
            _ => return false,
        };
        eprintln!("WOULD-LAUNCH {what}");
        self.dbg.launch_log.push(what);
        true
    }

    /// F5 on a Rust project: build first (`cargo build`), then debug the
    /// binary it wrote — not whatever an older build left in `target/`.
    pub(crate) fn dbg_rust_target(&self) -> Option<DebugTarget> {
        let root = &self.workspace_root;
        let active = self.active_path();
        let dir = crate::tasks::find_up(root, active.as_deref(), "Cargo.toml")?;
        let ws = cargo_workspace(&dir);
        let target_dir = std::env::var_os("CARGO_TARGET_DIR").map(PathBuf::from).unwrap_or_else(|| ws.join("target")).join("debug");
        let name = cargo_bin_name(&dir);
        let command = match &name {
            Some(n) => format!("cargo build --bin {}", crate::tools::shell_quote(n)),
            None => "cargo build".to_string(),
        };
        Some(DebugTarget::NativeBuild { label: "cargo build".into(), command, cwd: dir, program: name.map(|n| target_dir.join(n)), search: target_dir })
    }

    /// "Debug: Add Configuration…": write a starter `launch.json` for the
    /// project (or open the one there).
    pub(crate) fn dbg_add_configuration(&mut self) {
        let p = launch::path(&self.workspace_root);
        if !p.exists() {
            let text = launch::starter(&self.workspace_root, self.active_path().as_deref());
            if let Some(d) = p.parent() {
                let _ = std::fs::create_dir_all(d);
            }
            if let Err(e) = std::fs::write(&p, text) {
                return self.toast(ToastKind::Error, format!("Could not write {}: {e}", p.display()));
            }
            self.toast(ToastKind::Info, "Created .vscode/launch.json");
        }
        self.open_file(p);
    }

    /// "Attach to Process…": the Node and Python processes running.
    pub(crate) fn dbg_attach_picker(&mut self, config: Option<launch::Config>) {
        let procs = launch::processes();
        let procs: Vec<(u32, String)> = match config.as_ref().map(|c| c.kind) {
            Some(k) => procs.into_iter().filter(|(_, c)| launch::kind_of_process(c) == k).collect(),
            None => procs,
        };
        if procs.is_empty() {
            return self.toast(ToastKind::Info, "No Node or Python process is running");
        }
        let items: Vec<String> = procs.iter().map(|(pid, cmd)| format!("{pid}  {}", one_line(cmd, 90))).collect();
        let details: Vec<String> = procs.iter().map(|(_, c)| if launch::kind_of_process(c) == launch::Kind::Python { "Python".to_string() } else { "Node".to_string() }).collect();
        self.dbg.pick_pids = procs;
        self.dbg.pending_attach = config;
        self.open_pick(PickKind::Debug(0), "Attach to process…", items, details, None);
    }

    fn dbg_attach(&mut self, pid: u32, cmd: &str) {
        if let Some(c) = self.dbg.pending_attach.take() {
            return self.dbg_launch_config(&c, Some(pid));
        }
        let kind = launch::kind_of_process(cmd);
        let raw = match kind {
            launch::Kind::Python => match launch::debugpy_listen_port(cmd) {
                Some(port) => serde_json::json!({ "type": "debugpy", "request": "attach", "name": format!("Attach to {pid}"), "connect": { "host": "127.0.0.1", "port": port } }),
                // Without `--listen` debugpy injects itself through lldb,
                // which macOS guards with a password prompt.
                None => serde_json::json!({ "type": "debugpy", "request": "attach", "name": format!("Attach to {pid}"), "processId": pid }),
            },
            _ => serde_json::json!({ "type": "node", "request": "attach", "name": format!("Attach to {pid}"), "processId": pid }),
        };
        let c = launch::Config { name: format!("Attach to {pid}"), kind, request: "attach".into(), raw };
        self.dbg_launch_config(&c, Some(pid));
    }

    // ---- tests

    /// Script hooks: `dbg:…` (see `qa/debug/README.md`).
    pub(crate) fn dbg_hook(&mut self, rest: &str) {
        let (verb, arg) = rest.split_once(':').unwrap_or((rest, ""));
        let line_of = |s: &str| s.trim().parse::<u32>().ok().map(|l| l.saturating_sub(1));
        let path = self.active_file().path.clone();
        match verb {
            "dryrun" => self.dbg.dry_run = arg != "off",
            // `dbg:cond:LINE:EXPR`, `dbg:hit:LINE:N`, `dbg:log:LINE:MSG` on the active file.
            "cond" | "hit" | "log" => {
                let (l, text) = arg.split_once(':').unwrap_or((arg, ""));
                if let Some(l) = line_of(l) {
                    let kind = match verb {
                        "cond" => 0,
                        "hit" => 1,
                        _ => 2,
                    };
                    self.dbg_edit_bp(&path, l, Some(kind));
                    if let Some(e) = self.dbg.edit.as_mut() {
                        e.text = text.to_string();
                        e.field = FieldState::at_end(text);
                    }
                    self.dbg_commit_edit();
                }
            }
            "edit" => {
                if let Some(l) = line_of(arg) {
                    self.dbg_edit_bp(&path, l, None);
                }
            }
            "add" => {
                if let Some(l) = line_of(arg) {
                    self.dbg_set_bp(&path, l, Bp::default());
                }
            }
            "disable" | "enable" => {
                if let Some(l) = line_of(arg) {
                    self.dbg_set_enabled(&path, l, verb == "enable");
                }
            }
            "remove" => {
                if let Some(l) = line_of(arg) {
                    self.dbg_remove_bp(&path, l);
                }
            }
            "gutter" => {
                // `dbg:gutter:LINE`: right-click the gutter at that line.
                if let Some(l) = line_of(arg) {
                    let top = self.active_file().editor.viewport.top_line;
                    let y = self.renderer.as_ref().map_or(crate::renderer::EDITOR_TOP, |r| r.ed_top()) + (l.saturating_sub(top) as f32 + 0.5) * crate::renderer::line_height();
                    let x = self.renderer.as_ref().map(|r| r.ed().0 + 20.0).unwrap_or(0.0);
                    self.mouse_pos = Some((x, y));
                    let ok = self.dbg_gutter_menu(x, y);
                    eprintln!("SCRIPT   gutter menu at {x:.0},{y:.0}: {ok}");
                }
            }
            "menu" => {
                // `dbg:menu:LABEL`: pick an entry of the open menu.
                let pick = self.ctx_menu.as_ref().and_then(|m| m.items.iter().find(|i| i.label() == arg).copied());
                match pick {
                    Some(CtxAction::Dbg(a)) => self.dbg_ctx_action(a),
                    Some(other) => eprintln!("SCRIPT ! not a debugger entry: {other:?}"),
                    None => eprintln!("SCRIPT ! no menu entry {arg:?}: {:?}", self.ctx_menu.as_ref().map(|m| m.items.iter().map(|i| i.label()).collect::<Vec<_>>())),
                }
            }
            "watch" => self.dbg_add_watch(arg.to_string()),
            "unwatch" => {
                if let Ok(i) = arg.parse::<usize>() {
                    if i < self.dbg.watches.len() {
                        self.dbg.watches.remove(i);
                        self.dbg_save();
                    }
                }
            }
            "runto" => {
                let l = line_of(arg);
                self.dbg_run_to_cursor(l.map(|l| (path.clone(), l)));
            }
            "hover" | "hoverpane" => {
                // `dbg:hover:LINE:COL` (1-based): rest the pointer there;
                // `dbg:hoverpane:G:LINE:COL` in pane G (focused or not).
                let (g, arg) = match (verb, arg.split_once(':')) {
                    ("hoverpane", Some((g, rest))) => (g.parse::<usize>().ok(), rest),
                    _ => (None, arg),
                };
                let g = g.unwrap_or_else(|| self.focused_group());
                let idx = if g == self.focused_group() { Some(self.active_idx) } else { self.group_active_idx(g) };
                let (l, c) = arg.split_once(':').unwrap_or((arg, "1"));
                if let (Some(idx), Some(l), Ok(c)) = (idx, line_of(l), c.parse::<u32>()) {
                    let top = self.files[idx].editor.viewport.top_line;
                    let sub = self.files[idx].scroll.draw_sub_px();
                    // The x of column `c`: walk right until the editor maps there.
                    let mut found = None;
                    let mut y = crate::renderer::EDITOR_TOP;
                    if let Some(r) = self.renderer.as_mut() {
                        let f = &self.files[idx];
                        r.with_pane(g, sub, |r| {
                            y = r.ed_top() + (l.saturating_sub(top) as f32 + 0.5) * crate::renderer::line_height();
                            let (x0, x1) = r.ed();
                            let mut x = x0 + r.gutter_w();
                            while x < x1 {
                                if r.pixel_to_buffer_pos(&f.editor, &f.inlays, x, y).is_some_and(|(_, col)| col + 1 >= c) {
                                    found = Some(x + 3.0);
                                    break;
                                }
                                x += 2.0;
                            }
                        });
                    }
                    if let Some(x) = found {
                        self.mouse_pos = Some((x, y));
                        eprintln!("SCRIPT   hover at {x:.0},{y:.0}");
                    }
                    self.dbg_hover_at_mouse();
                }
            }
            "exc" => {
                let i = self.dbg.exc_known.get(&self.dbg.exc_adapter).and_then(|v| v.iter().position(|f| f.filter == arg));
                match i {
                    Some(i) => self.dbg_toggle_exception(i),
                    None => eprintln!("SCRIPT ! no exception filter {arg:?}"),
                }
            }
            "config" => self.dbg_start_config(arg),
            "pickpid" => {
                // `dbg:pickpid:PID`: pick that process in the open attach
                // picker — only that one (a test must never attach to
                // anything it did not start).
                let i = arg.trim().parse::<u32>().ok().and_then(|pid| self.dbg.pick_pids.iter().position(|p| p.0 == pid));
                match (i, self.palette.is_some()) {
                    (Some(i), true) => {
                        self.palette = None;
                        self.dbg_picked(0, i);
                    }
                    _ => eprintln!("SCRIPT ! process {arg:?} is not in the attach picker"),
                }
            }
            "attach" => {
                // `dbg:attach:PID`: as if picked in Attach to Process….
                if let Ok(pid) = arg.parse::<u32>() {
                    let cmd = launch::processes().into_iter().find(|p| p.0 == pid).map(|p| p.1).unwrap_or_else(|| "node".into());
                    self.dbg_attach(pid, &cmd);
                }
            }
            "setvar" => {
                // `dbg:setvar:NAME:VALUE` (a top-level variable).
                let (name, value) = arg.split_once(':').unwrap_or((arg, ""));
                let i = self.debug.as_ref().and_then(|s| dap::flatten_var_tree(&s.variables).iter().position(|t| t.1 == 0 && t.2.name == name));
                match i {
                    Some(i) => self.dbg_set_value(i as u32, value.to_string()),
                    None => eprintln!("SCRIPT ! no variable {name:?}"),
                }
            }
            "copyvar" => {
                let i = self.debug.as_ref().and_then(|s| dap::flatten_var_tree(&s.variables).iter().position(|t| t.1 == 0 && t.2.name == arg));
                if let Some(i) = i {
                    self.dbg.ctx = Some(CtxTarget::Var(i as u32));
                    self.dbg_ctx_action(DbgAct::CopyValue);
                }
            }
            "expand" => {
                // `dbg:expand:watch:N` / `dbg:expand:var:N` / `dbg:expand:hover:N` (flat rows).
                let (what, n) = arg.split_once(':').unwrap_or((arg, "0"));
                let n: u32 = n.parse().unwrap_or(0);
                match what {
                    "watch" => self.dbg_toggle_watch(n),
                    "var" => self.dbg_toggle_var(n),
                    _ => self.dbg_toggle_hover(n as usize),
                }
            }
            "type" => {
                // Type into the open inline field and press Enter.
                if let Some(e) = self.dbg.edit.as_mut() {
                    e.text = arg.to_string();
                    e.field = FieldState::at_end(arg);
                }
                self.dbg_commit_edit();
            }
            "scroll" => self.dbg.scroll = arg.parse().unwrap_or(0.0),
            "rclick" => {
                // `dbg:rclick:ZONE`: right-click the middle of a click zone.
                let z = self.renderer.as_ref().and_then(|r| r.debug_zones().into_iter().rev().find(|z| z.4.contains(arg)));
                match z {
                    Some((x, y, w, h, _)) => {
                        self.mouse_pos = Some((x + w * 0.5, y + h * 0.5));
                        self.open_context_menu(x + w * 0.5, y + h * 0.5);
                    }
                    None => eprintln!("SCRIPT ! no zone {arg:?}"),
                }
            }
            "point" => {
                // `dbg:point:ZONE`: rest the pointer on a click zone (row buttons show on hover).
                let z = self.renderer.as_ref().and_then(|r| r.debug_zones().into_iter().rev().find(|z| z.4.contains(arg)));
                match z {
                    Some((x, y, w, h, _)) => self.mouse_pos = Some((x + w * 0.5, y + h * 0.5)),
                    None => eprintln!("SCRIPT ! no zone {arg:?}"),
                }
            }
            _ => eprintln!("SCRIPT ! unknown dbg hook {rest:?}"),
        }
        self.request_redraw();
    }

    /// `dump` lines.
    pub(crate) fn dbg_state_lines(&self) -> Vec<String> {
        let rel = |p: &Path| p.strip_prefix(&self.workspace_root).unwrap_or(p).display().to_string();
        let bps: Vec<String> = self
            .dbg
            .bp_rows()
            .iter()
            .map(|(p, l, b)| {
                let mut s = format!("{}:{}", rel(p), l + 1);
                if let Some(c) = &b.opts.condition {
                    s.push_str(&format!(" if({c})"));
                }
                if let Some(h) = &b.opts.hit {
                    s.push_str(&format!(" hit({h})"));
                }
                if let Some(m) = &b.opts.log {
                    s.push_str(&format!(" log({m})"));
                }
                if !b.enabled {
                    s.push_str(" off");
                }
                match self.dbg.verified.get(&(p.to_path_buf(), *l)) {
                    Some(None) => s.push_str(" ✓"),
                    Some(Some(_)) => s.push_str(" ✗"),
                    None => {}
                }
                s.push_str(&format!(" [{:?}]", self.dbg.glyph(p, *l)));
                s
            })
            .collect();
        let watches: Vec<String> = self.dbg.watches.iter().map(|w| format!("{}={}", w.expr, w.node.as_ref().map(|n| n.value.clone()).or_else(|| w.error.clone().map(|e| format!("!{e}"))).unwrap_or_else(|| "?".into()))).collect();
        let watch_rows: Vec<String> = self.dbg.watch_rows().iter().filter(|r| r.1 > 0).map(|r| format!("{}{}={}", "  ".repeat(r.1), r.3, r.4)).collect();
        let hover = self.dbg.hover.as_ref().map(|h| format!("{}{}@{}:{}={} ({})", if h.group == self.focused_group() { String::new() } else { format!("pane{}:", h.group) }, h.expr, h.line + 1, h.col + 1, h.node.as_ref().map(|n| n.value.as_str()).unwrap_or(""), h.node.as_ref().and_then(|n| n.var_type.as_deref()).unwrap_or("-")));
        let hover_rows: Vec<String> = self.dbg.hover_rows().iter().skip(1).map(|(d, _, n)| format!("{}{}={}", "  ".repeat(*d), n.name, n.value)).collect();
        let exc: Vec<String> = self.dbg.exc_rows().iter().map(|(f, on)| format!("{}{}", if *on { "+" } else { "-" }, f.filter)).collect();
        let edit = self.dbg.edit.as_ref().map(|e| format!("{:?} kind={} text={:?}", e.target, e.kind, e.text));
        let menu = self.ctx_menu.as_ref().map(|m| m.items.iter().map(|i| i.label()).filter(|l| !l.is_empty()).collect::<Vec<_>>());
        let frames = self.debug.as_ref().map(|d| d.stack_frames.len()).unwrap_or(0);
        vec![
            format!("STATE dbg bps={bps:?} all_disabled={}", self.dbg.all_disabled),
            format!("STATE dbg watches={watches:?} rows={watch_rows:?}"),
            format!("STATE dbg hover={hover:?} rows={hover_rows:?}"),
            format!("STATE dbg exceptions={exc:?} adapter={:?} frames={frames} thread={:?}", self.dbg.exc_adapter, self.debug.as_ref().and_then(|d| d.thread_id)),
            format!("STATE dbg edit={edit:?} menu={menu:?} last_config={:?} pick_configs={:?}", self.dbg.last_config, self.dbg.pick_configs),
            format!("STATE dbg launches={:?} target={:?} copied={:?} pick_pids={:?}", self.dbg.launch_log, self.debug_target.as_ref().map(|t| t.label()), self.dbg.last_copy, self.dbg.pick_pids.iter().map(|p| format!("{} {}", p.0, p.1.chars().take(40).collect::<String>())).collect::<Vec<_>>()),
        ]
    }
}

fn short_error(e: &str) -> String {
    let e = e.strip_prefix("DAP error (evaluate): ").or_else(|| e.strip_prefix("DAP error (setVariable): ")).unwrap_or(e);
    one_line(e.lines().last().unwrap_or(e), 120)
}

fn one_line(s: &str, max: usize) -> String {
    let s = s.replace('\n', " ");
    if s.chars().count() <= max {
        s
    } else {
        let mut t: String = s.chars().take(max.saturating_sub(1)).collect();
        t.push('…');
        t
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn moved(old: &str, new: &str, lines: &[u32]) -> Vec<u32> {
        shift_lines(lines, &Rope::from_str(old), &Rope::from_str(new)).into_iter().map(|(_, b)| b).collect()
    }

    #[test]
    fn breakpoints_follow_edits() {
        let old = "a\nb\nc\nd\n";
        // Typing inside a line keeps it.
        assert_eq!(moved(old, "a\nbX\nc\nd\n", &[1, 2]), vec![1, 2]);
        // A line inserted above moves it down.
        assert_eq!(moved(old, "a\nnew\nb\nc\nd\n", &[1, 2]), vec![2, 3]);
        // Enter at the start of the breakpoint's line moves it with the text.
        assert_eq!(moved(old, "a\n\nb\nc\nd\n", &[1]), vec![2]);
        // Enter at the end of its line leaves it.
        assert_eq!(moved(old, "a\nb\n\nc\nd\n", &[1]), vec![1]);
        // Joining it to the line above moves it up.
        assert_eq!(moved(old, "a\nbc\nd\n", &[2]), vec![1]);
        // Deleting the line above.
        assert_eq!(moved(old, "a\nc\nd\n", &[2, 3]), vec![1, 2]);
        // Deleting its own line drops it where the deletion closed.
        assert_eq!(moved(old, "a\nc\nd\n", &[1]), vec![1]);
        // Before the edit: untouched.
        assert_eq!(moved(old, "a\nb\nc\nd\nmore\n", &[0, 3]), vec![0, 3]);
    }

    #[test]
    fn expression_under_the_pointer() {
        let t = "    total = inv.lines[0].price + self.rate";
        assert_eq!(expression_at(t, 5).map(|e| e.2), Some("total".into()));
        assert_eq!(expression_at(t, 17).map(|e| e.2), Some("inv.lines".into()));
        assert_eq!(expression_at(t, 13).map(|e| e.2), Some("inv".into()));
        assert_eq!(expression_at(t, 38).map(|e| e.2), Some("self.rate".into()));
        assert_eq!(expression_at(t, 3), None);
        assert_eq!(expression_at("for x in y:", 1), None);
        assert_eq!(expression_at("x = 42", 5), None);
    }

    #[test]
    fn glyphs_and_exception_defaults() {
        let mut ui = DebugUi::default();
        let p = PathBuf::from("/w/a.py");
        ui.bps.entry(p.clone()).or_default().insert(1, Bp::default());
        ui.bps.entry(p.clone()).or_default().insert(2, Bp { opts: BpOpts { condition: Some("x > 1".into()), ..Default::default() }, enabled: true });
        ui.bps.entry(p.clone()).or_default().insert(3, Bp { opts: BpOpts { log: Some("x={x}".into()), ..Default::default() }, enabled: true });
        ui.bps.entry(p.clone()).or_default().insert(4, Bp { opts: BpOpts::default(), enabled: false });
        ui.verified.insert((p.clone(), 1), Some("no code".into()));
        assert_eq!([1, 2, 3, 4].map(|l| ui.glyph(&p, l)), [BpGlyph::Unverified, BpGlyph::Conditional, BpGlyph::Log, BpGlyph::Disabled]);
        ui.exc_known.insert("debugpy".into(), vec![
            ExceptionBreakpointsFilter { filter: "raised".into(), label: "Raised".into(), description: None, default: Some(false) },
            ExceptionBreakpointsFilter { filter: "uncaught".into(), label: "Uncaught".into(), description: None, default: Some(true) },
        ]);
        assert_eq!(ui.exc_chosen("debugpy"), vec!["uncaught".to_string()]);
        ui.exc_on.insert("debugpy".into(), vec![]);
        assert!(ui.exc_chosen("debugpy").is_empty());
    }

    #[test]
    fn cargo_names() {
        let d = std::env::temp_dir().join(format!("ide2-cargo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("src")).unwrap();
        std::fs::write(d.join("Cargo.toml"), "[package]\nname = \"hello-app\"\nversion = \"0.1.0\"\n").unwrap();
        assert_eq!(cargo_bin_name(&d), None);
        std::fs::write(d.join("src/main.rs"), "fn main() {}").unwrap();
        assert_eq!(cargo_bin_name(&d).as_deref(), Some("hello-app"));
        std::fs::write(d.join("Cargo.toml"), "[package]\nname = \"x\"\n[[bin]]\nname = \"tool\"\npath = \"src/main.rs\"\n").unwrap();
        assert_eq!(cargo_bin_name(&d).as_deref(), Some("tool"));
        let _ = std::fs::remove_dir_all(&d);
    }
}
