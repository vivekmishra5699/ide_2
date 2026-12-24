//! Running tests from the editor.
//!
//! * **Gutter**: a play mark beside every test, suite and entry point the
//!   tree-sitter queries find (`runnables.rs`), in its own slot left of the
//!   breakpoints. Click runs that one test in the "Tests" terminal tab with
//!   the runner's own command (`npx vitest run f -t …`, `python -m pytest
//!   f::C::t`, `cargo test -p c path -- --exact`, `go test -run '^T$' ./p`);
//!   right-click: Run / Debug / Run with Coverage. After a run the mark
//!   shows passed / failed / skipped.
//! * **Results**: the runner's machine output (`test_report.rs`) is read
//!   when the run ends; a failed assertion's message sits at its line
//!   (`line_notes.rs`) and in the Problems list until the next run.
//! * **Test Explorer** (side bar, beaker icon): every test file of the
//!   project, scanned off the UI thread and kept current through the file
//!   watcher; state, durations, a filter, "failed only", Run All / Run
//!   Failed / Stop, a click jumps to the test, the selected test's output.
//! * **Coverage**: Run with Coverage (node, vitest / jest / bun, pytest
//!   with coverage.py, go), or Load Coverage File… (lcov, coverage.json,
//!   Cobertura, Go profiles): covered / uncovered lines tinted on the
//!   profiler's gutter strip, per-file percentages in the explorer.
//!
//! Nothing here runs while the window is idle: detection is a worker that
//! wakes on a file change, a run is polled only while it runs.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crossbeam_channel::Sender;
use winit::event_loop::EventLoopProxy;

use crate::coverage::Coverage;
use crate::field::{FieldEvent, FieldState};
use crate::line_notes::{LineNote, NoteKind, NoteSource};
use crate::runnables::{self as rn, Framework, RKind, Runnable, Selection, TLang};
use crate::test_report::{Outcome, TState};
use crate::tools::shell_quote;
use crate::{App, CtxAction, CtxMenu, SidebarView, ToastKind, UserEvent};

/// The terminal tab runs go to (each run replaces the last).
const TERM_LABEL: &str = "Tests";
/// More files than this in one runner: the runner finds them itself.
const MAX_FILE_ARGS: usize = 40;
const SCAN_MAX_FILES: usize = 5000;

// ------------------------------------------------------------ events

#[derive(Debug, Clone)]
pub enum TestEvent {
    /// A file's runnables (for buffer `stamp`).
    Detected { path: PathBuf, stamp: u64, found: Option<Detected> },
    /// The project's test files.
    Scanned { files: Vec<(PathBuf, Detected)>, ms: u64 },
    /// A run's reports were read.
    Finished { id: u64, results: Vec<Result<Vec<Outcome>, String>>, coverage: Option<Result<Coverage, String>> },
    /// A coverage file was read.
    CoverageLoaded(Result<Coverage, String>),
    /// A Rust test binary was built for debugging (`cargo test --no-run`).
    RustBuilt { cfg: serde_json::Value, program: Result<PathBuf, String> },
}

#[derive(Clone, Debug)]
pub struct Detected {
    pub lang: TLang,
    pub framework: Framework,
    pub runnables: Vec<Runnable>,
}

enum Job {
    /// A rope snapshot (a clone is O(1)): the text is made off the UI thread.
    /// `tree`: the editor's parse of `text`, when it had one (large files).
    Detect { root: PathBuf, path: PathBuf, stamp: u64, text: ide_buffer::ropey::Rope, tree: Option<tree_sitter::Tree> },
    Scan { root: PathBuf, candidates: Vec<PathBuf> },
}

fn detect_text(root: &Path, path: &Path, text: &str) -> Option<Detected> {
    detect_text_in(root, path, text, None)
}

fn detect_text_in(root: &Path, path: &Path, text: &str, tree: Option<tree_sitter::Tree>) -> Option<Detected> {
    let lang = rn::lang_of(path)?;
    let mut runnables = rn::detect_in(lang, text, tree);
    if lang == TLang::Go && !path.to_string_lossy().ends_with("_test.go") {
        // `go test` runs the tests of `_test.go` files only.
        runnables.retain(|r| r.kind == rn::RKind::Main);
    }
    let framework = rn::framework_for(root, path, text, lang, None, &runnables);
    Some(Detected { lang, framework, runnables })
}

fn worker(rx: crossbeam_channel::Receiver<Job>, proxy: EventLoopProxy<UserEvent>) {
    while let Ok(job) = rx.recv() {
        match job {
            Job::Detect { root, path, stamp, text, tree } => {
                let found = detect_text_in(&root, &path, &text.to_string(), tree);
                let _ = proxy.send_event(UserEvent::Tests(TestEvent::Detected { path, stamp, found }));
            }
            Job::Scan { root, candidates } => {
                let t0 = Instant::now();
                let mut files = Vec::new();
                for p in candidates.into_iter().take(SCAN_MAX_FILES) {
                    let Ok(text) = std::fs::read_to_string(&p) else { continue };
                    // Rust: only files that declare tests.
                    if p.extension().is_some_and(|e| e == "rs") && !text.contains("test]") && !text.contains("::test") && !text.contains("fn main") {
                        continue;
                    }
                    if let Some(d) = detect_text(&root, &p, &text) {
                        if d.runnables.iter().any(|r| r.is_test_like()) {
                            files.push((p, d));
                        }
                    }
                }
                let ms = t0.elapsed().as_millis() as u64;
                let _ = proxy.send_event(UserEvent::Tests(TestEvent::Scanned { files, ms }));
            }
        }
    }
}

// ------------------------------------------------------------ state

#[derive(Clone, Debug)]
pub struct FileTests {
    /// Buffer stamp it was found in (0: read from disk).
    pub stamp: u64,
    pub lang: TLang,
    pub framework: Framework,
    pub runnables: Vec<Runnable>,
}

#[derive(Clone, Debug)]
pub struct TResult {
    pub state: TState,
    pub ms: Option<f64>,
    pub message: Option<String>,
    pub at: Option<(PathBuf, u32)>,
    pub detail: String,
    /// Several outcomes (parametrised cases) folded in.
    pub cases: u32,
}

/// What a gutter mark / explorer row shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MarkState {
    Idle,
    Running,
    Passed,
    Failed,
    Skipped,
}

impl MarkState {
    pub fn label(self) -> &'static str {
        match self {
            MarkState::Idle => "idle",
            MarkState::Running => "running",
            MarkState::Passed => "passed",
            MarkState::Failed => "failed",
            MarkState::Skipped => "skipped",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct GutterMark {
    pub line: u32,
    pub kind: RKind,
    pub state: MarkState,
}

/// What to run.
#[derive(Clone, Debug)]
pub struct RunSpec {
    pub groups: Vec<(Framework, Vec<Selection>)>,
    pub coverage: bool,
    pub label: String,
}

pub struct ActiveRun {
    pub id: u64,
    pub term: u32,
    pub label: String,
    pub line: String,
    pub cmds: Vec<(rn::Command, Framework, Vec<Selection>)>,
    pub coverage: bool,
    pub started: Instant,
    typed_at: Instant,
    next_check: Instant,
    seen_running: bool,
    idle_polls: u8,
    /// Shell integration said the command started / ended (exit status).
    exec_mark: bool,
    done_mark: Option<Option<i32>>,
    /// Stop was asked for.
    stopped: bool,
}

/// Click targets (`OverlayHit::Tests`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TestHit {
    /// The run mark on a (0-based) line of `files[.1]` (a pane's file).
    Gutter(u32, u32),
    /// Explorer row `i`; its fold chevron; its inline run / debug buttons.
    Row(u32),
    Fold(u32),
    RowRun(u32),
    RowDebug(u32),
    /// A coverage row (`i`-th file).
    CovRow(u32),
    RunAll,
    RunFailed,
    Stop,
    Filter,
    FailedOnly,
    CollapseAll,
    ToggleCoverage,
    /// The status bar summary.
    Chip,
    CloseOutput,
}

/// The right-click menu on a run mark.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TestAct {
    Run,
    Debug,
    Coverage,
    RunFile,
    Watch,
}

impl TestAct {
    pub fn label(self) -> &'static str {
        match self {
            TestAct::Run => "Run Test",
            TestAct::Debug => "Debug Test",
            TestAct::Coverage => "Run with Coverage",
            TestAct::RunFile => "Run Tests in File",
            TestAct::Watch => "Watch Tests in File",
        }
    }

    /// The keys shown in the menu: what the keymap runs the command with
    /// (a rebinding in keybindings.json shows here too).
    pub fn shortcut(self) -> Option<&'static str> {
        use crate::commands::Command as C;
        let c = match self {
            TestAct::Run => C::RunTestAtCursor,
            TestAct::Debug => C::DebugTestAtCursor,
            TestAct::RunFile => C::RunTestsInFile,
            TestAct::Coverage => C::RunTestAtCursorWithCoverage,
            TestAct::Watch => C::ToggleTestWatch,
        };
        crate::keymap::shortcut_static(c)
    }
}

/// One explorer row.
#[derive(Clone, Debug)]
pub struct ExRow {
    pub depth: u8,
    /// 0 project, 1 file, 2 suite, 3 test / entry.
    pub level: u8,
    pub label: String,
    /// Fainter, right-aligned: a duration, a count, a percentage.
    pub detail: String,
    pub state: MarkState,
    pub path: PathBuf,
    pub id: Option<String>,
    pub line: u32,
    pub open: bool,
    pub has_kids: bool,
    pub kind: RKind,
}

#[derive(Default)]
pub struct Explorer {
    pub filter: String,
    pub field: FieldState,
    pub focused: bool,
    pub failed_only: bool,
    /// Collapsed rows, by key (`path` or `path#id`).
    pub collapsed: HashSet<String>,
    pub selected: Option<usize>,
    pub scroll: usize,
    pub rows: Vec<ExRow>,
    rows_gen: u64,
    /// Coverage rows: (relative path, percent, covered, total, path).
    pub cov_rows: Vec<(String, f64, usize, usize, PathBuf)>,
    /// Rows the view shows at once (set by the renderer).
    pub view_rows: std::cell::Cell<usize>,
}

/// The status bar summary.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Chip {
    pub passed: usize,
    pub failed: usize,
    pub skipped: usize,
    pub running: bool,
}

/// What the renderer reads (`test_view.rs`): one entry per file shown in
/// a pane (the focused pane's first).
#[derive(Default)]
pub struct TestView {
    pub panes: Vec<PaneView>,
    pub show_marks: bool,
}

impl TestView {
    pub fn for_path(&self, p: &Path) -> Option<&PaneView> {
        self.panes.iter().find(|v| v.path == p)
    }
}

#[derive(Default)]
pub struct PaneView {
    pub path: PathBuf,
    /// The file's marks, by line.
    pub marks: Vec<GutterMark>,
    /// Its coverage: (0-based line, hits), by line.
    pub cov: Vec<(u32, u64)>,
}

#[derive(Default)]
pub struct Tests {
    worker: Option<Sender<Job>>,
    pub files: HashMap<PathBuf, FileTests>,
    asked: HashMap<PathBuf, u64>,
    pub results: HashMap<PathBuf, HashMap<String, TResult>>,
    pub run: Option<ActiveRun>,
    pub last: Option<RunSpec>,
    /// Waiting for Save All.
    pending: Option<RunSpec>,
    seq: u64,
    generation: u64,
    view_stamp: (Vec<(PathBuf, u64)>, u64),
    pub view: TestView,
    pub ex: Explorer,
    pub scanned: bool,
    scanning: bool,
    scan_due: Option<Instant>,
    /// Run All waits for the scan.
    run_all_after_scan: bool,
    pub coverage: Option<Coverage>,
    pub coverage_on: bool,
    /// Said once: coverage is drawn over the profiler's heat strip.
    cov_over_heat_told: bool,
    /// The run mark a menu is about.
    ctx: Option<(PathBuf, u32)>,
    /// Watch mode: this file's tests run again when it is saved.
    pub watch: Option<PathBuf>,
    pub chip: Option<Chip>,
    /// Files with notes / diagnostics from the last run.
    noted: HashSet<PathBuf>,
    /// Load Coverage File…'s list.
    cov_pick: Vec<PathBuf>,
    /// Run Task…'s recently run tasks, for this folder (`tasks_ui.rs`;
    /// loaded on first use).
    pub task_hist: Option<Vec<crate::tasks_ui::HistEntry>>,
    /// For `dump`.
    pub log: Vec<String>,
    pub last_scan_ms: Option<u64>,
    pub ran: u64,
    /// A large file's run marks are found after its edits settle, from
    /// the editor's own parse (`tests_detect_big`): when to look, and since
    /// when it waits for that parse.
    big_due: Option<Instant>,
    big_wait: Option<Instant>,
}

/// Files over this size wait `BIG_SETTLE` after an edit and are read from
/// the editor highlighter's tree (a fresh parse of a 14,000-line Rust file
/// took ~50 ms of a core per keystroke and 33 MB of short-lived memory).
const BIG_BYTES: usize = 64 << 10;
const BIG_SETTLE: Duration = Duration::from_millis(250);

impl Tests {
    fn bump(&mut self) {
        self.generation += 1;
    }

    fn result_of(&self, path: &Path, r: &Runnable) -> Option<MarkState> {
        let res = self.results.get(path)?;
        if let Some(t) = res.get(&r.id()) {
            return Some(state_of(t.state));
        }
        if r.kind == RKind::Suite {
            // A suite: what its tests did.
            let prefix = format!("{} › ", r.id());
            let kids: Vec<&TResult> = res.iter().filter(|(k, _)| k.starts_with(&prefix)).map(|(_, v)| v).collect();
            if kids.is_empty() {
                return None;
            }
            return Some(if kids.iter().any(|t| t.state == TState::Failed) {
                MarkState::Failed
            } else if kids.iter().all(|t| t.state == TState::Skipped) {
                MarkState::Skipped
            } else {
                MarkState::Passed
            });
        }
        None
    }

    fn running(&self, path: &Path, r: &Runnable) -> bool {
        let Some(run) = self.run.as_ref() else { return false };
        run.cmds.iter().flat_map(|c| c.2.iter()).any(|s| {
            rn_same(&s.file, path)
                && (s.items.is_empty()
                    || s.items.iter().any(|i| {
                        let id = i.id();
                        let rid = r.id();
                        id == rid || rid.starts_with(&format!("{id} › ")) || (r.kind == RKind::Suite && id.starts_with(&format!("{rid} › ")))
                    }))
        })
    }

    pub fn mark_state(&self, path: &Path, r: &Runnable) -> MarkState {
        if self.running(path, r) {
            return MarkState::Running;
        }
        self.result_of(path, r).unwrap_or(MarkState::Idle)
    }
}

fn rn_same(a: &Path, b: &Path) -> bool {
    a == b
}

impl From<TState> for MarkState {
    fn from(s: TState) -> Self {
        state_of(s)
    }
}

fn state_of(s: TState) -> MarkState {
    match s {
        TState::Passed => MarkState::Passed,
        TState::Failed => MarkState::Failed,
        TState::Skipped => MarkState::Skipped,
    }
}

fn fmt_ms(ms: f64) -> String {
    if ms < 0.1 {
        "<0.1 ms".to_string()
    } else if ms < 1.0 {
        format!("{ms:.1} ms")
    } else if ms < 1000.0 {
        format!("{ms:.0} ms")
    } else {
        format!("{:.2} s", ms / 1000.0)
    }
}

fn now_stamp(f: &crate::OpenFile) -> u64 {
    (f.editor.buffer.id.0 << 32) ^ f.editor.buffer.version()
}

impl App {
    // ------------------------------------------------------------ detection

    fn tests_send(&mut self, job: Job) {
        if self.tests.worker.is_none() {
            let (tx, rx) = crossbeam_channel::unbounded();
            let proxy = self.proxy.clone();
            if std::thread::Builder::new().name("ide2-tests".into()).spawn(move || worker(rx, proxy)).is_err() {
                return;
            }
            self.tests.worker = Some(tx);
        }
        if let Some(tx) = self.tests.worker.as_ref() {
            let _ = tx.send(job);
        }
    }

    /// Before drawing: the runnables of the file in every pane are current
    /// (asked for when its text changed), and the view the renderer reads
    /// is rebuilt when anything it shows changed. Cheap when nothing did.
    pub(crate) fn sync_tests_view(&mut self) {
        let show = self.user_settings.test_gutter;
        // The file each pane shows (the focused one first), once each.
        let mut shown: Vec<usize> = vec![self.active_idx];
        for g in 0..self.group_count.max(1) {
            if let Some(i) = self.group_active_idx(g) {
                if !shown.iter().any(|&j| self.files.get(j).map(|f| &f.path) == self.files.get(i).map(|f| &f.path)) {
                    shown.push(i);
                }
            }
        }
        let mut panes: Vec<(PathBuf, bool)> = Vec::new();
        for &i in &shown {
            let Some(f) = self.files.get(i) else { continue };
            // (Very large files are not looked at.)
            let wanted = f.is_doc() && !f.untitled && rn::lang_of(&f.path).is_some() && f.editor.buffer.rope().len_bytes() < (4 << 20);
            let (path, stamp, text) = (f.path.clone(), now_stamp(f), f.editor.buffer.rope().clone());
            if wanted && text.len_bytes() > BIG_BYTES {
                let have = self.tests.files.get(&path).map(|t| t.stamp);
                if have != Some(stamp) && !self.tests.asked.contains_key(&path) {
                    // After the edits settle (`tests_detect_big`).
                    self.tests.big_due = Some(Instant::now() + BIG_SETTLE);
                }
            } else if wanted {
                let have = self.tests.files.get(&path).map(|t| t.stamp);
                if have != Some(stamp) && !self.tests.asked.contains_key(&path) {
                    self.tests.asked.insert(path.clone(), stamp);
                    let root = self.workspace_root.clone();
                    self.tests_send(Job::Detect { root, path: path.clone(), stamp, text, tree: None });
                }
            }
            panes.push((path, wanted));
        }
        // A file opened after a run gets its failures (Problems reads open
        // files' own lists).
        let path = self.active_file().path.clone();
        if self.tests.noted.contains(&path) && !self.active_file().diagnostics.iter().any(|d| d.server == "tests") {
            let uri = crate::lsp::path_to_file_uri(&path);
            let mine: Vec<crate::lsp::Diagnostic> = self.project_diags.get(&uri).map(|(_, d)| d.iter().filter(|x| x.server == "tests").cloned().collect()).unwrap_or_default();
            if !mine.is_empty() {
                let f = self.active_file_mut();
                f.diagnostics.extend(mine);
                f.diagnostics.sort_by_key(|x| (x.start_line, x.start_col));
                self.diag_gen += 1;
            }
        }
        let key: Vec<(PathBuf, u64)> = panes.iter().map(|(p, _)| (p.clone(), self.tests.files.get(p).map(|t| t.stamp).unwrap_or(0))).collect();
        let key = (key, self.tests.generation);
        if self.tests.view_stamp != key || self.tests.view.show_marks != show {
            self.tests.view_stamp = key;
            let t = &self.tests;
            let views: Vec<PaneView> = panes
                .iter()
                .map(|(path, wanted)| {
                    let marks: Vec<GutterMark> = match t.files.get(path).filter(|_| *wanted) {
                        Some(ft) => {
                            let mut seen = HashSet::new();
                            ft.runnables.iter().filter(|r| seen.insert(r.line)).map(|r| GutterMark { line: r.line, kind: r.kind, state: t.mark_state(path, r) }).collect()
                        }
                        None => Vec::new(),
                    };
                    let cov: Vec<(u32, u64)> = match t.coverage.as_ref().filter(|_| t.coverage_on).and_then(|c| c.file(path)) {
                        Some(fc) => fc.lines.iter().map(|(l, h)| (*l, *h)).collect(),
                        None => Vec::new(),
                    };
                    PaneView { path: path.clone(), marks, cov }
                })
                .collect();
            self.tests.view = TestView { panes: views, show_marks: show };
        }
        // Coverage and the profiler's heat map share the gutter's strip:
        // coverage is drawn over it. Say so once, when both are on a file
        // shown (the heat's notes, wash and scroll-bar marks stay).
        if !self.tests.cov_over_heat_told {
            let heat = self.profiler.view.as_ref().filter(|h| !h.marks.is_empty()).map(|h| h.path.clone());
            if let Some(p) = heat.filter(|p| self.tests.view.for_path(p).is_some_and(|v| !v.cov.is_empty())) {
                self.tests.cov_over_heat_told = true;
                let name = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                self.toast(ToastKind::Info, format!("{name}: coverage is drawn over the profiler's heat strip in the gutter — Hide Coverage (or Profiler: Hide Heat Map) to see the other"));
            }
        }
        if self.sidebar_visible && self.sidebar_view == SidebarView::Tests && self.tests.ex.rows_gen != self.tests.generation + 1 {
            self.tests_rebuild_rows();
        }
        if self.sidebar_visible && self.sidebar_view == SidebarView::Tests && !self.tests.scanned && !self.tests.scanning {
            self.tests_scan();
        }
    }

    /// Scan the project's test files (off the UI thread).
    pub(crate) fn tests_scan(&mut self) {
        let candidates: Vec<PathBuf> = self
            .workspace_files
            .iter()
            .filter(|p| rn::is_test_file_name(p) || (p.extension().is_some_and(|e| e == "rs") && p.components().any(|c| c.as_os_str() == "src")))
            .take(SCAN_MAX_FILES)
            .cloned()
            .collect();
        self.tests.scanning = true;
        self.tests.scan_due = None;
        let root = self.workspace_root.clone();
        self.tests_send(Job::Scan { root, candidates });
    }

    pub(crate) fn tests_event(&mut self, ev: TestEvent) {
        match ev {
            TestEvent::Detected { path, stamp, found } => {
                if self.tests.asked.get(&path) == Some(&stamp) {
                    self.tests.asked.remove(&path);
                }
                match found {
                    Some(d) => {
                        self.tests.files.insert(path, FileTests { stamp, lang: d.lang, framework: d.framework, runnables: d.runnables });
                    }
                    None => {
                        self.tests.files.remove(&path);
                    }
                }
                self.tests.bump();
            }
            TestEvent::Scanned { files, ms } => {
                self.tests.scanning = false;
                self.tests.scanned = true;
                self.tests.last_scan_ms = Some(ms);
                // Open buffers keep what was found in their text.
                let open: HashSet<PathBuf> = self.files.iter().filter(|f| f.is_doc()).map(|f| f.path.clone()).collect();
                let found: HashSet<PathBuf> = files.iter().map(|(p, _)| p.clone()).collect();
                self.tests.files.retain(|p, t| t.stamp != 0 || found.contains(p) || open.contains(p));
                for (p, d) in files {
                    if self.tests.files.get(&p).is_some_and(|t| t.stamp != 0 && open.contains(&p)) {
                        continue;
                    }
                    self.tests.files.insert(p, FileTests { stamp: 0, lang: d.lang, framework: d.framework, runnables: d.runnables });
                }
                self.tests.bump();
                if std::mem::take(&mut self.tests.run_all_after_scan) {
                    self.tests_run_all(false);
                }
            }
            TestEvent::Finished { id, results, coverage } => self.tests_finished(id, results, coverage),
            TestEvent::CoverageLoaded(r) => match r {
                Ok(c) => {
                    let (cov, total) = c.totals();
                    let n = c.files.len();
                    self.toast(ToastKind::Success, format!("Coverage from {}: {:.0}% of {} lines in {} file{}", c.source, c.percent(), total, n, if n == 1 { "" } else { "s" }));
                    let _ = cov;
                    self.tests.coverage = Some(c);
                    self.tests.coverage_on = true;
                    self.tests.bump();
                }
                Err(e) => self.toast(ToastKind::Error, e),
            },
            TestEvent::RustBuilt { mut cfg, program } => match program {
                Ok(p) => {
                    cfg["program"] = serde_json::json!(p.to_string_lossy());
                    self.tests_launch_debug(cfg, launch_kind_lldb());
                }
                Err(e) => self.toast(ToastKind::Error, format!("Could not build the test binary: {e}")),
            },
        }
        self.request_redraw();
    }

    /// Files changed on disk: test files are read again (after a short
    /// pause, all at once).
    pub(crate) fn tests_paths_changed(&mut self, paths: &[PathBuf]) {
        if !self.tests.scanned {
            return;
        }
        let relevant = paths.iter().any(|p| rn::lang_of(p).is_some() && (rn::is_test_file_name(p) || self.tests.files.contains_key(p) || p.extension().is_some_and(|e| e == "rs")));
        if relevant {
            self.tests.scan_due = Some(Instant::now() + Duration::from_millis(400));
        }
    }

    /// A file was saved: watch mode runs its tests again.
    pub(crate) fn tests_saved(&mut self, path: &Path) {
        if self.tests.watch.as_deref() == Some(path) && self.tests.run.is_none() {
            let sel = Selection { file: path.to_path_buf(), items: Vec::new() };
            if let Some(spec) = self.tests_spec(vec![sel], false, format!("watch {}", path.file_name().and_then(|n| n.to_str()).unwrap_or(""))) {
                self.tests_start(spec);
            }
        }
    }

    /// The runnables of `path` now: from the cache when it matches the
    /// buffer, else detected on the spot (an explicit command).
    fn tests_file_now(&mut self, path: &Path) -> Option<FileTests> {
        let open = self.files.iter().find(|f| f.is_doc() && f.path == path);
        let stamp = open.map(now_stamp).unwrap_or(0);
        if let Some(t) = self.tests.files.get(path).filter(|t| t.stamp == stamp || (stamp == 0)) {
            return Some(t.clone());
        }
        let text = match open {
            Some(f) => f.editor.buffer.rope().to_string(),
            None => std::fs::read_to_string(path).ok()?,
        };
        let d = detect_text(&self.workspace_root, path, &text)?;
        let ft = FileTests { stamp, lang: d.lang, framework: d.framework, runnables: d.runnables };
        self.tests.files.insert(path.to_path_buf(), ft.clone());
        self.tests.bump();
        Some(ft)
    }

    // ------------------------------------------------------------ commands

    fn caret_target(&mut self) -> Option<(PathBuf, Runnable, Framework)> {
        let (path, line) = {
            let f = self.active_file();
            if !f.is_doc() || f.untitled {
                return None;
            }
            let b = &f.editor.buffer;
            (f.path.clone(), b.offset_to_line_col(b.selections.primary().head).0 as u32)
        };
        let ft = self.tests_file_now(&path)?;
        let r = rn::at_line(&ft.runnables, line)?.clone();
        Some((path, r, ft.framework))
    }

    /// Run Test at Cursor (`coverage`: with coverage).
    pub(crate) fn tests_run_at_cursor(&mut self, coverage: bool) {
        match self.caret_target() {
            Some((path, r, _)) => self.tests_run_one(&path, r, coverage),
            None => self.toast(ToastKind::Info, "No test at the caret (put it inside a test, suite or main)"),
        }
    }

    fn tests_run_one(&mut self, path: &Path, r: Runnable, coverage: bool) {
        if r.kind == RKind::Main {
            // An entry point runs as ⌘R would.
            if self.active_file().path != path {
                self.open_file(path.to_path_buf());
            }
            self.run_command(crate::commands::Command::Run);
            return;
        }
        let label = r.name.clone();
        let sel = Selection { file: path.to_path_buf(), items: vec![r] };
        if let Some(spec) = self.tests_spec(vec![sel], coverage, label) {
            self.tests_start(spec);
        }
    }

    pub(crate) fn tests_debug_at_cursor(&mut self) {
        match self.caret_target() {
            Some((path, r, fw)) => self.tests_debug(&path, r, fw),
            None => self.toast(ToastKind::Info, "No test at the caret to debug"),
        }
    }

    /// Debug one test: Python through debugpy (pytest / unittest as a
    /// module), Node through js-debug (the file run in-process with a name
    /// pattern), Go through Delve (`mode: test`), Rust through lldb on the
    /// test binary `cargo test --no-run` builds; entry points as F5 does.
    fn tests_debug(&mut self, path: &Path, r: Runnable, fw: Framework) {
        if r.kind == RKind::Main {
            if self.active_file().path != path {
                self.open_file(path.to_path_buf());
            }
            self.run_command(crate::commands::Command::DebugStart);
            return;
        }
        let root = self.workspace_root.clone();
        self.tests.log.push(format!("debug {} ({})", r.id(), fw.label()));
        if fw == Framework::Cargo {
            self.tests_debug_rust(path, &r);
            return;
        }
        if matches!(fw, Framework::DartTest | Framework::FlutterTest) {
            let cwd = crate::tasks::find_up(&root, Some(path), "pubspec.yaml").unwrap_or_else(|| root.clone());
            self.start_debug_target(crate::DebugTarget::Dart { program: path.to_path_buf(), cwd, flutter: fw == Framework::FlutterTest, test: true, device: None });
            return;
        }
        let Some(cfg) = rn::debug_config(&root, fw, path, Some(&r)) else {
            self.toast(ToastKind::Info, format!("Debugging {} tests is not supported", fw.label()));
            return;
        };
        let kind = match fw {
            Framework::Pytest | Framework::Unittest => crate::launch::Kind::Python,
            Framework::GoTest => crate::launch::Kind::Go,
            _ => crate::launch::Kind::Node,
        };
        self.tests_launch_debug(cfg, kind);
    }

    fn tests_launch_debug(&mut self, cfg: serde_json::Value, kind: crate::launch::Kind) {
        let name = cfg.get("name").and_then(|n| n.as_str()).unwrap_or("Debug test").to_string();
        let c = crate::launch::Config { name, kind, request: "launch".into(), raw: cfg };
        let active = self.active_path();
        match crate::launch::resolve(&c, &crate::launch::Vars { root: &self.workspace_root, file: active.as_deref(), pid: None, ctx: None }) {
            Ok(r) => {
                self.tests.log.push(format!("debug-config {}", r.cfg));
                self.start_debug_session(crate::DebugTarget::Config(Box::new(r)));
            }
            Err(e) => self.toast(ToastKind::Error, e),
        }
    }

    /// Rust: build the test binary (`cargo test --no-run`), then debug it
    /// with the test's path and `--exact`.
    fn tests_debug_rust(&mut self, path: &Path, r: &Runnable) {
        let root = self.workspace_root.clone();
        let Some(dir) = crate::tasks::find_up(&root, Some(path), "Cargo.toml") else { return };
        let test = rn::rust_test_path(&dir, path, r);
        let pkg = rn::cargo_package(&dir);
        let probe = rn::command_for(&root, Framework::Cargo, &[Selection { file: path.to_path_buf(), items: vec![r.clone()] }], Path::new("/x"), 0, false).ok();
        // The target flag (`--lib`, `--test name`…) from the run command.
        let target: Vec<String> = probe
            .as_ref()
            .map(|c| c.line.split(" -- ").next().unwrap_or("").split_whitespace().skip(2).filter(|w| *w != "-p" && Some(w.to_string()) != pkg).map(str::to_string).collect())
            .unwrap_or_default();
        let mut args: Vec<String> = vec!["test".into(), "--no-run".into(), "--message-format=json".into()];
        if let Some(p) = &pkg {
            args.push("-p".into());
            args.push(p.clone());
        }
        args.extend(target);
        let cfg = serde_json::json!({
            "name": format!("Debug test: {}", r.name),
            "type": "lldb",
            "request": "launch",
            "args": [test, "--exact", "--nocapture"],
            "cwd": dir.to_string_lossy(),
        });
        self.toast(ToastKind::Info, format!("Building the test binary (cargo {})…", args.join(" ")));
        let proxy = self.proxy.clone();
        std::thread::spawn(move || {
            let out = std::process::Command::new("cargo").args(&args).current_dir(&dir).stdin(std::process::Stdio::null()).stderr(std::process::Stdio::null()).output();
            let program = match out {
                Ok(o) => {
                    let text = String::from_utf8_lossy(&o.stdout);
                    text.lines()
                        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
                        .filter(|v| v["reason"] == "compiler-artifact" && v["profile"]["test"] == true)
                        .filter_map(|v| v["executable"].as_str().map(PathBuf::from))
                        .last()
                        .ok_or_else(|| "cargo built no test binary".to_string())
                }
                Err(e) => Err(e.to_string()),
            };
            let _ = proxy.send_event(UserEvent::Tests(TestEvent::RustBuilt { cfg, program }));
        });
    }

    /// Run Tests in File.
    pub(crate) fn tests_run_file(&mut self, coverage: bool) {
        let f = self.active_file();
        if !f.is_doc() || f.untitled {
            self.toast(ToastKind::Info, "Open a test file first");
            return;
        }
        let path = f.path.clone();
        match self.tests_file_now(&path) {
            Some(ft) if ft.runnables.iter().any(|r| r.is_test_like()) => {
                let label = path.file_name().and_then(|n| n.to_str()).unwrap_or("file").to_string();
                if let Some(spec) = self.tests_spec(vec![Selection { file: path, items: Vec::new() }], coverage, label) {
                    self.tests_start(spec);
                }
            }
            _ => self.toast(ToastKind::Info, "No tests in this file"),
        }
    }

    pub(crate) fn tests_rerun(&mut self) {
        match self.tests.last.clone() {
            Some(spec) => self.tests_start(spec),
            None => self.toast(ToastKind::Info, "No test run yet: Run Test at Cursor (⌃⌘T) first"),
        }
    }

    /// Run every test the explorer knows.
    pub(crate) fn tests_run_all(&mut self, coverage: bool) {
        if !self.tests.scanned {
            self.tests.run_all_after_scan = true;
            if !self.tests.scanning {
                self.tests_scan();
            }
            self.toast(ToastKind::Info, "Finding the project's tests…");
            return;
        }
        let mut sels: Vec<Selection> = self.tests.files.iter().filter(|(_, t)| t.runnables.iter().any(|r| r.is_test_like())).map(|(p, _)| Selection { file: p.clone(), items: Vec::new() }).collect();
        sels.sort_by(|a, b| a.file.cmp(&b.file));
        if sels.is_empty() {
            self.toast(ToastKind::Info, "No tests found in this project");
            return;
        }
        if let Some(spec) = self.tests_spec(sels, coverage, "all tests".into()) {
            self.tests_start(spec);
        }
    }

    /// Run the tests that failed last time.
    pub(crate) fn tests_run_failed(&mut self) {
        let mut sels: Vec<Selection> = Vec::new();
        for (path, res) in &self.tests.results {
            let Some(ft) = self.tests.files.get(path) else { continue };
            let items: Vec<Runnable> = ft.runnables.iter().filter(|r| r.kind != RKind::Suite && res.get(&r.id()).is_some_and(|t| t.state == TState::Failed)).cloned().collect();
            if !items.is_empty() {
                sels.push(Selection { file: path.clone(), items });
            }
        }
        if sels.is_empty() {
            self.toast(ToastKind::Info, "No failed tests to run");
            return;
        }
        sels.sort_by(|a, b| a.file.cmp(&b.file));
        if let Some(spec) = self.tests_spec(sels, false, "failed tests".into()) {
            self.tests_start(spec);
        }
    }

    /// Stop the run (Ctrl+C to its terminal; the results so far are read).
    pub(crate) fn tests_stop(&mut self) {
        let Some(run) = self.tests.run.as_mut() else {
            self.toast(ToastKind::Info, "No test run to stop");
            return;
        };
        run.stopped = true;
        let term = run.term;
        if let Some(t) = self.terminals.iter().find(|t| t.session.id == term) {
            t.session.write_input(b"\x03");
        }
        self.tests.log.push("stop".into());
        self.request_redraw();
    }

    pub(crate) fn tests_toggle_watch(&mut self) {
        let f = self.active_file();
        if !f.is_doc() || f.untitled {
            return;
        }
        let path = f.path.clone();
        if self.tests.watch.as_deref() == Some(path.as_path()) {
            self.tests.watch = None;
            self.toast(ToastKind::Info, "Stopped watching this file's tests");
        } else {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("").to_string();
            self.tests.watch = Some(path);
            self.toast(ToastKind::Info, format!("Watching {name}: its tests run each time it is saved"));
        }
        self.tests.bump();
        self.request_redraw();
    }

    pub(crate) fn tests_clear(&mut self) {
        self.tests.results.clear();
        self.tests.chip = None;
        self.tests_clear_problems();
        self.tests.bump();
        self.request_redraw();
    }

    // ------------------------------------------------------------ running

    /// Group selections by runner.
    fn tests_spec(&mut self, sels: Vec<Selection>, coverage: bool, label: String) -> Option<RunSpec> {
        let mut groups: Vec<(Framework, Vec<Selection>)> = Vec::new();
        for s in sels {
            let Some(ft) = self.tests_file_now(&s.file) else { continue };
            let fw = ft.framework;
            match groups.iter_mut().find(|g| g.0 == fw) {
                Some(g) => g.1.push(s),
                None => groups.push((fw, vec![s])),
            }
        }
        if groups.is_empty() {
            self.toast(ToastKind::Info, "Nothing to run");
            return None;
        }
        Some(RunSpec { groups, coverage, label })
    }

    fn tests_start(&mut self, spec: RunSpec) {
        // Every file written first (Save All waits on formatters).
        self.save_all_files();
        if self.save_all_in_progress() {
            self.tests.pending = Some(spec);
            return;
        }
        let root = self.workspace_root.clone();
        let base = crate::settings::config_dir().join("test-runs");
        let _ = std::fs::create_dir_all(&base);
        // Keep the last few runs' folders.
        if let Ok(rd) = std::fs::read_dir(&base) {
            let mut dirs: Vec<PathBuf> = rd.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
            dirs.sort();
            while dirs.len() > 6 {
                let _ = std::fs::remove_dir_all(dirs.remove(0));
            }
        }
        self.tests.seq += 1;
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
        let dir = base.join(format!("{stamp}-{}", self.tests.seq));
        if let Err(e) = std::fs::create_dir_all(&dir) {
            self.toast(ToastKind::Error, format!("Could not make {}: {e}", dir.display()));
            return;
        }
        let mut cmds = Vec::new();
        let mut errors = Vec::new();
        for (n, (fw, sels)) in spec.groups.iter().enumerate() {
            if spec.coverage && !fw.coverage_supported() {
                errors.push(format!("{} has no coverage here", fw.label()));
            }
            let many = sels.len() > MAX_FILE_ARGS && sels.iter().all(|s| s.items.is_empty());
            let use_sels: Vec<Selection> = if many { project_sel(sels) } else { sels.clone() };
            match rn::command_for(&root, *fw, &use_sels, &dir, n, spec.coverage && fw.coverage_supported()) {
                Ok(c) => cmds.push((c, *fw, sels.clone())),
                Err(e) => errors.push(e),
            }
        }
        if cmds.is_empty() {
            self.toast(ToastKind::Error, errors.join("; "));
            return;
        }
        if !errors.is_empty() {
            self.toast(ToastKind::Info, errors.join("; "));
        }
        let line = if cmds.len() == 1 {
            let c = &cmds[0].0;
            if c.cwd == root { c.line.clone() } else { format!("cd {} && {}", shell_quote(&c.cwd.to_string_lossy()), c.line) }
        } else {
            cmds.iter().map(|(c, _, _)| format!("(cd {} && {})", shell_quote(&c.cwd.to_string_lossy()), c.line)).collect::<Vec<_>>().join("; ")
        };
        // A run still going is replaced (its terminal closes).
        if let Some(old) = self.tests.run.take() {
            if let Some(i) = self.terminals.iter().position(|t| t.session.id == old.term) {
                self.kill_terminal(i);
            }
        }
        if let Some(i) = self.terminals.iter().position(|t| t.task.as_deref() == Some(TERM_LABEL)) {
            self.kill_terminal(i);
        }
        let Some(term) = self.new_terminal(Some(TERM_LABEL.to_string())) else { return };
        // The keyboard stays in the editor (the run shows below).
        self.terminal_focused = false;
        let now = Instant::now();
        let typed_at = now + Duration::from_millis(450);
        self.pending_term_input = Some((term, format!("{line}\n"), typed_at));
        self.timeline_task(TERM_LABEL, &line);
        self.tests.log.push(format!("run {line}"));
        self.tests.ran += 1;
        self.tests.run = Some(ActiveRun {
            id: self.tests.seq,
            term,
            label: spec.label.clone(),
            line,
            cmds,
            coverage: spec.coverage,
            started: now,
            typed_at,
            next_check: typed_at + Duration::from_millis(150),
            seen_running: false,
            idle_polls: 0,
            exec_mark: false,
            done_mark: None,
            stopped: false,
        });
        self.tests.chip = Some(Chip { running: true, ..Default::default() });
        self.tests.last = Some(spec);
        self.tests.bump();
        self.request_redraw();
    }

    /// `about_to_wait`: start a run that waited for Save All; watch the
    /// running one (done when the shell has its prompt back and the
    /// reports are there); rescan after file changes. `None`: nothing to
    /// look at.
    /// The large files on screen whose run marks are out of date: once
    /// their edits settled, read them from the highlighter's tree of the
    /// current text (drawn by now), waiting a little longer for it while
    /// its first parse runs. Returns when to look again.
    fn tests_detect_big(&mut self, now: Instant) -> Option<Instant> {
        let due = self.tests.big_due?;
        if now < due {
            return Some(due);
        }
        let mut shown: Vec<usize> = vec![self.active_idx];
        for g in 0..self.group_count.max(1) {
            if let Some(i) = self.group_active_idx(g) {
                if !shown.contains(&i) {
                    shown.push(i);
                }
            }
        }
        let mut jobs = Vec::new();
        for i in shown {
            let Some(f) = self.files.get(i) else { continue };
            if !(f.is_doc() && !f.untitled && rn::lang_of(&f.path).is_some() && f.editor.buffer.rope().len_bytes() < (4 << 20)) {
                continue;
            }
            let stamp = now_stamp(f);
            if self.tests.files.get(&f.path).map(|t| t.stamp) == Some(stamp) || self.tests.asked.contains_key(&f.path) {
                continue;
            }
            let r = self.renderer.as_ref();
            let tree = r.and_then(|r| r.syntax_tree_of(&f.uri, f.editor.buffer.version()));
            if tree.is_none() && r.is_some_and(|r| r.syntax_first_parse_pending(&f.uri)) && now.duration_since(*self.tests.big_wait.get_or_insert(now)) < Duration::from_secs(3) {
                let again = now + Duration::from_millis(50);
                self.tests.big_due = Some(again);
                return Some(again);
            }
            jobs.push((f.path.clone(), stamp, f.editor.buffer.rope().clone(), tree));
        }
        self.tests.big_due = None;
        self.tests.big_wait = None;
        for (path, stamp, text, tree) in jobs {
            self.tests.asked.insert(path.clone(), stamp);
            let root = self.workspace_root.clone();
            self.tests_send(Job::Detect { root, path, stamp, text, tree });
        }
        None
    }

    pub(crate) fn tests_tick(&mut self, now: Instant) -> Option<Instant> {
        if self.tests.pending.is_some() && !self.save_all_in_progress() {
            if let Some(spec) = self.tests.pending.take() {
                self.tests_start(spec);
            }
        }
        let mut wake: Option<Instant> = self.tests_detect_big(now);
        if let Some(due) = self.tests.scan_due {
            if now >= due {
                self.tests.scan_due = None;
                if !self.tests.scanning {
                    self.tests_scan();
                }
            } else {
                wake = Some(due);
            }
        }
        if self.tests.pending.is_some() {
            let w = now + Duration::from_millis(100);
            wake = Some(wake.map_or(w, |x| x.min(w)));
        }
        let Some(run) = self.tests.run.as_mut() else { return wake };
        if now < run.next_check {
            let n = run.next_check;
            return Some(wake.map_or(n, |x| x.min(n)));
        }
        run.next_check = now + Duration::from_millis(200);
        let next = run.next_check;
        let term = run.term;
        let Some(t) = self.terminals.iter().find(|t| t.session.id == term) else {
            // Its terminal was closed: read what there is.
            return self.tests_collect().or(wake);
        };
        // The shell said the command ended (zsh with the Timeline's shell
        // integration): no guessing.
        if run.done_mark.is_some() {
            return self.tests_collect().or(wake);
        }
        let running = t.session.command_running();
        let reports_there = run.cmds.iter().all(|(c, _, _)| report_path(&c.report).exists());
        match running {
            Some(true) => {
                run.seen_running = true;
                run.idle_polls = 0;
                return Some(wake.map_or(next, |x| x.min(next)));
            }
            Some(false) => {
                run.idle_polls += 1;
                // Between two commands of one line the shell is briefly in
                // front: wait for a second look before calling it done.
                let done = (reports_there && run.idle_polls >= 2) || (run.seen_running && run.idle_polls >= 3) || now > run.typed_at + Duration::from_secs(15) && !run.seen_running;
                if !done {
                    return Some(wake.map_or(next, |x| x.min(next)));
                }
            }
            None if reports_there => {}
            None => return Some(wake.map_or(next, |x| x.min(next))),
        }
        self.tests_collect().or(wake)
    }

    /// Shell integration marks of the run's terminal: the command line
    /// started (`Exec`), then the prompt came back (`Done`).
    pub(crate) fn tests_shell_mark(&mut self, term: u32, mark: &crate::timeline::Mark) {
        let Some(run) = self.tests.run.as_mut().filter(|r| r.term == term) else { return };
        match mark {
            crate::timeline::Mark::Exec(_) => run.exec_mark = true,
            crate::timeline::Mark::Done(code) if run.exec_mark && run.done_mark.is_none() => {
                run.done_mark = Some(*code);
                run.next_check = Instant::now();
            }
            _ => {}
        }
    }

    /// The run ended: read its reports on a worker thread.
    fn tests_collect(&mut self) -> Option<Instant> {
        let run = self.tests.run.as_ref()?;
        let id = run.id;
        let root = self.workspace_root.clone();
        let jobs: Vec<(rn::Report, PathBuf, Option<rn::CovFile>)> = run.cmds.iter().map(|(c, _, _)| (c.report.clone(), c.cwd.clone(), c.coverage.clone())).collect();
        let coverage = run.coverage;
        let proxy = self.proxy.clone();
        std::thread::Builder::new()
            .name("ide2-test-report".into())
            .spawn(move || {
                let results: Vec<Result<Vec<Outcome>, String>> = jobs.iter().map(|(r, cwd, _)| crate::test_report::read_report(r, &root, cwd)).collect();
                let cov = if coverage {
                    let mut all = Coverage { source: "run".into(), ..Default::default() };
                    let mut err = None;
                    for (_, cwd, c) in &jobs {
                        let Some(c) = c else { continue };
                        match crate::coverage::load_run(c, cwd) {
                            Ok(x) => all.merge(x),
                            Err(e) => err = Some(e),
                        }
                    }
                    Some(if all.files.is_empty() { Err(err.unwrap_or_else(|| "the run wrote no coverage".into())) } else { Ok(all) })
                } else {
                    None
                };
                let _ = proxy.send_event(UserEvent::Tests(TestEvent::Finished { id, results, coverage: cov }));
            })
            .ok();
        // Marked done; the results arrive with `Finished`.
        if let Some(r) = self.tests.run.as_mut() {
            r.next_check = Instant::now() + Duration::from_secs(3600);
            r.seen_running = false;
        }
        None
    }

    fn tests_finished(&mut self, id: u64, results: Vec<Result<Vec<Outcome>, String>>, coverage: Option<Result<Coverage, String>>) {
        let Some(run) = self.tests.run.take().filter(|r| r.id == id) else { return };
        let secs = run.started.elapsed().as_secs_f64();
        let mut counts = Chip::default();
        let mut problems: Vec<String> = Vec::new();
        let mut touched: HashSet<PathBuf> = HashSet::new();
        for ((cmd, fw, sels), res) in run.cmds.iter().zip(results) {
            let outcomes = match res {
                Ok(o) => o,
                Err(e) => {
                    problems.push(format!("{}: no results ({e}) — see the Tests terminal", fw.label()));
                    continue;
                }
            };
            if outcomes.is_empty() {
                problems.push(format!("{} reported no tests — see the Tests terminal", fw.label()));
            }
            let _ = cmd;
            // The tests this run covered lose their old results.
            for s in sels {
                let res = self.tests.results.entry(s.file.clone()).or_default();
                if s.items.is_empty() {
                    res.clear();
                } else {
                    for r in &s.items {
                        let id = r.id();
                        let prefix = format!("{id} › ");
                        res.retain(|k, _| *k != id && !k.starts_with(&prefix));
                    }
                }
                touched.insert(s.file.clone());
            }
            let scope: Vec<PathBuf> = sels.iter().map(|s| s.file.clone()).collect();
            for o in &outcomes {
                match o.state {
                    TState::Passed => counts.passed += 1,
                    TState::Failed => counts.failed += 1,
                    TState::Skipped => counts.skipped += 1,
                }
                let Some((path, rid)) = self.tests_match(o, &scope) else { continue };
                touched.insert(path.clone());
                let res = self.tests.results.entry(path).or_default();
                let e = res.entry(rid).or_insert(TResult { state: o.state, ms: None, message: None, at: None, detail: String::new(), cases: 0 });
                if e.cases > 0 {
                    e.state = e.state.min_by_fail(o.state);
                }
                e.cases += 1;
                if let Some(ms) = o.ms {
                    e.ms = Some(e.ms.unwrap_or(0.0) + ms);
                }
                if o.state == TState::Failed && e.message.is_none() {
                    e.message = o.message.clone();
                    e.at = o.at.clone();
                    e.detail = o.detail.clone();
                }
            }
        }
        self.tests.chip = Some(counts.clone());
        self.tests_apply_problems();
        if let Some(c) = coverage {
            match c {
                Ok(c) => {
                    self.tests.coverage = Some(c);
                    self.tests.coverage_on = true;
                }
                Err(e) => problems.push(format!("coverage: {e}")),
            }
        }
        self.tests.log.push(format!("finished passed={} failed={} skipped={} in {secs:.1}s", counts.passed, counts.failed, counts.skipped));
        self.tests.bump();
        let total = counts.passed + counts.failed + counts.skipped;
        if run.stopped {
            self.toast(ToastKind::Info, format!("Test run stopped · {} passed, {} failed before it", counts.passed, counts.failed));
        } else if !problems.is_empty() && total == 0 {
            self.toast(ToastKind::Error, problems.join("; "));
        } else {
            let mut msg = format!("{} passed", counts.passed);
            if counts.failed > 0 {
                msg.push_str(&format!(", {} failed", counts.failed));
            }
            if counts.skipped > 0 {
                msg.push_str(&format!(", {} skipped", counts.skipped));
            }
            msg.push_str(&format!(" · {}", fmt_ms(secs * 1000.0)));
            if run.coverage {
                if let Some(c) = self.tests.coverage.as_ref() {
                    msg.push_str(&format!(" · coverage {:.0}%", c.percent()));
                }
            }
            if !problems.is_empty() {
                msg.push_str(&format!(" ({})", problems.join("; ")));
            }
            self.toast(if counts.failed > 0 { ToastKind::Error } else { ToastKind::Success }, msg);
        }
        let _ = touched;
        self.request_redraw();
    }

    /// The runnable an outcome is about: (file, runnable id).
    fn tests_match(&self, o: &Outcome, scope: &[PathBuf]) -> Option<(PathBuf, String)> {
        let (mut suite, mut name) = (o.suite.clone(), o.name.clone());
        // vitest: "suite > test".
        if suite.is_empty() && name.contains(" > ") {
            let mut parts: Vec<String> = name.split(" > ").map(str::to_string).collect();
            name = parts.pop().unwrap_or_default();
            suite = parts;
        }
        // pytest: `test_x[1-2]`.
        let base = match name.find('[') {
            Some(i) if name.ends_with(']') => name[..i].to_string(),
            _ => name.clone(),
        };
        let files: Vec<&PathBuf> = match o.file.as_ref() {
            Some(f) => {
                let hit: Vec<&PathBuf> = scope.iter().chain(self.tests.files.keys()).filter(|p| crate::test_report::same_file(p, f)).collect();
                if hit.is_empty() { scope.iter().collect() } else { hit }
            }
            None => scope.iter().collect(),
        };
        let mut best: Option<(u8, PathBuf, String)> = None;
        for p in files {
            let Some(ft) = self.tests.files.get(p) else { continue };
            for r in ft.runnables.iter().filter(|r| r.kind != RKind::Main) {
                let named = r.name == base || r.name == name || (r.param && param_matches(&r.name, &name));
                if !named {
                    continue;
                }
                let score = if r.parents == suite {
                    3
                } else if suite.ends_with(&r.parents) || r.parents.ends_with(&suite) {
                    2
                } else {
                    1
                };
                if best.as_ref().is_none_or(|b| score > b.0) {
                    best = Some((score, p.clone(), r.id()));
                }
            }
        }
        best.map(|b| (b.1, b.2))
    }

    /// Failures as line notes at their lines and in the Problems list.
    fn tests_apply_problems(&mut self) {
        self.tests_clear_problems();
        let mut notes: HashMap<PathBuf, Vec<LineNote>> = HashMap::new();
        let mut diags: HashMap<PathBuf, Vec<crate::lsp::Diagnostic>> = HashMap::new();
        for (path, res) in &self.tests.results {
            let Some(ft) = self.tests.files.get(path) else { continue };
            for r in &ft.runnables {
                let Some(t) = res.get(&r.id()).filter(|t| t.state == TState::Failed) else { continue };
                let (at_path, line) = match t.at.as_ref() {
                    Some((p, l)) => (p.clone(), *l),
                    None => (path.clone(), r.line),
                };
                let msg = t.message.clone().unwrap_or_else(|| "failed".into());
                let short: String = if msg.chars().count() > 90 { format!("{}…", msg.chars().take(89).collect::<String>()) } else { msg.clone() };
                let detail = format!("**{}** failed\n\n```\n{}\n```", r.id(), if t.detail.is_empty() { msg.as_str() } else { t.detail.trim() });
                notes.entry(at_path.clone()).or_default().push(LineNote { line, text: format!("✗ {short}"), badge: String::new(), kind: NoteKind::Error, detail, link: 0 });
                diags.entry(at_path).or_default().push(crate::lsp::Diagnostic {
                    start_line: line,
                    start_col: 0,
                    end_line: line,
                    end_col: 0,
                    severity: 1,
                    message: format!("{} failed: {msg}", r.name),
                    server: "tests",
                    source: Some(ft.framework.label().to_string()),
                    code: None,
                    unnecessary: false,
                    raw: Default::default(),
                });
            }
        }
        for (p, n) in notes {
            self.line_notes.set_notes(NoteSource::Tests, &p, n, None);
            self.tests.noted.insert(p);
        }
        for (p, d) in diags {
            let uri = crate::lsp::path_to_file_uri(&p);
            for f in self.files.iter_mut().filter(|f| f.is_doc() && f.path == p) {
                f.diagnostics.extend(d.iter().cloned());
                // Kept in line order (the drawing looks lines up by it).
                f.diagnostics.sort_by_key(|x| (x.start_line, x.start_col));
            }
            self.project_diags.entry(uri).or_insert_with(|| (p.clone(), Vec::new())).1.extend(d);
            self.tests.noted.insert(p);
        }
        self.diag_gen += 1;
    }

    fn tests_clear_problems(&mut self) {
        self.line_notes.clear_notes(NoteSource::Tests);
        if self.tests.noted.is_empty() {
            return;
        }
        for f in self.files.iter_mut() {
            f.diagnostics.retain(|d| d.server != "tests");
        }
        for (_, (_, d)) in self.project_diags.iter_mut() {
            d.retain(|x| x.server != "tests");
        }
        self.project_diags.retain(|_, (_, d)| !d.is_empty());
        self.tests.noted.clear();
        self.diag_gen += 1;
    }

    // ------------------------------------------------------------ clicks

    pub(crate) fn tests_click(&mut self, hit: TestHit) {
        match hit {
            TestHit::Gutter(line, idx) => {
                let idx = idx as usize;
                if idx >= self.files.len() {
                    return;
                }
                // A mark in another pane: that pane takes the focus.
                if idx != self.active_idx {
                    let g = self.files[idx].group;
                    self.focus_group(g);
                }
                let path = self.files[idx].path.clone();
                let Some(ft) = self.tests_file_now(&path) else { return };
                if let Some(r) = ft.runnables.iter().find(|r| r.line == line).cloned() {
                    self.tests_run_one(&path, r, false);
                }
            }
            TestHit::Fold(i) => {
                let Some(row) = self.tests.ex.rows.get(i as usize).cloned() else { return };
                let key = row_key(&row);
                if !self.tests.ex.collapsed.remove(&key) {
                    self.tests.ex.collapsed.insert(key);
                }
                self.tests.bump();
            }
            TestHit::Row(i) => {
                self.tests.ex.selected = Some(i as usize);
                self.tests.ex.focused = false;
                let Some(row) = self.tests.ex.rows.get(i as usize).cloned() else { return };
                if row.level == 0 {
                    // The project row folds.
                    self.tests_click(TestHit::Fold(i));
                    return;
                }
                // A file, suite or test: jump to it.
                self.open_preview(row.path.clone(), true);
                self.goto_line_col(row.line, 0);
                self.focus_editor();
            }
            TestHit::RowRun(i) | TestHit::RowDebug(i) => {
                let Some(row) = self.tests.ex.rows.get(i as usize).cloned() else { return };
                self.tests.ex.selected = Some(i as usize);
                let debug = matches!(hit, TestHit::RowDebug(_));
                if row.level == 0 {
                    self.tests_run_all(false);
                    return;
                }
                let Some(ft) = self.tests_file_now(&row.path) else { return };
                match row.id.as_ref().and_then(|id| ft.runnables.iter().find(|r| &r.id() == id).cloned()) {
                    Some(r) if debug => self.tests_debug(&row.path, r, ft.framework),
                    Some(r) => self.tests_run_one(&row.path, r, false),
                    None => {
                        let label = row.label.clone();
                        if let Some(spec) = self.tests_spec(vec![Selection { file: row.path.clone(), items: Vec::new() }], false, label) {
                            self.tests_start(spec);
                        }
                    }
                }
            }
            TestHit::CovRow(i) => {
                if let Some(p) = self.tests.ex.cov_rows.get(i as usize).map(|r| r.4.clone()) {
                    self.open_preview(p, true);
                }
            }
            TestHit::RunAll => self.tests_run_all(false),
            TestHit::RunFailed => self.tests_run_failed(),
            TestHit::Stop => self.tests_stop(),
            TestHit::Filter => {
                self.tests.ex.focused = true;
                self.terminal_focused = false;
            }
            TestHit::FailedOnly => {
                self.tests.ex.failed_only = !self.tests.ex.failed_only;
                self.tests.ex.scroll = 0;
                self.tests.bump();
            }
            TestHit::CollapseAll => {
                let all_closed = self.tests.ex.rows.iter().filter(|r| r.level == 1).all(|r| !r.open);
                if all_closed {
                    self.tests.ex.collapsed.clear();
                } else {
                    for r in self.tests.ex.rows.iter().filter(|r| r.level == 1) {
                        self.tests.ex.collapsed.insert(row_key(r));
                    }
                }
                self.tests.bump();
            }
            TestHit::ToggleCoverage => self.tests_toggle_coverage(),
            TestHit::Chip => self.show_sidebar_view(SidebarView::Tests),
            TestHit::CloseOutput => self.tests.ex.selected = None,
        }
        self.request_redraw();
    }

    /// A click elsewhere takes the keyboard from the filter box.
    pub(crate) fn tests_click_outside(&mut self, hit: Option<crate::renderer::OverlayHit>) {
        if self.tests.ex.focused && hit != Some(crate::renderer::OverlayHit::Tests(TestHit::Filter)) {
            self.tests.ex.focused = false;
            self.request_redraw();
        }
    }

    /// Right-click on a run mark: Run / Debug / Run with Coverage.
    pub(crate) fn tests_gutter_menu(&mut self, x: f32, y: f32) -> bool {
        let Some(crate::renderer::OverlayHit::Tests(TestHit::Gutter(line, idx))) = self.renderer.as_ref().and_then(|r| r.hit_test_overlay(x, y)) else { return false };
        let Some(path) = self.files.get(idx as usize).map(|f| f.path.clone()) else { return false };
        self.tests.ctx = Some((path.clone(), line));
        let mut items = vec![CtxAction::Test(TestAct::Run), CtxAction::Test(TestAct::Debug), CtxAction::Test(TestAct::Coverage), CtxAction::Separator, CtxAction::Test(TestAct::RunFile), CtxAction::Test(TestAct::Watch)];
        let main = self.tests.files.get(&path).and_then(|t| t.runnables.iter().find(|r| r.line == line)).is_some_and(|r| r.kind == RKind::Main);
        if main {
            items.truncate(2);
        }
        self.ctx_menu = Some(CtxMenu { x, y, items, path: None });
        self.request_redraw();
        true
    }

    pub(crate) fn tests_ctx_action(&mut self, a: TestAct) {
        let Some((path, line)) = self.tests.ctx.take() else { return };
        let Some(ft) = self.tests_file_now(&path) else { return };
        let Some(r) = ft.runnables.iter().find(|r| r.line == line).cloned() else { return };
        match a {
            TestAct::Run => self.tests_run_one(&path, r, false),
            TestAct::Coverage => self.tests_run_one(&path, r, true),
            TestAct::Debug => self.tests_debug(&path, r, ft.framework),
            TestAct::RunFile => self.tests_run_file(false),
            TestAct::Watch => self.tests_toggle_watch(),
        }
    }

    pub(crate) fn tests_wheel(&mut self, delta: winit::event::MouseScrollDelta) -> bool {
        let Some(r) = self.renderer.as_ref() else { return false };
        let Some((x, _)) = self.mouse_pos else { return false };
        if !(self.sidebar_visible && self.sidebar_view == SidebarView::Tests && x >= crate::renderer::ACTIVITY_W && x < r.sidebar_w) {
            return false;
        }
        let rows = match delta {
            winit::event::MouseScrollDelta::LineDelta(_, y) => -(y * 3.0) as i32,
            winit::event::MouseScrollDelta::PixelDelta(p) => -(p.y / 22.0).round() as i32,
        };
        let max = self.tests.ex.rows.len().saturating_sub(self.tests.ex.view_rows.get().max(1));
        self.tests.ex.scroll = (self.tests.ex.scroll as i32 + rows).clamp(0, max as i32) as usize;
        self.request_redraw();
        true
    }

    /// Keys for the explorer's filter box.
    pub(crate) fn tests_filter_key(&mut self, ev: &crate::commands::KeyInput) -> bool {
        if !self.tests.ex.focused || !(self.sidebar_visible && self.sidebar_view == SidebarView::Tests) {
            return false;
        }
        let ex = &mut self.tests.ex;
        match ex.field.key(&mut ex.filter, ev, self.modifiers, false) {
            FieldEvent::Submit | FieldEvent::Cancel => ex.focused = false,
            FieldEvent::Edited => {
                ex.scroll = 0;
                self.tests.bump();
            }
            FieldEvent::Moved => {}
            FieldEvent::Ignored => self.field_fallthrough(ev),
        }
        self.request_redraw();
        true
    }

    // ------------------------------------------------------------ explorer

    fn tests_rebuild_rows(&mut self) {
        let t = &self.tests;
        let root = &self.workspace_root;
        let filter = t.ex.filter.to_lowercase();
        let mut paths: Vec<&PathBuf> = t.files.iter().filter(|(_, f)| f.runnables.iter().any(|r| r.is_test_like())).map(|(p, _)| p).collect();
        paths.sort();
        let mut rows: Vec<ExRow> = Vec::new();
        let (mut np, mut nf, mut ns, mut ntotal) = (0usize, 0usize, 0usize, 0usize);
        let mut file_rows: Vec<ExRow> = Vec::new();
        for p in paths {
            let ft = &t.files[p];
            let rel = p.strip_prefix(root).unwrap_or(p).to_string_lossy().to_string();
            let fkey = rel.clone();
            let mut kids: Vec<ExRow> = Vec::new();
            for r in ft.runnables.iter().filter(|r| r.is_test_like()) {
                let st = t.mark_state(p, r);
                if r.kind != RKind::Suite {
                    ntotal += 1;
                    match st {
                        MarkState::Passed => np += 1,
                        MarkState::Failed => nf += 1,
                        MarkState::Skipped => ns += 1,
                        _ => {}
                    }
                }
                let matches_filter = filter.is_empty() || r.id().to_lowercase().contains(&filter) || rel.to_lowercase().contains(&filter);
                if !matches_filter || (t.ex.failed_only && st != MarkState::Failed) {
                    continue;
                }
                let res = t.results.get(p).and_then(|m| m.get(&r.id()));
                let mut detail = res.and_then(|x| x.ms).map(fmt_ms).unwrap_or_default();
                if let Some(x) = res.filter(|x| x.cases > 1) {
                    detail = format!("{} cases · {detail}", x.cases);
                }
                kids.push(ExRow {
                    depth: 2 + r.parents.len() as u8,
                    level: if r.kind == RKind::Suite { 2 } else { 3 },
                    label: r.name.clone(),
                    detail,
                    state: st,
                    path: p.clone(),
                    id: Some(r.id()),
                    line: r.line,
                    open: true,
                    has_kids: r.kind == RKind::Suite,
                    kind: r.kind,
                });
            }
            if kids.is_empty() {
                continue;
            }
            let fstate = if kids.iter().any(|k| k.state == MarkState::Running) {
                MarkState::Running
            } else if kids.iter().any(|k| k.state == MarkState::Failed) {
                MarkState::Failed
            } else if kids.iter().filter(|k| k.level == 3).all(|k| k.state == MarkState::Passed || k.state == MarkState::Skipped) && kids.iter().any(|k| k.state == MarkState::Passed) {
                MarkState::Passed
            } else {
                MarkState::Idle
            };
            let open = !t.ex.collapsed.contains(&fkey) || !filter.is_empty() || t.ex.failed_only;
            let ntests = kids.iter().filter(|k| k.level == 3).count();
            let mut detail = format!("{} · {}", ft.framework.label(), ntests);
            if let Some(fc) = t.coverage.as_ref().filter(|_| t.coverage_on).and_then(|c| c.file(p)) {
                detail = format!("{:.0}% · {detail}", fc.percent());
            }
            file_rows.push(ExRow { depth: 1, level: 1, label: rel, detail, state: fstate, path: p.clone(), id: None, line: 0, open, has_kids: true, kind: RKind::Suite });
            if open {
                // Folded suites hide what is under them.
                let mut hide: Option<String> = None;
                for k in kids {
                    if let Some(h) = hide.as_ref() {
                        if k.id.as_deref().is_some_and(|id| id.starts_with(h.as_str())) {
                            continue;
                        }
                        hide = None;
                    }
                    let key = format!("{}#{}", fkey, k.id.as_deref().unwrap_or(""));
                    let folded = k.level == 2 && t.ex.collapsed.contains(&key);
                    if folded {
                        hide = Some(format!("{} › ", k.id.as_deref().unwrap_or("")));
                    }
                    file_rows.push(ExRow { open: !folded, ..k });
                }
            }
        }
        let name = root.file_name().and_then(|n| n.to_str()).unwrap_or("project").to_string();
        let root_state = if t.run.is_some() { MarkState::Running } else if nf > 0 { MarkState::Failed } else if np > 0 { MarkState::Passed } else { MarkState::Idle };
        let mut detail = format!("{ntotal} tests");
        if np + nf + ns > 0 {
            detail = format!("{np}/{ntotal} passed");
        }
        let root_open = !t.ex.collapsed.contains("");
        rows.push(ExRow { depth: 0, level: 0, label: name, detail, state: root_state, path: root.clone(), id: None, line: 0, open: root_open, has_kids: true, kind: RKind::Suite });
        if root_open {
            rows.extend(file_rows);
        }
        let mut cov_rows: Vec<(String, f64, usize, usize, PathBuf)> = Vec::new();
        if let Some(c) = t.coverage.as_ref().filter(|_| t.coverage_on) {
            for (p, fc) in &c.files {
                if fc.total() == 0 {
                    continue;
                }
                let rel = p.strip_prefix(root).unwrap_or(p).to_string_lossy().to_string();
                if !filter.is_empty() && !rel.to_lowercase().contains(&filter) {
                    continue;
                }
                cov_rows.push((rel, fc.percent(), fc.covered(), fc.total(), p.clone()));
            }
            cov_rows.sort_by(|a, b| a.0.cmp(&b.0));
        }
        let generation = self.tests.generation;
        let ex = &mut self.tests.ex;
        ex.rows = rows;
        ex.cov_rows = cov_rows;
        ex.rows_gen = generation + 1;
        if ex.selected.is_some_and(|s| s >= ex.rows.len()) {
            ex.selected = None;
        }
        ex.scroll = ex.scroll.min(ex.rows.len().saturating_sub(1));
    }

    // ------------------------------------------------------------ coverage

    pub(crate) fn tests_toggle_coverage(&mut self) {
        if self.tests.coverage.is_none() {
            self.toast(ToastKind::Info, "No coverage loaded: Run with Coverage, or Load Coverage File…");
            return;
        }
        self.tests.coverage_on = !self.tests.coverage_on;
        self.tests.bump();
        self.request_redraw();
    }

    /// Load Coverage File…: the coverage files in the project, in a list
    /// (and a file dialog for one elsewhere).
    pub(crate) fn tests_load_coverage_pick(&mut self) {
        let names = ["lcov.info", "coverage.json", "coverage.xml", "cobertura.xml", "cobertura-coverage.xml", "cover.out", "coverage.out"];
        let mut found: Vec<PathBuf> = self.workspace_files.iter().filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| names.contains(&n) || n.ends_with(".lcov"))).cloned().collect();
        for n in names {
            for d in ["", "coverage"] {
                let p = self.workspace_root.join(d).join(n);
                if p.is_file() && !found.contains(&p) {
                    found.push(p);
                }
            }
        }
        found.sort();
        let root = self.workspace_root.clone();
        let mut items: Vec<String> = found.iter().map(|p| p.strip_prefix(&root).unwrap_or(p).to_string_lossy().to_string()).collect();
        let mut details: Vec<String> = found.iter().map(|_| "coverage file".to_string()).collect();
        items.push("Browse…".into());
        details.push("pick a file (lcov.info, coverage.json, Cobertura XML, Go profile)".into());
        self.tests.cov_pick = found;
        self.open_pick(crate::PickKind::Coverage, "Load coverage from…", items, details, None);
    }

    pub(crate) fn tests_coverage_picked(&mut self, idx: usize) {
        let path = match self.tests.cov_pick.get(idx).cloned() {
            Some(p) => p,
            None => {
                if crate::dialog_suppressed("Load Coverage File… (file dialog)") {
                    return;
                }
                match rfd::FileDialog::new().set_directory(&self.workspace_root).pick_file() {
                    Some(p) => p,
                    None => return,
                }
            }
        };
        self.tests_load_coverage(path);
    }

    pub(crate) fn tests_load_coverage(&mut self, path: PathBuf) {
        let root = self.workspace_root.clone();
        let proxy = self.proxy.clone();
        std::thread::spawn(move || {
            let r = crate::coverage::load_file(&path, &root);
            let _ = proxy.send_event(UserEvent::Tests(TestEvent::CoverageLoaded(r)));
        });
    }

    // ------------------------------------------------------------ harness

    /// Test hooks (`cmd tests:…`): `gutter:LINE` (click the run mark on a
    /// 1-based line), `ctx:LINE:run|debug|coverage`, `row:N`, `rowrun:N`,
    /// `rowdebug:N`, `filter:TEXT`, `failed`, `scan`, `coverage:PATH`
    /// (load a coverage file), `wait` (no-op).
    pub(crate) fn tests_test_hook(&mut self, rest: &str) {
        let (verb, arg) = rest.split_once(':').unwrap_or((rest, ""));
        match verb {
            "gutter" => self.tests_click(TestHit::Gutter(arg.parse::<u32>().unwrap_or(1).saturating_sub(1), self.active_idx as u32)),
            "ctx" => {
                let (l, a) = arg.split_once(':').unwrap_or((arg, "run"));
                let path = self.active_file().path.clone();
                self.tests.ctx = Some((path, l.parse::<u32>().unwrap_or(1).saturating_sub(1)));
                self.tests_ctx_action(match a {
                    "debug" => TestAct::Debug,
                    "coverage" => TestAct::Coverage,
                    "file" => TestAct::RunFile,
                    _ => TestAct::Run,
                });
            }
            "row" => self.tests_click(TestHit::Row(arg.parse().unwrap_or(0))),
            "fold" => self.tests_click(TestHit::Fold(arg.parse().unwrap_or(0))),
            "rowrun" => self.tests_click(TestHit::RowRun(arg.parse().unwrap_or(0))),
            "rowdebug" => self.tests_click(TestHit::RowDebug(arg.parse().unwrap_or(0))),
            "filter" => {
                self.tests.ex.filter = arg.to_string();
                self.tests.ex.field = FieldState::at_end(arg);
                self.tests.bump();
            }
            "failed" => self.tests_click(TestHit::FailedOnly),
            "scan" => self.tests_scan(),
            "coverage" => self.tests_load_coverage(if Path::new(arg).is_absolute() { PathBuf::from(arg) } else { self.workspace_root.join(arg) }),
            _ => eprintln!("SCRIPT ! unknown tests hook {rest:?}"),
        }
        self.request_redraw();
    }

    pub(crate) fn tests_state_lines(&self) -> Vec<String> {
        let t = &self.tests;
        if t.files.is_empty() && t.run.is_none() && t.results.is_empty() && t.coverage.is_none() && t.log.is_empty() && t.ran == 0 {
            return Vec::new();
        }
        let rel = |p: &Path| p.strip_prefix(&self.workspace_root).unwrap_or(p).display().to_string();
        let mut out = Vec::new();
        out.push(format!(
            "STATE tests: files={} scanned={} scan_ms={:?} run={} chip={:?} coverage={} coverage_on={} watch={:?} explorer_rows={} filter={:?} failed_only={} selected={:?}",
            t.files.len(),
            t.scanned,
            t.last_scan_ms,
            t.run.as_ref().map(|r| format!("{}(seen_running={} line={:?})", r.label, r.seen_running, r.line)).unwrap_or_else(|| "none".into()),
            t.chip,
            t.coverage.as_ref().map(|c| format!("{:.1}%/{}files", c.percent(), c.files.len())).unwrap_or_else(|| "none".into()),
            t.coverage_on,
            t.watch.as_deref().map(rel),
            t.ex.rows.len(),
            t.ex.filter,
            t.ex.failed_only,
            t.ex.selected,
        ));
        for l in t.log.iter().rev().take(8).rev() {
            out.push(format!("STATE tests-log: {l}"));
        }
        // Each pane's file: its runnables, marks, coverage.
        for v in &t.view.panes {
            if let Some(ft) = t.files.get(&v.path) {
                out.push(format!("STATE tests-file: {} lang={:?} framework={} runnables={}", rel(&v.path), ft.lang, ft.framework.label(), ft.runnables.len()));
            }
            if !v.marks.is_empty() {
                let m: Vec<String> = v.marks.iter().map(|m| format!("{}:{:?}:{}", m.line + 1, m.kind, m.state.label())).collect();
                let folds: Vec<u32> = self.files.iter().find(|f| f.path == v.path && f.is_doc()).map(|f| f.editor.folds.ranges().iter().map(|r| r.0 + 1).collect()).unwrap_or_default();
                out.push(format!("STATE tests-gutter: {} [{}] folds={folds:?}", rel(&v.path), m.join(" ")));
            }
            if !v.cov.is_empty() {
                let covered = v.cov.iter().filter(|c| c.1 > 0).count();
                let unc: Vec<String> = v.cov.iter().filter(|c| c.1 == 0).take(12).map(|c| (c.0 + 1).to_string()).collect();
                out.push(format!("STATE tests-cov: {} lines={} covered={} uncovered=[{}]", rel(&v.path), v.cov.len(), covered, unc.join(",")));
            }
        }
        let mut res: Vec<(&PathBuf, &HashMap<String, TResult>)> = t.results.iter().collect();
        res.sort_by(|a, b| a.0.cmp(b.0));
        // The first few files' results (a project run has hundreds).
        for (p, m) in res.into_iter().take(4) {
            let mut ids: Vec<(&String, &TResult)> = m.iter().collect();
            ids.sort_by(|a, b| a.0.cmp(b.0));
            for (id, r) in ids.into_iter().take(40) {
                out.push(format!(
                    "STATE tests-result: {} :: {id} = {:?}{}{}",
                    rel(p),
                    r.state,
                    r.message.as_ref().map(|m| format!(" msg={m:?}")).unwrap_or_default(),
                    r.at.as_ref().map(|(f, l)| format!(" at={}:{}", rel(f), l + 1)).unwrap_or_default()
                ));
            }
        }
        for (p, src, n) in self.line_notes.all_shown() {
            if src == NoteSource::Tests {
                out.push(format!("STATE tests-note: {}:{} {:?} {}", rel(p), n.line + 1, n.kind, n.text));
            }
        }
        let mut probs: Vec<String> = self.project_diags.values().flat_map(|(p, d)| d.iter().filter(|x| x.server == "tests").map(move |x| format!("{}:{} {}", rel(p), x.start_line + 1, x.message))).collect();
        probs.sort();
        for pr in probs {
            out.push(format!("STATE tests-problem: {pr}"));
        }
        for (i, r) in t.ex.rows.iter().enumerate().take(30) {
            out.push(format!("STATE tests-row {i}: {}{} [{}] {}", "  ".repeat(r.depth as usize), r.label, r.state.label(), r.detail));
        }
        for (i, r) in t.ex.cov_rows.iter().enumerate().take(10) {
            out.push(format!("STATE tests-covrow {i}: {} {:.1}% ({}/{})", r.0, r.1, r.2, r.3));
        }
        out
    }
}

/// `path` / `path#id`.
fn row_key(r: &ExRow) -> String {
    if r.level == 0 {
        return String::new();
    }
    let rel = r.label.clone();
    match &r.id {
        Some(id) => format!("{}#{id}", r.path.display()),
        None => rel,
    }
}

/// A name with placeholders matches a case's name.
fn param_matches(template: &str, name: &str) -> bool {
    let pat = format!("^{}$", template_regex(template));
    regex::Regex::new(&pat).is_ok_and(|re| re.is_match(name))
}

fn template_regex(t: &str) -> String {
    let re = regex::Regex::new(r"%[sdifjoOp#%]|\$\{[^}]*\}|\$[A-Za-z_][A-Za-z0-9_.]*").unwrap();
    let mut out = String::new();
    let mut last = 0;
    for m in re.find_iter(t) {
        out.push_str(&regex::escape(&t[last..m.start()]));
        out.push_str(".*");
        last = m.end();
    }
    out.push_str(&regex::escape(&t[last..]));
    out
}

/// A project-wide run for a runner given too many files to list: one
/// selection (in the files' common folder) the runner expands itself.
fn project_sel(sels: &[Selection]) -> Vec<Selection> {
    let mut common: Option<PathBuf> = None;
    for s in sels {
        let dir = s.file.parent().unwrap_or(Path::new("/")).to_path_buf();
        common = Some(match common {
            None => dir,
            Some(c) => {
                let mut c = c;
                while !dir.starts_with(&c) {
                    if !c.pop() {
                        break;
                    }
                }
                c
            }
        });
    }
    vec![Selection { file: common.unwrap_or_default().join(rn::PROJECT_FILE), items: Vec::new() }]
}

fn report_path(r: &rn::Report) -> &Path {
    match r {
        rn::Report::Junit(p) | rn::Report::JestJson(p) | rn::Report::CargoText(p) | rn::Report::GoText(p) | rn::Report::UnittestText(p) | rn::Report::DartJson(p) | rn::Report::BunJunit(p, _) => p,
    }
}

fn launch_kind_lldb() -> crate::launch::Kind {
    crate::launch::Kind::Lldb
}

trait FailFirst {
    fn min_by_fail(self, other: TState) -> TState;
}

impl FailFirst for TState {
    /// Folding cases: any failure fails it; all skipped is skipped.
    fn min_by_fail(self, other: TState) -> TState {
        match (self, other) {
            (TState::Failed, _) | (_, TState::Failed) => TState::Failed,
            (TState::Skipped, TState::Skipped) => TState::Skipped,
            _ => TState::Passed,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn params_selection_and_folding() {
        assert!(param_matches("adds %i + %i", "adds 1 + 2"));
        assert!(param_matches("deep ${x}", "deep 5"));
        assert!(param_matches("case $name", "case two words"));
        assert!(!param_matches("adds %i", "subtracts 1"));
        let sels = vec![Selection { file: "/p/a/x.test.js".into(), items: vec![] }, Selection { file: "/p/b/c/y.test.js".into(), items: vec![] }];
        assert_eq!(project_sel(&sels)[0].file, PathBuf::from("/p/*"));
        assert_eq!(TState::Passed.min_by_fail(TState::Failed), TState::Failed);
        assert_eq!(TState::Skipped.min_by_fail(TState::Skipped), TState::Skipped);
        assert_eq!(TState::Skipped.min_by_fail(TState::Passed), TState::Passed);
        assert_eq!((fmt_ms(0.05), fmt_ms(0.52), fmt_ms(12.4), fmt_ms(2500.0)), ("<0.1 ms".into(), "0.5 ms".into(), "12 ms".into(), "2.50 s".into()));
    }

    #[test]
    fn suite_marks_follow_their_tests() {
        let mut t = Tests::default();
        let p = PathBuf::from("/p/a.test.js");
        let suite = Runnable { line: 0, end_line: 9, kind: RKind::Suite, name: "math".into(), parents: vec![], param: false, skip: false };
        let res = |s| TResult { state: s, ms: None, message: None, at: None, detail: String::new(), cases: 1 };
        let mut m = HashMap::new();
        m.insert("math › adds".to_string(), res(TState::Passed));
        t.results.insert(p.clone(), m.clone());
        assert_eq!(t.mark_state(&p, &suite), MarkState::Passed);
        m.insert("math › nested › deep".to_string(), res(TState::Failed));
        t.results.insert(p.clone(), m);
        assert_eq!(t.mark_state(&p, &suite), MarkState::Failed);
        let other = Runnable { name: "top".into(), kind: RKind::Test, ..suite.clone() };
        assert_eq!(t.mark_state(&p, &other), MarkState::Idle);
    }
}
