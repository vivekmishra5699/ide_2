//! ide_2 native shell entry point. Phase 5 — multi-buffer + file tree + tabs.

// (`--features sysalloc`: the system allocator, so `heap`, `malloc_history`
// and Instruments can see who holds the Rust heap; slower, for diagnosis.)
#[cfg(not(feature = "sysalloc"))]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

mod ai;
mod ai_bridge;
mod browser_bridge;
mod canvas;
mod canvas_layout;
mod cli;
mod clone;
mod chat_extras;
mod claude_cli;
mod clip;
mod claude_debug;
mod threads;
mod threads_history;
mod commands;
mod dap;
mod debug_ui;
mod encoding;
mod explorer;
mod explorer_ops;
mod ext;
mod ext_compat;
mod ext_surface;
mod ext_ui;
mod ext_webview;
mod exthost;
mod field;
mod file_filter;
mod format;
mod git;
mod git_cli;
mod git_ui;
mod hunks;
mod blame_ui;
mod diff_git;
mod diff_model;
mod diff_syntax;
mod diff_tab;
mod agent_review;
mod inline_assist;
mod gpu_buf;
mod hot_exit;
mod file_icons;
mod icons;
mod image;
mod image_tabs;
mod imageview;
mod imgdecode;
mod inspect;
mod inspect_match;
mod keymap;
mod keymap_app;
mod keymap_editor;
mod keymap_file;
mod keymap_when;
mod launch;
mod line_notes;
mod lightbulb;
mod word_complete;
mod live_values;
mod lsp;
mod lsp_sync;
mod lsp_ui;
mod onboarding;
mod outline;
mod outline_ui;
mod menu;
mod native_menu;
mod notify;
mod perf_probe;
mod problems_view;
mod problems_filter;
mod profile_data;
mod profiler;
mod quad;
mod renderer;
mod resources;
mod rt;
mod scan;
mod search;
mod search_ui;
mod smooth_scroll;
mod polish;
mod zen;
mod jump;
mod pdf;
mod qa_hooks;
mod session;
mod setup_check;
mod settings;
mod settings_app;
mod settings_layers;
mod editorconfig;
mod inline_policy;
mod secrets;
mod vscode_import;
mod tabs;
mod panes;
mod panes_app;
mod ssr;
mod ssr_ui;
mod source_map;
mod syntax;
mod markdown;
mod native;
mod tasks;
mod runnables;
mod test_report;
mod coverage;
mod test_ui;
mod tasks_ui;
mod terminal;
mod term_links;
mod term_shell;
mod term_ui;
mod theme;
mod timeline;
mod tools;
mod text;
mod text_prefs;
mod tree;
mod vim_app;
#[cfg(test)]
mod visual;
mod watcher;
mod web_view;
mod webdev;
mod workspace_store;

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use ide_buffer::{Buffer, BufferId};
use ide_editor::Editor;
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};

use commands::KeyInput;
use field::{FieldEvent, FieldState};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, ModifiersState, NamedKey};
use winit::window::{Cursor, CursorIcon, Window, WindowId};

use ai::ChatPanel;
use dap::{DapBridge, DebugSession, DebugState};
use ide_dap_client::types::{StackFrame as DapFrame, Variable as DapVar};
use settings::{Settings, SettingsPanel};
use lsp::{CompletionItem, Diagnostic, LspBridge};
use renderer::{line_height, HitTarget, OverlayHit, Renderer, SidebarArgs};
use terminal::TerminalSession;

const INITIAL_SIZE: LogicalSize<f64> = LogicalSize::new(1280.0, 800.0);

const CURSOR_BLINK_PERIOD: Duration = Duration::from_millis(500);
const CURSOR_SOLID_AFTER_INPUT: Duration = Duration::from_millis(500);
/// How often the event loop looks in while nothing is animating.
const IDLE_HEARTBEAT: Duration = Duration::from_millis(1000);
const HOVER_DEBOUNCE: Duration = Duration::from_millis(500);

/// `(language, workspace root it was started for, outcome)` of a background
/// language-server start.
type LspStartResult = (&'static str, PathBuf, Result<LspBridge, lsp::StartError>);

/// A file read and decoded on a worker thread (see `App::open_file_bg`).
type LoadedText = Result<(Buffer, encoding::TextEncoding), encoding::OpenError>;

/// Hands a worker's result through `UserEvent` (which must be `Clone`).
pub struct Handoff<T>(Arc<std::sync::Mutex<Option<T>>>);

impl<T> Clone for Handoff<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<T> Handoff<T> {
    fn new(v: T) -> Self {
        Self(Arc::new(std::sync::Mutex::new(Some(v))))
    }
    fn take(&self) -> Option<T> {
        self.0.lock().ok()?.take()
    }
}

impl<T> std::fmt::Debug for Handoff<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Handoff")
    }
}

/// Background git work besides push / pull (`App::git_job`).
#[derive(Debug, Clone)]
pub enum GitJob {
    /// `git stash push` (with untracked files: `-u`).
    Stash { untracked: bool },
    /// `git stash pop|apply|drop <name>`.
    StashOp { op: u8, name: String },
    /// `git stash list`, to pick one for `op`.
    ListStashes { op: u8 },
    /// `git log` (for one file, if given), to pick a commit.
    Log { file: Option<PathBuf> },
    /// `git show <hash>`, opened as a read-only diff tab.
    Show { hash: String },
}

/// An in-place edit in the explorer (see `App::explorer_start_new`).
pub struct TreeEdit {
    pub kind: TreeEditKind,
    pub text: String,
    pub field: field::FieldState,
    /// Why the name can't be used (shown under the row).
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum TreeEditKind {
    New { dir: PathBuf, is_dir: bool },
    Rename { path: PathBuf },
}

/// At most one redraw per this for language-server progress text.
const PROGRESS_REDRAW_EVERY: std::time::Duration = std::time::Duration::from_millis(125);

/// Files at least this big are read off the UI thread when opened by hand.
const BG_OPEN_BYTES: u64 = 4 << 20;

#[derive(Debug, Clone)]
pub enum UserEvent {
    /// `tsc --noEmit` finished: its errors by file.
    TsCheckDone { found: Vec<(PathBuf, Vec<Diagnostic>)>, failed: Option<String> },
    /// A git command run in the background finished (`App::git_job`).
    GitJobDone { job: GitJob, result: Result<String, String> },
    /// A file copy started from the explorer progressed or finished.
    Explorer(explorer::ExplorerEvent),
    /// A macOS menu bar item was chosen.
    #[cfg(target_os = "macos")]
    NativeMenu(native_menu::MenuChoice),
    /// Something finished off the UI thread and only needs a frame drawn
    /// (a background syntax parse).
    Redraw,
    /// A large file finished loading in the background.
    FileLoaded { path: PathBuf, text: Handoff<LoadedText> },
    /// Something for the Extensions view arrived (search results, an icon,
    /// a finished install…).
    Ext(ext_ui::ExtEvent),
    /// Something from the extension host that isn't LSP (`exthost.rs`).
    ExtHost(exthost::HostEvent),
    /// A page in an extension's webview sent something.
    ExtWebview { id: u32, body: String },
    /// The Code Canvas's workers: the map's layout, files as they are
    /// highlighted, a definition lookup's answer.
    Canvas(canvas::CanvasEvent),
    /// Clone, import and setup-check results (`onboarding.rs`).
    Onboard(onboarding::OnbEvent),
    /// A picture for the image tab holding texture `key` was decoded.
    ImageLoaded { key: u64, svg_scale: f32, image: Handoff<image_tabs::LoadedImage> },
    /// An SVG was rasterized again at `scale` (its zoom changed).
    SvgRaster { key: u64, scale: f32, image: Handoff<imgdecode::Decoded> },
    /// The full set of `server`'s diagnostics for one file.
    Diagnostics {
        file_uri: String,
        server: &'static str,
        diagnostics: Vec<Diagnostic>,
    },
    HoverResult {
        file_uri: String,
        line: u32,
        col: u32,
        contents: String,
        /// Which hover request this answers (several servers may answer
        /// one; their contents are shown together).
        seq: u64,
        server: &'static str,
    },
    CompletionResult {
        file_uri: String,
        server: &'static str,
        anchor_line: u32,
        anchor_col: u32,
        items: Vec<CompletionItem>,
        /// The server truncated the list: ask again as more is typed.
        incomplete: bool,
    },
    /// Details for a completion item (`completionItem/resolve`).
    CompletionResolved {
        file_uri: String,
        server: &'static str,
        label: String,
        documentation: Option<String>,
        detail: Option<String>,
        additional_edits: Vec<lsp::TextEdit>,
        /// The item was already inserted: apply `additional_edits` now.
        apply: bool,
    },
    /// A code action, now with its edit.
    CodeActionResolved {
        action: lsp::CodeAction,
    },
    /// Result of Organize Imports / Fix All: the action to apply, if any.
    SourceActionResult {
        file_uri: String,
        server: &'static str,
        action: Option<lsp::CodeAction>,
        then_save: bool,
    },
    /// Colour swatches for a document (as of buffer `version`).
    DocumentColors {
        file_uri: String,
        server: &'static str,
        version: u64,
        colors: Vec<lsp::InlayHint>,
    },
    /// The page logged something (console.*, uncaught errors).
    WebConsole {
        level: String,
        text: String,
        source: Option<String>,
    },
    /// The page called `console.clear()`.
    WebConsoleCleared,
    /// A promise typed into the console's input line settled.
    WebReplResult {
        text: String,
        error: bool,
    },
    /// A request the page made finished.
    WebNet(Box<NetEntry>),
    /// Live Values: a batch of the page's console calls, errors, requests
    /// and React renders with their call sites (JSON, see `live_values.rs`).
    LiveValues(String),
    /// Live Values: a page script's source map (or file) was worked out.
    LiveValuesResolved(Box<live_values::Resolved>),
    /// A profiled run's profile was read (`profiler.rs`).
    ProfileLoaded(Box<profiler::Loaded>),
    /// Runnables found, a test run's results, coverage (`test_ui.rs`).
    Tests(test_ui::TestEvent),
    /// Inspect to Source: the page picked an element, a stylesheet was
    /// resolved, a snapshot arrived… (`inspect.rs`).
    Inspect(Box<inspect::Msg>),
    /// The value of an expression typed into the console's input line.
    ReplValue {
        json: String,
    },
    /// A server asked the editor to make edits; answer through `reply`.
    LspApplyEdit {
        edits: lsp::WorkspaceEdits,
        label: String,
        reply: lsp::ReplySlot,
    },
    /// A language server's process ended.
    LspExited {
        lang: &'static str,
    },
    /// A pull-diagnostics server asked for its diagnostics to be fetched
    /// again.
    LspDiagnosticRefresh {
        lang: &'static str,
    },
    /// Vue's server wants the TypeScript server's answer to `command`.
    TsserverRequest {
        from: &'static str,
        id: serde_json::Value,
        command: String,
        args: serde_json::Value,
    },
    DefinitionResult {
        target_uri: String,
        line: u32,
        col: u32,
        /// Every location found (the picker lists several).
        all: Vec<lsp::Location>,
    },
    /// Inlay hints for lines `[start_line, end_line)` of a document, as of
    /// buffer `version`.
    InlayHints {
        file_uri: String,
        version: u64,
        start_line: u32,
        end_line: u32,
        /// `None` when the request failed.
        hints: Option<Vec<lsp::InlayHint>>,
    },
    /// The Timeline's worker (or a terminal's shell integration) reports
    /// something (`timeline.rs`).
    Timeline(timeline::TlEvent),
    /// The user's `settings.json` changed on disk (`settings_app.rs`).
    SettingsFileChanged,
    /// `keybindings.json` changed on disk (`keymap_app.rs`).
    KeybindingsFileChanged,
    /// Files under the workspace changed on disk (see `watcher.rs`).
    FsChanged {
        paths: Vec<PathBuf>,
        /// Something was created, removed or renamed.
        structure: bool,
        /// The repository's own state (HEAD, index, refs) changed.
        git: bool,
    },
    /// PTY produced new output. App reads the latest grid snapshot on redraw.
    TerminalChanged,
    /// Another `ide2` process, or macOS (Open With, Dock drop), asks this
    /// window to open paths (`cli.rs`).
    CliRequest(cli::Request),
    /// A terminal's shell exited; its tab closes.
    TerminalExited {
        id: u32,
    },
    /// A language server finished starting in the background; the result
    /// waits in `App::lsp_ready_rx`.
    LspStarted,
    /// What a language server is busy with (installing, starting, indexing…);
    /// `None` when it is idle again. Shown in the status bar.
    LspProgress {
        lang: &'static str,
        text: Option<String>,
    },
    /// The Resource Meter's worker measured the processes, or the extension
    /// host sent its per-extension costs (`resources.rs`).
    Resources(resources::ResEvent),
    /// Background workspace walk finished (file finder / project search).
    /// The debug adapter wants the program run in a terminal
    /// (`runInTerminal`). `env` values of `None` unset the variable.
    DebugRunInTerminal {
        title: String,
        cwd: Option<PathBuf>,
        args: Vec<String>,
        env: Vec<(String, Option<String>)>,
    },
    /// `launch`/`attach` failed (the adapter's message).
    DebugFailed {
        message: String,
    },
    /// A tool install the debugger was waiting on finished.
    DebugToolReady {
        target: DebugTarget,
        result: Result<(), String>,
    },
    /// A C / C++ build for debugging finished: its output, then the
    /// program to debug (or why there is none).
    DebugBuilt {
        output: String,
        result: Result<PathBuf, String>,
    },
    /// Program or adapter output (DAP `output` event).
    DebugOutput {
        category: String,
        text: String,
    },
    /// A Debug Console expression was evaluated.
    DebugEvalResult {
        expression: String,
        result: Result<String, String>,
    },
    /// `flutter devices` finished.
    FlutterDevices {
        result: Result<Vec<tools::FlutterDevice>, String>,
    },
    /// An external formatter (Prettier, Ruff, Black) finished.
    ExternalFormatted {
        uri: String,
        version: u64,
        result: Result<String, String>,
    },
    /// Project search: results from its worker threads (`search.rs`).
    Search(search::SearchEvent),
    /// Structural search: a compiled pattern, results, a rescanned file.
    Ssr(ssr_ui::SsrEvent),
    /// Go-to locations, workspace symbols, document highlights, rename
    /// edits (`lsp_ui.rs`).
    LspUi(lsp_ui::LspUiEvent),
    /// Outlines from the worker, server symbols, call hierarchy
    /// (`outline_ui.rs`).
    Outline(outline_ui::OutlineEvent),
    WorkspaceScanned {
        root: PathBuf,
        files: Vec<PathBuf>,
        /// The safety ceiling (`scan::MAX_WORKSPACE_FILES`) was hit.
        truncated: bool,
    },
    /// DAP adapter reported the program stopped (breakpoint, step, pause...).
    /// The bridge then fires a stack-trace request whose result is
    /// `DebugStoppedAt`.
    DebugStopped {
        thread_id: u32,
        reason: String,
    },
    /// Top-of-stack location for a stopped event, fetched asynchronously.
    DebugStoppedAt {
        thread_id: u32,
        file_path: Option<String>,
        /// 1-based DAP line.
        line: u32,
    },
    DebugContinued,
    DebugTerminated,
    /// The debugged program's exit code (DAP `exited`).
    DebugExitCode {
        code: i64,
    },
    DebugStackFrames {
        frames: Vec<DapFrame>,
    },
    DebugVariables {
        frame_id: u32,
        vars: Vec<DapVar>,
    },
    DebugVariableChildren {
        path: Vec<usize>,
        vars: Vec<DapVar>,
    },
    /// Watches, hover values, breakpoint verification… (`debug_ui.rs`).
    DebugUi(debug_ui::DbgEvent),
    /// LLM reply for the chat panel (real or stub), delivered all at once.
    ChatAssistantReply {
        content: String,
    },
    /// An incremental streamed chunk for the in-progress assistant message.
    ChatAssistantDelta {
        content: String,
    },
    /// Marks the end of a streamed assistant message.
    ChatAssistantDone,
    /// Formatting edits for a document, to apply to its buffer.
    FormattingResult {
        file_uri: String,
        edits: Vec<lsp::TextEdit>,
        /// Buffer version the edits were computed for.
        version: u64,
    },
    /// Symbol outline for a document, used by the Go to Symbol overlay.
    SymbolsResult {
        file_uri: String,
        symbols: Vec<lsp::SymbolInfo>,
    },
    /// GitHub returned a device code: show it and the URL for the user to visit.
    CopilotDeviceCode {
        user_code: String,
        verification_uri: String,
    },
    CopilotSignedIn {
        username: String,
        plan: String,
    },
    CopilotSignedOut,
    CopilotModels {
        models: Vec<ai_bridge::ModelChoice>,
    },
    /// Any Copilot failure worth telling the user about.
    CopilotError {
        message: String,
    },
    /// Fresh repository status (branch, ahead/behind, per-file state).
    GitStatus {
        status: git::RepoStatus,
    },
    /// Gutter diff for one file's buffer against HEAD.
    GitDiff {
        path: PathBuf,
        diff: git::LineDiff,
    },
    /// Per-line blame for one file (HEAD version).
    GitBlame {
        path: PathBuf,
        lines: Vec<git::BlameLine>,
    },
    /// Outcome of a commit: `Ok(short_id)` or the failure reason.
    GitCommitDone {
        result: Result<String, String>,
    },
    GitError {
        message: String,
    },
    /// Commits through the `git` program, hunk staging, AI messages…
    /// (`git_ui.rs`).
    GitMore(git_ui::GitEvent),
    /// A diff tab's files loaded (`diff_tab.rs`).
    DiffTab(diff_tab::DiffEvent),
    /// The inline assistant's answer, Timeline snapshots for the per-hunk
    /// review of Claude's edits (`inline_assist.rs`, `agent_review.rs`).
    Assist(inline_assist::AssistEvent),
    /// A branch switch (or create + switch) succeeded.
    /// Diff view content for `path` (`staged`: index ↔ HEAD).
    GitDiffDoc {
        path: PathBuf,
        staged: bool,
        result: Result<git::DiffDoc, String>,
    },
    /// Discard finished: how many paths went back.
    GitDiscarded {
        paths: Vec<PathBuf>,
        result: Result<usize, String>,
    },
    /// Push / pull / fetch / sync finished.
    GitRemoteDone {
        op: git::RemoteOp,
        result: Result<String, String>,
    },
    GitCheckedOut {
        branch: String,
    },
    ReferencesResult {
        locations: Vec<lsp::Location>,
    },
    /// A workspace-wide edit to apply (rename, code action). `label` is
    /// toasted on success.
    WorkspaceEditResult {
        edits: lsp::WorkspaceEdits,
        label: String,
    },
    CodeActionsResult {
        anchor_line: u32,
        anchor_col: u32,
        actions: Vec<lsp::CodeAction>,
    },
    /// A server's code actions at a resting caret, for the lightbulb
    /// (`lightbulb.rs`): request number, a fix among them, another action.
    LightbulbResult {
        seq: u64,
        fix: bool,
        other: bool,
    },
    SignatureHelpResult {
        file_uri: String,
        line: u32,
        col: u32,
        signature: Option<lsp::SignatureInfo>,
    },
    LspError {
        message: String,
    },
    /// Embedded web view: a page started or finished loading.
    WebPageLoad {
        url: String,
        loading: bool,
        status: String,
    },
    /// Embedded web view: the page title changed.
    /// The address the browser panel was sent to can't be reached.
    BrowserLoadFailed {
        url: String,
        reason: String,
    },
    WebTitle {
        title: String,
    },
    /// A decoded browser screenshot ready to upload.
    BrowserFrame(std::sync::Arc<browser_bridge::Frame>),
    /// Periodic activity from the mirrored tab.
    BrowserActivity {
        url: String,
        console: Vec<ide_browser::ConsoleMessage>,
        network: Vec<ide_browser::NetworkEvent>,
    },
    BrowserStatus {
        text: String,
        error: bool,
    },
    BrowserEvalResult {
        text: String,
    },
    /// Claude Code session started: the model and permission mode in use.
    ClaudeInit {
        model: String,
        mode: String,
    },
    /// An event from the CLI of the panel's conversation `conv`: handled
    /// as that conversation's, whichever is in front (`threads.rs`).
    ClaudeConv {
        conv: u64,
        ev: Box<UserEvent>,
    },
    /// A notification about conversation `conv` was clicked: show it.
    ThreadsFocus {
        conv: u64,
    },
    /// The History view's listing or content search has results (`threads_history.rs`).
    ThreadsHistory(threads_history::HistoryEvent),
    /// Claude is thinking; `text` is the next piece of its reasoning
    /// summary (empty when the CLI only signals that it is thinking).
    ClaudeThinking {
        text: String,
    },
    /// The model and reasoning effort the session is running with.
    ClaudeSettings {
        model: String,
        effort: String,
    },
    /// How the context window is used: `(category, tokens, kind)`.
    ClaudeContext {
        total: u64,
        max: u64,
        percent: u32,
        categories: Vec<(String, u64, String)>,
    },
    /// MCP servers: `(name, status, error)`.
    ClaudeMcp {
        servers: Vec<(String, String, String)>,
    },
    /// Claude called one of the editor's own tools (`browser_*`). Answered
    /// with `ClaudeSession::respond_ide_tool`.
    ClaudeIdeTool {
        request_id: String,
        rpc_id: serde_json::Value,
        name: String,
        args: serde_json::Value,
    },
    /// A tool result carried a picture (base64).
    ClaudeToolImage {
        tool_use_id: String,
        media_type: String,
        data: String,
    },
    /// An editor tool finished (page script returned, load ended).
    IdeToolDone {
        request_id: String,
        rpc_id: serde_json::Value,
        text: String,
        is_error: bool,
    },
    /// The browser panel has had a frame to lay out: take the snapshot.
    IdeShotReady {
        request_id: String,
        rpc_id: serde_json::Value,
    },
    /// The snapshot, as PNG bytes.
    IdeShot {
        request_id: String,
        rpc_id: serde_json::Value,
        png: Result<Vec<u8>, String>,
    },
    /// A navigation Claude asked for has not reported finishing.
    IdeNavTimeout {
        request_id: String,
    },
    /// Where the program stopped, read for Claude's waiting `debug_*`
    /// calls (`to`: one call to answer instead).
    ClaudeDebugStop {
        generation: u64,
        to: Option<(String, serde_json::Value)>,
        info: Result<claude_debug::StopInfo, String>,
    },
    /// A `debug_*` call waiting for the program to stop has waited long
    /// enough.
    ClaudeDebugTimeout {
        token: u64,
    },
    /// Claude called a tool.
    ClaudeTool {
        id: String,
        name: String,
        input: serde_json::Value,
    },
    /// A tool call finished.
    ClaudeToolResult {
        id: String,
        output: String,
        is_error: bool,
    },
    /// Claude needs approval to use a tool.
    ClaudePermission {
        request_id: String,
        tool: String,
        tool_use_id: String,
        input: serde_json::Value,
        suggestion: Option<serde_json::Value>,
    },
    /// The CLI withdrew a pending approval request.
    ClaudePermissionCancel {
        request_id: String,
    },
    /// What this Claude Code install offers: slash commands, models, and
    /// the signed-in account (the reply to `initialize`).
    ClaudeInfo {
        commands: Vec<ai::SlashCommand>,
        models: Vec<ai::ClaudeModel>,
        account: String,
    },
    /// The slash-command list changed (a skill or plugin was added).
    ClaudeCommands {
        commands: Vec<ai::SlashCommand>,
    },
    /// A stored conversation, read back from disk to continue it.
    ClaudeTranscript {
        id: String,
        entries: Vec<claude_cli::TranscriptEntry>,
    },
    /// A turn ended.
    ClaudeTurnDone {
        /// Model round-trips in the turn; 0 for a command the CLI answered
        /// by itself.
        turns: u64,
        duration_ms: u64,
        cost_usd: f64,
        error: Option<String>,
    },
    /// A tool Claude used during the current turn (shown as an activity line).
    ChatToolActivity {
        text: String,
    },
    /// Ghost-text suggestion for the buffer at (`version`, `offset`).
    InlineCompletionResult {
        file_uri: String,
        version: u64,
        offset: usize,
        text: String,
    },
}

#[derive(Debug, Clone)]
pub struct HoverPopup {
    pub line: u32,
    pub col: u32,
    pub contents: String,
    /// The request it answers; answers from other servers to the same
    /// request are appended.
    pub seq: u64,
    pub servers: Vec<&'static str>,
    /// Problems under the pointer, shown above the servers' text.
    pub diags: Vec<Diagnostic>,
}

#[derive(Debug, Clone)]
pub struct CompletionPopup {
    /// Start of the word being completed: the popup hangs off it, and the
    /// text from here to the caret is the filter.
    pub anchor_line: u32,
    pub anchor_col: u32,
    /// The matches for what has been typed so far, best first (this is what
    /// is drawn).
    pub items: Vec<CompletionItem>,
    pub selected: usize,
    /// Everything the server sent, to re-filter from as typing continues.
    pub all: Vec<CompletionItem>,
    pub incomplete: bool,
    /// Items already sent for `completionItem/resolve` (server, label).
    pub resolve_sent: std::collections::HashSet<(&'static str, String)>,
}

/// Re-indent multi-line completion text: every line after the first gets
/// the current line's indentation `base`, and leading tabs become `unit`.
/// The caret `(offset, selected chars)` is moved along with the text.
fn adjust_indentation(text: &str, caret: Option<(usize, usize)>, base: &str, unit: &str) -> (String, Option<(usize, usize)>) {
    const MARK: char = '\u{E000}';
    const MARK_END: char = '\u{E001}';
    let mut marked: String = String::with_capacity(text.len() + 2);
    for (i, c) in text.chars().enumerate() {
        if let Some((at, len)) = caret {
            if i == at {
                marked.push(MARK);
            }
            if len > 0 && i == at + len {
                marked.push(MARK_END);
            }
        }
        marked.push(c);
    }
    if let Some((at, len)) = caret {
        let n = text.chars().count();
        if at == n {
            marked.push(MARK);
        }
        if len > 0 && at + len == n {
            marked.push(MARK_END);
        }
    }
    let mut out = String::with_capacity(marked.len() + 16);
    for (i, l) in marked.split('\n').enumerate() {
        if i > 0 {
            out.push('\n');
            out.push_str(base);
            let tabs = l.chars().take_while(|c| *c == '\t').count();
            for _ in 0..tabs {
                out.push_str(unit);
            }
            out.push_str(&l.chars().skip(tabs).collect::<String>());
        } else {
            out.push_str(l);
        }
    }
    let pos = |m: char| out.chars().position(|c| c == m);
    let new_caret = match (pos(MARK), caret) {
        (Some(a), Some((_, len))) => {
            let end = if len > 0 { pos(MARK_END).map(|e| e - 1).unwrap_or(a + len) } else { a };
            Some((a, end.saturating_sub(a)))
        }
        _ => None,
    };
    let cleaned: String = out.chars().filter(|c| *c != MARK && *c != MARK_END).collect();
    (cleaned, new_caret)
}

/// How well `candidate` matches the typed `prefix`: lower is better, `None`
/// is no match. Exact-case prefix, then any-case prefix, then the letters in
/// order anywhere (so `gtl` finds `get_total`).
fn completion_rank(prefix: &str, candidate: &str) -> Option<u32> {
    if prefix.is_empty() {
        return Some(0);
    }
    if candidate.starts_with(prefix) {
        return Some(0);
    }
    let (p, c) = (prefix.to_lowercase(), candidate.to_lowercase());
    if c.starts_with(&p) {
        return Some(1);
    }
    if c.contains(&p) {
        return Some(2);
    }
    let mut it = c.chars();
    p.chars().all(|pc| it.any(|cc| cc == pc)).then_some(3)
}

/// A snippet being filled in: Tab moves through its remaining tab stops
/// while the caret stays inside it.
pub struct SnippetSession {
    /// Buffer the snippet is in.
    buffer_id: u64,
    /// Start and end of each tab stop still to visit, tracked through edits.
    stops: Vec<(ide_buffer::anchor::Anchor, ide_buffer::anchor::Anchor)>,
    /// The snippet's own extent. Leaving it ends the session.
    range: (ide_buffer::anchor::Anchor, ide_buffer::anchor::Anchor),
}

/// Cmd+F in-file find state. Case-insensitive substring search; all
/// occurrences in the active buffer are highlighted, current match is
/// emphasized + auto-revealed.
#[derive(Debug, Clone, Default)]
pub struct FindBar {
    pub query: String,
    /// Replacement text (used when `replace_mode` is on).
    pub replace: String,
    /// Carets / selections of the two fields.
    pub query_field: FieldState,
    pub replace_field: FieldState,
    /// (start_char_offset, end_char_offset) for each match, in document order.
    pub matches: Vec<(usize, usize)>,
    pub current: usize,
    pub visible: bool,
    /// When true, the replace input row is shown and replace ops are enabled.
    pub replace_mode: bool,
    /// When true, keystrokes edit `replace`; otherwise they edit `query`.
    pub focus_replace: bool,
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub regex: bool,
    /// Set when `regex` is on and the pattern doesn't compile.
    pub regex_error: bool,
    /// Find in selection: matches only inside `scope` (char offsets, kept
    /// current through `scope_anchors`).
    pub in_selection: bool,
    pub scope: Option<(usize, usize)>,
    pub scope_anchors: Option<(ide_buffer::Anchor, ide_buffer::Anchor)>,
    /// ↑/↓ through earlier queries (`search_ui.rs`).
    pub hist: search::HistNav,
}

/// What the palette is listing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaletteMode {
    /// Cmd+P: workspace files (recent first).
    Files,
    /// Cmd+Shift+P (or `>` prefix): every command.
    Commands,
    /// Ctrl+G (or `:` prefix): go to line[:col].
    Line,
    /// Git branch picker: `items` are branch names.
    Branches,
    /// A list of choices for one action (`pick` says which); `items` are
    /// the labels, `details` an optional right-aligned note per item.
    Pick,
}

/// What a `PaletteMode::Pick` list chooses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickKind {
    ReopenEncoding,
    SaveEncoding,
    /// LF / CRLF for the active file (`text_prefs.rs`).
    EndOfLine,
    /// The status bar's indentation menu; `TabSize(tabs)` asks the size.
    Indentation,
    TabSize(bool),
    /// `App::pick_tasks[idx]`.
    RunTask,
    /// `App::pick_debug[idx]`.
    DebugTarget,
    /// `App::pick_devices[idx]`.
    FlutterDevice,
    /// A stash to apply (0), pop (1) or drop (2); items start with `stash@{n}`.
    Stash(u8),
    /// A commit to show; items start with its hash.
    Commit,
    /// Zoom level of the active picture ("Fit", "150%").
    ImageZoom,
    /// A colour theme, previewed while the selection moves.
    Theme,
    /// A file icon theme (`App::pick_icon_themes[idx]` is its key).
    IconTheme,
    /// A question from an extension: a message's buttons, a quick pick,
    /// or an input box (no items; Enter returns what was typed).
    HostAsk,
    /// The arguments to run the active file with (no items; Enter runs
    /// it with what was typed); `true`: with the profiler.
    RunArgs(bool),
    /// A branch to delete (0), or the new name of the current branch (1;
    /// no items, Enter renames) (`git_ui.rs`).
    GitBranch(u8),
    /// One of several places a "go to" found (`lsp_ui.pick_locations`).
    Location,
    /// The active buffer's language (`lsp_ui.rs`).
    Language,
    /// The debugger's lists (`debug_ui::dbg_picked`): 0 a process to
    /// attach to, 1 a thread.
    Debug(u8),
    /// A coverage file to load (`App::tests.cov_pick[idx]`; past the end:
    /// a file dialog).
    Coverage,
}

/// Cmd+P / Cmd+Shift+P / Ctrl+G palette state.
#[derive(Debug, Clone)]
pub struct CommandPalette {
    pub mode: PaletteMode,
    /// Query text (without the `>` / `:` mode prefix).
    pub query: String,
    /// Files: indices into `App.workspace_files`. Commands: indices into
    /// `commands`. Line: unused.
    pub matches: Vec<usize>,
    pub selected: usize,
    /// All commands, in registry order.
    pub commands: Vec<commands::Command>,
    /// Commands of extensions; `matches` refers to them as
    /// `PALETTE_EXT + index`.
    pub ext_commands: Vec<exthost::PaletteCommand>,
    /// Branches mode: the branch names, and the checked-out one.
    pub items: Vec<String>,
    pub current_item: Option<String>,
    /// Pick mode: which action, the per-item detail text and the prompt.
    pub pick: Option<PickKind>,
    pub details: Vec<String>,
    pub placeholder: String,
    /// Caret / selection in `query`.
    pub field: FieldState,
    /// Workspace root: file queries match the path below it, so the
    /// folders above the project can't produce hits.
    pub root: PathBuf,
    /// Files: the last query and what it matched (`file_filter.rs`).
    narrow: file_filter::Narrow,
}

/// `CommandPalette.matches` entry for the "create branch from query" row.
pub const PALETTE_CREATE: usize = usize::MAX;
/// `CommandPalette.matches` entries from here up are extension commands.
pub const PALETTE_EXT: usize = 1 << 24;

impl CommandPalette {
    fn new(mode: PaletteMode, all: &[PathBuf], recent: &[PathBuf]) -> Self {
        let mut p = Self {
            mode,
            query: String::new(),
            matches: Vec::new(),
            selected: 0,
            commands: commands::Command::all(),
            ext_commands: Vec::new(),
            items: Vec::new(),
            current_item: None,
            pick: None,
            details: Vec::new(),
            placeholder: String::new(),
            field: FieldState::default(),
            root: PathBuf::new(),
            narrow: Default::default(),
        };
        p.refilter(all, recent);
        p
    }

    /// The `path:line:col` suffix of a file query, if any.
    fn line_suffix(query: &str) -> (&str, Option<(u32, Option<u32>)>) {
        let Some(idx) = query.rfind(':') else { return (query, None) };
        let (head, tail) = query.split_at(idx);
        let tail = &tail[1..];
        // Allow `path:12:4`.
        let (h2, line_part, col_part) = if let Some(i2) = head.rfind(':') {
            let (h2, l) = head.split_at(i2);
            if l[1..].chars().all(|c| c.is_ascii_digit()) && !l[1..].is_empty() {
                (h2, &l[1..], Some(tail))
            } else {
                (head, tail, None)
            }
        } else {
            (head, tail, None)
        };
        if line_part.is_empty() || !line_part.chars().all(|c| c.is_ascii_digit()) {
            return (query, None);
        }
        let line: u32 = line_part.parse().unwrap_or(1);
        let col = col_part.and_then(|c| c.parse::<u32>().ok());
        (h2, Some((line, col)))
    }

    /// Recompute matches for the current query.
    fn refilter(&mut self, all: &[PathBuf], recent: &[PathBuf]) {
        self.selected = 0;
        match self.mode {
            PaletteMode::Line => {
                self.matches.clear();
            }
            PaletteMode::Pick => {
                let q = self.query.trim().to_lowercase();
                let mut scored: Vec<(usize, u32)> = self
                    .items
                    .iter()
                    .enumerate()
                    .filter_map(|(i, b)| {
                        let hay = format!("{} {}", b, self.details.get(i).map(String::as_str).unwrap_or("")).to_lowercase();
                        if q.is_empty() {
                            Some((i, i as u32))
                        } else if let Some(pos) = hay.find(&q) {
                            Some((i, pos as u32))
                        } else if subsequence(&q, &hay) {
                            Some((i, 1000 + hay.len() as u32))
                        } else {
                            None
                        }
                    })
                    .collect();
                scored.sort_by_key(|&(_, s)| s);
                self.matches = scored.into_iter().map(|(i, _)| i).collect();
            }
            PaletteMode::Branches => {
                let q = self.query.trim().to_lowercase();
                let mut scored: Vec<(usize, u32)> = self
                    .items
                    .iter()
                    .enumerate()
                    .filter_map(|(i, b)| {
                        let b = b.to_lowercase();
                        if q.is_empty() {
                            Some((i, i as u32))
                        } else if let Some(pos) = b.find(&q) {
                            Some((i, pos as u32))
                        } else if subsequence(&q, &b) {
                            Some((i, 1000 + b.len() as u32))
                        } else {
                            None
                        }
                    })
                    .collect();
                scored.sort_by_key(|&(_, s)| s);
                self.matches = scored.into_iter().map(|(i, _)| i).collect();
                let name = self.query.trim();
                let valid = !name.is_empty() && !name.contains(char::is_whitespace) && !name.contains("..");
                if valid && !self.items.iter().any(|b| b == name) {
                    self.matches.push(PALETTE_CREATE);
                }
            }
            PaletteMode::Commands => {
                let q = self.query.to_lowercase();
                let words: Vec<&str> = q.split_whitespace().collect();
                let score_of = |i: usize, hay: String| -> Option<(usize, u32)> {
                    if words.is_empty() {
                        return Some((i, i as u32));
                    }
                    let mut score = 0u32;
                    for w in &words {
                        if let Some(pos) = hay.find(w) {
                            score += pos as u32;
                        } else if subsequence(w, &hay) {
                            score += 500;
                        } else {
                            return None;
                        }
                    }
                    Some((i, score))
                };
                let mut scored: Vec<(usize, u32)> = self.commands.iter().enumerate().filter_map(|(i, c)| score_of(i, format!("{}: {}", c.category(), c.label()).to_lowercase())).collect();
                // Extension commands, after the editor's own on a tie.
                scored.extend(self.ext_commands.iter().enumerate().filter_map(|(i, c)| score_of(PALETTE_EXT + i, format!("{}: {}", c.category, c.label).to_lowercase())));
                scored.sort_by_key(|&(_, s)| s);
                self.matches = scored.into_iter().map(|(i, _)| i).collect();
            }
            PaletteMode::Files => {
                let (name_q, _) = Self::line_suffix(&self.query);
                let q = name_q.to_lowercase();
                if q.is_empty() {
                    // Recent files first (most recent at top), then the rest.
                    let mut out: Vec<usize> = Vec::new();
                    for r in recent.iter().rev() {
                        // Byte comparison (a path's `==` walks components:
                        // slow over 200,000 files per recent entry).
                        if let Some(i) = all.iter().position(|p| p.as_os_str() == r.as_os_str()) {
                            if !out.contains(&i) {
                                out.push(i);
                            }
                        }
                    }
                    for i in 0..all.len() {
                        if !out.contains(&i) {
                            out.push(i);
                        }
                        if out.len() >= 200 {
                            break;
                        }
                    }
                    self.matches = out;
                    return;
                }
                // Lowercased once per file list, narrowed while typing, on
                // all cores (`file_filter.rs`); same scores as before.
                self.matches = file_filter::filter(&self.root, all, recent, &q, &mut self.narrow);
            }
        }
    }
}

/// One project-wide search hit.
#[derive(Debug, Clone)]
pub struct SearchHit {
    pub path: PathBuf,
    /// 0-based line.
    pub line: u32,
    /// 0-based char column of the match start.
    pub col: u32,
    /// The full (trimmed) line text, for display.
    pub text: String,
}

/// Cmd+Shift+F project-wide text search overlay.
/// Transient notification shown bottom-right, auto-dismissed.
#[derive(Clone, Debug)]
pub struct Toast {
    pub text: String,
    pub kind: ToastKind,
    pub until: Instant,
    /// A button on the toast ("Undo"): its label, and the id
    /// `App::toast_button` gets when it is clicked.
    pub button: Option<(&'static str, u64)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToastKind {
    Info,
    Success,
    Error,
}

/// Which strip the browser panel's lower half shows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BrowserTab {
    Console,
    Network,
    /// Inspect to Source: the picked element's breadcrumb, source and styles.
    Element,
}

/// One console line in the browser panel (repeats of the same message
/// in a row are folded into `count`).
#[derive(Debug, Clone)]
pub struct ConsoleEntry {
    pub id: u64,
    /// `log`, `info`, `warn`, `error`, `debug`; `input` / `result` for the
    /// console's own input line.
    pub level: String,
    pub text: String,
    /// `file.js:12` where the page logged it.
    pub source: Option<String>,
    pub count: u32,
}

/// One request the page made.
#[derive(Debug, Clone, Default)]
pub struct NetEntry {
    pub id: u64,
    /// `response` or `failed`.
    pub kind: &'static str,
    pub method: Option<String>,
    pub url: Option<String>,
    pub status: Option<i64>,
    pub mime_type: Option<String>,
    /// `fetch`, `xhr`, `document`, `script`, `link` (CSS), `img`, `css`…
    pub initiator: String,
    pub duration_ms: Option<f64>,
    pub size: Option<u64>,
    pub error_text: Option<String>,
    pub request_headers: Vec<(String, String)>,
    pub request_body: Option<String>,
    pub response_headers: Vec<(String, String)>,
    /// Start of a text response (fetch/XHR).
    pub body: Option<String>,
    pub timestamp_ms: f64,
}

impl NetEntry {
    /// The Network filter group this request belongs to.
    pub fn group(&self) -> NetFilter {
        let mime = self.mime_type.as_deref().unwrap_or("");
        let url = self.url.as_deref().unwrap_or("").split(['?', '#']).next().unwrap_or("").to_ascii_lowercase();
        match self.initiator.as_str() {
            "fetch" | "xhr" | "xmlhttprequest" | "beacon" => NetFilter::Fetch,
            "document" | "navigation" | "iframe" => NetFilter::Doc,
            "script" => NetFilter::Js,
            "img" | "image" => NetFilter::Img,
            "link" | "css" if url.ends_with(".css") || mime.contains("css") || self.initiator == "css" => NetFilter::Css,
            _ if url.ends_with(".js") || url.ends_with(".mjs") => NetFilter::Js,
            _ if url.ends_with(".css") => NetFilter::Css,
            _ if [".png", ".jpg", ".jpeg", ".gif", ".webp", ".svg", ".avif", ".ico"].iter().any(|e| url.ends_with(e)) => NetFilter::Img,
            _ => NetFilter::Other,
        }
    }

    /// Short name for the list: the last path segment (and query).
    pub fn name(&self) -> String {
        let url = self.url.as_deref().unwrap_or("");
        let rest = url.split("://").nth(1).unwrap_or(url);
        let path = rest.find('/').map(|i| &rest[i..]).unwrap_or("/");
        let last = path.trim_end_matches('/').rsplit('/').next().unwrap_or("");
        if last.is_empty() {
            rest.split('/').next().unwrap_or(url).to_string()
        } else {
            last.to_string()
        }
    }

    /// The request as a `curl` command line.
    pub fn as_curl(&self) -> String {
        let q = |s: &str| format!("'{}'", s.replace('\'', "'\\''"));
        let mut out = format!("curl {}", q(self.url.as_deref().unwrap_or("")));
        let m = self.method.as_deref().unwrap_or("GET");
        if m != "GET" {
            out.push_str(&format!(" -X {m}"));
        }
        for (k, v) in &self.request_headers {
            out.push_str(&format!(" -H {}", q(&format!("{k}: {v}"))));
        }
        if let Some(b) = &self.request_body {
            out.push_str(&format!(" --data-raw {}", q(b)));
        }
        out
    }
}

/// Console level filter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogFilter {
    All,
    Errors,
    Warnings,
    Logs,
}

impl LogFilter {
    pub const ALL: [LogFilter; 4] = [LogFilter::All, LogFilter::Errors, LogFilter::Warnings, LogFilter::Logs];
    pub fn label(self) -> &'static str {
        match self {
            LogFilter::All => "All",
            LogFilter::Errors => "Errors",
            LogFilter::Warnings => "Warnings",
            LogFilter::Logs => "Logs",
        }
    }
    pub fn admits(self, level: &str) -> bool {
        match self {
            LogFilter::All => true,
            LogFilter::Errors => level == "error",
            LogFilter::Warnings => matches!(level, "warn" | "warning"),
            LogFilter::Logs => !matches!(level, "error" | "warn" | "warning"),
        }
    }
}

/// Network type filter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetFilter {
    All,
    Fetch,
    Doc,
    Js,
    Css,
    Img,
    Other,
}

impl NetFilter {
    pub const ALL: [NetFilter; 7] = [NetFilter::All, NetFilter::Fetch, NetFilter::Doc, NetFilter::Js, NetFilter::Css, NetFilter::Img, NetFilter::Other];
    pub fn label(self) -> &'static str {
        match self {
            NetFilter::All => "All",
            NetFilter::Fetch => "Fetch/XHR",
            NetFilter::Doc => "Doc",
            NetFilter::Js => "JS",
            NetFilter::Css => "CSS",
            NetFilter::Img => "Img",
            NetFilter::Other => "Other",
        }
    }
}

/// Page width the browser panel emulates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrowserDevice {
    /// The panel's own width.
    Responsive,
    Phone,
    Tablet,
}

impl BrowserDevice {
    pub fn width(self) -> Option<f32> {
        match self {
            BrowserDevice::Responsive => None,
            BrowserDevice::Phone => Some(390.0),
            BrowserDevice::Tablet => Some(820.0),
        }
    }
    pub fn next(self) -> Self {
        match self {
            BrowserDevice::Responsive => BrowserDevice::Phone,
            BrowserDevice::Phone => BrowserDevice::Tablet,
            BrowserDevice::Tablet => BrowserDevice::Responsive,
        }
    }
}

/// Embedded browser panel: mirrors the DevTools-controlled Chrome tab.
pub struct BrowserPanel {
    pub visible: bool,
    pub url_input: String,
    /// Caret / selection in `url_input`.
    pub url_field: FieldState,
    pub url_focused: bool,
    pub current_url: String,
    pub status: String,
    pub status_error: bool,
    pub connected: bool,
    pub console: Vec<ConsoleEntry>,
    pub network: Vec<NetEntry>,
    pub tab: BrowserTab,
    next_entry_id: u64,
    /// Height of the Console / Network strip, and whether it is folded
    /// down to its tab row.
    pub strip_h: f32,
    pub strip_collapsed: bool,
    /// Rows scrolled up from the newest (0 = following new output).
    pub console_scroll: usize,
    pub network_scroll: usize,
    /// Rows scrolled down in a request's details.
    pub detail_scroll: usize,
    pub level_filter: LogFilter,
    pub net_filter: NetFilter,
    /// Text filter for the visible tab.
    pub filter: String,
    pub filter_field: FieldState,
    pub filter_focused: bool,
    /// The console's input line (JavaScript run in the page).
    pub repl: String,
    pub repl_field: FieldState,
    pub repl_focused: bool,
    pub repl_history: Vec<String>,
    repl_hist_pos: Option<usize>,
    /// Console entries shown in full (stack traces, long objects).
    pub expanded: std::collections::HashSet<u64>,
    /// Highlighted console entry (copy / right-click target).
    pub selected: Option<u64>,
    /// Request whose details are shown instead of the list.
    pub net_selected: Option<u64>,
    /// Request a right-click menu is about.
    net_hover: Option<u64>,
    pub device: BrowserDevice,
    /// True once at least one frame has been uploaded.
    pub has_frame: bool,
    /// A page load is in progress.
    pub loading: bool,
    /// Title of the loaded page.
    pub title: String,
    /// The URL last asked for (URL bar, Retry).
    pub requested: String,
    /// That URL could not be reached: `(url, why)`. The panel shows this
    /// instead of the page until the next navigation.
    pub failed: Option<(String, String)>,
    /// Inspect to Source: the mode and the element last picked.
    pub inspect: inspect::Inspect,
}

impl BrowserPanel {
    /// Add a console line; the same message again right after it bumps its
    /// count instead. Output arriving while scrolled up keeps the view still.
    fn push_console(&mut self, level: String, text: String, source: Option<String>) {
        if let Some(last) = self.console.last_mut() {
            if last.level == level && last.text == text && last.source == source && !matches!(level.as_str(), "input" | "result") {
                last.count += 1;
                return;
            }
        }
        let id = self.next_entry_id;
        self.next_entry_id += 1;
        self.console.push(ConsoleEntry { id, level, text, source, count: 1 });
        if self.console_scroll > 0 {
            self.console_scroll += 1;
        }
        const CAP: usize = 2000;
        if self.console.len() > CAP {
            let n = self.console.len() - CAP;
            self.console.drain(..n);
        }
    }

    fn push_net(&mut self, mut e: NetEntry) {
        e.id = self.next_entry_id;
        self.next_entry_id += 1;
        self.network.push(e);
        if self.network_scroll > 0 {
            self.network_scroll += 1;
        }
        const CAP: usize = 2000;
        if self.network.len() > CAP {
            let n = self.network.len() - CAP;
            self.network.drain(..n);
        }
    }

    /// Forget the page's output (a new page, or Clear).
    fn clear_tab(&mut self, tab: BrowserTab) {
        match tab {
            BrowserTab::Console => {
                self.console.clear();
                self.console_scroll = 0;
                self.expanded.clear();
                self.selected = None;
            }
            BrowserTab::Network => {
                self.network.clear();
                self.network_scroll = 0;
                self.net_selected = None;
                self.detail_scroll = 0;
            }
            BrowserTab::Element => {
                self.inspect.pick = None;
                self.inspect.scroll = 0;
            }
        }
    }

    /// Console entries the filters let through.
    pub fn visible_console(&self) -> impl Iterator<Item = &ConsoleEntry> {
        let needle = self.filter.to_ascii_lowercase();
        self.console.iter().filter(move |m| self.level_filter.admits(&m.level) && (needle.is_empty() || m.text.to_ascii_lowercase().contains(&needle)))
    }

    /// Requests the filters let through.
    pub fn visible_network(&self) -> impl Iterator<Item = &NetEntry> {
        let needle = self.filter.to_ascii_lowercase();
        self.network.iter().filter(move |e| {
            (self.net_filter == NetFilter::All || e.group() == self.net_filter) && (needle.is_empty() || e.url.as_deref().unwrap_or("").to_ascii_lowercase().contains(&needle))
        })
    }

    fn new() -> Self {
        Self {
            visible: false,
            url_input: String::new(),
            url_field: FieldState::default(),
            url_focused: false,
            current_url: String::new(),
            status: String::new(),
            status_error: false,
            connected: false,
            console: Vec::new(),
            network: Vec::new(),
            tab: BrowserTab::Console,
            next_entry_id: 1,
            strip_h: 220.0,
            strip_collapsed: false,
            console_scroll: 0,
            network_scroll: 0,
            detail_scroll: 0,
            level_filter: LogFilter::All,
            net_filter: NetFilter::All,
            filter: String::new(),
            filter_field: FieldState::default(),
            filter_focused: false,
            repl: String::new(),
            repl_field: FieldState::default(),
            repl_focused: false,
            repl_history: Vec::new(),
            repl_hist_pos: None,
            expanded: std::collections::HashSet::new(),
            selected: None,
            net_selected: None,
            net_hover: None,
            device: BrowserDevice::Responsive,
            has_frame: false,
            loading: false,
            title: String::new(),
            requested: String::new(),
            failed: None,
            inspect: inspect::Inspect::default(),
        }
    }
}

/// One entry in a right-click menu.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CtxAction {
    // Editor
    Cut,
    Copy,
    Paste,
    SelectAll,
    GoToDefinition,
    GoToTypeDefinition,
    GoToImplementation,
    GoToDeclaration,
    FindReferences,
    RenameSymbol,
    FormatDocument,
    CodeActions,
    // Git (editor)
    GitOpenChanges,
    GitRevertChange,
    GitOpenFile,
    /// Commit menu and hunk actions (`git_ui.rs`).
    Git(git_ui::GitMenuItem),
    // Browser Console / Network
    BrowserCopy,
    BrowserCopyAll,
    BrowserCopyUrl,
    BrowserCopyCurl,
    BrowserCopyResponse,
    BrowserClearTab,
    /// A bottom-panel tab the strip had no room for (its "…" menu).
    ShowPanel(BottomTab),
    // File tree (path in `CtxMenu::path`)
    NewFileHere,
    NewFolderHere,
    RenameFile,
    DeleteFile,
    CopyPath,
    CopyRelativePath,
    RevealInFinder,
    // File tree, on the whole selection (`explorer.rs`)
    TreeCut,
    TreeCopy,
    TreePaste,
    TreeDuplicate,
    OpenInTerminal,
    CollapseAll,
    RefreshTree,
    /// A tab's right-click menu (`tabs.rs`).
    Tab(tabs::TabAct),
    /// Project search limited to this folder (`search_ui::search_in_folder`).
    FindInFolder,
    /// Compare two files: remember this one, then diff another against
    /// it (`diff_tab.rs`).
    SelectForCompare,
    CompareWithSelected,
    /// Breakpoints, Run to Cursor, watches… (`debug_ui.rs`).
    Dbg(debug_ui::DbgAct),
    /// A run mark's menu: Run / Debug / Run with Coverage (`test_ui.rs`).
    Test(test_ui::TestAct),
    /// The inline assistant: 0 open it, 1 explain, 2 fix (`inline_assist.rs`).
    Assist(u8),
    /// Visual divider; not clickable.
    Separator,
}

impl CtxAction {
    pub fn label(self) -> &'static str {
        match self {
            CtxAction::Cut => "Cut",
            CtxAction::Copy => "Copy",
            CtxAction::Paste => "Paste",
            CtxAction::SelectAll => "Select All",
            CtxAction::GoToDefinition => "Go to Definition",
            CtxAction::GoToTypeDefinition => "Go to Type Definition",
            CtxAction::GoToImplementation => "Go to Implementations",
            CtxAction::GoToDeclaration => "Go to Declaration",
            CtxAction::FindReferences => "Find All References",
            CtxAction::RenameSymbol => "Rename Symbol",
            CtxAction::FormatDocument => "Format Document",
            CtxAction::CodeActions => "Code Actions…",
            CtxAction::GitOpenChanges => "Open Changes",
            CtxAction::GitRevertChange => "Revert Change",
            CtxAction::GitOpenFile => "Open File",
            CtxAction::Git(i) => i.label(),
            CtxAction::NewFileHere => "New File…",
            CtxAction::NewFolderHere => "New Folder…",
            CtxAction::RenameFile => "Rename…",
            CtxAction::DeleteFile => "Move to Trash",
            CtxAction::CopyPath => "Copy Path",
            CtxAction::CopyRelativePath => "Copy Relative Path",
            CtxAction::RevealInFinder => "Reveal in Finder",
            CtxAction::TreeCut => "Cut",
            CtxAction::TreeCopy => "Copy",
            CtxAction::TreePaste => "Paste",
            CtxAction::TreeDuplicate => "Duplicate",
            CtxAction::OpenInTerminal => "Open in Integrated Terminal",
            CtxAction::CollapseAll => "Collapse All",
            CtxAction::RefreshTree => "Refresh",
            CtxAction::FindInFolder => "Find in Folder…",
            CtxAction::SelectForCompare => "Select for Compare",
            CtxAction::CompareWithSelected => "Compare with Selected",
            CtxAction::BrowserCopy => "Copy Message",
            CtxAction::BrowserCopyAll => "Copy All",
            CtxAction::BrowserCopyUrl => "Copy URL",
            CtxAction::BrowserCopyCurl => "Copy as cURL",
            CtxAction::BrowserCopyResponse => "Copy Response",
            CtxAction::BrowserClearTab => "Clear",
            CtxAction::ShowPanel(t) => match t {
                BottomTab::Terminal => "Terminal",
                BottomTab::Problems => "Problems",
                BottomTab::Output => "Output",
                BottomTab::DebugConsole => "Debug Console",
                BottomTab::Timeline => "Timeline",
                BottomTab::Resources => "Resources",
                BottomTab::HotSpots => "Hot Spots",
            },
            CtxAction::Tab(t) => t.label(),
            CtxAction::Dbg(a) => a.label(),
            CtxAction::Test(a) => a.label(),
            CtxAction::Assist(0) => "Inline Assist…",
            CtxAction::Assist(1) => "Explain with Claude",
            CtxAction::Assist(_) => "Fix with Claude",
            CtxAction::Separator => "",
        }
    }
    /// The keys shown beside it: what the keymap binds now (`keymap.rs`).
    pub fn shortcut(self) -> Option<&'static str> {
        use commands::Command as C;
        use keymap::Widget as W;
        let cmd = |c: C| keymap::shortcut_static(c);
        let w = |w: W| keymap::widget_shortcut_static(w);
        match self {
            CtxAction::Cut => cmd(C::Cut),
            CtxAction::Copy => cmd(C::Copy),
            CtxAction::Paste => cmd(C::Paste),
            CtxAction::SelectAll => cmd(C::SelectAll),
            CtxAction::GoToDefinition => cmd(C::GoToDefinition),
            CtxAction::GoToTypeDefinition => cmd(C::GoToTypeDefinition),
            CtxAction::GoToImplementation => cmd(C::GoToImplementation),
            CtxAction::GoToDeclaration => cmd(C::GoToDeclaration),
            CtxAction::FindReferences => cmd(C::FindReferences),
            CtxAction::RenameSymbol => cmd(C::RenameSymbol),
            CtxAction::FormatDocument => cmd(C::FormatDocument),
            CtxAction::CodeActions => cmd(C::CodeActions),
            CtxAction::TreeCut => w(W::ExplorerCut),
            CtxAction::TreeCopy => w(W::ExplorerCopy),
            CtxAction::TreePaste => w(W::ExplorerPaste),
            CtxAction::TreeDuplicate => w(W::ExplorerDuplicate),
            // The explorer's own key (`handle_explorer_key`).
            CtxAction::RenameFile => Some("F2"),
            CtxAction::DeleteFile => w(W::ExplorerTrash),
            CtxAction::CopyPath => w(W::ExplorerCopyPath),
            CtxAction::CopyRelativePath => w(W::ExplorerCopyRelativePath),
            CtxAction::Tab(t) => t.shortcut(),
            CtxAction::Dbg(a) => a.shortcut(),
            CtxAction::Test(a) => a.shortcut(),
            CtxAction::Assist(0) => cmd(C::InlineAssist),
            _ => None,
        }
    }
}

/// An open right-click menu.
pub struct CtxMenu {
    pub x: f32,
    pub y: f32,
    pub items: Vec<CtxAction>,
    /// For file-tree menus: the path the menu is about.
    pub path: Option<PathBuf>,
}

/// A ghost-text suggestion shown after the cursor; Tab inserts it.
pub struct Ghost {
    pub text: String,
    /// Char offset it was generated for. Any cursor move invalidates it.
    pub offset: usize,
    pub version: u64,
    /// The file it is for: switching tabs must not show (or insert) it in
    /// another one.
    pub file_uri: String,
}

/// Inline rename box anchored at the symbol under the cursor.
pub struct RenameBox {
    pub line: u32,
    pub col: u32,
    pub text: String,
    pub field: FieldState,
}

/// Code-action menu anchored at the cursor.
pub struct CodeActionMenu {
    pub anchor_line: u32,
    pub anchor_col: u32,
    pub actions: Vec<lsp::CodeAction>,
    pub selected: usize,
    /// True until the server answers, so the menu can say "Loading…".
    pub loading: bool,
}

/// Signature-help popup for the call the cursor is inside.
pub struct SignaturePopup {
    pub line: u32,
    pub col: u32,
    pub sig: lsp::SignatureInfo,
}

/// Which tab the bottom panel shows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BottomTab {
    Terminal,
    Problems,
    DebugConsole,
    /// Output channels of extensions.
    Output,
    /// Everything that happened in the workspace, to scrub back through.
    Timeline,
    /// The Resource Meter (`resources.rs`).
    Resources,
    /// The profiler's ranking of hot lines and functions.
    HotSpots,
}

/// Which view the sidebar shows; switched from the activity bar.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SidebarView {
    Explorer,
    Search,
    SourceControl,
    Debug,
    /// The Test Explorer (`test_ui.rs`).
    Tests,
    Extensions,
    /// A container contributed by an extension (which one:
    /// `host.surface.active_container`).
    Extension,
    /// The active file's symbols, and the call hierarchy (`outline_ui.rs`).
    Outline,
}

/// Source Control view state. The file lists come from `RepoStatus`; this
/// holds only what the panel itself owns.
#[derive(Default)]
pub struct GitPanel {
    pub commit_msg: String,
    pub commit_field: FieldState,
    /// True when the commit box has keyboard focus.
    pub focused: bool,
    /// Set while a commit is in flight so the button can't double-fire.
    pub committing: bool,
    /// Amend mode, the AI message writer, expanded hunks (`git_ui.rs`).
    pub x: git_ui::GitExtra,
}

/// Go to Symbol overlay state. Holds the full outline from the server plus a
/// filtered view, so typing narrows without another round trip.
pub struct SymbolPanel {
    pub query: String,
    pub field: FieldState,
    /// Everything the server reported, in document order.
    pub all: Vec<lsp::SymbolInfo>,
    /// Indices into `all` that match `query`.
    pub matches: Vec<usize>,
    pub selected: usize,
    /// True until the server answers, so the overlay can say so.
    pub loading: bool,
    /// ⌘T: symbols of the whole workspace, asked as the query changes;
    /// `uris[i]` is the file of `all[i]`.
    pub workspace: bool,
    pub uris: Vec<String>,
    /// No running server searches the workspace.
    pub no_server: bool,
    /// ⇧⌘O on the outline: kind filters, grouping, preview
    /// (`outline_ui.rs`).
    pub outline: Option<Box<outline_ui::PickerState>>,
}

impl SymbolPanel {
    fn new() -> Self {
        Self {
            query: String::new(),
            field: FieldState::default(),
            all: Vec::new(),
            matches: Vec::new(),
            selected: 0,
            loading: true,
            workspace: false,
            uris: Vec::new(),
            no_server: false,
            outline: None,
        }
    }

    /// Recompute `matches` for the current query. Empty query lists everything;
    /// otherwise this is a case-insensitive subsequence match, so "nfn" finds
    /// "new_function".
    fn refilter(&mut self) {
        if self.outline.is_some() {
            outline_ui::picker_refilter(self);
            return;
        }
        let q = self.query.to_ascii_lowercase();
        self.matches = self
            .all
            .iter()
            .enumerate()
            .filter(|(_, sym)| q.is_empty() || subsequence(&q, &sym.name.to_ascii_lowercase()))
            .map(|(i, _)| i)
            .collect();
        self.selected = 0;
    }
}

/// Character-offset bounds of the word containing `off`. "Word" is the usual
/// identifier class (alphanumeric + underscore); on a non-word char the char
/// itself is selected so a double-click always selects something.
fn word_bounds(buf: &ide_buffer::Buffer, off: usize) -> (usize, usize) {
    let (line_idx, col) = buf.offset_to_line_col(off);
    let text = buf.line(line_idx).unwrap_or_default();
    let chars: Vec<char> = text.trim_end_matches(['\n', '\r']).chars().collect();
    let line_start = off - col;
    if chars.is_empty() {
        return (off, off);
    }
    let col = col.min(chars.len().saturating_sub(1));
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    if !is_word(chars[col]) {
        return (line_start + col, line_start + col + 1);
    }
    let mut s = col;
    while s > 0 && is_word(chars[s - 1]) {
        s -= 1;
    }
    let mut e = col;
    while e < chars.len() && is_word(chars[e]) {
        e += 1;
    }
    (line_start + s, line_start + e)
}

/// The application half of vim: clipboard, comment marker, and a queue of
/// commands (`:w`, `:q`, `gd`…) the app runs after the key is handled.
struct AppVimHost {
    comment: String,
    tab: String,
    cmds: Vec<ide_editor::vim::HostCommand>,
    /// The active file's grammar (`af` `ic` `ia` `]m`), path (global
    /// marks) and Rewrap length (`gq`).
    lang: Option<syntax::Lang>,
    path: Option<String>,
    width: usize,
}

impl ide_editor::vim::VimHost for AppVimHost {
    fn clipboard_get(&mut self) -> Option<String> {
        if background_launch() {
            return vim_app::test_clipboard(None);
        }
        crate::clip::Clipboard::new().and_then(|mut c| c.get_text()).ok()
    }
    fn clipboard_set(&mut self, text: &str) {
        // A background test run never touches the owner's clipboard.
        if background_launch() {
            vim_app::test_clipboard(Some(text));
            return;
        }
        if let Ok(mut cb) = crate::clip::Clipboard::new() {
            let _ = cb.set_text(text.to_string());
        }
    }
    fn line_comment_prefix(&self) -> String {
        self.comment.clone()
    }
    fn tab_string(&self) -> String {
        self.tab.clone()
    }
    fn command(&mut self, cmd: ide_editor::vim::HostCommand) {
        self.cmds.push(cmd);
    }
    fn syntax_nodes(&mut self, text: &str, kind: ide_editor::vim::SyntaxKind) -> Vec<ide_editor::vim::SyntaxNode> {
        self.lang.map(|l| vim_app::syntax_nodes(l, text, kind)).unwrap_or_default()
    }
    fn text_width(&self) -> usize {
        self.width
    }
    fn file_path(&self) -> Option<String> {
        self.path.clone()
    }
}

/// Translate a winit key event into a vim keystroke. Alt combos and keys
/// vim has no notion of return `None` (the app keymap handles them).
fn vim_key_of(ev: &KeyInput, mods: ModifiersState) -> Option<ide_editor::vim::VimKey> {
    use ide_editor::vim::VimKey as V;
    match &ev.logical_key {
        Key::Named(n) => Some(match n {
            NamedKey::Escape => V::Esc,
            NamedKey::Enter => V::Enter,
            NamedKey::Backspace => V::Backspace,
            NamedKey::Delete => V::Delete,
            NamedKey::Tab => {
                if mods.control_key() {
                    return None;
                }
                V::Tab
            }
            NamedKey::ArrowUp => V::Up,
            NamedKey::ArrowDown => V::Down,
            NamedKey::ArrowLeft => V::Left,
            NamedKey::ArrowRight => V::Right,
            NamedKey::Home => V::Home,
            NamedKey::End => V::End,
            NamedKey::PageUp => V::PageUp,
            NamedKey::PageDown => V::PageDown,
            NamedKey::Space => {
                if mods.control_key() {
                    return None;
                }
                V::Char(' ')
            }
            _ => return None,
        }),
        Key::Character(s) => {
            let c = s.chars().next()?;
            if mods.control_key() {
                Some(V::Ctrl(c.to_ascii_lowercase()))
            } else {
                Some(V::Char(c))
            }
        }
        _ => None,
    }
}

/// Show `path` in the OS file manager (Finder / Explorer / xdg).
fn reveal_in_file_manager(path: &Path) {
    if external_suppressed(format!("reveal {}", path.display())) {
        return;
    }
    #[cfg(target_os = "macos")]
    let r = std::process::Command::new("open").arg("-R").arg(path).spawn();
    #[cfg(target_os = "windows")]
    let r = std::process::Command::new("explorer").arg("/select,").arg(path).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let r = std::process::Command::new("xdg-open")
        .arg(path.parent().unwrap_or(path))
        .spawn();
    if let Err(e) = r {
        tracing::warn!("reveal failed: {e}");
    }
}

/// Hand a URL to the OS default browser. Best-effort: a failure is logged, not
/// surfaced, since the URL is also shown on screen for manual entry.
fn open_in_browser(url: &str) {
    if external_suppressed(format!("open {url}")) {
        return;
    }
    #[cfg(target_os = "macos")]
    let (cmd, args): (&str, Vec<&str>) = ("open", vec![url]);
    #[cfg(target_os = "windows")]
    let (cmd, args): (&str, Vec<&str>) = ("cmd", vec!["/C", "start", "", url]);
    #[cfg(all(unix, not(target_os = "macos")))]
    let (cmd, args): (&str, Vec<&str>) = ("xdg-open", vec![url]);

    match std::process::Command::new(cmd).args(&args).spawn() {
        Ok(_) => tracing::info!("opened {url}"),
        Err(e) => tracing::warn!("could not open {url}: {e}"),
    }
}

/// Page script for `browser_navigate` / `browser_read`: where the page is,
/// its title, and its visible text (up to `LIMIT` characters).
const PAGE_SUMMARY_JS: &str = "(() => { const t = (document.body ? document.body.innerText : '').replace(/\\n{3,}/g, '\\n\\n'); return 'URL: ' + location.href + '\\nTitle: ' + document.title + '\\n\\n' + (t.length > LIMIT ? t.slice(0, LIMIT) + '\\n… (' + (t.length - LIMIT) + ' more characters)' : t); })()";

/// What a page script returned, as text: WebKit hands the value over
/// JSON-encoded, so a string arrives quoted.
fn page_value(json: &str) -> String {
    match serde_json::from_str::<serde_json::Value>(json) {
        Ok(serde_json::Value::String(s)) => s,
        Ok(serde_json::Value::Null) | Err(_) if json.trim().is_empty() => "undefined".to_string(),
        Ok(v) => v.to_string(),
        Err(_) => json.to_string(),
    }
}

/// Decode a PNG to tightly packed RGBA8.
fn decode_png(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().ok()?;
    let mut buf = vec![0u8; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buf).ok()?;
    let (w, h) = (info.width, info.height);
    let n = (w as usize) * (h as usize);
    let rgba = match info.color_type {
        png::ColorType::Rgba => {
            buf.truncate(n * 4);
            buf
        }
        png::ColorType::Rgb => buf[..n * 3].chunks_exact(3).flat_map(|p| [p[0], p[1], p[2], 255]).collect(),
        png::ColorType::Grayscale => buf[..n].iter().flat_map(|g| [*g, *g, *g, 255]).collect(),
        png::ColorType::GrayscaleAlpha => buf[..n * 2].chunks_exact(2).flat_map(|p| [p[0], p[0], p[0], p[1]]).collect(),
        _ => return None,
    };
    Some((w, h, rgba))
}

/// Shrink an RGBA8 image by the whole-number factor `k`, averaging each
/// `k`×`k` block.
fn box_shrink(rgba: &[u8], w: u32, h: u32, k: u32) -> (u32, u32, Vec<u8>) {
    let (nw, nh) = ((w / k).max(1), (h / k).max(1));
    let mut out = vec![0u8; (nw * nh * 4) as usize];
    for y in 0..nh {
        for x in 0..nw {
            let mut acc = [0u32; 4];
            let mut count = 0u32;
            for dy in 0..k {
                for dx in 0..k {
                    let (sx, sy) = (x * k + dx, y * k + dy);
                    if sx < w && sy < h {
                        let i = ((sy * w + sx) * 4) as usize;
                        for c in 0..4 {
                            acc[c] += rgba[i + c] as u32;
                        }
                        count += 1;
                    }
                }
            }
            let o = ((y * nw + x) * 4) as usize;
            for c in 0..4 {
                out[o + c] = (acc[c] / count.max(1)) as u8;
            }
        }
    }
    (nw, nh, out)
}

/// Turn the CLI's `/usage` text into a card: every "… N% used · resets …"
/// line becomes a meter, the rest small print.
fn usage_card(text: &str) -> Option<ai::InfoCard> {
    let mut rows: Vec<ai::InfoRow> = Vec::new();
    let mut meters = 0;
    for line in text.lines() {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        // The per-request breakdown that follows is a screenful of
        // terminal-formatted advice; the limits are what was asked for.
        if t.starts_with("What's contributing") {
            break;
        }
        // "Current session: 11% used · resets Nov 17 at 7:50pm (Asia/Calcutta)"
        let meter = t.split_once(": ").and_then(|(label, rest)| {
            let (pct, tail) = rest.split_once("% used")?;
            let pct: f32 = pct.trim().parse().ok()?;
            let resets = tail.trim_start_matches([' ', '·']).trim();
            // The time zone in brackets is noise in a narrow panel.
            let resets = resets.split(" (").next().unwrap_or(resets).to_string();
            Some((label.to_string(), pct, resets))
        });
        match meter {
            Some((label, pct, resets)) => {
                meters += 1;
                let tint = if pct >= 90.0 { 3 } else if pct >= 70.0 { 2 } else { 0 };
                rows.push(ai::InfoRow::Item { label, value: format!("{pct:.0}%"), frac: Some(pct / 100.0), tint });
                if !resets.is_empty() {
                    rows.push(ai::InfoRow::Note(format!("   {resets}")));
                }
            }
            None => rows.push(ai::InfoRow::Note(line.trim_end().to_string())),
        }
    }
    (meters > 0).then(|| ai::InfoCard { title: "Plan usage".to_string(), rows })
}

/// True if every char of `needle` appears in `haystack` in order.
fn subsequence(needle: &str, haystack: &str) -> bool {
    let mut chars = haystack.chars();
    needle.chars().all(|c| chars.any(|h| h == c))
}

#[cfg(test)]
mod indent_tests {
    use super::adjust_indentation;

    #[test]
    fn multi_line_completions_follow_the_line_indent() {
        let (t, c) = adjust_indentation("<ul>\n\t<li></li>\n</ul>", Some((13, 0)), "    ", "  ");
        assert_eq!(t, "<ul>\n      <li></li>\n    </ul>");
        // The caret was inside `<li>|</li>` (after 4 + 1 + 1 + 4 chars).
        let _ = c;
        let (t, c) = adjust_indentation("a\n\tb", Some((3, 1)), "", "    ");
        assert_eq!(t, "a\n    b");
        assert_eq!(c, Some((6, 1)));
        assert_eq!(adjust_indentation("x", None, "  ", " ").0, "x");
    }
}

#[cfg(test)]
mod filter_tests {
    use super::subsequence;

    #[test]
    fn matches_in_order_only() {
        // Initials-style abbreviations are the point of the filter.
        assert!(subsequence("nfn", "new_function_name"));
        assert!(subsequence("draw", "draw"));
        assert!(subsequence("", "anything"));
        // Order matters: the same letters reversed must not match.
        assert!(!subsequence("nfn", "function_new"));
        // A char that simply isn't there fails.
        assert!(!subsequence("xyz", "new_function"));
        // The needle cannot be longer than what remains.
        assert!(!subsequence("aaa", "aa"));
    }

    #[test]
    fn each_needle_char_consumes_one_haystack_char() {
        // "oo" needs two distinct o's, not one matched twice.
        assert!(subsequence("oo", "foo"));
        assert!(!subsequence("oo", "fo"));
    }
}

/// The Search view's state (`search_ui.rs`).
pub use search_ui::SearchPanel;

/// Something F5 can debug.
#[derive(Debug, Clone)]
pub enum DebugTarget {
    /// A native binary under lldb (Rust/C).
    Native { program: PathBuf },
    /// A Python file, or a module (`uvicorn main:app`), under debugpy.
    Python { file: Option<PathBuf>, module: Option<String>, args: Vec<String>, python: PathBuf, cwd: PathBuf },
    /// A JavaScript/TypeScript file under vscode-js-debug.
    Node { file: PathBuf, ts: bool, cwd: PathBuf },
    /// A package.json script (`npm run dev`) under vscode-js-debug.
    NpmScript { pm: String, script: String, cwd: PathBuf },
    /// A C / C++ program that has to be built first (clang, CMake, make);
    /// becomes `Native` once the build succeeds. `program` is known for a
    /// single-file build; otherwise the newest executable under `search`.
    NativeBuild { label: String, command: String, cwd: PathBuf, program: Option<PathBuf>, search: PathBuf },
    /// A Go package (or its tests) under Delve.
    Go { package: PathBuf, test: bool, cwd: PathBuf },
    /// A Dart program / Flutter app (or tests) under the SDK's own adapter.
    Dart { program: PathBuf, cwd: PathBuf, flutter: bool, test: bool, device: Option<tools::FlutterDevice> },
    /// A `.vscode/launch.json` configuration, resolved (`launch.rs`).
    Config(Box<launch::Resolved>),
}

impl DebugTarget {
    fn label(&self) -> String {
        let name = |p: &Path| p.file_name().and_then(|n| n.to_str()).unwrap_or("?").to_string();
        match self {
            DebugTarget::Native { program } => format!("Debug {}", name(program)),
            DebugTarget::Python { module: Some(m), args, .. } => format!("Python: {m} {}", args.join(" ")),
            DebugTarget::Python { file, .. } => format!("Python: {}", file.as_deref().map(name).unwrap_or_default()),
            DebugTarget::Node { file, ts, .. } => format!("{}: {}", if *ts { "TypeScript" } else { "Node" }, name(file)),
            DebugTarget::NpmScript { pm, script, .. } => format!("{pm} run {script}"),
            DebugTarget::NativeBuild { label, program, .. } => match program {
                Some(p) => format!("Build & debug {} ({label})", name(p)),
                None => format!("Build & debug ({label})"),
            },
            DebugTarget::Go { package, test, cwd } => {
                let rel = package.strip_prefix(cwd).ok().map(|r| r.to_string_lossy().to_string()).filter(|r| !r.is_empty()).unwrap_or_else(|| ".".into());
                let what = if rel == "." { name(package) } else { rel };
                if *test { format!("Go: test {what}") } else { format!("Go: run {what}") }
            }
            DebugTarget::Config(r) => r.name.clone(),
            DebugTarget::Dart { program, flutter, test, device, .. } => {
                let kind = match (flutter, test) {
                    (true, true) => "Flutter test",
                    (true, false) => "Flutter",
                    (false, true) => "Dart test",
                    (false, false) => "Dart",
                };
                match device {
                    Some(d) => format!("{kind}: {} on {}", name(program), d.name),
                    None => format!("{kind}: {}", name(program)),
                }
            }
        }
    }
}

/// One integrated-terminal tab.
pub struct TermTab {
    pub session: TerminalSession,
    /// Set for a terminal started to run a task (`cargo run`, `npm run
    /// dev`): its tab shows the task, and re-running replaces it.
    pub task: Option<String>,
}

impl TermTab {
    fn label(&self) -> String {
        match &self.task {
            Some(t) => t.clone(),
            None => self.session.label(),
        }
    }
}

/// One open file in the editor. Each has its own buffer, viewport, and
/// per-file LSP + debug state.
pub struct OpenFile {
    /// Git gutter marks for this buffer, refreshed after edits.
    pub git_diff: git::LineDiff,
    pub path: PathBuf,
    pub uri: String,
    pub editor: Editor,
    pub diagnostics: Vec<Diagnostic>,
    pub last_lsp_version: u64,
    /// Merge conflicts in the text (`<<<<<<<` … `>>>>>>>`), and the buffer
    /// version they were found in.
    pub conflicts: Vec<git::Conflict>,
    /// A version of the text known to hold no conflict marker: after an
    /// edit only the changed bytes need a look (`refresh_conflicts`).
    conflicts_clean: Option<ide_buffer::ropey::Rope>,
    conflicts_version: u64,
    /// Editor group (split view) the tab is in: 0 left, 1 right.
    pub group: usize,
    /// Buffer version when this file and its twin (the same file open in
    /// the other group) were last made equal.
    twin_seen: u64,
    /// The text the language servers last received (`didOpen`/`didChange`),
    /// so the next change can be sent as a range instead of the whole file.
    /// A rope shared with the buffer (`lsp_sync.rs`), not a copy.
    lsp_text: Option<lsp_sync::SentText>,
    /// Lines with breakpoints set (0-based). Sorted for fast lookup + render.
    /// In Phase 7.0 these are local-only (not pushed to a DAP adapter yet).
    pub breakpoints: BTreeSet<u32>,
    /// True for a Cmd+N buffer that has never been written to disk; Save
    /// prompts for a location.
    pub untitled: bool,
    /// Per-line `git blame` (author, when, summary) when inline blame is on.
    pub blame: Option<Arc<Vec<git::BlameLine>>>,
    /// Inlay hints from the language server, sorted by position. Colour
    /// swatches (from `colors`) are merged in as hints with `color` set.
    pub inlays: Vec<lsp::InlayHint>,
    /// Ranges decorated by extensions (highlights, text after a line).
    pub ext_decos: Vec<exthost::Deco>,
    /// Colour swatches per server (CSS and Tailwind can both report).
    colors: Vec<(&'static str, Vec<lsp::InlayHint>)>,
    /// Buffer version colours were last asked for.
    colors_version: Option<u64>,
    /// Buffer version diagnostics were last pulled for (servers that only
    /// report when asked).
    pulled_version: Option<u64>,
    /// Buffer version and line count `inlays` were last made to match.
    inlay_version: u64,
    inlay_lines: usize,
    /// Encoding (and BOM) the file was read with; saving writes it back
    /// the same way.
    pub encoding: encoding::TextEncoding,
    /// Set for a read-only diff tab showing `path`'s changes.
    pub diff: Option<DiffView>,
    /// Set for an image tab: `path` shown as a picture (zoom, pan) instead
    /// of text. The buffer is empty and never edited.
    pub image: Option<Box<imageview::ImageView>>,
    /// Set for an extension's webview panel: the host's webview id and
    /// the tab's title. The buffer is empty; a native web view is shown.
    pub webview: Option<(u32, String)>,
    /// Pinned: kept at the left of its group, left alone by the bulk
    /// closes (`tabs.rs`).
    pub pinned: bool,
    /// Opened as a preview tab, at this buffer version (`tabs::is_preview`).
    pub preview: Option<u64>,
    /// Removed text and buttons drawn between lines (expanded git hunks;
    /// `hunks.rs`).
    pub inline_blocks: Vec<hunks::InlineBlock>,
    /// Where this editor was last drawn and its glide, if any
    /// (`smooth_scroll.rs`).
    pub scroll: smooth_scroll::FileScroll,
    /// Set for a PDF tab: its native web view (`pdf.rs`). The buffer is
    /// empty and never edited.
    pub pdf: Option<u32>,
}

/// What a diff tab shows.
pub struct DiffView {
    pub doc: git::DiffDoc,
    /// Index ↔ HEAD (staged changes) rather than work tree ↔ index.
    pub staged: bool,
    /// A change Claude proposes (not a git diff): the permission request
    /// it answers. Accept / Reject in the tab strip.
    pub review: Option<String>,
    /// A commit's changes (`git show`): its one-line summary.
    pub commit: Option<String>,
}

impl OpenFile {
    fn new(path: PathBuf, content: String, next_id: u64) -> Self {
        // `from_text`, not `new` + `insert`: the initial contents must not
        // be an edit, or one stray undo empties the file. (`from_text`
        // also records the text as the saved state.)
        Self::from_buffer(path, Buffer::from_text(BufferId(next_id), &content))
    }

    fn from_buffer(path: PathBuf, mut buffer: Buffer) -> Self {
        buffer.undo_boundary();
        let uri = lsp::path_to_file_uri(&path);
        Self {
            path,
            uri,
            editor: Editor::new(buffer),
            diagnostics: Vec::new(),
            last_lsp_version: 0,
            conflicts: Vec::new(),
            conflicts_clean: None,
            conflicts_version: u64::MAX,
            group: 0,
            twin_seen: 0,
            lsp_text: None,
            breakpoints: BTreeSet::new(),
            git_diff: git::LineDiff::default(),
            untitled: false,
            blame: None,
            inlays: Vec::new(),
            ext_decos: Vec::new(),
            inlay_version: 0,
            colors: Vec::new(),
            colors_version: None,
            pulled_version: None,
            inlay_lines: 0,
            encoding: encoding::TextEncoding::default(),
            diff: None,
            image: None,
            webview: None,
            pinned: false,
            preview: None,
            inline_blocks: Vec::new(),
            scroll: Default::default(),
            pdf: None,
        }
    }

    /// An ordinary text document (possibly untitled): not a diff view and
    /// not a picture. Only these are saved, sent to language servers,
    /// searched for by path…
    pub fn is_doc(&self) -> bool {
        self.diff.is_none() && self.image.is_none() && self.webview.is_none() && self.pdf.is_none()
    }

    /// A read-only view (diff or picture) rather than a document.
    pub fn is_view(&self) -> bool {
        !self.is_doc()
    }

    /// Keep the hints roughly in place across an edit, until the server
    /// sends fresh ones: hints on the edited line go (they describe text
    /// that just changed), hints below it move with their lines. Without
    /// this every keystroke would make all hints vanish and the code jump.
    /// Put the colour swatches from every server into `inlays` (where the
    /// renderer, soft wrap and click mapping already account for them).
    fn rebuild_color_hints(&mut self) {
        self.inlays.retain(|h| h.color.is_none());
        let mut seen: std::collections::HashSet<(u32, u32)> = std::collections::HashSet::new();
        for (_, list) in &self.colors {
            for h in list {
                if seen.insert((h.line, h.col)) {
                    self.inlays.push(h.clone());
                }
            }
        }
        self.inlays.sort_by_key(|h| (h.line, h.col, h.color.is_none()));
        self.drop_inlays_on_long_lines();
    }

    /// No inlay hints or colour swatches on very long lines (minified
    /// code): the renderer places each hint by walking its line from the
    /// start and shapes the whole line, which took 3 s per frame for a
    /// 1 MB minified bundle with the TypeScript server's hints; without
    /// hints such a line is drawn clipped to what is on screen.
    fn drop_inlays_on_long_lines(&mut self) {
        const MAX_HINT_LINE_BYTES: usize = 10_000;
        let rope = self.editor.buffer.rope();
        let mut last: Option<(u32, bool)> = None;
        self.inlays.retain(|h| {
            let keep = match last {
                Some((l, k)) if l == h.line => k,
                _ => {
                    let k = (h.line as usize) >= rope.len_lines() || rope.line(h.line as usize).len_bytes() <= MAX_HINT_LINE_BYTES;
                    last = Some((h.line, k));
                    k
                }
            };
            keep
        });
    }

    fn shift_inlays_after_edit(&mut self, cursor_line: u32) {
        let version = self.editor.buffer.version();
        let lines = self.editor.buffer.line_count();
        if version == self.inlay_version {
            return;
        }
        let delta = lines as i64 - self.inlay_lines as i64;
        // Old line numbers the edit touched, and where untouched lines
        // after it now start.
        let (first, last) = if delta >= 0 {
            let l = cursor_line.saturating_sub(delta as u32);
            (l, l)
        } else {
            (cursor_line, cursor_line + (-delta) as u32)
        };
        self.inlays.retain_mut(|h| {
            if h.line >= first && h.line <= last {
                return false;
            }
            if h.line > last {
                h.line = (h.line as i64 + delta).max(0) as u32;
            }
            true
        });
        self.inlay_version = version;
        self.inlay_lines = lines;
    }

    pub fn display_name(&self) -> String {
        if let Some((_, title)) = &self.webview {
            return title.clone();
        }
        let name = self.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "untitled".into());
        if self.image.as_ref().is_some_and(|v| v.preview) {
            return format!("Preview {name}");
        }
        if self.uri.starts_with(timeline::DIFF_URI) || self.uri.starts_with(timeline::PREVIEW_URI) || self.uri.starts_with(diff_tab::MULTI_URI) || self.uri.starts_with(diff_tab::CLIP_URI) {
            return name;
        }
        match &self.diff {
            Some(d) => format!("{name} ({})", if d.staged { "Index" } else { "Working Tree" }),
            None => name,
        }
    }

    pub fn toggle_breakpoint(&mut self, line: u32) {
        if !self.breakpoints.remove(&line) {
            self.breakpoints.insert(line);
        }
    }
}

/// Resolve which workspace to open and (optionally) which file to focus.
///
/// Precedence:
/// 1. **CLI arg** — folder path → workspace root; file path → its parent
///    is the workspace + the file opens preselected.
/// 2. **Terminal launch** (stdout is a TTY) with a cwd that contains code →
///    use cwd. Convenient for `cd project && ide2`.
/// 3. **GUI launch** (Finder / Spotlight / Dock) or empty-cwd fallback →
///    show a native folder picker so the user chooses their project.
/// The project a file belongs to: the nearest ancestor that is a git
/// repository, else the outermost one with a project manifest (below the
/// home folder), else the file's own folder. Opening `src/main.rs` from a terminal should show the whole
/// project in the explorer, like VS Code and Zed do.
/// Encode a key press the way a terminal sends it to the program inside:
/// control bytes for Ctrl chords, xterm escape sequences for navigation and
/// function keys (with the modifier parameter when Shift/Alt/Ctrl is held),
/// `ESC O x` arrows when the program switched on application cursor keys.
fn terminal_key_bytes(ev: &KeyInput, mods: ModifiersState, app_cursor: bool) -> Option<Vec<u8>> {
    let (ctrl, alt, shift) = (mods.control_key(), mods.alt_key(), mods.shift_key());
    // xterm's modifier parameter: 1 + Shift(1) + Alt(2) + Ctrl(4).
    let modp = 1 + shift as u8 + 2 * alt as u8 + 4 * ctrl as u8;
    let cursor = |c: char| -> Vec<u8> {
        if modp > 1 {
            format!("\x1b[1;{modp}{c}").into_bytes()
        } else if app_cursor {
            format!("\x1bO{c}").into_bytes()
        } else {
            format!("\x1b[{c}").into_bytes()
        }
    };
    let tilde = |n: u8| -> Vec<u8> {
        if modp > 1 { format!("\x1b[{n};{modp}~").into_bytes() } else { format!("\x1b[{n}~").into_bytes() }
    };
    let fkey = |c: char| -> Vec<u8> {
        if modp > 1 { format!("\x1b[1;{modp}{c}").into_bytes() } else { format!("\x1bO{c}").into_bytes() }
    };
    match &ev.logical_key {
        Key::Named(named) => Some(match named {
            NamedKey::Enter => if alt { b"\x1b\r".to_vec() } else { b"\r".to_vec() },
            // Option+Backspace deletes a word, as in every Mac terminal.
            NamedKey::Backspace => if alt { b"\x1b\x7f".to_vec() } else { vec![0x7f] },
            NamedKey::Tab => if shift { b"\x1b[Z".to_vec() } else { b"\t".to_vec() },
            NamedKey::Escape => vec![0x1b],
            NamedKey::Space => if ctrl { vec![0] } else { b" ".to_vec() },
            // Option+←/→ move by word (readline's ESC b / ESC f).
            NamedKey::ArrowLeft if alt && !ctrl && !shift => b"\x1bb".to_vec(),
            NamedKey::ArrowRight if alt && !ctrl && !shift => b"\x1bf".to_vec(),
            NamedKey::ArrowUp => cursor('A'),
            NamedKey::ArrowDown => cursor('B'),
            NamedKey::ArrowRight => cursor('C'),
            NamedKey::ArrowLeft => cursor('D'),
            NamedKey::Home => cursor('H'),
            NamedKey::End => cursor('F'),
            NamedKey::Insert => tilde(2),
            NamedKey::Delete => if alt && modp == 3 { b"\x1bd".to_vec() } else { tilde(3) },
            NamedKey::PageUp => tilde(5),
            NamedKey::PageDown => tilde(6),
            NamedKey::F1 => fkey('P'),
            NamedKey::F2 => fkey('Q'),
            NamedKey::F3 => fkey('R'),
            NamedKey::F4 => fkey('S'),
            NamedKey::F5 => tilde(15),
            NamedKey::F6 => tilde(17),
            NamedKey::F7 => tilde(18),
            NamedKey::F8 => tilde(19),
            NamedKey::F9 => tilde(20),
            NamedKey::F10 => tilde(21),
            NamedKey::F11 => tilde(23),
            NamedKey::F12 => tilde(24),
            _ => return None,
        }),
        Key::Character(s) => {
            if ctrl {
                // Ctrl + key → the C0 control code for it.
                let ch = match &ev.base {
                    Key::Character(b) => b.chars().next(),
                    _ => s.chars().next(),
                }?;
                let byte = match ch.to_ascii_lowercase() {
                    c @ 'a'..='z' => c as u8 - b'a' + 1,
                    '@' | '2' | ' ' => 0,
                    '[' | '3' => 0x1b,
                    '\\' | '4' => 0x1c,
                    ']' | '5' => 0x1d,
                    '^' | '6' => 0x1e,
                    '_' | '-' | '7' | '/' => 0x1f,
                    '?' | '8' => 0x7f,
                    _ => return None,
                };
                return Some(if alt { vec![0x1b, byte] } else { vec![byte] });
            }
            // Plain text, including characters typed with Option on
            // layouts that need it (`@`, `{`, `|` on many keyboards).
            let text = ev.text.as_ref()?;
            if text.is_empty() { None } else { Some(text.as_bytes().to_vec()) }
        }
        _ => None,
    }
}

/// `[package] name` of a Cargo manifest, if it has one (a virtual workspace
/// manifest doesn't).
fn cargo_package_name(manifest: &Path) -> Option<String> {
    let text = std::fs::read_to_string(manifest).ok()?;
    let mut in_package = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_package = line == "[package]";
            continue;
        }
        if in_package {
            if let Some(rest) = line.strip_prefix("name") {
                let value = rest.trim_start().strip_prefix('=')?.trim();
                return Some(value.trim_matches(|c| c == '"' || c == '\'').to_string()).filter(|n| !n.is_empty());
            }
        }
    }
    None
}

/// Watch `root` for outside changes — unless it is the home directory or the
/// filesystem root, where the churn of unrelated files would drown the
/// signal.
fn start_fs_watcher(proxy: &EventLoopProxy<UserEvent>, root: &Path) -> Option<watcher::FsWatcher> {
    if root.parent().is_none() || dirs::home_dir().as_deref() == Some(root) {
        return None;
    }
    let t = Instant::now();
    let w = watcher::FsWatcher::start(proxy.clone(), root);
    tracing::debug!("file watcher started in {} ms", t.elapsed().as_millis());
    w
}

/// Native modal dialogs block until answered, which a scripted test run
/// (`IDE2_SCRIPT`) can't do — there they are skipped.
fn dialogs_enabled() -> bool {
    std::env::var_os("IDE2_SCRIPT").is_none() && std::env::var_os("IDE2_NO_DIALOGS").is_none()
}

/// A file or message dialog that a test run must not show (it would come up
/// on the user's screen and block the script): recorded instead (`STATE
/// external: …` in `dump`). True when the caller should not open it.
fn dialog_suppressed(what: impl Into<String>) -> bool {
    let what = what.into();
    if dialogs_enabled() && !background_launch() {
        return false;
    }
    if !external_suppressed(what.clone()) {
        tracing::info!("test run: no dialog: {what}");
    }
    true
}

fn project_root_for(file: &Path) -> PathBuf {
    let parent = file.parent().map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from("."));
    let home = dirs::home_dir();
    let stop = |d: &Path| home.as_deref() == Some(d) || d.parent().is_none();
    const MARKERS: &[&str] = &["Cargo.toml", "package.json", "go.mod", "pyproject.toml", "setup.py", "Makefile", "CMakeLists.txt", "pom.xml", "build.gradle"];
    let mut marker_dir: Option<PathBuf> = None;
    for dir in parent.ancestors() {
        if stop(dir) {
            break;
        }
        if dir.join(".git").exists() || dir.join(".hg").exists() {
            return dir.to_path_buf();
        }
        // Keep the outermost manifest: in a Cargo/npm workspace that is
        // the workspace root, not the member crate the file lives in.
        if MARKERS.iter().any(|m| dir.join(m).is_file()) {
            marker_dir = Some(dir.to_path_buf());
        }
    }
    marker_dir.unwrap_or(parent)
}

fn resolve_startup(cli: &cli::Cli) -> (PathBuf, Option<PathBuf>) {
    use std::io::IsTerminal;

    // `ide2 . a.ts:3`: the first folder is the workspace, else the first
    // file's project; the first file is shown (the rest open after).
    let first_file = cli.targets.iter().find(|t| t.path.is_file()).map(|t| t.path.clone());
    if let Some(dir) = cli.targets.iter().find(|t| t.path.is_dir()) {
        return (dir.path.clone(), first_file);
    }
    if let Some(f) = first_file {
        return (project_root_for(&f), Some(f));
    }

    // Only honour cwd-as-workspace when run from a terminal AND it actually
    // looks like a project. Finder launches the binary with cwd = `/`, which
    // would otherwise dump the user into a never-quite-loading scan.
    let from_terminal = std::io::stdout().is_terminal();
    if from_terminal {
        if let Ok(cwd) = std::env::current_dir() {
            if scan::has_any_file(&cwd, is_binary_name) {
                return (cwd, None);
            }
        }
    }

    // Nothing was named: the folder of last time when the user asked for
    // that, else no folder at all — the Welcome page takes it from there.
    let dir = if cli.new_window { None } else { onboarding::last_folder() };
    (dir.unwrap_or_else(|| onboarding::no_folder_dir().to_path_buf()), None)
}

fn language_id_for(path: &Path) -> Option<&'static str> {
    match path.extension().and_then(|e| e.to_str()) {
        Some("rs") => Some("rust"),
        Some("ts" | "tsx") => Some("typescript"),
        Some("js" | "jsx") => Some("javascript"),
        Some("py") => Some("python"),
        Some("go") => Some("go"),
        Some("c" | "h") => Some("c"),
        Some("cpp" | "hpp" | "cc" | "cxx") => Some("cpp"),
        Some("dart") => Some("dart"),
        _ => None,
    }
}

/// Which language server (a key of `ide_lsp_client::LspRegistry`) serves
/// `path`. One server can serve several languages: TypeScript and JavaScript
/// share `typescript`, C and C++ share `c` (clangd).
fn lsp_key_for(path: &Path) -> Option<&'static str> {
    if ide_lsp_client::registry::language_override(path).is_some() {
        return lsp_key_for(&ide_lsp_client::registry::path_for_language(path));
    }
    if matches!(path.file_name().and_then(|n| n.to_str()), Some("go.mod" | "go.work")) {
        return Some("go");
    }
    let ext = path.extension().and_then(|e| e.to_str())?.to_ascii_lowercase();
    Some(match ext.as_str() {
        "rs" => "rust",
        "ts" | "tsx" | "mts" | "cts" | "js" | "jsx" | "mjs" | "cjs" => "typescript",
        "py" | "pyi" => "python",
        "go" => "go",
        "c" | "h" | "cpp" | "hpp" | "cc" | "cxx" | "hh" | "hxx" | "ipp" | "tpp" | "inl" | "ino" | "cu" | "cuh" | "m" | "mm" => "c",
        "dart" => "dart",
        "md" | "markdown" | "mdx" => "markdown",
        "toml" => "toml",
        "json" | "jsonc" => "json",
        "css" | "scss" | "less" => "css",
        "html" | "htm" => "html",
        "vue" => "vue",
        "svelte" => "svelte",
        "astro" => "astro",
        "lua" => "lua",
        "yaml" | "yml" => "yaml",
        "sh" | "bash" | "zsh" => "bash",
        _ => return None,
    })
}

/// Servers for languages people write code in. A missing one is worth a
/// message; a missing JSON or YAML server is not.
fn lsp_is_primary(key: &str) -> bool {
    matches!(key, "rust" | "typescript" | "python" | "go" | "c" | "dart" | "lua" | "vue" | "svelte" | "astro")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DragSplitter {
    Sidebar,
    /// The divider between two editor groups.
    Groups,
    Terminal,
    Chat,
    /// The top edge of the browser's Console / Network strip.
    BrowserStrip,
}

/// Directories `default_file_for` doesn't look in.
const SCAN_SKIP_DIRS: &[&str] = &[
    "target", "node_modules", "dist", "build", ".git", ".svn", ".hg",
    "Library", "Pictures", "Movies", "Music", ".cache", ".cargo", ".rustup",
    ".npm", ".yarn", ".m2", ".gradle", ".android", "Android",
];

/// The file to show when a folder is opened with no session to restore: a
/// README at the root, else the shallowest conventional entry point
/// (`main.rs`, `index.ts`, …), else the shallowest code file. Breadth-first
/// and bounded, so it is instant even before the full scan finishes.
fn default_file_for(root: &Path) -> Option<PathBuf> {
    for name in ["README.md", "readme.md", "Readme.md", "README"] {
        let p = root.join(name);
        if p.is_file() {
            return Some(p);
        }
    }
    const ENTRY: &[&str] = &[
        "main.rs", "lib.rs", "main.go", "main.py", "app.py", "index.ts", "index.tsx", "index.js",
        "App.tsx", "main.ts", "main.c", "main.cpp",
    ];
    let mut queue = std::collections::VecDeque::from([(root.to_path_buf(), 0usize)]);
    let mut first_code: Option<PathBuf> = None;
    let mut seen = 0usize;
    while let Some((dir, depth)) = queue.pop_front() {
        let Ok(read) = std::fs::read_dir(&dir) else { continue };
        let mut entries: Vec<_> = read.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            seen += 1;
            if seen > 4000 {
                return first_code;
            }
            let path = e.path();
            let name = e.file_name().to_string_lossy().to_string();
            if name.starts_with('.') || SCAN_SKIP_DIRS.contains(&name.as_str()) {
                continue;
            }
            match e.file_type() {
                Ok(t) if t.is_dir() && depth < 4 => queue.push_back((path, depth + 1)),
                Ok(t) if t.is_file() => {
                    if ENTRY.contains(&name.as_str()) {
                        return Some(path);
                    }
                    if first_code.is_none() && language_id_for(&path).is_some() {
                        first_code = Some(path);
                    }
                }
                _ => {}
            }
        }
    }
    first_code
}

/// Files that are never text, by extension — kept out of the file finder
/// and project search.
fn is_binary_name(name: &str) -> bool {
    let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    matches!(
        ext.as_str(),
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "ico" | "icns" | "bmp" | "tiff" | "heic" | "pdf" | "zip" | "gz" | "tgz" | "bz2" | "xz"
            | "7z" | "rar" | "dmg" | "iso" | "exe" | "dll" | "so" | "dylib" | "a" | "o" | "rlib" | "rmeta" | "class" | "jar" | "wasm"
            | "bin" | "dat" | "db" | "sqlite" | "sqlite3" | "woff" | "woff2" | "ttf" | "otf" | "eot" | "mp3" | "mp4" | "mov" | "avi"
            | "mkv" | "wav" | "flac" | "ogg" | "pyc" | "node" | "pdb"
    )
}

/// Walk the workspace once and return a flat list of text files
/// (`.gitignore`-aware, see `scan.rs`), and whether the safety ceiling cut
/// it short.
fn scan_workspace_files(root: &Path) -> (Vec<PathBuf>, bool) {
    scan::scan_workspace_files(root, is_unopenable_name)
}

/// Binary files the editor has no viewer for (pictures have one, so they
/// stay in the file finder).
fn is_unopenable_name(name: &str) -> bool {
    is_binary_name(name) && !imgdecode::is_image_path(Path::new(name)) && !pdf::is_pdf_path(Path::new(name))
}

struct ScrollAccum {
    pixels: f32,
}

impl ScrollAccum {
    fn new() -> Self {
        Self { pixels: 0.0 }
    }
    fn add_pixels(&mut self, dy_pixels: f32) -> i32 {
        self.pixels += dy_pixels;
        let lines = (self.pixels / line_height()) as i32;
        if lines != 0 {
            self.pixels -= lines as f32 * line_height();
        }
        lines
    }
}

/// One place the cursor has been, for Go Back / Go Forward.
#[derive(Debug, Clone, PartialEq, Eq)]
struct NavEntry {
    path: PathBuf,
    line: usize,
    col: usize,
}

/// Cursor-position history (Ctrl+- / Ctrl+Shift+-), Zed/VS Code style:
/// jumps push the *origin*; going back pushes the current spot so forward
/// can return.
#[derive(Default)]
struct NavHistory {
    entries: Vec<NavEntry>,
    /// Index of the entry we're "at" when navigating; `entries.len()` when
    /// at the live position.
    idx: usize,
}

impl NavHistory {
    fn push(&mut self, e: NavEntry) {
        self.entries.truncate(self.idx);
        if self.entries.last().is_some_and(|l| l.path == e.path && l.line == e.line) {
            self.entries.pop();
        }
        self.entries.push(e);
        if self.entries.len() > 100 {
            self.entries.remove(0);
        }
        self.idx = self.entries.len();
    }
    fn back(&mut self, current: NavEntry) -> Option<NavEntry> {
        if self.idx == 0 {
            return None;
        }
        if self.idx == self.entries.len() {
            // Remember where we are so Forward can return.
            self.entries.push(current);
        }
        self.idx -= 1;
        // Skip an entry equal to the current spot.
        let e = self.entries[self.idx].clone();
        Some(e)
    }
    fn forward(&mut self) -> Option<NavEntry> {
        if self.idx + 1 >= self.entries.len() {
            return None;
        }
        self.idx += 1;
        Some(self.entries[self.idx].clone())
    }
}

struct App {
    window: Option<Arc<Window>>,
    renderer: Option<Renderer>,
    /// All currently-open files. `active_idx` is the one shown in the editor.
    files: Vec<OpenFile>,
    active_idx: usize,
    /// Counter for new BufferIds.
    next_buffer_id: u64,
    /// Current workspace folder. Set at startup (CLI arg / dialog / cwd) and
    /// can be swapped at runtime via `Cmd+O → pick folder`.
    workspace_root: PathBuf,
    /// Flat list of all code files in the workspace — used by the Cmd+P
    /// fuzzy palette which needs everything regardless of tree expansion.
    /// Shared (`Arc`): searches and other workers take the list without
    /// copying 200,000 paths on the UI thread.
    workspace_files: Arc<Vec<PathBuf>>,
    /// Hierarchical sidebar tree with per-directory expand/collapse.
    tree: tree::WorkspaceTree,
    /// Sidebar scroll offset in pixels.
    sidebar_scroll: f32,
    scroll: ScrollAccum,
    /// Sub-line pixel offset of the active editor (trackpad scrolling), and
    /// the `(tab, top line)` it belongs to — any other viewport change
    /// (typing, jumps, switching tabs) snaps back to whole lines.
    scroll_sub_px: f32,
    scroll_sub_anchor: (usize, u32),
    /// Smooth scrolling's frame counter and switches (`smooth_scroll.rs`).
    smooth: smooth_scroll::Smooth,
    /// Zen mode and the centred layout (`zen.rs`).
    zen: zen::Zen,
    /// Jump labels waiting for a character or a label (`jump.rs`).
    jump: Option<jump::Jump>,
    /// Native web views of PDF tabs (`pdf.rs`).
    pdfs: pdf::PdfViews,
    cursor_visible: bool,
    blink_due: Instant,
    force_visible_until: Instant,
    /// The window has the keyboard. An unfocused window's caret is solid:
    /// blinking would draw a frame twice a second for nobody.
    window_focused: bool,
    /// The last key, click, scroll or edit; the caret stops blinking a
    /// while after it (`cursor_blink_idle_secs`), so that an idle editor
    /// draws nothing at all. Drawing even one frame a second keeps tens
    /// of megabytes of the GPU driver's memory alive (measured: 48 MB).
    last_activity: Instant,
    /// Set by the test hook `focus:on|off`: real focus events are ignored.
    focus_forced: bool,
    /// `request_redraw` calls so far (`IDE2_EVENT_TRACE`, see `perf_probe`).
    redraw_asks: std::sync::Arc<std::sync::atomic::AtomicU64>,
    /// One language server per language id, started lazily the first time a
    /// file of that language is opened. Keyed by `language_id_for` output.
    lsps: std::collections::HashMap<&'static str, LspBridge>,
    /// Languages we already tried and couldn't start (server not installed),
    /// so we don't retry — and toast — on every file open.
    lsp_unavailable: std::collections::HashSet<&'static str>,
    /// Languages whose server is being started on a background thread.
    lsp_starting: std::collections::HashSet<&'static str>,
    /// What each server is busy with right now (status bar).
    lsp_progress: std::collections::HashMap<&'static str, String>,
    lsp_ready_tx: crossbeam_channel::Sender<LspStartResult>,
    lsp_ready_rx: crossbeam_channel::Receiver<LspStartResult>,
    /// The Resource Meter: what everything costs, sleeping servers.
    res: resources::ResourceMeter,
    /// What the workspace uses (ESLint, Tailwind, Vue…): decides the add-on
    /// servers and their settings.
    webproj: webdev::WebProject,
    /// Hover requests sent so far (answers carry the number).
    hover_seq: u64,
    /// Go-to pickers, workspace symbols, highlights, Save All (`lsp_ui.rs`).
    lsp_ui: lsp_ui::LspUi,
    /// The code-action lightbulb in the gutter (`lightbulb.rs`).
    lightbulb: lightbulb::Lightbulb,
    /// Words from the open files in the completion list (`word_complete.rs`).
    words: word_complete::WordCompletions,
    /// The Problems panel's filter row (`problems_filter.rs`).
    problems_filter: problems_filter::ProblemsFilter,
    /// Outlines, the Outline view, breadcrumb drop-downs (`outline_ui.rs`).
    outline: outline_ui::OutlineUi,
    /// Live preview server (static files with live reload), once started.
    preview: Option<webdev::PreviewServer>,
    /// Dev-server addresses seen in terminal output, newest last.
    dev_urls: Vec<String>,
    /// "Open Dev Server" started the server: open its page when it is up.
    dev_open_pending: bool,
    /// When terminal output was last scanned for dev-server addresses.
    dev_url_scan_due: Option<Instant>,
    /// A `browser_navigate` call waiting for its page to load:
    /// `(request id, rpc id, load has started)`.
    ide_nav: Option<(String, serde_json::Value, bool)>,
    /// Next key for a picture shown in the chat transcript.
    next_image_key: u64,
    proxy: EventLoopProxy<UserEvent>,
    modifiers: ModifiersState,
    mouse_pos: Option<(f32, f32)>,
    hover_due: Option<Instant>,
    hover: Option<HoverPopup>,
    completion: Option<CompletionPopup>,
    palette: Option<CommandPalette>,
    /// Active sidebar view.
    sidebar_view: SidebarView,
    /// Project-wide search — lives in the Search sidebar view.
    search: SearchPanel,
    /// True when the search input owns the keyboard.
    search_focused: bool,
    /// Source Control view state.
    git_panel: GitPanel,
    /// Active toasts, oldest first.
    toasts: Vec<Toast>,
    rename_box: Option<RenameBox>,
    code_actions: Option<CodeActionMenu>,
    signature: Option<SignaturePopup>,
    /// Current ghost-text suggestion, if any.
    ghost: Option<Ghost>,
    ctx_menu: Option<CtxMenu>,
    /// Debounce: when to ask Copilot for a suggestion after the last edit.
    ghost_due: Option<Instant>,
    /// Go to Symbol overlay (Cmd/Ctrl+Shift+O).
    symbols: Option<SymbolPanel>,
    /// True while an assistant message is being streamed token-by-token.
    /// Open terminals, one tab each, and the one shown.
    terminals: Vec<TermTab>,
    active_term: usize,
    next_term_id: u32,
    /// Terminal links (⌘-hover / ⌘-click) and find in the terminal.
    term_ui: term_ui::TermUi,
    /// The command line's socket and `--wait` requests (`cli.rs`).
    cli: cli::CliState,
    /// True when the bottom panel is visible (toggled with Cmd/Ctrl+J).
    terminal_visible: bool,
    /// True when keystrokes go to the terminal (opened it, or clicked in
    /// it); clicking the editor takes focus back.
    terminal_focused: bool,
    /// Every diagnostic the servers (and project checks like `tsc`) reported,
    /// by document URI — open or not — for the Problems panel.
    project_diags: HashMap<String, (PathBuf, Vec<Diagnostic>)>,
    /// Bumped whenever diagnostics are replaced (the Problems rows' cache
    /// key, `problems_view.rs`), and that cache.
    diag_gen: u64,
    problem_cache: problems_view::ProblemCache,
    /// First Problems row shown (the list scrolls).
    problems_scroll: usize,
    /// A whole-project TypeScript check is running.
    ts_checking: bool,
    /// Editor panes (`panes_app.rs`): how many groups, each group's active
    /// tab (by buffer id, so it survives tabs moving), the split tree, the
    /// maximised pane, a divider being dragged, a drop being aimed.
    group_count: usize,
    group_active: Vec<u64>,
    pane_tree: panes::Node,
    pane_zoom: Option<usize>,
    pane_divider_drag: Option<panes::Divider>,
    pane_drop: Option<panes_app::PaneDrop>,
    /// The pane focused before the current one (vim `ctrl-w p`), and a
    /// pending Open Definition to the Side.
    pane_prev_focus: Option<usize>,
    pane_def_side: Option<Instant>,
    /// The explorer tree takes the keyboard (arrows, Enter, F2…).
    explorer_focused: bool,
    /// An in-place rename / new file / new folder in the explorer.
    tree_edit: Option<TreeEdit>,
    /// Explorer clipboard, drag and drop, undo, diagnostics marks (`explorer.rs`).
    explorer: explorer::ExplorerState,
    /// Which bottom-panel tab is showing.
    bottom_tab: BottomTab,
    /// True while left mouse button is held inside the editor — drives
    /// drag-to-select. Updated by MouseInput Pressed/Released.
    dragging_editor: bool,
    /// The picture in the active image tab is being dragged.
    image_drag: Option<image_tabs::ImageDrag>,
    /// The Code Canvas (a zoomable map of the project; `canvas.rs`).
    canvas: canvas::CanvasState,
    /// The Welcome page and its sheets (`onboarding.rs`).
    onb: onboarding::Onboarding,
    /// Keys of the rows in the file icon theme picker.
    pick_icon_themes: Vec<String>,
    /// A snippet was just inserted and has tab stops still to visit.
    snippet_stops: Option<SnippetSession>,
    /// Extensions view state, and the installed extensions.
    ext: ext_ui::ExtPanel,
    ext_registry: ext::Registry,
    /// What the extension host shows and asks (`exthost.rs`).
    host: exthost::HostUi,
    /// An extension command chosen before the host was running.
    host_pending_command: Option<(String, serde_json::Value)>,
    /// Extensions whose failure to start was already announced.
    host_reported: std::collections::HashSet<String>,
    /// The host was started once for the window (extensions that start
    /// with the editor must not wait for a file to be opened).
    host_boot_tried: bool,
    /// Active panel-splitter drag, if any.
    dragging_splitter: Option<DragSplitter>,
    /// True while dragging the editor scrollbar thumb.
    dragging_scrollbar: bool,
    /// True while dragging on the minimap to scroll.
    dragging_minimap: bool,
    /// Left button is down in the terminal grid: movement extends its
    /// selection.
    dragging_terminal: bool,
    /// Last terminal click `(when, row, col, count)`, for double / triple
    /// click selection.
    term_last_click: Option<(Instant, u16, u16, u8)>,
    /// When to ask the language server for inlay hints again, and what the
    /// last request covered: `(uri, version, first line, last line)`.
    inlay_due: Option<Instant>,
    /// When to ask for colour swatches next (after a pause in typing).
    colors_due: Option<Instant>,
    /// When to pull diagnostics next (after a pause in typing).
    pull_due: Option<Instant>,
    /// When to move a just-opened Web Inspector into its own window.
    devtools_detach: Vec<Instant>,
    /// The Web Inspector was open at the last check (it can also be opened
    /// from the page's own right-click menu, "Inspect Element").
    devtools_was_open: bool,
    inlay_requested: Option<(String, u64, u32, u32)>,
    /// Follow-up requests made for the current file since it became active
    /// (the server's answers improve while it indexes).
    inlay_retries: u8,
    /// The buffer version and top line a "settle" retry was planned for
    /// (see `UserEvent::InlayHints`): while they still hold, the retry
    /// keeps its own, later time.
    inlay_settle_at: Option<(u64, u32)>,
    /// A command to type into a terminal that was only just spawned, once
    /// its shell has had a moment to print a prompt.
    /// Text for a just-started terminal (by id), sent once its shell is up.
    pending_term_input: Option<(u32, String, Instant)>,
    /// Multi-click detection: (time, x, y, count). Two clicks within the
    /// double-click window and a few pixels of each other select the word;
    /// a third selects the line.
    last_click: Option<(Instant, f32, f32, u8)>,
    /// DAP bridge — present iff an adapter binary was on $PATH at startup.
    dap: Option<DapBridge>,
    /// Active debug session (None until F5 launches).
    debug: Option<DebugSession>,
    /// Chat panel — visibility toggled with Cmd/Ctrl+L.
    chat: ChatPanel,
    /// User settings loaded from disk at startup. Phase 9.0 displays them;
    /// the renderer still uses compile-time constants until 9.1.
    user_settings: Settings,
    /// Every settings layer (user, `[language]`, project, `.editorconfig`)
    /// for `settings_for` (`settings_layers.rs`, `settings_app.rs`).
    settings_store: settings_layers::SettingsStore,
    /// Watches `settings.json` for hand edits.
    settings_watch: Option<settings_app::ConfigWatcher>,
    /// Chords, troubleshooting, the Keyboard Shortcuts editor (`keymap.rs`).
    keymap: keymap::KeymapUi,
    /// Settings overlay panel — Cmd+, toggles.
    settings_panel: SettingsPanel,
    /// Git worker; `None` outside a repository.
    git: Option<git::GitBridge>,
    /// Watches the workspace for changes made outside the editor.
    fs_watcher: Option<watcher::FsWatcher>,
    /// The Timeline: workspace history, its strip and playhead.
    tl: timeline::Timeline,
    /// Claude's edits reviewed hunk by hunk in the editor (`agent_review.rs`).
    review: agent_review::AgentReview,
    /// The inline assistant, ⌘I (`inline_assist.rs`).
    assist: inline_assist::InlineAssist,
    /// Latest repository status from the worker.
    git_status: git::RepoStatus,
    /// Claude Code CLI session (subscription-backed Claude provider).
    claude: claude_cli::ClaudeSession,
    /// The panel's other conversations, parked while another is in front
    /// (`threads.rs`; `chat` and `claude` hold the one in front).
    threads: threads::Threads,
    /// Embedded browser panel + its worker.
    browser: BrowserPanel,
    browser_bridge: Option<browser_bridge::BrowserBridge>,
    /// The browser panel's native web view.
    web: web_view::WebPanel,
    /// Notes drawn after the end of lines (Live Values, profiler).
    line_notes: line_notes::LineNotes,
    /// Live Values: the page's runtime values placed in the code.
    live: live_values::LiveValues,
    /// Run with Profiler: the loaded profile, the heat map, Hot Spots.
    profiler: profiler::Profiler,
    /// Running tests from the editor (`test_ui.rs`).
    tests: test_ui::Tests,
    /// Async bridge to the AI clients in `crates/ai`. `None` if its runtime
    /// could not be created.
    ai: Option<ai_bridge::AiBridge>,
    /// Cmd+F find overlay.
    find: FindBar,
    /// Menu bar state (which dropdown, if any, is open).
    menu_bar: menu::MenuBar,
    /// Vim emulation state; `Some` iff `user_settings.vim_mode`.
    vim: Option<ide_editor::vim::Vim>,
    /// Cursor-position history for Go Back / Go Forward.
    nav: NavHistory,
    /// Recently closed tabs (paths), newest last — Cmd+Shift+T reopens.
    closed_tabs: Vec<PathBuf>,
    /// Recently opened files, newest last (Cmd+P ordering, session restore).
    recent_files: Vec<PathBuf>,
    untitled_counter: u32,
    /// URI of a file to write once its pending format result lands
    /// (format-on-save).
    save_after_format: Option<String>,
    /// When a save waiting on a formatter is written regardless.
    save_deadline: Option<Instant>,
    /// When to auto-save dirty buffers (autosave setting).
    autosave_due: Option<Instant>,
    /// Sidebar (activity bar + panel) visible; Cmd+B toggles.
    sidebar_visible: bool,
    /// Transient status-bar message from vim (`:reg`, errors).
    vim_message: Option<(String, Instant)>,
    /// Problems row vim's `:cn` / `:cp` / `:cc` last went to.
    vim_problem: usize,
    /// A diff tab the user asked for, opened when its content arrives.
    pending_diff: Option<(PathBuf, bool)>,
    /// When the read-only notice for diff tabs was last shown.
    diff_notice: Option<Instant>,
    /// Tasks listed by the open Run Task picker, and the last task run.
    pick_tasks: Vec<tasks::Task>,
    last_task: Option<tasks::Task>,
    /// Debug targets listed by the open picker.
    pick_debug: Vec<DebugTarget>,
    /// What the running (or last) debug session debugs: Restart reuses
    /// it, saves hot-reload a Flutter app.
    debug_target: Option<DebugTarget>,
    /// Program and adapter output, and the expression REPL.
    debug_console: dap::DebugConsole,
    /// Claude driving the debugger (`debug_*` tools).
    claude_debug: claude_debug::ClaudeDebug,
    /// The debugger's own UI: breakpoints, watches, configurations (`debug_ui.rs`).
    dbg: debug_ui::DebugUi,
    /// Devices from `flutter devices` (`None` until asked).
    flutter_devices: Option<Vec<tools::FlutterDevice>>,
    flutter_devices_loading: bool,
    /// The device picked in the status bar.
    flutter_device_id: Option<String>,
    /// A Flutter launch waiting for the device list.
    pending_flutter: Option<DebugTarget>,
    /// Devices listed by the open device picker.
    pick_devices: Vec<tools::FlutterDevice>,
    /// The Markdown file shown in the browser panel, and the buffer version
    /// last rendered.
    md_preview: Option<(PathBuf, u64)>,
    /// `in_flutter_project` for the last active path (it runs every frame).
    flutter_cache: std::cell::RefCell<Option<(Option<PathBuf>, bool)>>,
    /// Version an external formatter was given, per file URI (its result
    /// only applies if the buffer is still at that version).
    formatting: HashMap<String, u64>,
    /// Input-method composition in progress (dead key, CJK candidate).
    ime_preedit: Option<String>,
    /// Caret rect last reported to the input method, so it is only sent
    /// when it moves.
    ime_area: Option<(f32, f32, f32)>,
    /// True while Alt+drag is creating a column selection.
    dragging_column: Option<(usize, usize)>,
    /// Last click on empty title-bar space (double-click zooms the window).
    last_title_click: Option<Instant>,
    /// Tab being dragged: its current index and the x where the press began.
    dragging_tab: Option<(usize, f32)>,
    tab_drag_moved: bool,
    /// The last copy had no selection (whole lines) — paste as lines.
    clipboard_linewise: bool,
    /// Test hooks (see `about_to_wait`).
    screenshot_due: Option<Instant>,
    exit_due: Option<Instant>,
    startup_cmds_due: Option<Instant>,
    /// `IDE2_SCRIPT`: scripted input still to run, and when the next step is
    /// due (see `run_script_step`).
    script: Option<(std::collections::VecDeque<String>, Instant)>,
    /// `IDE2_PERF=1`: per-frame render times (µs), summarized on exit.
    perf: Option<Vec<u32>>,
    /// `bench:type` startup command: keystrokes still to type, one per frame.
    bench_keys_left: usize,
    /// Build the macOS menu bar after the next frame (see `resumed`).
    native_menu_due: bool,
    /// Throttle for LSP progress redraws (see `UserEvent::LspProgress`).
    progress_redraw_at: Instant,
    progress_redraw_due: Option<Instant>,
    /// Large files being read in the background (`open_file_bg`).
    opening: HashMap<PathBuf, Instant>,
    /// Tab menu, pins, previews, ⌃Tab switcher, Open Recent, layout and
    /// hot exit (`tabs.rs`).
    tabs: tabs::Tabs,
    /// Diff tabs: side by side, structural, Project Diff (`diff_tab.rs`).
    diff_tabs: diff_tab::DiffTabs,
}

impl App {
    fn new(
        workspace_root: PathBuf,
        startup_path: PathBuf,
        startup_content: String,
        workspace_files: Vec<PathBuf>,
        proxy: EventLoopProxy<UserEvent>,
    ) -> Self {
        let now = Instant::now();
        let (lsp_ready_tx, lsp_ready_rx) = crossbeam_channel::unbounded();
        let first = OpenFile::new(startup_path, startup_content, 1);
        let tree = tree::WorkspaceTree::new(workspace_root.clone());
        let workspace_root_for_web = workspace_root.clone();
        // Started before `workspace_root` moves into the struct. An initial
        // refresh + diff of the startup file are queued right away.
        startup_mark("first file");
        let git = if workspace_root == onboarding::no_folder_dir() { None } else { git::GitBridge::start(proxy.clone(), &workspace_root) };
        startup_mark("git");
        let fs_watcher = start_fs_watcher(&proxy, &workspace_root);
        startup_mark("watcher");
        // The browser panel embeds the OS web view (`web_view.rs`); the
        // DevTools-mirroring bridge is no longer started.
        let browser_bridge: Option<browser_bridge::BrowserBridge> = None;
        if let Some(g) = &git {
            g.refresh();
            g.diff_file(first.path.clone(), first.editor.buffer.disk_rope());
        }
        let mut app = Self {
            window: None,
            renderer: None,
            files: vec![first],
            active_idx: 0,
            next_buffer_id: 2,
            workspace_root,
            workspace_files: Arc::new(workspace_files),
            tree,
            sidebar_scroll: 0.0,
            scroll: ScrollAccum::new(),
            scroll_sub_px: 0.0,
            scroll_sub_anchor: (0, 0),
            smooth: Default::default(),
            zen: Default::default(),
            jump: None,
            pdfs: Default::default(),
            cursor_visible: true,
            blink_due: now + CURSOR_BLINK_PERIOD,
            force_visible_until: now,
            window_focused: true,
            last_activity: now,
            redraw_asks: Default::default(),
            focus_forced: false,
            lsps: std::collections::HashMap::new(),
            lsp_unavailable: std::collections::HashSet::new(),
            lsp_starting: std::collections::HashSet::new(),
            lsp_progress: std::collections::HashMap::new(),
            lsp_ready_tx,
            lsp_ready_rx,
            res: Default::default(),
            webproj: webdev::WebProject::detect(&workspace_root_for_web),
            hover_seq: 0,
            lsp_ui: Default::default(),
            lightbulb: Default::default(),
            words: Default::default(),
            problems_filter: Default::default(),
            outline: Default::default(),
            preview: None,
            dev_urls: Vec::new(),
            dev_open_pending: false,
            dev_url_scan_due: None,
            ide_nav: None,
            next_image_key: 1,
            proxy,
            modifiers: ModifiersState::empty(),
            mouse_pos: None,
            hover_due: None,
            hover: None,
            completion: None,
            palette: None,
            sidebar_view: SidebarView::Explorer,
            search: SearchPanel::default(),
            search_focused: false,
            git_panel: GitPanel::default(),
            toasts: Vec::new(),
            rename_box: None,
            code_actions: None,
            signature: None,
            ghost: None,
            ghost_due: None,
            ctx_menu: None,
            symbols: None,
            terminals: Vec::new(),
            active_term: 0,
            next_term_id: 1,
            terminal_visible: false,
            project_diags: HashMap::new(),
            diag_gen: 0,
            problem_cache: Default::default(),
            problems_scroll: 0,
            ts_checking: false,
            group_count: 1,
            group_active: vec![0],
            pane_tree: panes::Node::Leaf(0),
            pane_zoom: None,
            pane_divider_drag: None,
            pane_drop: None,
            pane_prev_focus: None,
            pane_def_side: None,
            explorer_focused: false,
            tree_edit: None,
            explorer: Default::default(),
            terminal_focused: false,
            term_ui: Default::default(),
            cli: Default::default(),
            bottom_tab: BottomTab::Terminal,
            dragging_editor: false,
            image_drag: None,
            canvas: canvas::CanvasState::default(),
            onb: Default::default(),
            pick_icon_themes: Vec::new(),
            snippet_stops: None,
            ext: ext_ui::ExtPanel::default(),
            host: exthost::HostUi::default(),
            host_pending_command: None,
            host_boot_tried: false,
            host_reported: std::collections::HashSet::new(),
            ext_registry: ext::Registry::load(),
            dragging_scrollbar: false,
            dragging_minimap: false,
            dragging_terminal: false,
            term_last_click: None,
            pending_term_input: None,
            inlay_due: None,
            colors_due: None,
            pull_due: None,
            devtools_detach: Vec::new(),
            devtools_was_open: false,
            inlay_requested: None,
            inlay_retries: 0,
            inlay_settle_at: None,
            last_click: None,
            dap: None,
            debug: None,
            dragging_splitter: None,
            chat: {
                // The model and permission mode picked last time.
                let saved = Settings::load_or_default();
                let mut chat = ChatPanel::new();
                if !saved.claude_model.is_empty() {
                    chat.claude_model = Some(saved.claude_model);
                }
                if claude_cli::MODES.iter().any(|(m, _, _)| *m == saved.claude_mode) {
                    chat.claude_mode = saved.claude_mode;
                }
                chat.claude_effort = saved.claude_effort;
                chat
            },
            git,
            fs_watcher,
            tl: timeline::Timeline::default(),
            review: Default::default(),
            assist: Default::default(),
            git_status: git::RepoStatus::default(),
            claude: {
                let session = claude_cli::ClaudeSession::for_conv(threads::FIRST);
                // No process yet: this only records the level for when one
                // starts.
                let saved = Settings::load_or_default().claude_effort;
                if !saved.is_empty() {
                    session.set_effort(Some(&saved));
                }
                session
            },
            threads: threads::Threads::default(),
            browser: {
                startup_mark("struct: chat");
                BrowserPanel::new()
            },
            browser_bridge,
            web: web_view::WebPanel::new(),
            line_notes: line_notes::LineNotes::default(),
            live: live_values::LiveValues::default(),
            profiler: profiler::Profiler::default(),
            tests: test_ui::Tests::default(),
            ai: match ai_bridge::AiBridge::new() {
                Ok(b) => Some(b),
                Err(e) => {
                    tracing::warn!("AI bridge unavailable: {e:#}");
                    None
                }
            },
            user_settings: {
                startup_mark("struct: ai");
                Settings::load_or_default()
            },
            settings_store: settings_layers::SettingsStore::new(Settings::path(), None),
            settings_watch: None,
            keymap: Default::default(),
            settings_panel: SettingsPanel::default(),
            find: FindBar::default(),
            menu_bar: menu::MenuBar::default(),
            vim: None,
            nav: NavHistory::default(),
            closed_tabs: Vec::new(),
            recent_files: Vec::new(),
            untitled_counter: 0,
            save_after_format: None,
            save_deadline: None,
            autosave_due: None,
            sidebar_visible: true,
            vim_message: None,
            vim_problem: 0,
            ime_preedit: None,
            ime_area: None,
            pending_diff: None,
            diff_notice: None,
            pick_tasks: Vec::new(),
            last_task: None,
            pick_debug: Vec::new(),
            debug_target: None,
            debug_console: dap::DebugConsole::default(),
            claude_debug: Default::default(),
            dbg: Default::default(),
            flutter_devices: None,
            flutter_devices_loading: false,
            flutter_device_id: None,
            pending_flutter: None,
            pick_devices: Vec::new(),
            md_preview: None,
            flutter_cache: std::cell::RefCell::new(None),
            formatting: HashMap::new(),
            dragging_column: None,
            dragging_tab: None,
            last_title_click: None,
            tab_drag_moved: false,
            clipboard_linewise: false,
            screenshot_due: std::env::var("IDE2_SCREENSHOT").ok().map(|_| {
                let ms: u64 = std::env::var("IDE2_SCREENSHOT_AFTER_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(2500);
                Instant::now() + Duration::from_millis(ms)
            }),
            exit_due: None,
            startup_cmds_due: std::env::var("IDE2_STARTUP_CMDS").ok().map(|_| Instant::now() + Duration::from_millis(1500)),
            perf: std::env::var("IDE2_PERF").ok().map(|_| Vec::with_capacity(1024)),
            bench_keys_left: 0,
            progress_redraw_at: Instant::now(),
            native_menu_due: false,
            progress_redraw_due: None,
            opening: Default::default(),
            tabs: Default::default(),
            diff_tabs: Default::default(),
            script: std::env::var("IDE2_SCRIPT").ok().and_then(|p| std::fs::read_to_string(p).ok()).map(|text| {
                let steps = text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).map(String::from).collect();
                (steps, Instant::now() + Duration::from_millis(1500))
            }),
        };
        app.settings_init();
        app.sidebar_visible = app.user_settings.sidebar_visible;
        if app.user_settings.vim_mode {
            app.vim = Some(ide_editor::vim::Vim::new());
        }
        app
    }

    /// Dispatch a command from the keymap, a menu, the palette or a
    /// context menu.
    fn run_command(&mut self, cmd: commands::Command) {
        self.onb_before_command(cmd);
        // A code command for a file whose server sleeps: wake it, and run
        // the command once it is up.
        if self.res_wake_for_command(cmd) {
            return;
        }
        let guard = self.diff_guard();
        self.run_command_inner(cmd);
        self.enforce_diff_readonly(guard);
    }

    /// `(tab, buffer version)` when the active tab is a read-only view (a
    /// diff or a picture).
    fn diff_guard(&self) -> Option<(usize, u64)> {
        let f = self.files.get(self.active_idx)?;
        (f.is_view() && !self.diff_tab_editable(self.active_idx)).then(|| (self.active_idx, f.editor.buffer.version()))
    }

    /// A diff tab is read-only: any edit that got through is put back.
    fn enforce_diff_readonly(&mut self, guard: Option<(usize, u64)>) {
        let Some((idx, version)) = guard else { return };
        let Some(f) = self.files.get_mut(idx) else { return };
        if f.editor.buffer.version() == version {
            return;
        }
        // A picture's, a PDF's or an extension page's buffer stays empty;
        // nothing to say about it (⌘V / ⌘/ on a PDF tab edited it and
        // marked the tab unsaved).
        if f.diff.is_none() {
            let mut buffer = Buffer::from_text(f.editor.buffer.id, "");
            buffer.mark_saved();
            f.editor = ide_editor::Editor::new(buffer);
            return;
        }
        let Some(d) = f.diff.as_ref() else { return };
        let mut text = d.doc.text.clone();
        if let Some(t) = self.diff_tab_readonly_text(idx) {
            text = t;
        }
        let Some(f) = self.files.get_mut(idx) else { return };
        let head = f.editor.buffer.selections.primary().head;
        let id = f.editor.buffer.id;
        let mut buffer = Buffer::from_text(id, &text);
        buffer.mark_saved();
        let top = f.editor.viewport;
        f.editor = ide_editor::Editor::new(buffer);
        f.editor.viewport = top;
        f.editor.move_cursor_to(head.min(f.editor.buffer.len_chars()));
        if self.diff_notice.is_none_or(|t| t.elapsed() > Duration::from_secs(5)) {
            self.diff_notice = Some(Instant::now());
            self.toast(ToastKind::Info, "Diff views are read-only. Use Git: Open File to edit the file.");
        }
    }

    // ---- git: diff tabs, discard, revert, remote ----

    /// Open (or focus) the diff tab for `path`.
    fn open_diff(&mut self, path: PathBuf, staged: bool) {
        let Some(g) = self.git.as_ref() else {
            self.toast(ToastKind::Info, "Not a git repository");
            return;
        };
        // The live buffer when the file is open, so unsaved edits show.
        let content = if staged {
            None
        } else {
            self.files.iter().find(|f| f.path == path && f.is_doc()).map(|f| f.editor.buffer.text_for_save())
        };
        g.diff_doc(path.clone(), staged, content);
        self.pending_diff = Some((path, staged));
    }

    fn show_diff_doc(&mut self, path: PathBuf, staged: bool, doc: git::DiffDoc) {
        let wanted = self.pending_diff.as_ref() == Some(&(path.clone(), staged));
        if wanted {
            self.pending_diff = None;
        }
        let same = |f: &OpenFile| f.path == path && f.diff.as_ref().is_some_and(|d| d.staged == staged && d.review.is_none() && d.commit.is_none());
        if let Some(i) = self.files.iter().position(same) {
            // A diff tab drawn by `diff_tab.rs` refreshes its own model.
            if self.diff_tab_refresh(i, &doc) {
                // So do its other views (a split shows the same diff twice).
                let views: Vec<usize> = (i + 1..self.files.len()).filter(|&k| same(&self.files[k])).collect();
                for k in views {
                    self.diff_tab_refresh(k, &doc);
                }
                if wanted {
                    // The view in the focused pane, when there is one.
                    let k = if same(&self.files[self.active_idx]) { self.active_idx } else { i };
                    self.switch_tab(k);
                }
                return;
            }
            // Refresh in place, keeping the scroll position.
            let f = &mut self.files[i];
            if f.diff.as_ref().is_some_and(|d| d.doc.text != doc.text || d.doc.kinds != doc.kinds) {
                let head = f.editor.buffer.selections.primary().head;
                let top = f.editor.viewport;
                let mut buffer = Buffer::from_text(f.editor.buffer.id, &doc.text);
                buffer.mark_saved();
                f.editor = ide_editor::Editor::new(buffer);
                f.editor.viewport = top;
                f.editor.move_cursor_to(head.min(f.editor.buffer.len_chars()));
            }
            if let Some(d) = f.diff.as_mut() {
                d.doc = doc;
            }
            if wanted {
                self.switch_tab(i);
                self.jump_to_first_change();
            }
            self.request_redraw();
            return;
        }
        if !wanted {
            return;
        }
        let id = self.next_buffer_id;
        self.next_buffer_id += 1;
        let mut f = OpenFile::new(path.clone(), doc.text.clone(), id);
        // Never announced to a language server, never confused with the file.
        f.uri = format!("ide2-diff://{}{}", if staged { "index" } else { "worktree" }, lsp::path_to_file_uri(&path).trim_start_matches("file://"));
        f.diff = Some(DiffView { doc, staged, review: None, commit: None });
        // In the pane that asked (it landed in the first one before).
        f.group = self.focused_group();
        self.files.push(f);
        self.active_idx = self.files.len() - 1;
        self.dismiss_overlays();
        self.on_active_file_changed();
        self.jump_to_first_change();
        self.request_redraw();
    }

    /// Put the cursor on the first changed line of the active diff tab.
    fn jump_to_first_change(&mut self) {
        let Some(line) = self.active_file().diff.as_ref().and_then(|d| d.doc.kinds.iter().position(|&k| k != 0)) else { return };
        self.goto_line_col(line as u32, 0);
        self.active_file_mut().editor.scroll_cursor(ide_editor::editor::ScrollTo::Center);
    }

    /// Re-diff every open diff tab (after a save, a stage, a commit…).
    fn refresh_diff_tabs(&mut self) {
        let Some(g) = self.git.as_ref() else { return };
        for f in &self.files {
            // Commit and Timeline tabs don't show the work tree.
            if let Some(d) = f.diff.as_ref().filter(|d| d.commit.is_none()) {
                let content = if d.staged {
                    None
                } else {
                    self.files.iter().find(|o| o.path == f.path && o.is_doc()).map(|o| o.editor.buffer.text_for_save())
                };
                g.diff_doc(f.path.clone(), d.staged, content);
            }
        }
    }

    /// From a diff tab: open the file itself at the same line.
    fn open_diff_source(&mut self) {
        let f = self.active_file();
        let Some(d) = f.diff.as_ref() else {
            return;
        };
        let (line, _) = f.editor.buffer.offset_to_line_col(f.editor.buffer.selections.primary().head);
        let mut target = d.doc.new_no.get(line).copied().filter(|&n| n > 0).or_else(|| d.doc.new_no[..line.min(d.doc.new_no.len())].iter().rev().copied().find(|&n| n > 0)).unwrap_or(1);
        // A diff tab of `diff_tab.rs` holds the file's own lines.
        if let Some(l) = self.diff_tab_source_line() {
            target = l + 1;
        }
        let path = f.path.clone();
        self.open_file(path);
        self.goto_line_col(target.saturating_sub(1), 0);
        self.active_file_mut().editor.scroll_cursor(ide_editor::editor::ScrollTo::Center);
    }

    /// Ask before throwing work away (always yes under a test script).
    fn confirm(&self, title: &str, text: &str) -> bool {
        if !dialogs_enabled() {
            return true;
        }
        match rfd::MessageDialog::new()
            .set_title(title)
            .set_description(text)
            .set_level(rfd::MessageLevel::Warning)
            .set_buttons(rfd::MessageButtons::OkCancelCustom("Discard".into(), "Cancel".into()))
            .show()
        {
            rfd::MessageDialogResult::Ok => true,
            rfd::MessageDialogResult::Custom(label) => label == "Discard",
            _ => false,
        }
    }

    fn git_discard(&mut self, paths: Vec<PathBuf>) {
        let Some(_) = self.git.as_ref() else { return };
        let what = match paths.as_slice() {
            [] => "all changes in the working tree".to_string(),
            [p] => format!("your changes to {}", p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()),
            ps => format!("your changes to {} files", ps.len()),
        };
        if !self.confirm("Discard changes", &format!("Discard {what}? This can't be undone; untracked files are deleted.")) {
            return;
        }
        if let Some(g) = self.git.as_ref() {
            g.discard(paths);
        }
    }

    /// Put the HEAD version of the change under the cursor back (one undo
    /// step).
    fn git_revert_change(&mut self) {
        if self.git.is_none() || self.active_file().is_view() {
            return;
        }
        let f = self.active_file();
        let (line, _) = f.editor.buffer.offset_to_line_col(f.editor.buffer.selections.primary().head);
        let line = line as u32;
        let hunks = git::hunks_against_head(&self.workspace_root, &f.path, &f.editor.buffer.text_for_save());
        let hit = hunks.iter().find(|h| {
            if h.new_lines == 0 {
                line == h.new_start || line + 1 == h.new_start
            } else {
                line >= h.new_start && line < h.new_start + h.new_lines
            }
        });
        let Some(h) = hit.cloned() else {
            self.toast(ToastKind::Info, "No change at the cursor");
            return;
        };
        let f = self.active_file_mut();
        let buf = &mut f.editor.buffer;
        let n = buf.line_count();
        let start = buf.line_col_to_offset(h.new_start as usize, 0).unwrap_or_else(|| buf.len_chars());
        let end = if (h.new_start + h.new_lines) as usize >= n {
            buf.len_chars()
        } else {
            buf.line_col_to_offset((h.new_start + h.new_lines) as usize, 0).unwrap_or_else(|| buf.len_chars())
        };
        let mut old = ide_buffer::normalize_line_endings(&h.old_text).into_owned();
        // Replacing the file's last line: keep its (missing) newline as is.
        if end == buf.len_chars() && !buf.text().ends_with('\n') && old.ends_with('\n') {
            old.pop();
        }
        buf.begin_transaction();
        buf.replace(start, end, &old);
        buf.end_transaction();
        f.editor.move_cursor_to(start);
        f.editor.reveal_cursor();
        self.after_buffer_edit();
        self.sync_lsp_after_edit();
    }

    /// Run a push/pull/fetch/sync in the background.
    fn git_remote(&mut self, op: git::RemoteOp) {
        if self.git.is_none() {
            self.toast(ToastKind::Info, "Not a git repository");
            return;
        }
        if self.git_status.busy.is_some() {
            return;
        }
        if matches!(op, git::RemoteOp::Pull | git::RemoteOp::Sync) {
            self.save_all();
            if self.git_after_save(git_ui::AfterSave::Remote(op)) {
                return;
            }
        }
        self.git_status.busy = Some(op.busy_label());
        let (root, proxy) = (self.workspace_root.clone(), self.proxy.clone());
        std::thread::spawn(move || {
            let result = git::run_remote(&root, op);
            let _ = proxy.send_event(UserEvent::GitRemoteDone { op, result });
        });
        self.request_redraw();
    }

    fn run_command_inner(&mut self, cmd: commands::Command) {
        use commands::Command as C;
        tracing::debug!("command {cmd:?}");
        let tab_w = self.active_file().editor.tab_size() as usize;
        let tab = self.active_file().editor.indent_unit();
        match cmd {
            // ---- File
            C::NewFile => self.new_untitled_file(),
            C::OpenFile => {
                if dialog_suppressed("file dialog: Open file") {
                    return;
                }
                if let Some(path) = rfd::FileDialog::new().set_title("Open file").pick_file() {
                    self.open_file_bg(path);
                }
            }
            C::OpenFolder => self.pick_workspace(),
            C::OpenRecent => self.open_recent_popup(),
            C::OpenRecentProject(n) => self.open_recent_index(n),
            C::ClearRecentProjects => self.clear_recent(),
            C::Save => {
                self.save_active_file();
            }
            C::SaveAs => self.save_as_dialog(),
            C::SaveAll => self.save_all(),
            C::CloseTab => self.close_tab(self.active_idx),
            C::CloseOtherTabs => self.close_other_tabs(),
            C::CloseAllTabs => self.close_all_tabs(),
            C::CloseTabsToLeft => self.tabs_command(tabs::TabAct::CloseLeft),
            C::CloseTabsToRight => self.tabs_command(tabs::TabAct::CloseRight),
            C::CloseSavedTabs => self.tabs_command(tabs::TabAct::CloseSaved),
            C::TogglePinTab => self.tabs_command(tabs::TabAct::Pin),
            C::KeepEditorOpen => self.tabs_command(tabs::TabAct::KeepOpen),
            C::ReopenClosedTab => self.reopen_closed_tab(),
            C::NextTab => self.cycle_tab(1),
            C::PrevTab => self.cycle_tab(-1),
            C::Tab(n) => {
                if n >= 1 && n <= self.files.len() {
                    self.switch_tab(n - 1);
                }
            }
            C::RenameFile => {
                let p = self.active_file().path.clone();
                if self.active_file().untitled || !p.exists() {
                    self.rename_active_file();
                } else {
                    self.explorer_start_rename(p);
                }
            }
            C::DeleteFile => {
                let p = self.active_file().path.clone();
                if !self.active_file().untitled && p.exists() {
                    self.explorer_trash(p);
                }
            }
            C::ExplorerNewFile => self.explorer_start_new(false, None),
            C::ExplorerNewFolder => self.explorer_start_new(true, None),
            C::RevealInFinder => {
                // An untitled buffer (or a file deleted since) has nothing
                // on disk to show: `open -R` would fail silently.
                let p = self.active_file().path.clone();
                if self.active_file().untitled || !p.exists() {
                    self.toast(ToastKind::Info, "Not saved yet: nothing to reveal");
                } else {
                    reveal_in_file_manager(&p);
                }
            }
            C::CopyPath => {
                let p = self.active_file().path.to_string_lossy().to_string();
                self.set_clipboard(&p);
                self.toast(ToastKind::Info, "Copied path");
            }
            C::CopyRelativePath => {
                let p = self.active_file().path.clone();
                let rel = p.strip_prefix(&self.workspace_root).unwrap_or(&p).to_string_lossy().to_string();
                self.set_clipboard(&rel);
                self.toast(ToastKind::Info, "Copied relative path");
            }
            C::ReloadFile => self.reload_active_file(),
            C::ReopenWithEncoding => self.open_encoding_picker(PickKind::ReopenEncoding),
            C::ChangeEndOfLine | C::ChangeIndentation | C::IndentUsingSpaces | C::IndentUsingTabs | C::DetectIndentation | C::ConvertIndentationToSpaces | C::ConvertIndentationToTabs => {
                self.text_command(cmd);
            }
            C::Run => self.run_active(),
            C::RunWithProfiler => self.profile_run_active(),
            C::RunWithArgs => self.run_args_prompt(false),
            C::RunWithProfilerArgs => self.run_args_prompt(true),
            C::ClearProfile => self.profile_clear(),
            C::ToggleHeatMap => self.profile_toggle_heat(),
            C::ShowHotSpots => self.profile_show_hot_spots(),
            C::RunTests => self.run_tests(),
            C::RunTask => self.open_task_picker(),
            C::RerunTask => match self.last_task.clone() {
                Some(t) => self.run_task(t),
                None => self.open_task_picker(),
            },
            C::DebugSelect => self.open_debug_picker(),
            C::DebugWithClaude => self.claude_debug_ask(),
            C::DebugRestart => match self.debug_target.clone() {
                Some(t) => self.start_debug_target(t),
                None => self.start_debug(),
            },
            C::ToggleDebugConsole => {
                if self.terminal_visible && self.bottom_tab == BottomTab::DebugConsole {
                    self.terminal_visible = false;
                    self.terminal_focused = false;
                } else {
                    self.show_debug_console(true);
                }
            }
            C::FlutterHotReload => self.flutter_reload(false, true),
            C::FlutterHotRestart => self.flutter_reload(true, true),
            C::FlutterSelectDevice => self.open_flutter_device_picker(),
            C::MarkdownPreview => self.open_markdown_preview(),
            C::OrganizeImports => self.run_source_action(&["source.organizeImports"], "typescript", false),
            C::FixAll => self.run_source_action(&["source.fixAll.eslint", "source.fixAll"], "eslint", false),
            C::LivePreview => self.open_live_preview(),
            C::ToggleLiveValues => self.toggle_live_values(),
            C::InspectElement => self.inspect_toggle(),
            C::RevealInPage => self.inspect_reveal(),
            C::ClearLiveValues => self.clear_live_values(),
            C::StopLivePreview => {
                if self.preview.take().is_some() {
                    self.toast(ToastKind::Info, "Live preview stopped");
                } else {
                    self.toast(ToastKind::Info, "Live preview is not running");
                }
            }
            C::OpenDevServer => self.open_dev_server(),
            C::OpenInDefaultBrowser => self.open_in_default_browser(),
            C::GitPull => self.git_remote(git::RemoteOp::Pull),
            C::GitPush => self.git_remote(git::RemoteOp::Push),
            C::GitFetch => self.git_remote(git::RemoteOp::Fetch),
            C::GitSync => self.git_remote(git::RemoteOp::Sync),
            C::GitStash => self.git_job(GitJob::Stash { untracked: false }),
            C::GitStashUntracked => self.git_job(GitJob::Stash { untracked: true }),
            C::GitStashPop => self.git_job(GitJob::StashOp { op: 1, name: "stash@{0}".into() }),
            C::GitStashApply => self.git_job(GitJob::ListStashes { op: 0 }),
            C::GitStashDrop => self.git_job(GitJob::ListStashes { op: 2 }),
            C::GitViewHistory => self.git_job(GitJob::Log { file: None }),
            C::GitFileHistory => {
                if !self.active_file().untitled && self.active_file().is_doc() {
                    let p = self.active_file().path.clone();
                    // The commit picked opens with this file first.
                    self.diff_tabs.history_file = Some(p.clone());
                    self.git_job(GitJob::Log { file: Some(p) });
                }
            }
            C::MergeAcceptCurrent => self.accept_conflict_at_cursor(0),
            C::MergeAcceptIncoming => self.accept_conflict_at_cursor(1),
            C::MergeAcceptBoth => self.accept_conflict_at_cursor(2),
            C::MergeNextConflict => self.next_conflict(),
            C::TsCheckProject => self.ts_check_project(),
            C::GitOpenChanges => {
                if self.active_file().is_doc() && !self.active_file().untitled {
                    let p = self.active_file().path.clone();
                    self.open_diff(p, false);
                }
            }
            C::GitOpenFile => self.open_diff_source(),
            C::GitDiscardFile => {
                if self.active_file().is_doc() && !self.active_file().untitled {
                    let p = self.active_file().path.clone();
                    self.git_discard(vec![p]);
                }
            }
            C::GitDiscardAll => self.git_discard(Vec::new()),
            C::GitRevertChange => self.git_revert_change(),
            C::GitCommitAmend => self.git_amend(!self.git_panel.x.amend),
            C::GitUncommit => self.git_uncommit(false),
            C::GitGenerateCommitMessage => self.git_ai_message(),
            C::GitNextChange => {
                self.goto_change(1);
            }
            C::GitPrevChange => {
                self.goto_change(-1);
            }
            C::GitToggleHunk => self.hunk_toggle_at_cursor(),
            C::GitStageHunk => self.hunk_stage_at_cursor(false),
            C::GitStageHunkAndNext => self.hunk_stage_at_cursor(true),
            C::GitPullRebase => self.git_remote_extra(false),
            C::GitForcePush => self.git_remote_extra(true),
            C::GitInit => self.git_init(),
            C::GitCopyPermalink => self.git_copy_permalink(),
            C::GitDeleteBranch => self.git_branch_prompt(0),
            C::GitRenameBranch => self.git_branch_prompt(1),
            C::GitOpenProjectDiff => self.diff_open_project(),
            C::ToggleBlameColumn => self.toggle_blame_column(),
            C::DiffClipboardWithSelection => self.diff_clipboard_with_selection(),
            C::GitCompareWithBranch => self.diff_compare_branch_prompt(),
            C::GitShowStash => self.git_job(GitJob::ListStashes { op: 3 }),
            C::AgentKeepHunk => self.agent_review_command("keep"),
            C::AgentRejectHunk => self.agent_review_command("reject"),
            C::AgentKeepAll => self.agent_review_command("keepall"),
            C::AgentRejectAll => self.agent_review_command("rejectall"),
            C::AgentNextHunk => self.agent_review_command("next"),
            C::AgentPrevHunk => self.agent_review_command("prev"),
            C::InlineAssist => self.inline_assist_open(None),
            C::InlineAssistExplain => self.assist_explain_fix(false),
            C::InlineAssistFix => self.assist_explain_fix(true),
            C::SaveWithEncoding => self.open_encoding_picker(PickKind::SaveEncoding),
            C::Quit => self.request_quit(),
            // ---- Edit
            C::Undo => {
                let f = self.active_file_mut();
                f.editor.undo();
                f.editor.reveal_cursor();
                if let Some(v) = self.vim.as_mut() {
                    v.reset(&mut self.files[self.active_idx].editor);
                }
            }
            C::Redo => {
                let f = self.active_file_mut();
                f.editor.redo();
                f.editor.reveal_cursor();
            }
            C::Cut => self.clipboard_copy(true),
            C::Copy => self.clipboard_copy(false),
            C::Paste => self.clipboard_paste(),
            C::SelectAll => self.active_file_mut().editor.select_all(),
            C::SelectLine => self.active_file_mut().editor.select_line(),
            C::SelectWord => self.active_file_mut().editor.select_word(),
            C::DuplicateLine => self.edit_op(|e| e.duplicate_line()),
            C::DeleteLine => self.edit_op(|e| e.delete_line()),
            C::MoveLineUp => self.edit_op(|e| e.move_line_up()),
            C::MoveLineDown => self.edit_op(|e| e.move_line_down()),
            C::Rewrap => self.rewrap_active(),
            C::JoinLines => self.edit_op(|e| e.join_lines()),
            C::Transpose => self.edit_op(|e| e.transpose()),
            C::ToggleLineComment => {
                // Where the caret is decides the syntax: `<!-- -->` in a
                // template, `//` in its script block, `{/* */}` in JSX.
                match self.comment_style_at_cursor() {
                    Some(syntax::CommentStyle { line: Some(p), .. }) => self.edit_op(|e| e.toggle_line_comment(p)),
                    Some(syntax::CommentStyle { line: None, block: (o, c) }) => self.edit_op(|e| e.toggle_lines_block_comment(o, c)),
                    None => {
                        let prefix = self.comment_prefix();
                        self.edit_op(|e| e.toggle_line_comment(&prefix));
                    }
                }
            }
            C::ToggleBlockComment => {
                let (o, c) = match self.comment_style_at_cursor() {
                    Some(st) => (st.block.0.to_string(), st.block.1.to_string()),
                    None => self.block_comment_pair(),
                };
                self.edit_op(|e| e.toggle_block_comment(&o, &c));
            }
            C::Indent => self.edit_op(|e| e.indent_lines(&tab)),
            C::Outdent => self.edit_op(|e| e.dedent(tab_w)),
            C::NewlineBelow => self.edit_op(|e| e.newline_below(&tab)),
            C::NewlineAbove => self.edit_op(|e| e.newline_above(&tab)),
            C::DeleteWordLeft => self.edit_op(|e| e.delete_word_left()),
            C::DeleteWordRight => self.edit_op(|e| e.delete_word_right()),
            C::DeleteToLineStart => self.edit_op(|e| e.delete_to_line_start()),
            C::DeleteToLineEnd => self.edit_op(|e| e.delete_to_line_end()),
            C::UpperCase => self.edit_op(|e| e.to_uppercase()),
            C::LowerCase => self.edit_op(|e| e.to_lowercase()),
            C::TitleCase => self.edit_op(|e| e.to_title_case()),
            C::SnakeCase => self.edit_op(|e| e.to_snake_case()),
            C::CamelCase => self.edit_op(|e| e.to_camel_case()),
            C::SortLines => self.edit_op(|e| e.sort_lines(false)),
            C::SortLinesReverse => self.edit_op(|e| e.sort_lines(true)),
            C::ReverseLines => self.edit_op(|e| e.reverse_lines()),
            C::UniqueLines => self.edit_op(|e| e.unique_lines()),
            C::TrimTrailingWhitespace => self.edit_op(|e| {
                e.clean_on_save(true, false);
            }),
            // ---- Selection
            C::SelectNextOccurrence => {
                let f = self.active_file_mut();
                f.editor.select_next_occurrence();
                f.editor.reveal_cursor();
            }
            C::SelectAllOccurrences => self.active_file_mut().editor.select_all_occurrences(),
            C::AddCursorAbove => {
                let f = self.active_file_mut();
                f.editor.add_cursor_vertical(false);
                f.editor.reveal_cursor();
            }
            C::AddCursorBelow => {
                let f = self.active_file_mut();
                f.editor.add_cursor_vertical(true);
                f.editor.reveal_cursor();
            }
            C::SplitSelectionIntoLines => self.active_file_mut().editor.split_selection_into_lines(),
            C::ExpandSelection => self.expand_selection(),
            C::ShrinkSelection => self.active_file_mut().editor.shrink_selection(),
            C::GoToMatchingBracket => {
                let f = self.active_file_mut();
                f.editor.move_to_matching_bracket(false);
                f.editor.reveal_cursor();
            }
            // ---- Code
            C::FormatDocument => self.format_document(),
            C::RestartLanguageServer => self.restart_language_servers(),
            C::RenameSymbol => self.open_rename_box(),
            C::CodeActions => self.open_code_actions(),
            C::GoToDefinition => self.request_definition(),
            C::GoToTypeDefinition => self.goto_kind(lsp_ui::NavKind::TypeDefinition),
            C::GoToImplementation => self.goto_kind(lsp_ui::NavKind::Implementation),
            C::GoToDeclaration => self.goto_kind(lsp_ui::NavKind::Declaration),
            C::ChangeLanguageMode => self.open_language_picker(),
            C::FindReferences => {
                if let Some(lsp) = self.active_server_with("textDocument/references") {
                    let (line, col) = self.cursor_lsp();
                    let uri = self.active_file().uri.clone();
                    lsp.request_references(self.proxy.clone(), uri, line, col);
                } else {
                    self.toast(ToastKind::Info, "No language server for this file");
                }
            }
            C::ShowHover => self.show_hover_at_caret(),
            C::TriggerCompletion => self.request_completion(),
            C::ShowWordCompletions => self.offer_words(true),
            C::NextDiagnostic => self.jump_diagnostic(true),
            C::PrevDiagnostic => self.jump_diagnostic(false),
            // ---- Go
            C::FileFinder => self.open_palette(PaletteMode::Files),
            C::CommandPalette => self.open_palette(PaletteMode::Commands),
            C::GoToLine => self.open_palette(PaletteMode::Line),
            C::GitSwitchBranch => self.open_branch_picker(),
            C::Fold => {
                let (l, _) = self.cursor_lc();
                if !self.active_file_mut().editor.fold_at(l) {
                    self.toast(ToastKind::Info, "Nothing to fold here");
                }
            }
            C::Unfold => {
                let (l, _) = self.cursor_lc();
                self.active_file_mut().editor.unfold_line(l);
            }
            C::ToggleFold => {
                let (l, _) = self.cursor_lc();
                self.active_file_mut().editor.toggle_fold(l);
            }
            C::FoldAll => self.active_file_mut().editor.fold_all(),
            C::UnfoldAll => self.active_file_mut().editor.unfold_all(),
            C::GoToSymbol => self.open_symbols(),
            C::GoToWorkspaceSymbol => self.open_workspace_symbols(),
            C::NextSymbol | C::PrevSymbol | C::SelectEnclosingSymbol | C::ShowCallHierarchy | C::FoldFunctions | C::FoldLevel(_) | C::FocusOutline => self.outline_command(cmd),
            C::NavBack => self.nav_back(),
            C::NavForward => self.nav_forward(),
            C::ScrollCursorCenter => self.active_file_mut().editor.scroll_cursor(ide_editor::editor::ScrollTo::Center),
            C::ScrollCursorTop => self.active_file_mut().editor.scroll_cursor(ide_editor::editor::ScrollTo::Top),
            C::ScrollCursorBottom => self.active_file_mut().editor.scroll_cursor(ide_editor::editor::ScrollTo::Bottom),
            // ---- Find
            C::Find => self.open_find(),
            C::Replace => self.open_replace(),
            C::FindInFiles => self.open_search(),
            C::ReplaceInFiles => {
                self.open_search();
                self.search.focus = search_ui::Focus::Replace;
                self.search.replace_field.select_all(&self.search.replace);
            }
            C::StructuralSearch => self.ssr_open(),
            C::FindNext => {
                if self.find.visible || !self.find.query.is_empty() {
                    if !self.find.visible {
                        self.find.visible = true;
                        self.refresh_find_matches();
                    }
                    self.find_next();
                }
            }
            C::FindPrev => {
                if self.find.visible || !self.find.query.is_empty() {
                    if !self.find.visible {
                        self.find.visible = true;
                        self.refresh_find_matches();
                    }
                    self.find_prev();
                }
            }
            // With the Search view focused, its own toggles.
            C::ToggleFindCase if self.search_has_keyboard() => self.search_toggle(search_ui::SearchZone::ToggleCase),
            C::ToggleFindWholeWord if self.search_has_keyboard() => self.search_toggle(search_ui::SearchZone::ToggleWord),
            C::ToggleFindRegex if self.search_has_keyboard() => self.search_toggle(search_ui::SearchZone::ToggleRegex),
            C::ToggleFindCase => {
                self.find.case_sensitive = !self.find.case_sensitive;
                self.refresh_find_matches();
                self.find_jump_to_current();
            }
            C::ToggleFindWholeWord => {
                self.find.whole_word = !self.find.whole_word;
                self.refresh_find_matches();
                self.find_jump_to_current();
            }
            C::ToggleFindRegex => {
                self.find.regex = !self.find.regex;
                self.refresh_find_matches();
                self.find_jump_to_current();
            }
            C::ToggleFindInSelection => {
                // Opening the bar on a multi-line selection turns it on already.
                let was_open = self.find.visible;
                if !was_open {
                    self.open_find();
                }
                if was_open || !self.find.in_selection {
                    self.toggle_find_in_selection();
                }
            }
            C::UseSelectionForFind => self.use_selection_for_find(),
            C::NextSearchResult => self.search_next(true, !self.search_focused),
            C::PrevSearchResult => self.search_next(false, !self.search_focused),
            C::QuickTextSearch => self.quick_open(),
            // ---- View
            C::ToggleSidebar => self.toggle_sidebar(),
            C::ToggleTerminal => self.toggle_terminal(),
            C::ToggleProblems => self.toggle_problems(),
            C::ToggleTimeline => self.toggle_timeline(),
            C::ShowResourceMeter => self.res_toggle(),
            C::ToggleChat => self.toggle_chat(),
            C::ClaudeNewConversation => self.threads_new(),
            C::ClaudeNextConversation => self.threads_cycle(1),
            C::ClaudePrevConversation => self.threads_cycle(-1),
            C::ClaudeConversationHistory => self.history_open(),
            C::ClaudeRenameConversation => self.threads_rename_active(),
            C::ClaudeCloseConversation => self.threads_close(self.threads.active),
            C::ClaudeFollowAgent => self.threads_toggle_follow(),
            C::ClaudeExportConversation => self.threads_export_markdown(),
            C::ToggleBrowser => self.toggle_browser(),
            C::SplitEditor => self.split_editor(),
            C::MoveEditorToOtherGroup => self.move_editor_to_other_group(),
            C::FocusOtherGroup => self.focus_group_step(1),
            C::JoinEditorGroups => self.merge_groups(),
            C::SplitEditorDown => self.split_dir(panes::Dir::Down),
            C::SplitEditorLeft => self.split_dir(panes::Dir::Left),
            C::SplitEditorUp => self.split_dir(panes::Dir::Up),
            C::CloseEditorGroup => self.close_group(),
            C::FocusGroupLeft => _ = self.focus_group_dir(panes::Dir::Left),
            C::FocusGroupRight => _ = self.focus_group_dir(panes::Dir::Right),
            C::FocusGroupUp => _ = self.focus_group_dir(panes::Dir::Up),
            C::FocusGroupDown => _ = self.focus_group_dir(panes::Dir::Down),
            C::FocusNextGroup => self.focus_group_step(1),
            C::FocusPrevGroup => self.focus_group_step(-1),
            C::MoveEditorLeft => self.move_editor_dir(panes::Dir::Left),
            C::MoveEditorRight => self.move_editor_dir(panes::Dir::Right),
            C::MoveEditorUp => self.move_editor_dir(panes::Dir::Up),
            C::MoveEditorDown => self.move_editor_dir(panes::Dir::Down),
            C::MoveEditorToPrevGroup => self.move_editor_step(-1),
            C::ToggleMaximizeGroup => self.toggle_maximize_group(),
            C::EvenGroupSizes => self.even_group_sizes(),
            C::OpenDefinitionToSide => self.open_definition_to_side(),
            C::FocusExplorer => {
                self.show_sidebar_view(SidebarView::Explorer);
                self.focus_explorer();
            }
            C::FocusSearch => {
                self.show_sidebar_view(SidebarView::Search);
                self.search_focused = true;
            }
            C::FocusSourceControl => {
                self.show_sidebar_view(SidebarView::SourceControl);
                self.git_panel.focused = true;
                self.search_focused = false;
            }
            C::FocusDebug => self.show_sidebar_view(SidebarView::Debug),
            C::FocusTestExplorer => self.show_sidebar_view(SidebarView::Tests),
            C::RunTestAtCursor => self.tests_run_at_cursor(false),
            C::DebugTestAtCursor => self.tests_debug_at_cursor(),
            C::RunTestsInFile => self.tests_run_file(false),
            C::RerunLastTest => self.tests_rerun(),
            C::RunAllTests => self.tests_run_all(false),
            C::RunFailedTests => self.tests_run_failed(),
            C::StopTestRun => self.tests_stop(),
            C::RunTestAtCursorWithCoverage => self.tests_run_at_cursor(true),
            C::RunTestsInFileWithCoverage => self.tests_run_file(true),
            C::LoadCoverageFile => self.tests_load_coverage_pick(),
            C::ToggleCoverage => self.tests_toggle_coverage(),
            C::ClearTestResults => self.tests_clear(),
            C::ToggleTestWatch => self.tests_toggle_watch(),
            C::ShowExtensions => self.show_extensions(),
            C::ShowOutput => {
                self.terminal_visible = true;
                self.bottom_tab = BottomTab::Output;
                self.request_redraw();
            }
            C::OpenExtensionSettings => {
                let file = Self::host_settings_file();
                if !file.exists() {
                    if let Some(dir) = file.parent() {
                        let _ = std::fs::create_dir_all(dir);
                    }
                    let _ = std::fs::write(&file, "{\n  // Settings of extensions, by the names their documentation uses:\n  // \"prettier.semi\": false\n}\n");
                }
                self.open_file(file);
            }
            C::RestartExtensionHost => {
                self.lsps.remove(exthost::KEY);
                self.lsp_unavailable.remove(exthost::KEY);
                self.lsp_starting.remove(exthost::KEY);
                self.host_stopped();
                self.host_reported.clear();
                if self.host_wanted() {
                    self.host_start();
                    self.toast(ToastKind::Info, "Restarting the extension host…");
                } else {
                    self.toast(ToastKind::Info, "No enabled extension has code to run");
                }
            }
            C::SelectColorTheme => self.open_theme_picker(None),
            C::SelectIconTheme => self.open_icon_theme_picker(None),
            C::InstallExtensionVsix => self.install_vsix_dialog(),
            // With a picture in front these zoom the picture.
            C::ZoomIn => {
                if !self.canvas_zoom_command(1) && !self.image_zoom_command(1) && !self.pdf_zoom_command(1) {
                    self.zoom_by(1.0)
                }
            }
            C::ZoomOut => {
                if !self.canvas_zoom_command(-1) && !self.image_zoom_command(-1) && !self.pdf_zoom_command(-1) {
                    self.zoom_by(-1.0)
                }
            }
            C::ZoomReset => {
                if !self.canvas_zoom_command(0) && !self.image_zoom_command(0) && !self.pdf_zoom_command(0) {
                    self.user_settings.font_size = 14.0;
                    self.persist_settings();
                }
            }
            C::ToggleCodeCanvas => self.canvas_toggle(),
            C::ToggleMinimap => {
                self.user_settings.minimap = !self.user_settings.minimap;
                self.persist_settings();
            }
            C::ToggleZenMode => self.toggle_zen_mode(),
            C::JumpToText => self.start_jump(false),
            C::ToggleCenteredLayout => self.toggle_centered_layout(),
            C::ToggleWordWrap => {
                // Flip it for what's on screen: on everywhere, or off.
                let on = self.user_settings.wraps(&self.active_file().path);
                self.user_settings.word_wrap = if on { "off" } else { "on" }.to_string();
                self.persist_settings();
                self.sync_viewport();
                self.active_file_mut().editor.reveal_cursor();
            }
            C::ToggleRelativeLineNumbers => {
                self.user_settings.relative_line_numbers = !self.user_settings.relative_line_numbers;
                self.persist_settings();
            }
            C::ToggleVimMode => self.set_vim_mode(!self.user_settings.vim_mode),
            C::ToggleInlineBlame => {
                self.user_settings.inline_blame = !self.user_settings.inline_blame;
                self.persist_settings();
                if self.user_settings.inline_blame {
                    self.request_blame();
                }
            }
            C::ToggleTheme => {
                let light = self.user_settings.theme.eq_ignore_ascii_case("light");
                self.user_settings.theme = if light { "dark" } else { "light" }.to_string();
                self.persist_settings();
            }
            C::OpenSettings => self.toggle_settings(),
            C::OpenSettingsJson => {
                if !Settings::path().exists() {
                    let _ = self.user_settings.save();
                }
                self.settings_panel.visible = false;
                self.open_file(Settings::path());
            }
            C::OpenProjectSettings => self.open_project_settings(),
            C::ToggleInlineCompletions => self.toggle_inline_completions(),
            C::OpenKeyboardShortcuts | C::ImportVsCodeKeybindings | C::ToggleKeybindingsTroubleshooting | C::AddLineComment | C::RemoveLineComment => self.keymap_command(cmd),
            C::OpenKeybindings => {
                let path = keybindings_path();
                if !path.exists() {
                    let _ = std::fs::create_dir_all(settings::config_dir());
                    let _ = std::fs::write(&path, commands::KEYBINDINGS_TEMPLATE);
                }
                self.open_file(path);
            }
            C::RevealActiveFile => {
                let p = self.active_file().path.clone();
                self.show_sidebar_view(SidebarView::Explorer);
                self.tree.reveal(&p);
                self.scroll_tree_to(&p);
            }
            C::CollapseTree => self.tree.collapse_all(),
            // ---- Debug
            C::DebugStart => {
                if self.debug.is_some() {
                    self.debug_continue();
                } else {
                    self.start_debug();
                }
            }
            C::DebugStepOver => self.debug_step_over(),
            C::DebugStepInto => self.debug_step_into(),
            C::DebugStepOut => self.debug_step_out(),
            C::DebugStop => self.debug_terminate(),
            C::DebugPause => self.dbg_pause(),
            C::DebugRunToCursor => self.dbg_run_to_cursor(None),
            C::DebugEvaluateSelection => self.dbg_eval_selection(),
            C::DebugAddWatch => {
                let e = self.active_file().editor.selected_text().unwrap_or_default();
                if e.trim().is_empty() {
                    self.dbg_click(debug_ui::DbgHit::WatchAdd);
                    self.show_sidebar_view(SidebarView::Debug);
                } else {
                    self.dbg_add_watch(e);
                }
            }
            C::DebugConditionalBreakpoint | C::DebugAddLogpoint => {
                let (line, _) = self.cursor_lc();
                let path = self.active_file().path.clone();
                self.dbg_edit_bp(&path, line, Some(if cmd == C::DebugAddLogpoint { 2 } else { 0 }));
            }
            C::DebugRemoveAllBreakpoints => self.dbg_remove_all(),
            C::DebugToggleAllBreakpoints => {
                let off = !self.dbg.all_disabled;
                self.dbg_set_all_disabled(off);
            }
            C::DebugAddConfiguration => self.dbg_add_configuration(),
            C::DebugAttach => self.dbg_attach_picker(None),
            C::DebugSelectThread => self.dbg_click(debug_ui::DbgHit::Thread),
            C::ToggleBreakpoint => {
                let (line, _) = self.cursor_lc();
                self.active_file_mut().toggle_breakpoint(line);
                self.sync_breakpoints(self.active_idx);
            }
            // ---- Git
            C::GitStageAll => self.git_stage(Vec::new()),
            C::GitUnstageAll => self.git_unstage(Vec::new()),
            C::GitCommit => {
                self.show_sidebar_view(SidebarView::SourceControl);
                self.git_panel.focused = true;
                if !self.git_panel.commit_msg.trim().is_empty() {
                    self.git_commit();
                }
            }
            C::GitRefresh => {
                if let Some(g) = self.git.as_ref() {
                    g.refresh();
                }
                self.refresh_git_diff();
            }
            // ---- Misc
            C::Welcome | C::CloneRepository | C::ImportFromVsCode | C::SetupCheck | C::GettingStarted | C::ReleaseNotes | C::ReportIssue
            | C::CopySystemInfo | C::ConfigureSnippets | C::About => self.onb_command(cmd),
            C::CargoRun => self.run_cargo("run"),
            C::CargoBuild => self.run_cargo("build"),
            C::CargoCheck => self.run_cargo("check"),
            C::CargoTest => self.run_cargo("test"),
            C::CargoClippy => self.run_cargo("clippy"),
            C::CargoFmt => self.run_cargo("fmt"),
            C::NewTerminal => {
                self.new_terminal(None);
            }
            C::KillTerminal => self.kill_terminal(self.active_term),
            C::NextTerminal => self.cycle_terminal(1),
            C::PrevTerminal => self.cycle_terminal(-1),
            C::ClearTerminal => {
                if let Some(t) = self.term() {
                    // Form feed clears most shells' screens.
                    t.write_input(&[0x0c]);
                }
            }
            C::InstallCliCommand => self.cli_install_command(),
        }
        self.request_redraw();
    }

    /// Run a buffer-editing closure on the active editor, then reveal the
    /// cursor and mark it as touched (cursor solid, LSP sync happens in the
    /// key path).
    fn edit_op(&mut self, f: impl FnOnce(&mut Editor)) {
        let ed = &mut self.active_file_mut().editor;
        f(ed);
        ed.reveal_cursor();
        self.touched_input();
        self.sync_lsp_after_edit();
        self.after_buffer_edit();
    }

    /// Housekeeping after any edit: autosave timer, vim search refresh.
    fn after_buffer_edit(&mut self) {
        if self.user_settings.autosave_delay_ms > 0 {
            self.autosave_due = Some(Instant::now() + Duration::from_millis(self.user_settings.autosave_delay_ms));
        }
        if let Some(v) = self.vim.as_mut() {
            v.refresh_search(&self.files[self.active_idx].editor);
        }
    }

    fn set_clipboard(&self, text: &str) {
        if let Ok(mut cb) = crate::clip::Clipboard::new() {
            let _ = cb.set_text(text.to_string());
        }
    }

    /// Line-comment marker for the active file's language.
    fn comment_prefix(&self) -> String {
        // A language from an extension says how it comments.
        if syntax::Lang::from_path(&self.active_file().path).is_none() {
            if let Some((Some(line), _)) = self.ext_registry.comment_tokens(&self.active_file().path) {
                return line;
            }
        }
        let ext = self.active_file().path.extension().and_then(|e| e.to_str()).unwrap_or("");
        match ext {
            "py" | "sh" | "bash" | "zsh" | "rb" | "yml" | "yaml" | "toml" | "cfg" | "ini" | "conf" | "pl" | "r" | "make" | "dockerfile" | "gitignore" => "#",
            "lua" | "sql" | "hs" => "--",
            "vim" => "\"",
            "html" | "htm" | "xml" | "md" | "svg" | "vue" => "<!--",
            "css" | "scss" | "less" => "/*",
            "clj" | "lisp" | "el" | "scm" => ";",
            "tex" | "erl" => "%",
            "bat" => "REM",
            _ => "//",
        }
        .to_string()
    }

    /// Comment syntax at the caret's line (its first non-blank character),
    /// for languages that mix several.
    fn comment_style_at_cursor(&self) -> Option<syntax::CommentStyle> {
        let f = self.active_file();
        let lang = syntax::Lang::from_path(&f.path)?;
        let buf = &f.editor.buffer;
        let (line, _) = buf.offset_to_line_col(buf.selections.primary().start());
        let text = buf.line(line).unwrap_or_default();
        let indent = text.chars().take_while(|c| c.is_whitespace()).count();
        let at = buf.line_col_to_offset(line, indent)?;
        syntax::comment_style_at(lang, &buf.text(), at)
    }

    fn block_comment_pair(&self) -> (String, String) {
        if syntax::Lang::from_path(&self.active_file().path).is_none() {
            if let Some((_, Some((open, close)))) = self.ext_registry.comment_tokens(&self.active_file().path) {
                return (format!("{open} "), format!(" {close}"));
            }
        }
        let ext = self.active_file().path.extension().and_then(|e| e.to_str()).unwrap_or("");
        let (o, c) = match ext {
            "html" | "htm" | "xml" | "md" | "svg" | "vue" => ("<!-- ", " -->"),
            "py" => ("\"\"\"", "\"\"\""),
            "lua" => ("--[[", "]]"),
            "hs" => ("{-", "-}"),
            _ => ("/* ", " */"),
        };
        (o.to_string(), c.to_string())
    }

    fn zoom_by(&mut self, delta: f32) {
        self.user_settings.font_size = (self.user_settings.font_size + delta).clamp(8.0, 32.0);
        self.persist_settings();
    }

    /// Expand the selection to the enclosing syntax node when tree-sitter
    /// knows the language, else the bracket/word heuristic.
    fn expand_selection(&mut self) {
        let f = self.active_file_mut();
        let lang = syntax::Lang::from_path(&f.path);
        let sels: Vec<ide_buffer::selection::Selection> = f.editor.buffer.selections.all().to_vec();
        if let Some(lang) = lang {
            let text = f.editor.buffer.text();
            let ranges: Option<Vec<(usize, usize)>> = sels
                .iter()
                .map(|s| syntax::enclosing_node_range(lang, &text, s.start(), s.end()))
                .collect();
            if let Some(ranges) = ranges {
                f.editor.expand_selection_to(ranges);
                f.editor.reveal_cursor();
                return;
            }
        }
        f.editor.expand_selection();
        f.editor.reveal_cursor();
    }

    fn request_definition(&mut self) {
        self.record_nav();
        if let Some(lsp) = self.active_server_with("textDocument/definition") {
            let (line, col) = self.cursor_lsp();
            let uri = self.active_file().uri.clone();
            let key = lsp.key();
            lsp.request_definition(self.proxy.clone(), uri.clone(), line, col);
            // A server that has only just come up (woken from sleep) may
            // answer from the file alone: ask again while the caret stays.
            let version = self.active_file().editor.buffer.version();
            let asked = uri.clone();
            self.res_lookup_sent(
                key,
                move |app| {
                    let f = app.active_file();
                    f.uri == asked && f.editor.buffer.version() == version && app.cursor_lsp() == (line, col)
                },
                move |app| {
                    if let Some(lsp) = app.active_server_with("textDocument/definition") {
                        lsp.request_definition(app.proxy.clone(), uri.clone(), line, col);
                    }
                },
            );
        } else if !self.res_wake_for_command(commands::Command::GoToDefinition) && !self.res_retry_when_up(commands::Command::GoToDefinition) {
            // (⌘-click on a sleeping or still waking server: asked again
            // once it is up.)
            self.toast(ToastKind::Info, "No language server for this file");
        }
    }

    // ---- files & tabs ----

    fn new_untitled_file(&mut self) {
        self.untitled_counter += 1;
        let name = if self.untitled_counter == 1 { "untitled".to_string() } else { format!("untitled-{}", self.untitled_counter) };
        let path = self.workspace_root.join(&name);
        let id = self.next_buffer_id;
        self.next_buffer_id += 1;
        let mut f = OpenFile::new(path, String::new(), id);
        f.untitled = true;
        // In the group that has focus (split view).
        f.group = self.focused_group();
        self.files.push(f);
        self.active_idx = self.files.len() - 1;
        self.dismiss_overlays();
        self.request_redraw();
    }

    fn save_as_dialog(&mut self) {
        let start_dir = self.active_file().path.parent().filter(|p| *p != onboarding::no_folder_dir()).map(|p| p.to_path_buf()).unwrap_or_else(|| self.start_dir());
        let name = self.active_file().display_name();
        if dialog_suppressed(format!("file dialog: Save As {name}")) {
            return;
        }
        let Some(path) = rfd::FileDialog::new()
            .set_title("Save As")
            .set_directory(&start_dir)
            .set_file_name(&name)
            .save_file()
        else {
            return;
        };
        let text = self.active_file().editor.buffer.text_for_save();
        let enc = self.active_file().encoding;
        match std::fs::write(&path, encoding::encode(&text, enc)) {
            Ok(_) => {
                let f = self.active_file_mut();
                f.path = path.clone();
                f.uri = lsp::path_to_file_uri(&path);
                f.untitled = false;
                f.editor.buffer.mark_saved();
                self.refresh_workspace();
                self.toast(ToastKind::Info, format!("Saved {}", path.display()));
            }
            Err(e) => self.toast(ToastKind::Error, format!("Save failed: {e}")),
        }
    }

    fn save_all(&mut self) {
        // One file at a time: each may wait on its formatter (`lsp_ui.rs`).
        self.save_all_files();
    }

    fn reload_active_file(&mut self) {
        // An untitled buffer has nothing on disk to reload.
        if self.active_file().untitled || !self.active_file().is_doc() {
            return;
        }
        let path = self.active_file().path.clone();
        let enc = self.active_file().encoding;
        let content = match encoding::read_text_file(&path, Some(enc)) {
            Ok((c, _)) => c,
            Err(e) => {
                let name = self.active_file().display_name();
                self.toast(ToastKind::Error, e.message(&name));
                return;
            }
        };
        let f = self.active_file_mut();
        let head = f.editor.buffer.selections.primary().head;
        f.editor.buffer.reload_from_disk(&content);
        f.editor.move_cursor_to(head.min(f.editor.buffer.len_chars()));
        self.sync_lsp_after_edit();
        self.toast(ToastKind::Info, "Reloaded from disk");
    }

    fn close_other_tabs(&mut self) {
        // The other tabs of its group; pinned ones stay; one question for
        // all unsaved changes (`tabs.rs`).
        self.tabs_command(tabs::TabAct::CloseOthers);
    }

    fn close_all_tabs(&mut self) {
        // Pinned tabs stay; one question for all unsaved ones (`tabs.rs`).
        if self.files.iter().any(|f| f.pinned || f.editor.buffer.is_modified()) {
            self.close_all_unpinned();
            return;
        }
        while self.files.len() > 1 {
            self.close_tab(0);
        }
        // Closing the last one leaves an empty untitled buffer.
        self.close_tab(0);
    }

    fn reopen_closed_tab(&mut self) {
        while let Some(p) = self.closed_tabs.pop() {
            if p.exists() {
                self.open_file_bg(p);
                return;
            }
        }
    }

    fn cycle_tab(&mut self, dir: isize) {
        let n = self.files.len() as isize;
        if n <= 1 {
            return;
        }
        let next = (self.active_idx as isize + dir).rem_euclid(n) as usize;
        self.switch_tab(next);
    }

    // ---- navigation ----

    fn current_nav(&self) -> NavEntry {
        let f = self.active_file();
        let head = f.editor.buffer.selections.primary().head;
        let (line, col) = f.editor.buffer.offset_to_line_col(head);
        NavEntry { path: f.path.clone(), line, col }
    }

    /// Remember the current position before a jump.
    fn record_nav(&mut self) {
        let e = self.current_nav();
        self.nav.push(e);
    }

    fn goto_nav(&mut self, e: NavEntry) {
        if self.active_file().path != e.path {
            if let Some(i) = self.files.iter().position(|f| f.path == e.path) {
                self.switch_tab(i);
            } else if e.path.exists() {
                self.open_file(e.path.clone());
            } else {
                return;
            }
        }
        let f = self.active_file_mut();
        f.editor.goto_line_col(e.line, e.col);
        f.editor.reveal_cursor();
        self.touched_input();
    }

    fn nav_back(&mut self) {
        let cur = self.current_nav();
        if let Some(e) = self.nav.back(cur) {
            self.goto_nav(e);
        }
    }

    fn nav_forward(&mut self) {
        if let Some(e) = self.nav.forward() {
            self.goto_nav(e);
        }
    }

    /// F8 / Shift+F8: move to the next/previous diagnostic in the active
    /// file (wrapping), and show its message as a toast.
    fn jump_diagnostic(&mut self, forward: bool) {
        let f = self.active_file();
        if f.diagnostics.is_empty() {
            self.toast(ToastKind::Info, "No problems in this file");
            return;
        }
        let (line, col) = self.cursor_lc();
        let mut diags: Vec<(u32, u32, usize)> = f
            .diagnostics
            .iter()
            .enumerate()
            .map(|(i, d)| (d.start_line, d.start_col, i))
            .collect();
        diags.sort();
        let pos = (line, col);
        let pick = if forward {
            diags.iter().find(|(l, c, _)| (*l, *c) > pos).or(diags.first())
        } else {
            diags.iter().rev().find(|(l, c, _)| (*l, *c) < pos).or(diags.last())
        };
        let Some(&(l, c, i)) = pick else { return };
        let msg = f.diagnostics[i].message.clone();
        self.record_nav();
        self.goto_line_col(l, c);
        self.toast(ToastKind::Info, msg.lines().next().unwrap_or("").to_string());
    }

    // ---- view ----

    fn toggle_sidebar(&mut self) {
        self.sidebar_visible = !self.sidebar_visible;
        self.user_settings.sidebar_visible = self.sidebar_visible;
        let _ = self.user_settings.save();
        if let Some(r) = self.renderer.as_mut() {
            r.set_sidebar_visible(self.sidebar_visible);
        }
        self.request_redraw();
    }

    fn show_sidebar_view(&mut self, view: SidebarView) {
        if !self.sidebar_visible {
            self.toggle_sidebar();
        }
        self.set_sidebar_view(view);
    }

    fn scroll_tree_to(&mut self, path: &Path) {
        if let Some(idx) = self.tree.rows.iter().position(|r| r.path == path) {
            let row_h = 22.0;
            let visible_h = self
                .renderer
                .as_ref()
                .map(|r| r.window_dims().1 - 28.0 - renderer::STATUS_BAR_H - 28.0)
                .unwrap_or(400.0)
                .max(row_h);
            let y = idx as f32 * row_h;
            let max_scroll = (self.tree.rows.len() as f32 * row_h - visible_h).max(0.0);
            if y < self.sidebar_scroll || y + row_h > self.sidebar_scroll + visible_h {
                // Center it, snapped to whole rows so no row is half-hidden.
                let target = ((y - visible_h / 2.0) / row_h).round() * row_h;
                self.sidebar_scroll = target.clamp(0.0, max_scroll);
            }
            self.sidebar_scroll = self.sidebar_scroll.min(max_scroll);
        }
    }

    /// Turn vim emulation on/off at runtime.
    fn set_vim_mode(&mut self, on: bool) {
        self.user_settings.vim_mode = on;
        let _ = self.user_settings.save();
        if on {
            let mut v = ide_editor::vim::Vim::new();
            v.relative_numbers = self.user_settings.relative_line_numbers;
            v.reset(&mut self.files[self.active_idx].editor);
            self.vim = Some(v);
            self.toast(ToastKind::Info, "Vim mode on — :set, :w, :q, / search, . repeat…");
        } else {
            if let Some(mut v) = self.vim.take() {
                v.reset(&mut self.files[self.active_idx].editor);
            }
            self.toast(ToastKind::Info, "Vim mode off");
        }
        self.request_redraw();
    }

    /// Snapshot open tabs + cursors for `session::save`.
    fn session_snapshot(&self) -> session::Session {
        let open = self
            .files
            .iter()
            .filter(|f| !f.untitled && (f.is_doc() || f.image.as_ref().is_some_and(|v| !v.preview) || f.pdf.is_some()))
            .map(|f| {
                let head = f.editor.buffer.selections.primary().head;
                let (line, col) = f.editor.buffer.offset_to_line_col(head);
                session::SessionFile { path: f.path.clone(), line, col, top_line: f.editor.viewport.top_line }
            })
            .collect();
        session::Session {
            open,
            active: self.active_idx,
            recent: self.recent_files.clone(),
        }
    }

    /// Print p50/p95/max of recorded frame times (`IDE2_PERF=1`).
    fn perf_report(&mut self, label: &str) {
        perf_probe::report(label);
        let Some(p) = self.perf.as_mut() else { return };
        if p.is_empty() {
            return;
        }
        let mut v = p.clone();
        v.sort_unstable();
        let pct = |q: f64| v[((v.len() - 1) as f64 * q) as usize] as f64 / 1000.0;
        let msg = format!(
            "perf[{label}]: {} frames  p50 {:.2} ms  p95 {:.2} ms  max {:.2} ms",
            v.len(),
            pct(0.5),
            pct(0.95),
            pct(1.0)
        );
        eprintln!("{msg}");
        p.clear();
    }

    fn save_session(&self) {
        session::save(&self.workspace_root, &self.session_snapshot());
        self.tabs_save_state();
        self.chat_draft_save();
    }

    /// Reopen the files from the last session for this workspace.
    fn restore_session(&mut self) {
        self.chat_draft_load();
        // The startup file's caret and folds of last time (`tabs.rs`).
        self.tabs_startup_file_state();
        let Some(sess) = session::load(&self.workspace_root) else {
            // A folder opened for the first time: still in Open Recent.
            self.tabs_after_restore();
            return;
        };
        // Reopened tabs start their servers once shown (`res_after_restore`).
        self.res.restoring = true;
        self.recent_files = sess.recent.into_iter().filter(|p| p.exists()).collect();
        let startup = self.active_file().path.clone();
        for f in &sess.open {
            if !f.path.is_file() {
                continue;
            }
            self.open_file(f.path.clone());
            let ed = &mut self.active_file_mut().editor;
            ed.goto_line_col(f.line, f.col);
            ed.viewport.top_line = f.top_line.min(ed.buffer.line_count().saturating_sub(1) as u32);
            ed.reveal_cursor();
        }
        // Prefer the session's active tab; if the startup file wasn't part
        // of it and is a real file, keep it too (it's already open).
        if let Some(active) = sess.open.get(sess.active) {
            if let Some(i) = self.files.iter().position(|f| f.path == active.path) {
                self.active_idx = i;
            }
        }
        // Drop the synthetic "untitled" placeholder if real files were
        // restored.
        if self.files.len() > 1 {
            if let Some(i) = self.files.iter().position(|f| f.path == startup && !startup.exists()) {
                self.files.remove(i);
                if self.active_idx >= self.files.len() {
                    self.active_idx = self.files.len() - 1;
                } else if i < self.active_idx {
                    self.active_idx -= 1;
                }
            }
        }
        self.res_after_restore();
        self.on_active_file_changed();
        // Split layout, pins, previews, unsaved buffers (`tabs.rs`).
        self.tabs_after_restore();
    }

    fn request_blame(&mut self) {
        if self.active_file().is_view() {
            return;
        }
        let path = self.active_file().path.clone();
        if let Some(g) = self.git.as_ref() {
            g.blame(path);
        }
    }

    /// The find bar gets the keys again (⌘F, a click on it): the chat
    /// prompt, the terminal and the explorer let go of them.
    fn find_take_keyboard(&mut self) {
        self.chat.focused = false;
        self.terminal_focused = false;
        self.explorer_focused = false;
        self.search_focused = false;
        // … and from the commit box, the Outline view, the Test Explorer's
        // filter and the Extensions search (ahead of the find bar in
        // `key_focus`: ⌘F there opened the bar but the typing stayed put).
        self.git_panel.focused = false;
        self.outline.panel.focused = false;
        self.tests.ex.focused = false;
        self.ext.focused = false;
    }

    /// Another panel was clicked while the find bar is open, and has the keys.
    fn find_lost_keyboard(&self) -> bool {
        (self.chat.visible && self.chat.focused)
            || (self.terminal_visible && self.terminal_focused)
            || self.tree_edit.is_some()
            || (self.explorer_focused && self.sidebar_visible && self.sidebar_view == SidebarView::Explorer)
    }

    fn open_find(&mut self) {
        self.find.visible = true;
        // The find bar takes the keyboard (from the Search view, the chat
        // prompt, the terminal and the explorer too).
        self.find_take_keyboard();
        self.find.replace_mode = false;
        self.find.focus_replace = false;
        self.find.current = 0;
        self.find.hist.reset();
        self.find.in_selection = false;
        self.find.scope = None;
        self.find.scope_anchors = None;
        // Seed the query with selected text if any; a selection over
        // several lines is searched in instead.
        let sel = *self.active_file().editor.buffer.selections.primary();
        if !sel.is_empty() {
            let s = sel.start();
            let e = sel.end();
            let take: String = self.active_file().editor.buffer.rope().slice(s..e).to_string();
            if take.contains('\n') {
                self.find_scope_from_selection();
            } else if !take.is_empty() {
                self.find.query = take;
            }
        }
        // Typing replaces the query (as in VS Code and Zed).
        self.find.query_field.select_all(&self.find.query);
        self.find.focus_replace = false;
        self.refresh_find_matches();
        self.find_jump_to_current();
        self.request_redraw();
    }

    /// Open the find bar with the replace row shown (Cmd/Ctrl+H).
    fn open_replace(&mut self) {
        self.open_find();
        self.find.replace_mode = true;
        self.find.focus_replace = false;
        self.request_redraw();
    }

    fn close_find(&mut self) {
        self.find_commit_history();
        self.find.visible = false;
        self.find.matches.clear();
        self.request_redraw();
    }

    /// Replace the current match with the replacement text, then advance.
    fn replace_current(&mut self) {
        if !self.find.replace_mode {
            return;
        }
        // The text may have changed since (an undo): match it as it is.
        self.refresh_find_matches();
        let Some(&(s, e)) = self.find.matches.get(self.find.current) else {
            return;
        };
        // In regex mode `$1` / `\n` are expanded for this match.
        let rep = self.find_replacements().and_then(|v| v.into_iter().find(|r| r.0 == s && r.1 == e)).map(|r| r.2).unwrap_or_else(|| self.find.replace.clone());
        self.find_commit_history();
        let f = self.active_file_mut();
        f.editor.buffer.replace(s, e, &rep);
        f.editor.move_cursor_to(s + rep.chars().count());
        f.editor.reveal_cursor();
        // Offsets shifted; recompute. The replaced occurrence is gone, so the
        // same index now points at the following match.
        self.refresh_find_matches();
        self.find_jump_to_current();
        self.sync_lsp_after_edit();
        self.request_redraw();
    }

    /// Replace every match in the active buffer. Applies edits back-to-front so
    /// earlier offsets stay valid and replacements aren't re-matched.
    fn replace_all(&mut self) {
        if !self.find.replace_mode || self.find.query.is_empty() {
            return;
        }
        let matches = self.find.matches.clone();
        if matches.is_empty() {
            return;
        }
        let rep = self.find.replace.clone();
        // In regex mode `$1` / `\n` are expanded per match.
        let edits: Vec<(usize, usize, String)> = self.find_replacements().unwrap_or_else(|| matches.iter().map(|&(s, e)| (s, e, rep.clone())).collect());
        self.find_commit_history();
        let f = self.active_file_mut();
        // One undo step for the whole operation.
        f.editor.buffer.begin_transaction();
        for (s, e, r) in edits.iter().rev() {
            f.editor.buffer.replace(*s, *e, r);
        }
        f.editor.buffer.end_transaction();
        f.editor.reveal_cursor();
        self.refresh_find_matches();
        self.sync_lsp_after_edit();
        self.request_redraw();
    }

    fn refresh_find_matches(&mut self) {
        let q = self.find.query.clone();
        let text = self.active_file().editor.buffer.text();
        let case = self.find.case_sensitive || (self.user_settings.search_smart_case && q.chars().any(char::is_uppercase));
        let (m, err) = find_all_opts(&text, &q, case, self.find.whole_word, self.find.regex);
        self.find.matches = m;
        self.find.regex_error = err;
        self.find_apply_scope();
        if self.find.current >= self.find.matches.len() {
            self.find.current = 0;
        }
    }

    fn find_next(&mut self) {
        if self.pdf_find(false) {
            return;
        }
        if self.find.matches.is_empty() {
            return;
        }
        self.find.current = (self.find.current + 1) % self.find.matches.len();
        self.find_jump_to_current();
        self.request_redraw();
    }
    fn find_prev(&mut self) {
        if self.pdf_find(true) {
            return;
        }
        if self.find.matches.is_empty() {
            return;
        }
        self.find.current = if self.find.current == 0 {
            self.find.matches.len() - 1
        } else {
            self.find.current - 1
        };
        self.find_jump_to_current();
        self.request_redraw();
    }

    fn find_jump_to_current(&mut self) {
        let Some(&(s, e)) = self.find.matches.get(self.find.current) else {
            return;
        };
        let f = self.active_file_mut();
        // Make selection span the match.
        f.editor.buffer.selections.set_primary(
            ide_buffer::selection::Selection::new(s, e),
        );
        f.editor.reveal_cursor();
    }

    fn handle_find_key(&mut self, ev: &KeyInput) -> bool {
        if ev.state != ElementState::Pressed {
            return false;
        }
        let mod_super_or_ctrl = self.modifiers.super_key() || self.modifiers.control_key();
        if let Key::Named(named) = &ev.logical_key {
            match named {
                // Tab toggles focus between the search and replace fields.
                NamedKey::Tab if self.find.replace_mode => {
                    self.find.focus_replace = !self.find.focus_replace;
                    self.request_redraw();
                    return true;
                }
                NamedKey::Enter if self.modifiers.alt_key() => {
                    // Alt+Enter: a cursor on every match (Zed/VS Code).
                    let sels: Vec<ide_buffer::selection::Selection> = self
                        .find
                        .matches
                        .iter()
                        .map(|&(a, b)| ide_buffer::selection::Selection::new(a, b))
                        .collect();
                    if !sels.is_empty() {
                        self.active_file_mut().editor.set_selections(sels);
                        self.close_find();
                    }
                    return true;
                }
                // ↑/↓ in the query: earlier queries (`search_ui.rs`).
                NamedKey::ArrowUp | NamedKey::ArrowDown if !self.find.focus_replace && !mod_super_or_ctrl && !self.modifiers.alt_key() => {
                    if self.find_history_step(*named == NamedKey::ArrowUp) {
                        self.find.current = 0;
                        self.refresh_find_matches();
                        self.find_jump_to_current();
                    }
                    self.request_redraw();
                    return true;
                }
                NamedKey::Enter => {
                    self.find_commit_history();
                    if mod_super_or_ctrl && self.find.replace_mode {
                        self.replace_all();
                    } else if self.find.focus_replace {
                        self.replace_current();
                    } else if self.modifiers.shift_key() {
                        self.find_prev();
                    } else {
                        self.find_next();
                    }
                    return true;
                }
                _ => {}
            }
        }
        let f = &mut self.find;
        let on_query = !f.focus_replace;
        let (text, field) = if on_query { (&mut f.query, &mut f.query_field) } else { (&mut f.replace, &mut f.replace_field) };
        match field.key(text, ev, self.modifiers, false) {
            FieldEvent::Cancel => self.close_find(),
            FieldEvent::Edited => {
                if on_query {
                    self.find.hist.reset();
                    self.refresh_find_matches();
                    self.find_jump_to_current();
                }
            }
            FieldEvent::Submit | FieldEvent::Moved => {}
            FieldEvent::Ignored => self.field_fallthrough(ev),
        }
        self.request_redraw();
        true
    }

    /// Append a character to whichever find-bar field has focus.
    fn find_input_push(&mut self, c: char) {
        if self.find.focus_replace {
            self.find.replace.push(c);
        } else {
            self.find.query.push(c);
            self.refresh_find_matches();
            self.find_jump_to_current();
        }
        self.request_redraw();
    }

    /// Show a native folder picker and swap to the chosen workspace. Closes
    /// all currently-open files, rescans the new folder, opens its first
    /// code file (or leaves an empty buffer), updates the window title.
    fn pick_workspace(&mut self) {
        if dialog_suppressed("file dialog: Open project folder") {
            return;
        }
        let Some(folder) = rfd::FileDialog::new()
            .set_title("Open project folder")
            .pick_folder()
        else {
            return;
        };
        self.switch_workspace(folder);
    }

    /// Re-diff the active buffer against HEAD. Cheap enough to call after
    /// every keystroke burst; the worker coalesces.
    fn refresh_git_diff(&mut self) {
        let Some(g) = self.git.as_ref() else { return };
        let f = self.active_file();
        // An untitled buffer is no file of the repository (staging its
        // "change" ran `git add` on a path that doesn't exist).
        if f.is_view() || f.untitled {
            return;
        }
        g.diff_file(f.path.clone(), f.editor.buffer.disk_rope());
    }

    fn switch_workspace(&mut self, folder: PathBuf) {
        // The open files are about to be closed.
        if !self.confirm_discard_or_save_all("opening another folder") {
            return;
        }
        self.flush_pending_save();
        tracing::info!("switching workspace → {}", folder.display());
        self.save_session();
        self.onb.welcome = false;
        // Close all open files (LSP did_close happens implicitly when the
        // bridge is dropped on Rust shutdown; for runtime swaps we just drop
        // the per-file state — LSPs will see the new files on did_open).
        self.files.clear();
        self.next_buffer_id = 1;
        self.active_idx = 0;
        self.workspace_root = folder.clone();
        self.workspace_files = Arc::default();
        file_filter::files_changed();
        self.spawn_workspace_scan();
        self.tree.set_root(folder.clone());
        let path = default_file_for(&folder).unwrap_or_else(|| folder.join("untitled"));
        let content = std::fs::read_to_string(&path).unwrap_or_default();
        let id = self.next_buffer_id;
        self.next_buffer_id += 1;
        self.files.push(OpenFile::new(path, content, id));
        // Language servers are rooted at the workspace; drop them and let
        // the next file open start fresh ones.
        self.lsps.clear();
        self.host_stopped();
        self.lsp_unavailable.clear();
        self.lsp_starting.clear();
        self.lsp_progress.clear();
        // Servers asleep for the old folder have nothing to wake for.
        self.res.sleeping.clear();
        self.res_forget_starts();
        // What the new folder uses (ESLint, Tailwind…); the preview server
        // and dev-server addresses belonged to the old one.
        self.webproj = webdev::WebProject::detect(&folder);
        self.preview = None;
        self.dev_urls.clear();
        self.dev_open_pending = false;
        if let Some(p) = self.files.first().map(|f| f.path.clone()) {
            self.ensure_lsp_for(&p);
        }
        // The git worker is bound to one repository; restart it for the new
        // root (or drop it if the new folder isn't a repo).
        self.git = if self.no_folder() { None } else { git::GitBridge::start(self.proxy.clone(), &folder) };
        self.fs_watcher = start_fs_watcher(&self.proxy, &folder);
        self.settings_folder_changed();
        self.timeline_start();
        self.git_status = git::RepoStatus::default();
        if let Some(g) = self.git.as_ref() {
            g.refresh();
        }
        self.refresh_git_diff();
        // Update window title.
        if let Some(w) = &self.window {
            w.set_title(&onboarding::window_title(&folder));
        }
        // Drop any active debug/chat overlays; they're project-scoped.
        self.dismiss_overlays();
        self.find.visible = false;
        self.palette = None;
        self.sidebar_scroll = 0.0;
        self.recent_files.clear();
        self.closed_tabs.clear();
        self.nav = NavHistory::default();
        self.restore_session();
        self.request_redraw();
    }

    fn toggle_settings(&mut self) {
        self.settings_panel.visible = !self.settings_panel.visible;
        // The page takes the keyboard (opened from a focused terminal or
        // panel, typing would otherwise go on there behind it).
        if self.settings_panel.visible {
            self.focus_editor();
            // The editor's find bar comes first in `key_focus` too: it
            // closes (its query is kept), or it would keep the typing.
            if self.find.visible {
                self.close_find();
            }
            self.tests.ex.focused = false;
            self.outline.panel.focused = false;
            if let Some(a) = self.assist.editor.as_mut() {
                a.focused = false;
            }
        }
        // Hand edits of the file apply as they are saved (it is watched);
        // here only which values a project or language overrides.
        self.settings_page_refresh();
        self.request_redraw();
    }

    /// Persist the active buffer's contents to its file path. Returns true on
    /// success. Marks the buffer as "saved" so the dirty `●` clears.
    fn save_active_file(&mut self) -> bool {
        // Saving keeps a preview tab.
        self.files[self.active_idx].preview = None;
        // The work-tree diff saves the file it shows (`diff_tab.rs`).
        if let Some(ok) = self.diff_tab_save() {
            return ok;
        }
        // A diff tab is a view, never written anywhere.
        if self.active_file().is_view() {
            return true;
        }
        if self.active_file().untitled {
            self.save_as_dialog();
            return !self.active_file().untitled;
        }
        // ESLint fix-on-save first (the built-in server's, or the ESLint
        // extension's: `eslint_fix_server`); the save continues when the
        // fixes are in (`SourceActionResult`).
        let eslint = if self.active_settings().eslint_fix_on_save && self.save_after_format.is_none() { self.eslint_fix_server() } else { None };
        if let Some(key) = eslint {
            let uri = self.active_file().uri.clone();
            self.save_after_format = Some(uri.clone());
            self.save_deadline = Some(Instant::now() + Duration::from_millis(2500));
            self.run_source_action(&["source.fixAll.eslint"], key, true);
            return true;
        }
        self.save_active_after_fixes()
    }

    /// The rest of a save once lint fixes (if any) are applied: format on
    /// save, then write.
    fn save_active_after_fixes(&mut self) -> bool {
        // Format-on-save: ask the formatter first; the write happens when
        // the edits come back (`FormattingResult`), or after a deadline if
        // they never do.
        if self.active_settings().format_on_save && self.can_format() {
            self.save_after_format = Some(self.active_file().uri.clone());
            self.save_deadline = Some(Instant::now() + Duration::from_millis(2500));
            self.format_document();
            return true;
        }
        self.save_after_format = None;
        self.save_deadline = None;
        self.write_active_file()
    }

    /// A save waiting on a formatter or lint fixes: write it now (before
    /// quitting, closing the tab or switching folders, or when the
    /// formatter took too long).
    fn flush_pending_save(&mut self) {
        let Some(uri) = self.save_after_format.take() else { return };
        self.save_deadline = None;
        if let Some(i) = self.files.iter().position(|f| f.uri == uri) {
            let prev = self.active_idx;
            self.active_idx = i;
            self.write_active_file();
            self.active_idx = prev.min(self.files.len().saturating_sub(1));
        }
    }

    /// Organize Imports / Fix All: ask the right server for that source
    /// action over the whole file and apply it. `prefer` picks the server
    /// when several offer it (ESLint for fix-all).
    fn run_source_action(&mut self, kinds: &[&str], prefer: &str, then_save: bool) {
        let servers = self.active_servers();
        let pick = servers.iter().find(|b| b.key() == prefer && b.supports("textDocument/codeAction")).or_else(|| servers.iter().find(|b| b.supports("textDocument/codeAction")));
        let Some(lsp) = pick else {
            if then_save {
                self.save_after_format = None;
                self.save_active_after_fixes();
            } else {
                self.toast(ToastKind::Info, "No language server for this file");
            }
            return;
        };
        let f = self.active_file();
        let last = f.editor.buffer.line_count().saturating_sub(1);
        let len = f.editor.buffer.line(last).map(|l| l.trim_end_matches(['\n', '\r']).encode_utf16().count()).unwrap_or(0) as u32;
        let diags: Vec<serde_json::Value> = f.diagnostics.iter().filter(|d| d.server == lsp.key()).map(|d| (*d.raw).clone()).collect();
        let uri = f.uri.clone();
        lsp.request_source_action(self.proxy.clone(), uri, (last as u32, len), kinds.iter().map(|k| k.to_string()).collect(), serde_json::Value::Array(diags), then_save);
    }

    /// The actual write (after any format-on-save round trip).
    fn write_active_file(&mut self) -> bool {
        if self.active_file().is_view() {
            return true;
        }
        let file_settings = self.active_settings();
        let trim = file_settings.trim_trailing_whitespace;
        let nl = file_settings.ensure_final_newline;
        let f = self.active_file_mut();
        if (trim || nl) && f.editor.clean_on_save(trim, nl) {
            f.editor.reveal_cursor();
        }
        f.editor.undo_boundary();
        let text = f.editor.buffer.text();
        let enc = f.encoding;
        if !encoding::can_encode(&text, enc) {
            let msg = format!(
                "Some characters can't be written as {}; they were saved as &#NNNN; references. Use Save with Encoding… to pick UTF-8.",
                enc.label()
            );
            self.toast(ToastKind::Error, msg);
        }
        let bytes = encoding::encode(&ide_buffer::with_line_ending(&text, self.active_file().editor.buffer.line_ending()), enc);
        let f = self.active_file_mut();
        match std::fs::write(&f.path, &bytes) {
            Ok(_) => {
                f.editor.buffer.mark_saved();
                tracing::info!("saved {}", f.path.display());
                let saved = f.path.clone();
                self.timeline_saved(&saved, &bytes);
                // Tell the server the file hit disk — some only run their
                // heavier checks (clippy, type-check-on-save) on this.
                let uri = self.active_file().uri.clone();
                for lsp in self.active_servers() {
                    lsp.notify_did_save(uri.clone(), text.clone());
                }
                let saved_path = self.active_file().path.clone();
                self.live_reload_after_save(&saved_path);
                self.live_values_file_changed(&saved_path);
                self.profile_file_changed(&saved_path);
                self.tests_saved(&saved_path);
                if saved_path == keybindings_path() {
                    self.reload_keybindings(true);
                }
                self.settings_file_saved(&saved_path);
                // Working-tree status changes on save; the gutter diff already
                // tracks the buffer, so only the tree/status bar need it.
                if let Some(g) = self.git.as_ref() {
                    g.refresh();
                }
                let name = self
                    .active_file()
                    .path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default();
                // Flutter: hot reload on save, like VS Code.
                if name.ends_with(".dart") && self.debug.is_some() && self.user_settings.flutter_hot_reload_on_save {
                    self.flutter_reload(false, false);
                }
                self.refresh_markdown_preview();
                self.toast(ToastKind::Info, format!("Saved {name}"));
                self.request_redraw();
                true
            }
            Err(e) => {
                tracing::warn!("save failed for {}: {e}", f.path.display());
                let msg = format!("Save failed: {e}");
                self.toast(ToastKind::Error, msg);
                false
            }
        }
    }

    fn toggle_chat(&mut self) {
        self.chat.visible = !self.chat.visible;
        if self.chat.visible {
            self.chat.focused = true;
            self.search_focused = false;
            self.git_panel.focused = false;
            self.chat_warm_up();
        } else {
            self.chat.focused = false;
            self.chat.menu = None;
        }
        self.sync_right_layout();
        self.request_redraw();
    }

    /// Tell the renderer which right-hand panels are open (the browser and
    /// the chat sit side by side when both are).
    fn sync_right_layout(&mut self) {
        if let Some(r) = self.renderer.as_mut() {
            r.set_right_layout(self.chat.visible, self.browser.visible);
        }
    }

    // ---- The editor's own tools, called by Claude ----

    /// Carry out a `browser_*` tool call. Replies at once, or when the page
    /// has loaded / its script has returned / the snapshot is ready.
    fn ide_tool_call(&mut self, request_id: String, rpc_id: serde_json::Value, name: &str, args: &serde_json::Value) {
        if name.starts_with("debug_") {
            return self.debug_tool_call(request_id, rpc_id, name, args);
        }
        if name == "browser_source_of" {
            return self.inspect_tool_call(request_id, rpc_id, args);
        }
        if name == "diagnostics" {
            return self.diagnostics_tool_call(request_id, rpc_id, args);
        }
        let reply = |app: &Self, text: String, is_error: bool| {
            app.claude.respond_ide_tool(&request_id, &rpc_id, vec![serde_json::json!({"type": "text", "text": text})], is_error);
        };
        const NO_PAGE: &str = "No page is open in the editor's browser panel. Call browser_navigate first.";
        // Run a script in the page; its value comes back as `IdeToolDone`.
        let run = |app: &Self, js: String| -> bool {
            let proxy = app.proxy.clone();
            let (rid, pid) = (request_id.clone(), rpc_id.clone());
            app.web.eval_with(&js, move |value| {
                let _ = proxy.send_event(UserEvent::IdeToolDone { request_id: rid.clone(), rpc_id: pid.clone(), text: page_value(&value), is_error: false });
            })
        };
        let quoted = |v: &serde_json::Value| serde_json::to_string(v.as_str().unwrap_or("")).unwrap_or_else(|_| "\"\"".into());
        match name {
            "browser_navigate" => {
                let url = args["url"].as_str().unwrap_or("").trim().to_string();
                if url.is_empty() {
                    reply(self, "browser_navigate needs a url".into(), true);
                    return;
                }
                // Only one load can be waited on.
                if let Some((old, old_rpc, _)) = self.ide_nav.take() {
                    self.claude.respond_ide_tool(&old, &old_rpc, vec![serde_json::json!({"type": "text", "text": "Superseded by a newer navigation."})], false);
                }
                self.set_browser_visible(true);
                self.browser.url_input = url;
                self.browser_go();
                self.ide_nav = Some((request_id.clone(), rpc_id.clone(), false));
                let proxy = self.proxy.clone();
                let _ = std::thread::Builder::new().name("ide2-nav-timeout".into()).spawn(move || {
                    std::thread::sleep(Duration::from_secs(20));
                    let _ = proxy.send_event(UserEvent::IdeNavTimeout { request_id });
                });
            }
            "browser_screenshot" => {
                if !self.web.is_open() {
                    reply(self, NO_PAGE.into(), true);
                    return;
                }
                // The panel may have been closed: show it, and give it a
                // frame to be laid out before capturing.
                self.set_browser_visible(true);
                let proxy = self.proxy.clone();
                let _ = std::thread::Builder::new().name("ide2-shot".into()).spawn(move || {
                    std::thread::sleep(Duration::from_millis(350));
                    let _ = proxy.send_event(UserEvent::IdeShotReady { request_id, rpc_id });
                });
            }
            "browser_read" => {
                if !run(self, PAGE_SUMMARY_JS.replace("LIMIT", "30000")) {
                    reply(self, NO_PAGE.into(), true);
                }
            }
            "browser_click" => {
                let js = format!(
                    "(() => {{ const el = document.querySelector({sel}); if (!el) return 'No element matches ' + {sel}; el.scrollIntoView({{block: 'center'}}); el.click(); return 'Clicked <' + el.tagName.toLowerCase() + '> ' + (el.innerText || el.value || '').trim().slice(0, 80); }})()",
                    sel = quoted(&args["selector"])
                );
                if !run(self, js) {
                    reply(self, NO_PAGE.into(), true);
                }
            }
            "browser_type" => {
                // Set the value the way a framework's change handlers see
                // it, then fire the events typing would.
                let js = format!(
                    "(() => {{ const el = document.querySelector({sel}); if (!el) return 'No element matches ' + {sel}; el.focus(); const proto = el instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype; const set = Object.getOwnPropertyDescriptor(proto, 'value'); if (set && set.set && 'value' in el) set.set.call(el, {text}); else el.textContent = {text}; el.dispatchEvent(new Event('input', {{bubbles: true}})); el.dispatchEvent(new Event('change', {{bubbles: true}})); if ({submit}) {{ if (el.form) {{ if (el.form.requestSubmit) el.form.requestSubmit(); else el.form.submit(); }} else {{ el.dispatchEvent(new KeyboardEvent('keydown', {{key: 'Enter', code: 'Enter', keyCode: 13, bubbles: true}})); }} }} return 'Typed into <' + el.tagName.toLowerCase() + '>' + ({submit} ? ' and submitted' : ''); }})()",
                    sel = quoted(&args["selector"]),
                    text = quoted(&args["text"]),
                    submit = args["submit"].as_bool().unwrap_or(false)
                );
                if !run(self, js) {
                    reply(self, NO_PAGE.into(), true);
                }
            }
            "browser_eval" => {
                let js = format!(
                    "(() => {{ try {{ const r = (0, eval)({script}); return r === undefined ? 'undefined' : (typeof r === 'string' ? r : JSON.stringify(r, null, 1)); }} catch (e) {{ return 'Error: ' + (e && e.message || e); }} }})()",
                    script = quoted(&args["script"])
                );
                if !run(self, js) {
                    reply(self, NO_PAGE.into(), true);
                }
            }
            "browser_console" => {
                let mut out = String::new();
                for m in self.browser.console.iter().rev().take(60).rev() {
                    out.push_str(&format!("[{}] {}\n", m.level, m.text));
                }
                let failed: Vec<String> = self
                    .browser
                    .network
                    .iter()
                    .filter(|n| n.kind == "failed" || n.status.is_some_and(|s| s >= 400))
                    .rev()
                    .take(30)
                    .map(|n| format!("{} {} → {}", n.method.as_deref().unwrap_or("GET"), n.url.as_deref().unwrap_or(""), n.status.map(|s| s.to_string()).or(n.error_text.clone()).unwrap_or_default()))
                    .collect();
                if out.is_empty() {
                    out.push_str("(no console messages)\n");
                }
                if !failed.is_empty() {
                    out.push_str("\nFailed requests:\n");
                    out.push_str(&failed.join("\n"));
                }
                reply(self, out, false);
            }
            other => reply(self, format!("Unknown tool: {other}"), true),
        }
        self.request_redraw();
    }

    /// Put a picture into the transcript. Returns its size, or `None` if
    /// the PNG could not be decoded.
    fn chat_show_png(&mut self, png_bytes: &[u8], caption: String) -> Option<(u32, u32)> {
        let (mut w, mut h, mut rgba) = decode_png(png_bytes)?;
        // The transcript shows it a few hundred pixels wide; a huge image
        // is shrunk first rather than held in full on the GPU.
        let k = (w.max(h) as f32 / 2048.0).ceil().max(1.0) as u32;
        if k > 1 {
            (w, h, rgba) = box_shrink(&rgba, w, h, k);
        }
        let key = self.next_image_key;
        self.next_image_key += 1;
        self.renderer.as_mut()?.upload_image(key, w, h, &rgba);
        self.chat.messages.push(ai::ChatMessage { role: ai::ChatRole::Tool, content: caption.clone() });
        self.chat.shots.insert(self.chat.messages.len() - 1, ai::ChatImage { key, caption });
        self.chat.scroll_lines = 0;
        self.request_redraw();
        Some((w, h))
    }

    // ---- Claude panel: menus, attachments, model / mode, history ----

    /// Start the Claude CLI in the background the first time the panel is
    /// shown, so its slash commands, models and account are there before
    /// the first message. Makes no model call.
    fn chat_warm_up(&mut self) {
        if self.chat.provider == ai::Provider::Claude && claude_cli::available() {
            self.claude.warm_up(&self.proxy, &self.workspace_root, self.chat.claude_model.clone(), &self.chat.claude_mode);
        }
    }

    /// The `/command` or `@file` being typed at the caret, if any: the menu
    /// it calls for, the byte offset of its sigil, and the text after it.
    fn chat_trigger(&self) -> Option<(ai::MenuKind, usize, String)> {
        let input = &self.chat.input;
        let mut st = self.chat.input_field;
        st.clamp(input);
        let before = &input[..st.cursor];
        if self.chat.provider == ai::Provider::Claude && before.starts_with('/') && !before.contains(char::is_whitespace) {
            return Some((ai::MenuKind::Slash, 0, before[1..].to_string()));
        }
        let at = before.rfind('@')?;
        let token = &before[at + 1..];
        if token.contains(char::is_whitespace) {
            return None;
        }
        if at > 0 && !before[..at].ends_with(char::is_whitespace) {
            return None; // an e-mail address, not a mention
        }
        Some((ai::MenuKind::Mention, at, token.to_string()))
    }

    /// Path of `p` as it is written in a mention: relative to the workspace
    /// when inside it.
    fn mention_path(&self, p: &Path) -> String {
        p.strip_prefix(&self.workspace_root).unwrap_or(p).to_string_lossy().into_owned()
    }

    /// Rows of the popup for `kind`, filtered by `query`.
    fn chat_menu_items(&self, kind: ai::MenuKind, query: &str) -> Vec<ai::MenuItem> {
        use ai::{MenuItem, MenuKind};
        let q = query.to_lowercase();
        match kind {
            MenuKind::Slash => {
                let mut scored: Vec<(u32, MenuItem)> = self
                    .chat
                    .slash_commands()
                    .into_iter()
                    .enumerate()
                    .filter_map(|(i, c)| {
                        let name = c.name.to_lowercase();
                        // After a plugin prefix (`engineering:debug`) too.
                        let tail = name.rsplit(':').next().unwrap_or(&name).to_string();
                        let score = if q.is_empty() {
                            i as u32
                        } else if name.starts_with(&q) || tail.starts_with(&q) {
                            i as u32
                        } else if let Some(pos) = name.find(&q) {
                            1_000 + pos as u32
                        } else if subsequence(&q, &name) {
                            2_000 + i as u32
                        } else if q.len() >= 3 && c.description.to_lowercase().contains(&q) {
                            3_000 + i as u32
                        } else {
                            return None;
                        };
                        // Plugin commands carry a "(plugin) " prefix that
                        // repeats what the name already says.
                        let detail = match c.description.strip_prefix('(').and_then(|d| d.split_once(") ")) {
                            Some((_, rest)) => rest.to_string(),
                            None => c.description.clone(),
                        };
                        Some((score, MenuItem { label: format!("/{}", c.name), hint: c.hint.clone(), detail, value: c.name.clone(), checked: false }))
                    })
                    .collect();
                scored.sort_by_key(|(s, _)| *s);
                scored.into_iter().map(|(_, m)| m).collect()
            }
            MenuKind::Mention => {
                let item = |p: &Path| -> MenuItem {
                    let rel = self.mention_path(p);
                    let name = p.file_name().and_then(|n| n.to_str()).unwrap_or(&rel).to_string();
                    let dir = Path::new(&rel).parent().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
                    MenuItem { label: name, hint: String::new(), detail: dir, value: rel, checked: false }
                };
                const MAX: usize = 60;
                if q.is_empty() {
                    // Nothing typed yet: what is open, then what was open
                    // recently, then the rest of the project.
                    let mut seen: Vec<&Path> = Vec::new();
                    let open = self.files.iter().filter(|f| !f.untitled).map(|f| f.path.as_path());
                    for p in open.chain(self.recent_files.iter().map(|p| p.as_path())).chain(self.workspace_files.iter().map(|p| p.as_path())) {
                        if !seen.contains(&p) {
                            seen.push(p);
                            if seen.len() >= MAX {
                                break;
                            }
                        }
                    }
                    let mut items: Vec<MenuItem> = seen.into_iter().map(item).collect();
                    self.chat_mention_extras(&q, &mut items);
                    return items;
                }
                let mut scored: Vec<(u32, &PathBuf)> = self
                    .workspace_files
                    .iter()
                    .filter_map(|p| {
                        let rel = self.mention_path(p).to_lowercase();
                        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("").to_lowercase();
                        let score = if name.starts_with(&q) {
                            name.len() as u32
                        } else if let Some(pos) = name.find(&q) {
                            200 + pos as u32
                        } else if let Some(pos) = rel.find(&q) {
                            1_000 + pos as u32
                        } else if subsequence(&q, &rel) {
                            5_000 + rel.len() as u32
                        } else {
                            return None;
                        };
                        Some((score, p))
                    })
                    .collect();
                scored.sort_by_key(|(s, _)| *s);
                let mut items: Vec<MenuItem> = scored.into_iter().take(MAX).map(|(_, p)| item(p)).collect();
                self.chat_mention_extras(&q, &mut items);
                items
            }
            MenuKind::Model => {
                let chosen = self.chat.claude_model.as_deref().unwrap_or("default");
                if self.chat.claude_models.is_empty() {
                    ai::CLAUDE_MODELS
                        .iter()
                        .map(|(id, name)| MenuItem { label: name.to_string(), value: id.to_string(), checked: *id == chosen, ..Default::default() })
                        .collect()
                } else {
                    self.chat
                        .claude_models
                        .iter()
                        .map(|m| MenuItem { label: m.name.clone(), detail: m.description.clone(), value: m.value.clone(), checked: m.value == chosen, ..Default::default() })
                        .collect()
                }
            }
            MenuKind::Effort => {
                let current = self.chat.claude_effort.as_str();
                self.chat
                    .effort_levels()
                    .iter()
                    .map(|l| MenuItem { label: ai::effort_label(l).to_string(), detail: ai::effort_description(l).to_string(), value: l.clone(), checked: l == current, ..Default::default() })
                    .collect()
            }
            MenuKind::Mode => claude_cli::MODES
                .iter()
                .map(|(id, label, desc)| MenuItem { label: label.to_string(), detail: desc.to_string(), value: id.to_string(), checked: *id == self.chat.claude_mode, ..Default::default() })
                .collect(),
            MenuKind::Attach => {
                let row = |label: &str, detail: &str, value: &str, checked: bool| MenuItem { label: label.to_string(), detail: detail.to_string(), value: value.to_string(), checked, ..Default::default() };
                vec![
                    row("Add file", "Mention a file from this project (@)", "file", false),
                    row("Upload from computer…", "Attach images, or mention any file", "upload", false),
                    row("Paste image", "Attach the image on the clipboard (⌘V)", "paste", false),
                    row("Current file as context", "Tell Claude which file and selection you are on", "context", self.chat.include_context),
                    row("Slash commands", "Run a command or skill (/)", "slash", false),
                    row("Past conversations", "Continue an earlier conversation", "history", false),
                ]
            }
            MenuKind::History => {
                let now = std::time::SystemTime::now();
                claude_cli::list_sessions(&self.workspace_root, 30)
                    .into_iter()
                    .map(|s| {
                        let secs = now.duration_since(s.modified).map(|d| d.as_secs()).unwrap_or(0);
                        let ago = match secs {
                            0..=59 => "just now".to_string(),
                            60..=3599 => format!("{} min ago", secs / 60),
                            3600..=86_399 => format!("{} h ago", secs / 3600),
                            _ => format!("{} d ago", secs / 86_400),
                        };
                        MenuItem { label: s.title, hint: String::new(), detail: ago, checked: self.claude.session_id().as_deref() == Some(s.id.as_str()), value: s.id }
                    })
                    .collect()
            }
        }
    }

    /// Open one of the button-driven menus (model, mode, +, history).
    fn chat_open_menu(&mut self, kind: ai::MenuKind) {
        use ai::MenuKind;
        // Past conversations have their own view (`threads_history.rs`).
        if kind == MenuKind::History {
            return self.history_open();
        }
        // The same button again closes it.
        if self.chat.menu.as_ref().is_some_and(|m| m.kind == kind) {
            self.chat.menu = None;
            self.request_redraw();
            return;
        }
        match kind {
            // These two are driven by the text: put the sigil in the prompt.
            MenuKind::Slash => {
                self.chat.input = "/".to_string();
                self.chat.input_field.to_end(&self.chat.input);
                self.chat.focused = true;
                self.chat_refresh_menu();
                return;
            }
            MenuKind::Mention => {
                let chat = &mut self.chat;
                chat.input_field.clamp(&chat.input);
                let needs_space = chat.input[..chat.input_field.cursor].chars().last().is_some_and(|c| !c.is_whitespace());
                chat.input_field.insert(&mut chat.input, if needs_space { " @" } else { "@" });
                chat.focused = true;
                self.chat_refresh_menu();
                return;
            }
            _ => {}
        }
        let items = self.chat_menu_items(kind, "");
        if items.is_empty() && kind == MenuKind::Effort {
            self.toast(ToastKind::Info, "This model's reasoning effort can't be changed");
            self.chat.menu = None;
            return;
        }
        let title = match kind {
            MenuKind::Model => "Model",
            MenuKind::Effort => "Reasoning effort",
            MenuKind::Mode => "Permission mode",
            MenuKind::History => "Past conversations",
            _ => "",
        };
        if items.is_empty() && kind == MenuKind::History {
            self.toast(ToastKind::Info, "No earlier conversations in this project");
            self.chat.menu = None;
            return;
        }
        let sel = items.iter().position(|i| i.checked).unwrap_or(0);
        self.chat.menu = Some(ai::ChatMenu { kind, title, items, sel });
        self.chat.focused = true;
        self.request_redraw();
    }

    /// Bring the `/` and `@` menus in line with the prompt after an edit.
    fn chat_refresh_menu(&mut self) {
        match self.chat_trigger() {
            Some((kind, _, query)) => {
                let items = self.chat_menu_items(kind, &query);
                self.chat.menu = if items.is_empty() { None } else { Some(ai::ChatMenu { kind, title: "", items, sel: 0 }) };
            }
            None => {
                if self.chat.menu.as_ref().is_some_and(|m| matches!(m.kind, ai::MenuKind::Slash | ai::MenuKind::Mention)) {
                    self.chat.menu = None;
                }
            }
        }
        self.request_redraw();
    }

    /// Act on row `i` of the open menu.
    fn chat_menu_pick(&mut self, i: usize) {
        use ai::MenuKind;
        let Some(menu) = self.chat.menu.take() else { return };
        let Some(item) = menu.items.get(i).cloned() else { return };
        self.chat.focused = true;
        match menu.kind {
            MenuKind::Slash => match item.value.as_str() {
                "clear" => {
                    self.chat.input.clear();
                    self.chat_new();
                }
                "model" => {
                    self.chat.input.clear();
                    self.chat_open_menu(MenuKind::Model);
                }
                "resume" => {
                    self.chat.input.clear();
                    self.chat_open_menu(MenuKind::History);
                }
                "effort" => {
                    self.chat.input.clear();
                    self.chat_open_menu(MenuKind::Effort);
                }
                // Shown as a card right away: nothing more to type.
                name @ ("context" | "usage" | "mcp" | "help") => {
                    self.chat.input = format!("/{name}");
                    self.chat_send();
                }
                name => {
                    self.chat.input = format!("/{name} ");
                    self.chat.input_field.to_end(&self.chat.input);
                }
            },
            MenuKind::Mention => {
                if let Some((MenuKind::Mention, at, _)) = self.chat_trigger() {
                    let chat = &mut self.chat;
                    chat.input_field.clamp(&chat.input);
                    let caret = chat.input_field.cursor;
                    let text = format!("@{} ", item.value);
                    chat.input.replace_range(at..caret, &text);
                    chat.input_field.cursor = at + text.len();
                    chat.input_field.anchor = None;
                }
            }
            MenuKind::Model => self.chat_set_model(&item.value),
            MenuKind::Effort => self.chat_set_effort(&item.value),
            MenuKind::Mode => self.chat_set_mode(&item.value),
            MenuKind::Attach => match item.value.as_str() {
                "file" => self.chat_open_menu(MenuKind::Mention),
                "upload" => self.chat_attach_dialog(),
                "paste" => {
                    if !self.chat_paste_image() {
                        self.toast(ToastKind::Info, "No image on the clipboard");
                    }
                }
                "context" => self.chat.include_context = !self.chat.include_context,
                "slash" => self.chat_open_menu(MenuKind::Slash),
                "history" => self.chat_open_menu(MenuKind::History),
                _ => {}
            },
            MenuKind::History => self.chat_resume(item.value, item.label),
        }
        self.request_redraw();
    }

    fn chat_set_model(&mut self, value: &str) {
        self.chat.claude_model = Some(value.to_string()).filter(|v| v != "default");
        self.claude.set_model(self.chat.claude_model.as_deref());
        self.user_settings.claude_model = self.chat.claude_model.clone().unwrap_or_default();
        let _ = self.user_settings.save();
        let name = self.chat.claude_model_name();
        self.toast(ToastKind::Info, format!("Model: {name}"));
    }

    /// Set how much the model reasons before answering.
    fn chat_set_effort(&mut self, level: &str) {
        if !self.chat.effort_levels().iter().any(|l| l == level) {
            self.toast(ToastKind::Error, format!("This model has no “{level}” effort level"));
            return;
        }
        self.chat.claude_effort = level.to_string();
        self.claude.set_effort(Some(level));
        self.user_settings.claude_effort = level.to_string();
        let _ = self.user_settings.save();
        self.toast(ToastKind::Info, format!("Reasoning effort: {}", ai::effort_label(level)));
    }

    /// Put a command the panel answers itself into the transcript, as the
    /// CLI would have echoed it.
    fn chat_echo_command(&mut self, text: &str) {
        self.chat.messages.push(ai::ChatMessage { role: ai::ChatRole::User, content: text.to_string() });
        self.chat.scroll_lines = 0;
    }

    /// Add a card (context usage, plan usage, MCP servers) to the transcript.
    fn chat_push_card(&mut self, card: ai::InfoCard) {
        self.chat.messages.push(ai::ChatMessage { role: ai::ChatRole::Tool, content: card.title.clone() });
        self.chat.cards.insert(self.chat.messages.len() - 1, card);
        self.chat.scroll_lines = 0;
        self.request_redraw();
    }

    /// The reasoning summary stopped: close its card.
    fn chat_end_thinking(&mut self) {
        for c in self.chat.tools.values_mut().filter(|c| c.name == "Thinking" && c.status == ai::ToolStatus::Running) {
            c.status = ai::ToolStatus::Done;
        }
    }

    fn chat_set_mode(&mut self, mode: &str) {
        self.claude.set_mode(mode);
        self.chat.claude_mode = mode.to_string();
        self.user_settings.claude_mode = mode.to_string();
        let _ = self.user_settings.save();
        self.request_redraw();
    }

    /// Start a fresh conversation.
    fn chat_new(&mut self) {
        self.chat.messages.clear();
        self.chat.tools.clear();
        self.chat.asks.clear();
        self.chat.cards.clear();
        self.chat.shots.clear();
        self.chat.context_pct = None;
        self.chat.pending_card = None;
        self.chat.images.clear();
        self.chat.menu = None;
        self.chat.streaming = false;
        self.chat.stopping = false;
        self.chat.thinking = false;
        self.chat.scroll_lines = 0;
        self.chat_extras_reset();
        self.claude_debug_cancel_front("The conversation was reset.");
        self.claude.reset();
        self.threads_cleared();
        self.toast(ToastKind::Info, "New conversation");
    }

    /// Continue a stored conversation: its transcript is read back on a
    /// worker thread (the files are large) and shown when it arrives.
    fn chat_resume(&mut self, id: String, title: String) {
        // As a live conversation beside the others (`threads.rs`).
        self.threads_resume(id, title, None);
    }

    /// Attach an image file to the next message. Returns whether `path` was
    /// an image (anything else is mentioned by path instead).
    fn chat_add_image_file(&mut self, path: &Path) -> bool {
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
        let media_type = match ext.as_str() {
            "png" => "image/png",
            "jpg" | "jpeg" => "image/jpeg",
            "gif" => "image/gif",
            "webp" => "image/webp",
            _ => return false,
        };
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("image").to_string();
        match std::fs::read(path) {
            Ok(bytes) if bytes.len() <= 5 * 1024 * 1024 => {
                // A PNG states its size in the header; others stay unknown.
                let (width, height) = if media_type == "image/png" && bytes.len() > 24 {
                    (u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]), u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]))
                } else {
                    (0, 0)
                };
                use base64::Engine;
                let data = base64::engine::general_purpose::STANDARD.encode(&bytes);
                self.chat.images.push(ai::ImageAttachment { name, media_type: media_type.to_string(), data, width, height });
            }
            Ok(_) => self.toast(ToastKind::Error, format!("{name} is larger than 5 MB")),
            Err(e) => self.toast(ToastKind::Error, format!("Could not read {name}: {e}")),
        }
        self.request_redraw();
        true
    }

    /// Attach the image on the clipboard (a screenshot, a copied picture).
    /// Returns false when the clipboard holds no image.
    fn chat_paste_image(&mut self) -> bool {
        let Ok(img) = crate::clip::Clipboard::new().and_then(|mut c| c.get_image()) else {
            return false;
        };
        let (mut w, mut h) = (img.width as u32, img.height as u32);
        if w == 0 || h == 0 || img.bytes.len() < (w * h * 4) as usize {
            return false;
        }
        let mut rgba: Vec<u8> = img.bytes.into_owned();
        // The model sees at most ~1568 px on the long side; a full-screen
        // capture is shrunk (box filter, whole-number factor) before upload.
        let k = (w.max(h) as f32 / 1568.0).ceil().max(1.0) as u32;
        if k > 1 {
            (w, h, rgba) = box_shrink(&rgba, w, h, k);
        }
        let mut png_bytes = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut png_bytes, w, h);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            let ok = enc.write_header().and_then(|mut wr| wr.write_image_data(&rgba)).is_ok();
            if !ok {
                return false;
            }
        }
        use base64::Engine;
        let n = self.chat.images.len() + 1;
        self.chat.images.push(ai::ImageAttachment {
            name: format!("Pasted image {n}"),
            media_type: "image/png".to_string(),
            data: base64::engine::general_purpose::STANDARD.encode(&png_bytes),
            width: w,
            height: h,
        });
        self.request_redraw();
        true
    }

    /// Put `paths` into the prompt: images become attachments, anything
    /// else an `@path` mention.
    fn chat_attach_paths(&mut self, paths: &[PathBuf]) {
        for p in paths {
            if self.chat_add_image_file(p) {
                continue;
            }
            let mention = self.mention_path(p);
            let chat = &mut self.chat;
            chat.input_field.clamp(&chat.input);
            let needs_space = chat.input[..chat.input_field.cursor].chars().last().is_some_and(|c| !c.is_whitespace());
            let text = format!("{}@{} ", if needs_space { " " } else { "" }, mention);
            chat.input_field.insert(&mut chat.input, &text);
        }
        self.chat.focused = true;
        self.chat.menu = None;
        self.request_redraw();
    }

    /// "Upload from computer…": the system file picker.
    fn chat_attach_dialog(&mut self) {
        if !dialogs_enabled() {
            return;
        }
        if let Some(paths) = rfd::FileDialog::new().set_title("Attach to message").set_directory(&self.workspace_root).pick_files() {
            self.chat_attach_paths(&paths);
        }
    }

    /// ↑ / ↓ in an empty prompt walk back through what was sent before.
    fn chat_recall(&mut self, older: bool) -> bool {
        let n = self.chat.prompt_history.len();
        if n == 0 {
            return false;
        }
        let pos = match (self.chat.history_pos, older) {
            (None, true) if self.chat.input.is_empty() => n - 1,
            (Some(p), true) => p.saturating_sub(1),
            (Some(p), false) if p + 1 < n => p + 1,
            (Some(_), false) => {
                self.chat.history_pos = None;
                self.chat.input.clear();
                return true;
            }
            _ => return false,
        };
        // Only while the prompt still shows the recalled text untouched.
        if let Some(p) = self.chat.history_pos {
            if self.chat.prompt_history.get(p) != Some(&self.chat.input) {
                self.chat.history_pos = None;
                return false;
            }
        }
        self.chat.history_pos = Some(pos);
        self.chat.input = self.chat.prompt_history[pos].clone();
        self.chat.input_field.to_end(&self.chat.input);
        true
    }

    /// True when anything occupies the right-hand column.
    fn right_panel_open(&self) -> bool {
        self.chat.visible || self.browser.visible
    }

    fn set_browser_visible(&mut self, on: bool) {
        self.browser.visible = on;
        if let Some(b) = self.browser_bridge.as_ref() {
            b.set_live(on);
        }
        self.sync_right_layout();
        self.request_redraw();
    }

    fn toggle_browser(&mut self) {
        let on = !self.browser.visible;
        self.set_browser_visible(on);
        // First open with nothing loaded: focus the URL bar so typing works.
        if on && !self.browser.connected {
            self.browser.url_focused = true;
            if self.browser.url_input.is_empty() {
                self.browser.url_input = "http://localhost:3000".to_string();
            }
            // Selected, so typing a URL replaces the suggestion.
            self.browser.url_field.select_all(&self.browser.url_input);
        }
    }

    /// Markdown: render the active file into the browser panel beside it
    /// (⇧⌘V); it follows edits and the active Markdown tab.
    fn open_markdown_preview(&mut self) {
        let path = self.active_file().path.clone();
        if !markdown::is_markdown(&path) {
            self.toast(ToastKind::Info, "Open a Markdown file to preview it");
            return;
        }
        if !self.browser.visible {
            self.set_browser_visible(true);
        }
        self.show_markdown(&path);
    }

    /// Status-bar text for a running dev server (`localhost:5173`) or the
    /// live preview (`Live Preview :5500`).
    fn web_server_label(&self) -> Option<String> {
        if let Some(u) = self.dev_urls.last() {
            let host = u.split("://").nth(1).unwrap_or(u).trim_end_matches('/');
            return Some(host.to_string());
        }
        self.preview.as_ref().map(|p| format!("Live Preview :{}", p.port))
    }

    /// Copy / clear from the Console / Network right-click menu.
    fn browser_ctx_action(&mut self, a: CtxAction) {
        let b = &self.browser;
        let net = b.net_hover.or(b.net_selected).and_then(|id| b.network.iter().find(|e| e.id == id)).cloned();
        let text = match a {
            CtxAction::BrowserCopy => b.selected.and_then(|id| b.console.iter().find(|m| m.id == id)).map(|m| m.text.clone()),
            CtxAction::BrowserCopyAll => Some(match b.tab {
                BrowserTab::Console => b.visible_console().map(|m| format!("{}{}", if m.level == "input" { "› " } else { "" }, m.text)).collect::<Vec<_>>().join("\n"),
                BrowserTab::Network => b
                    .visible_network()
                    .map(|e| format!("{} {} {}", e.status.map(|s| s.to_string()).unwrap_or_else(|| "failed".into()), e.method.as_deref().unwrap_or("GET"), e.url.as_deref().unwrap_or("")))
                    .collect::<Vec<_>>()
                    .join("\n"),
                BrowserTab::Element => self.inspect_summary(),
            }),
            CtxAction::BrowserCopyUrl => net.as_ref().and_then(|e| e.url.clone()),
            CtxAction::BrowserCopyCurl => net.as_ref().map(|e| e.as_curl()),
            CtxAction::BrowserCopyResponse => net.as_ref().map(|e| e.body.clone().unwrap_or_default()),
            CtxAction::BrowserClearTab => {
                let tab = self.browser.tab;
                self.browser.clear_tab(tab);
                None
            }
            _ => None,
        };
        self.browser.net_hover = None;
        if let Some(t) = text {
            if t.is_empty() {
                self.toast(ToastKind::Info, "Nothing to copy");
            } else {
                self.set_clipboard(&t);
            }
        }
        self.request_redraw();
    }

    /// Run the console input line's JavaScript in the page.
    fn run_repl(&mut self) {
        let src = self.browser.repl.trim().to_string();
        if src.is_empty() {
            return;
        }
        if self.browser.repl_history.last() != Some(&src) {
            self.browser.repl_history.push(src.clone());
        }
        self.browser.repl_hist_pos = None;
        self.browser.repl.clear();
        self.browser.repl_field = FieldState::default();
        self.browser.push_console("input".into(), src.clone(), None);
        self.browser.console_scroll = 0;
        self.browser.tab = BrowserTab::Console;
        if self.browser.level_filter != LogFilter::All {
            self.browser.level_filter = LogFilter::All;
        }
        let js = format!(
            "(window.__ide2eval ? window.__ide2eval({src}, 0) : (function(){{ try {{ return {{ text: String((0, eval)({src})) }}; }} catch (e) {{ return {{ error: true, text: String(e) }}; }} }})())",
            src = serde_json::to_string(&src).unwrap_or_default()
        );
        let proxy = self.proxy.clone();
        let ran = self.web.eval_with(&js, move |value| {
            let _ = proxy.send_event(UserEvent::ReplValue { json: value });
        });
        if !ran {
            self.browser.push_console("error".into(), "No page is open".into(), None);
        }
        self.request_redraw();
    }

    /// Keys for the Console / Network filter field.
    fn handle_browser_filter_key(&mut self, ev: &KeyInput) -> bool {
        if ev.state != ElementState::Pressed {
            return false;
        }
        let b = &mut self.browser;
        match b.filter_field.key(&mut b.filter, ev, self.modifiers, false) {
            FieldEvent::Submit | FieldEvent::Cancel => b.filter_focused = false,
            FieldEvent::Edited => {
                b.console_scroll = 0;
                b.network_scroll = 0;
            }
            FieldEvent::Moved => {}
            FieldEvent::Ignored => self.field_fallthrough(ev),
        }
        self.request_redraw();
        true
    }

    /// Keys for the console's input line: Enter runs, ↑/↓ walk history.
    fn handle_browser_repl_key(&mut self, ev: &KeyInput) -> bool {
        if ev.state != ElementState::Pressed {
            return false;
        }
        // ⇧Enter: a new line in the input (multi-line snippets).
        let shift_enter = matches!(ev.logical_key, Key::Named(NamedKey::Enter)) && self.modifiers.shift_key();
        let b = &mut self.browser;
        match b.repl_field.key(&mut b.repl, ev, self.modifiers, shift_enter) {
            FieldEvent::Submit => self.run_repl(),
            FieldEvent::Cancel => b.repl_focused = false,
            FieldEvent::Edited | FieldEvent::Moved => b.repl_hist_pos = None,
            FieldEvent::Ignored => match &ev.logical_key {
                Key::Named(NamedKey::ArrowUp) if !b.repl_history.is_empty() => {
                    let i = b.repl_hist_pos.map(|i| i.saturating_sub(1)).unwrap_or(b.repl_history.len() - 1);
                    b.repl_hist_pos = Some(i);
                    b.repl = b.repl_history[i].clone();
                    b.repl_field = FieldState::default();
                    b.repl_field.to_end(&b.repl);
                }
                Key::Named(NamedKey::ArrowDown) => {
                    if let Some(i) = b.repl_hist_pos {
                        if i + 1 < b.repl_history.len() {
                            b.repl_hist_pos = Some(i + 1);
                            b.repl = b.repl_history[i + 1].clone();
                        } else {
                            b.repl_hist_pos = None;
                            b.repl.clear();
                        }
                        b.repl_field = FieldState::default();
                        b.repl_field.to_end(&b.repl);
                    }
                }
                _ => self.field_fallthrough(ev),
            },
        }
        self.request_redraw();
        true
    }

    /// Wheel over the Console / Network strip: scroll it. Returns whether
    /// the pointer was there.
    fn browser_strip_wheel(&mut self, delta: MouseScrollDelta) -> bool {
        let Some((mx, my)) = self.mouse_pos else { return false };
        let Some(r) = self.renderer.as_ref() else { return false };
        if !self.browser.visible || !r.in_browser_strip_rows(mx, my) {
            return false;
        }
        let (visible, total) = r.browser_strip_rows();
        let rows = match delta {
            MouseScrollDelta::LineDelta(_, dy) => (dy * 3.0).round() as i32,
            MouseScrollDelta::PixelDelta(p) => self.scroll.add_pixels(p.y as f32),
        };
        if rows == 0 {
            return true;
        }
        let max = total.saturating_sub(visible);
        let b = &mut self.browser;
        let detail = (b.tab == BrowserTab::Network && b.net_selected.is_some()) || b.tab == BrowserTab::Element;
        let slot = if b.tab == BrowserTab::Element {
            &mut b.inspect.scroll
        } else if detail {
            &mut b.detail_scroll
        } else if b.tab == BrowserTab::Console {
            &mut b.console_scroll
        } else {
            &mut b.network_scroll
        };
        // Lists count rows up from the newest; details count down.
        let up = rows > 0;
        let n = rows.unsigned_abs() as usize;
        *slot = if detail == up { slot.saturating_sub(n) } else { (*slot + n).min(max) };
        self.request_redraw();
        true
    }

    /// Show `url` in the browser panel (opening it if needed).
    fn open_in_browser_panel(&mut self, url: &str) {
        if !self.browser.visible {
            self.set_browser_visible(true);
        }
        self.browser.url_input = url.to_string();
        self.browser_go();
    }

    /// The HTML page a live preview should show: the active file when it is
    /// one, else the project's `index.html` (root, `public/`, `src/`).
    fn preview_page(&self) -> Option<PathBuf> {
        let f = self.active_file();
        let ext = f.path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
        if !f.untitled && matches!(ext.as_str(), "html" | "htm" | "svg") {
            return Some(f.path.clone());
        }
        ["index.html", "public/index.html", "src/index.html", "www/index.html", "docs/index.html"]
            .iter()
            .map(|p| self.workspace_root.join(p))
            .find(|p| p.is_file())
    }

    /// Live Preview: serve the workspace on 127.0.0.1 with live reload and
    /// show the page in the browser panel.
    fn open_live_preview(&mut self) {
        let Some(page) = self.preview_page() else {
            self.toast(ToastKind::Info, "Open an HTML file to preview it (or add an index.html)");
            return;
        };
        if self.preview.as_ref().is_some_and(|p| !page.starts_with(&p.root) && !std::fs::canonicalize(&page).is_ok_and(|c| c.starts_with(&p.root))) {
            self.preview = None;
        }
        if self.preview.is_none() {
            match webdev::PreviewServer::start(&self.workspace_root) {
                Ok(srv) => {
                    self.toast(ToastKind::Success, format!("Live preview on http://127.0.0.1:{} — pages reload when you save", srv.port));
                    self.preview = Some(srv);
                }
                Err(e) => {
                    self.toast(ToastKind::Error, format!("Could not start the preview server: {e}"));
                    return;
                }
            }
        }
        let Some(url) = self.preview.as_ref().and_then(|p| p.url_for(&page)) else {
            self.toast(ToastKind::Error, "That file is outside the workspace");
            return;
        };
        self.open_in_browser_panel(&url);
    }

    /// Open the running dev server's page in the browser panel; with none
    /// running, start the project's `dev` (or `start`) script and open the
    /// page as soon as it prints its address.
    fn open_dev_server(&mut self) {
        if let Some(url) = self.dev_urls.last().cloned() {
            self.open_in_browser_panel(&url);
            return;
        }
        let root = self.workspace_root.clone();
        let file = self.active_path();
        let tasks = tasks::detect(&root, file.as_deref());
        let pick = ["dev", "start", "serve", "preview"].iter().find_map(|name| {
            tasks.iter().find(|t| t.source == "npm" && (t.label.ends_with(&format!(" {name}")) || t.label.ends_with(&format!("run {name}")))).cloned()
        });
        match pick {
            Some(t) => {
                self.toast(ToastKind::Info, format!("Starting {} — the page opens when the server is up", t.label));
                self.dev_open_pending = true;
                self.run_task(t);
            }
            None if self.preview_page().is_some() => self.open_live_preview(),
            None => self.toast(ToastKind::Info, "No dev server found: run one from a terminal, or add a \"dev\" script to package.json"),
        }
    }

    /// The page being worked on (preview, dev server, or the HTML file) in
    /// the system's default browser.
    fn open_in_default_browser(&mut self) {
        let url = if self.browser.visible && self.browser.requested.starts_with("http") {
            Some(self.browser.requested.clone())
        } else {
            self.dev_urls.last().cloned().or_else(|| {
                let page = self.preview_page()?;
                match self.preview.as_ref() {
                    Some(p) => p.url_for(&page),
                    None => Some(lsp::path_to_file_uri(&page)),
                }
            })
        };
        match url {
            Some(u) => open_in_browser(&u),
            None => self.toast(ToastKind::Info, "Nothing to open: start a dev server or open an HTML file"),
        }
    }

    /// After a save: live-reload preview pages (only stylesheets for CSS).
    fn live_reload_after_save(&mut self, path: &Path) {
        if !self.user_settings.live_reload {
            return;
        }
        let Some(p) = self.preview.as_ref() else { return };
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
        if !matches!(ext.as_str(), "html" | "htm" | "css" | "js" | "mjs" | "json" | "svg" | "png" | "jpg" | "jpeg" | "gif" | "webp" | "md" | "txt" | "xml") {
            return;
        }
        p.reload(ext == "css");
    }

    /// Load the whole preview page for `path` (an open file).
    fn show_markdown(&mut self, path: &Path) {
        let Some(f) = self.files.iter().find(|f| f.path == path && f.is_doc()) else { return };
        let (text, version) = (f.editor.buffer.text(), f.editor.buffer.version());
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("Markdown").to_string();
        let Some(theme) = self.renderer.as_ref().map(|r| r.theme) else { return };
        let base = path.parent().map(Path::to_path_buf).unwrap_or_else(|| self.workspace_root.clone());
        let html = markdown::render_page(&text, &base, &name, &theme);
        let Some(win) = self.window.clone() else { return };
        match self.web.load_html(&win, &self.proxy, &html) {
            Ok(()) => {
                self.md_preview = Some((path.to_path_buf(), version));
                self.help_page_left();
                self.browser.url_input = format!("Preview: {name}");
                self.browser.url_focused = false;
                self.browser.failed = None;
                self.browser.status.clear();
                self.browser.status_error = false;
                self.browser.title = format!("Preview {name}");
            }
            Err(e) => self.toast(ToastKind::Error, format!("Could not open the preview: {e}")),
        }
        self.request_redraw();
    }

    /// Keep the preview in step with its buffer (called every frame; only
    /// works when something changed).
    fn refresh_markdown_preview(&mut self) {
        let Some((path, version)) = self.md_preview.clone() else { return };
        if !self.browser.visible {
            return;
        }
        // Follow the active tab when it is another Markdown file.
        let active = self.active_file().path.clone();
        if active != path && markdown::is_markdown(&active) && self.active_file().is_doc() {
            self.show_markdown(&active);
            return;
        }
        let Some(f) = self.files.iter().find(|f| f.path == path && f.is_doc()) else { return };
        if f.editor.buffer.version() == version {
            return;
        }
        let (text, v) = (f.editor.buffer.text(), f.editor.buffer.version());
        let base = path.parent().map(Path::to_path_buf).unwrap_or_default();
        let body = markdown::render_body(&text, &base);
        self.web.run_js(&markdown::update_script(&body));
        self.md_preview = Some((path, v));
    }

    /// Navigate to the URL bar's contents (launching the browser if needed).
    fn browser_go(&mut self) {
        self.md_preview = None;
        self.help_page_left();
        let mut url = self.browser.url_input.trim().to_string();
        if url.is_empty() {
            return;
        }
        if !url.contains("://") {
            // Bare hosts default to http, words become a search.
            if url.contains('.') || url.starts_with("localhost") {
                url = format!("http://{url}");
            } else {
                url = format!("https://www.google.com/search?q={}", url.replace(' ', "+"));
            }
        }
        self.browser.url_input = url.clone();
        self.browser.url_field = FieldState::default();
        self.browser.url_focused = false;
        self.browser.requested = url.clone();
        self.browser.failed = None;
        if let Some(win) = self.window.clone() {
            self.browser.status = "Loading…".into();
            self.browser.status_error = false;
            self.browser.loading = true;
            if let Err(e) = self.web.navigate(&win, &self.proxy, &url) {
                self.browser.status = format!("Could not open the web view: {e}");
                self.browser.status_error = true;
                self.browser.loading = false;
            } else {
                self.probe_browser_target(url.clone());
            }
        } else if let Some(b) = self.browser_bridge.as_ref() {
            if self.browser.connected {
                b.navigate(url);
            } else {
                b.open(url);
            }
        } else {
            self.toast(ToastKind::Error, "Browser runtime unavailable");
        }
        self.request_redraw();
    }

    /// The web view reports when a page starts and finishes loading, but
    /// not when it can't load at all — a dev server that isn't running just
    /// leaves "Loading…" up forever. So check for ourselves, without
    /// touching the page: can the host be resolved and connected to?
    fn probe_browser_target(&self, url: String) {
        let proxy = self.proxy.clone();
        rt::rt().spawn(async move {
            let Ok(parsed) = reqwest::Url::parse(&url) else { return };
            let reason = match parsed.scheme() {
                "http" | "https" => {
                    let Some(host) = parsed.host_str().map(str::to_string) else { return };
                    let port = parsed.port_or_known_default().unwrap_or(80);
                    let attempt = tokio::time::timeout(Duration::from_secs(8), tokio::net::TcpStream::connect((host.as_str(), port))).await;
                    match attempt {
                        Ok(Ok(_)) => return,
                        Ok(Err(e)) if e.kind() == std::io::ErrorKind::ConnectionRefused => {
                            format!("Nothing is listening on {host}:{port}. Is the server running?")
                        }
                        Ok(Err(e)) => {
                            let text = e.to_string();
                            if text.contains("lookup") || text.contains("nodename") || text.contains("resolve") {
                                format!("The address \u{201c}{host}\u{201d} could not be found.")
                            } else {
                                format!("Could not connect to {host}:{port} ({text}).")
                            }
                        }
                        Err(_) => format!("{host} took too long to respond."),
                    }
                }
                "file" => match parsed.to_file_path() {
                    Ok(p) if !p.exists() => format!("{} does not exist.", p.display()),
                    _ => return,
                },
                _ => return,
            };
            let _ = proxy.send_event(UserEvent::BrowserLoadFailed { url, reason });
        });
    }

    /// Give the keyboard back to the editor: every text field (search,
    /// commit message, chat input, browser URL bar, terminal) loses focus.
    fn focus_editor(&mut self) {
        // (The Outline view and the Test Explorer's filter come before the
        // terminal and the settings page in `key_focus`.)
        self.outline.panel.focused = false;
        self.tests.ex.focused = false;
        self.ext.focused = false;
        self.explorer_focused = false;
        self.search_focused = false;
        self.git_panel.focused = false;
        self.chat.focused = false;
        self.terminal_focused = false;
        self.browser.url_focused = false;
        self.browser.repl_focused = false;
        self.browser.filter_focused = false;
    }

    fn handle_browser_key(&mut self, ev: &KeyInput) -> bool {
        if ev.state != ElementState::Pressed {
            return false;
        }
        let b = &mut self.browser;
        match b.url_field.key(&mut b.url_input, ev, self.modifiers, false) {
            FieldEvent::Submit => self.browser_go(),
            FieldEvent::Cancel => self.browser.url_focused = false,
            FieldEvent::Edited | FieldEvent::Moved => {}
            FieldEvent::Ignored => self.field_fallthrough(ev),
        }
        self.request_redraw();
        true
    }

    /// A key the focused text field had no use for. If it is a shortcut
    /// that makes sense while typing (save, palette, switch panel…) run it;
    /// otherwise drop it. Either way it never reaches the code editor.
    fn field_fallthrough(&mut self, ev: &KeyInput) {
        if let Some(cmd) = commands::lookup(ev, self.modifiers) {
            if cmd.allowed_while_typing() {
                self.run_command(cmd);
            }
        }
    }

    /// Send the input box's contents to the active provider.
    fn chat_send(&mut self) {
        // While a reply streams the message is queued (`chat_extras`).
        if self.chat_queue_if_busy() {
            return;
        }
        // Claude works on the files of a folder; without one it would write
        // them where nobody looks.
        if self.no_folder() {
            self.toast(ToastKind::Info, "Open a folder first. Claude works on the files in it.");
            return;
        }
        self.chat.menu = None;
        // Commands this panel carries out itself.
        let raw = self.chat.input.trim().to_string();
        let is_claude = self.chat.provider == ai::Provider::Claude;
        if is_claude && raw.starts_with('/') {
            let (cmd, arg) = raw[1..].split_once(char::is_whitespace).map(|(c, a)| (c, a.trim())).unwrap_or((&raw[1..], ""));
            let handled = match cmd {
                "clear" | "new" | "reset" => {
                    self.chat_new();
                    true
                }
                "model" if arg.is_empty() => {
                    self.chat_open_menu(ai::MenuKind::Model);
                    true
                }
                "model" => {
                    // Accept a model's id or its display name.
                    let wanted = arg.to_lowercase();
                    let value = self
                        .chat
                        .claude_models
                        .iter()
                        .find(|m| m.value.to_lowercase() == wanted || m.name.to_lowercase() == wanted)
                        .map(|m| m.value.clone())
                        .unwrap_or_else(|| arg.to_string());
                    self.chat_set_model(&value);
                    true
                }
                "resume" | "continue" => {
                    self.chat_open_menu(ai::MenuKind::History);
                    true
                }
                "effort" if arg.is_empty() => {
                    self.chat_open_menu(ai::MenuKind::Effort);
                    true
                }
                "effort" => {
                    self.chat_set_effort(&arg.to_lowercase());
                    true
                }
                // Answered with a card built from the CLI's structured
                // reply, not its terminal-formatted text.
                "context" | "mcp" => {
                    self.chat_warm_up();
                    let asked = if cmd == "context" { self.claude.request_context() } else { self.claude.request_mcp() };
                    self.chat_echo_command(&raw);
                    if asked {
                        self.chat.pending_card = Some(if cmd == "context" { "context" } else { "mcp" });
                    } else {
                        self.chat.messages.push(ai::ChatMessage { role: ai::ChatRole::System, content: "✗ Claude Code is not running".to_string() });
                    }
                    true
                }
                "help" => {
                    self.chat_echo_command(&raw);
                    self.chat.messages.push(ai::ChatMessage {
                        role: ai::ChatRole::Assistant,
                        content: [
                            "**In this panel**",
                            "",
                            "- `@` mentions a file from the project; `+` attaches files or images; ⌘V pastes an image",
                            "- `/` lists commands and skills — `/model`, `/effort`, `/context`, `/usage`, `/mcp`, `/compact`, `/resume`, `/clear`",
                            "- The chips under the prompt switch the **model**, its **reasoning effort** and the **permission mode** (⇧Tab cycles modes)",
                            "- Enter sends, ⇧Enter adds a line, Esc stops a reply, ↑ recalls earlier prompts",
                            "- Enter while Claude works queues the message (edit, remove or **Send now** above the prompt); `@diagnostics` attaches the Problems list, `@folder/` a folder",
                            "- An approval card answers to ⌘Y (allow), ⌥⌘Y (always allow), ⌥⌘Z (deny); files Claude changed are listed above the prompt with Keep / Reject",
                            "- The clock in the header reopens past conversations",
                        ]
                        .join("\n"),
                    });
                    true
                }
                // These only open a web page in the terminal app. Say where
                // instead of launching a browser from under the user.
                name if claude_cli::browser_command(name).is_some() => {
                    self.chat_echo_command(&raw);
                    let url = claude_cli::browser_command(name).unwrap_or("");
                    let note = if url.is_empty() {
                        format!("`/{name}` opens a report in the browser and isn't available in this panel — run it in the Claude Code terminal app.")
                    } else {
                        format!("`/{name}` is managed on the web: {url}")
                    };
                    self.chat.messages.push(ai::ChatMessage { role: ai::ChatRole::Assistant, content: note });
                    true
                }
                _ => false,
            };
            if handled {
                self.chat.input.clear();
                self.request_redraw();
                return;
            }
        }
        if !raw.is_empty() && self.chat.prompt_history.last() != Some(&raw) {
            self.chat.prompt_history.push(raw.clone());
        }
        // A command the CLI answers itself: its reply is shown without the
        // "done" line, and `/usage` as a card.
        self.chat.command_turn = is_claude && raw.starts_with('/');
        self.chat.pending_card = (is_claude && matches!(raw.as_str(), "/usage" | "/cost" | "/stats")).then_some("usage");
        self.chat.history_pos = None;
        let images = std::mem::take(&mut self.chat.images);
        // `submit_with` shows them in the transcript.
        self.chat.images = images.clone();
        self.chat.stopping = false;
        let proxy = self.proxy.clone();
        let provider = self.chat.provider;
        let model = self.chat.copilot_model.clone();
        let copilot = match (provider, self.ai.as_ref()) {
            (ai::Provider::Copilot, Some(_)) => true,
            (ai::Provider::Copilot, None) => {
                self.chat.messages.push(ai::ChatMessage {
                    role: ai::ChatRole::System,
                    content: "AI runtime unavailable.".to_string(),
                });
                false
            }
            _ => false,
        };
        let use_cli = provider == ai::Provider::Claude && claude_cli::available();

        // Context chip: tell Claude what's on screen. It can read the file
        // itself, so the path (plus any selection) is enough.
        let context = if self.chat.include_context {
            let f = self.active_file();
            let rel = f
                .path
                .strip_prefix(&self.workspace_root)
                .unwrap_or(&f.path)
                .to_string_lossy()
                .to_string();
            let sel = f.editor.selected_text().filter(|t| !t.trim().is_empty());
            let (line, _) = self.cursor_lc();
            Some(match sel {
                Some(t) => format!(
                    "Context: I'm editing `{rel}` (cursor at line {}). Selected text:\n```\n{t}\n```\n\n",
                    line + 1
                ),
                None => format!("Context: I'm editing `{rel}` (cursor at line {}).\n\n", line + 1),
            })
        } else {
            None
        };

        let mut pending_copilot: Option<Vec<ai::ChatMessage>> = None;
        let mut pending_cli: Option<String> = None;
        let submitted = self.chat.submit_with(|msgs| {
            if copilot {
                pending_copilot = Some(msgs);
                return;
            }
            if use_cli {
                // The CLI keeps history itself; send only the newest message.
                pending_cli = Some(raw.clone());
                return;
            }
            std::thread::Builder::new()
                .name("ide2-llm".into())
                .spawn(move || {
                    let p = proxy.clone();
                    let result = ai::anthropic_stream(&msgs, |chunk| {
                        let _ = p.send_event(UserEvent::ChatAssistantDelta {
                            content: chunk.to_string(),
                        });
                    });
                    if let Err(e) = result {
                        let _ = proxy.send_event(UserEvent::ChatAssistantDelta { content: e });
                    }
                    let _ = proxy.send_event(UserEvent::ChatAssistantDone);
                })
                .ok();
        });
        if let (Some(msgs), Some(bridge)) = (pending_copilot, self.ai.as_ref()) {
            self.chat.streaming = true;
            bridge.copilot_chat(self.proxy.clone(), model, msgs);
        }
        self.chat.images.clear();
        // Elements picked in the browser panel (Inspect to Source).
        let elements = std::mem::take(&mut self.chat.elements);
        if let Some(prompt) = pending_cli {
            self.timeline_claude_turn(&prompt);
            self.chat.streaming = true;
            // A slash command must be the first thing in the message, so it
            // goes as typed; everything else gets the editor context.
            let mut text = match context {
                Some(c) if !prompt.starts_with('/') => format!("{c}{prompt}"),
                _ => prompt.clone(),
            };
            // `@path` mentions: the CLI doesn't expand them for us, so say
            // where each mentioned file is.
            let mut refs: Vec<String> = Vec::new();
            for token in prompt.split_whitespace().filter(|t| t.len() > 1 && t.starts_with('@')) {
                let rel = token[1..].trim_end_matches([',', '.', ';', ':', ')', '?', '!']);
                let abs = if Path::new(rel).is_absolute() { PathBuf::from(rel) } else { self.workspace_root.join(rel) };
                if abs.exists() {
                    let dir = abs.is_dir();
                    let mut abs = abs.to_string_lossy().trim_end_matches('/').to_string();
                    if dir {
                        abs.push_str("/ (folder)");
                    }
                    if !refs.contains(&abs) {
                        refs.push(abs);
                    }
                }
            }
            if !refs.is_empty() {
                text.push_str("\n\nFiles mentioned with @ (read them as needed):");
                for r in &refs {
                    text.push_str(&format!("\n- {r}"));
                }
            }
            // `@diagnostics`: the problems list now.
            text.push_str(&self.chat_mention_attachments(&prompt));
            let (element_text, element_images) = inspect::elements_prompt(&elements);
            text.push_str(&element_text);
            if text.trim().is_empty() {
                text = "See the attached image.".to_string();
            }
            let mut content = vec![serde_json::json!({"type": "text", "text": text})];
            for img in &images {
                content.push(serde_json::json!({
                    "type": "image",
                    "source": {"type": "base64", "media_type": img.media_type, "data": img.data}
                }));
            }
            if !elements.is_empty() {
                tracing::debug!("chat: sending {} picked element(s), {} image(s); text:\n{text}", elements.len(), element_images.len());
            }
            content.extend(element_images);
            self.chat.thinking = false;
            self.chat_extras_sent(&prompt, &images, &elements);
            self.claude.send(
                self.proxy.clone(),
                self.workspace_root.clone(),
                content,
                self.chat.claude_model.clone(),
                &self.chat.claude_mode.clone(),
            );
        }
        if submitted {
            self.chat.scroll_lines = 0;
            self.request_redraw();
        }
    }

    /// Abort the in-flight reply.
    fn chat_stop(&mut self) {
        if !self.chat.streaming {
            return;
        }
        self.claude.stop();
        self.claude_debug_cancel_front("The user stopped Claude's turn. The program was left as it is.");
        // The UI unblocks right away; whatever the interrupted turn still
        // sends (a few chunks, its closing status) is dropped — see
        // `ChatPanel::stopping`.
        self.chat.streaming = false;
        self.chat.stopping = true;
        self.chat.thinking = false;
        self.chat_awake_sync();
        self.request_redraw();
    }

    /// Keys for the chat input. Only runs while the input is focused; every
    /// Cmd/Ctrl chord except paste falls through to the global shortcuts so
    /// the editor stays usable with the panel open.
    fn handle_chat_key(&mut self, ev: &KeyInput) -> bool {
        if ev.state != ElementState::Pressed {
            return false;
        }
        // Conversations: ⌘N, ⌘⇧] / ⌘⇧[, ⌘F, rename, History (`threads.rs`).
        if self.threads_key(ev) {
            return true;
        }
        let mods = self.modifiers;
        let primary = if cfg!(target_os = "macos") { mods.super_key() } else { mods.control_key() };
        let named = match &ev.logical_key {
            Key::Named(n) => Some(*n),
            _ => None,
        };
        // An open menu takes the navigation keys.
        if let Some(menu) = self.chat.menu.as_mut() {
            let n = menu.items.len();
            match named {
                Some(NamedKey::ArrowDown) if n > 0 => {
                    menu.sel = (menu.sel + 1) % n;
                    self.request_redraw();
                    return true;
                }
                Some(NamedKey::ArrowUp) if n > 0 => {
                    menu.sel = (menu.sel + n - 1) % n;
                    self.request_redraw();
                    return true;
                }
                Some(NamedKey::Enter | NamedKey::Tab) if n > 0 && !mods.shift_key() => {
                    let sel = menu.sel;
                    // A fully typed command that takes no argument runs on
                    // Enter instead of needing a second one.
                    let item = &menu.items[sel];
                    let runs_now = menu.kind == ai::MenuKind::Slash
                        && named == Some(NamedKey::Enter)
                        && item.hint.is_empty()
                        && self.chat.input.trim() == format!("/{}", item.value)
                        && !matches!(item.value.as_str(), "clear" | "model" | "resume" | "effort");
                    if runs_now {
                        self.chat.menu = None;
                        self.chat_send();
                    } else {
                        self.chat_menu_pick(sel);
                    }
                    return true;
                }
                Some(NamedKey::Escape) => {
                    self.chat.menu = None;
                    self.request_redraw();
                    return true;
                }
                _ => {}
            }
        }
        // Approval keys, a question's "Other" field (`chat_extras`).
        if self.chat_extras_key(ev) {
            return true;
        }
        let is_claude = self.chat.provider == ai::Provider::Claude;
        // ⇧Tab steps through the permission modes, as in Claude Code.
        if named == Some(NamedKey::Tab) && mods.shift_key() && is_claude {
            let modes = claude_cli::MODES;
            let i = modes.iter().position(|(m, _, _)| *m == self.chat.claude_mode).unwrap_or(0);
            let next = modes[(i + 1) % modes.len()].0;
            self.chat_set_mode(next);
            return true;
        }
        // ⌘V with an image (and no text) on the clipboard attaches it.
        if primary && matches!(&ev.base, Key::Character(c) if c.as_str() == "v") {
            let has_text = crate::clip::Clipboard::new().and_then(|mut c| c.get_text()).map(|t| !t.is_empty()).unwrap_or(false);
            if !has_text && self.chat_paste_image() {
                return true;
            }
        }
        // ↑ / ↓ recall earlier prompts.
        if !primary && !mods.shift_key() && !mods.alt_key() {
            let recalled = match named {
                Some(NamedKey::ArrowUp) => self.chat_recall(true),
                Some(NamedKey::ArrowDown) if self.chat.history_pos.is_some() => self.chat_recall(false),
                _ => false,
            };
            if recalled {
                self.request_redraw();
                return true;
            }
        }
        // Backspace in an empty prompt removes the last attached image.
        if named == Some(NamedKey::Backspace) && self.chat.input.is_empty() && self.chat.images.pop().is_some() {
            self.request_redraw();
            return true;
        }
        let chat = &mut self.chat;
        match chat.input_field.key(&mut chat.input, ev, self.modifiers, true) {
            FieldEvent::Submit => self.chat_send(),
            FieldEvent::Cancel => {
                if self.chat.streaming {
                    self.chat_stop();
                } else {
                    self.chat.focused = false;
                }
            }
            FieldEvent::Edited => {
                self.chat.history_pos = None;
                self.chat_refresh_menu();
            }
            FieldEvent::Moved => self.chat_refresh_menu(),
            FieldEvent::Ignored => self.field_fallthrough(ev),
        }
        self.request_redraw();
        // Always consumed: a key the prompt didn't use must not edit the code.
        true
    }

    fn find_open_file_by_path(&self, raw: &str) -> Option<usize> {
        let needle = std::path::PathBuf::from(raw);
        for (i, f) in self.files.iter().enumerate() {
            if f.path == needle {
                return Some(i);
            }
            // Compare canonicalized forms when the raw path is absolute.
            if let (Ok(a), Ok(b)) = (f.path.canonicalize(), needle.canonicalize()) {
                if a == b {
                    return Some(i);
                }
            }
        }
        None
    }

    /// Collect all breakpoints across open files keyed by file URI. Used to
    /// hand to the DAP adapter at launch.
    fn collect_breakpoints(&self) -> std::collections::HashMap<String, Vec<u32>> {
        // Every enabled breakpoint, open files or not (`debug_ui.rs`).
        self.dbg_launch_breakpoints()
    }

    /// Send a file's breakpoints to a running session after a toggle
    /// (and keep the saved breakpoints in step).
    fn sync_breakpoints(&mut self, idx: usize) {
        self.dbg_pull(idx);
    }

    /// What F5 debugs by default: the active Python / JS / TS file, else a
    /// Rust binary; `None` means ask (the picker).
    fn default_debug_target(&self) -> Option<DebugTarget> {
        let root = self.workspace_root.clone();
        if let Some(p) = self.active_path() {
            let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
            let pkg = tasks::find_up(&root, Some(&p), "package.json").unwrap_or_else(|| root.clone());
            match ext.as_str() {
                "py" => {
                    let cwd = tasks::find_up(&root, Some(&p), "pyproject.toml").unwrap_or_else(|| root.clone());
                    return Some(DebugTarget::Python { file: Some(p.clone()), module: None, args: Vec::new(), python: tools::project_python(&root, Some(&p)), cwd });
                }
                "js" | "mjs" | "cjs" | "jsx" => return Some(DebugTarget::Node { file: p, ts: false, cwd: pkg }),
                "ts" | "mts" | "cts" | "tsx" => return Some(DebugTarget::Node { file: p, ts: true, cwd: pkg }),
                "go" => return Some(self.go_target(&p)),
                "dart" => return Some(self.dart_target(&p)),
                e if native::is_c_family(e) => {
                    let b = native::build_for(&root, &p);
                    return Some(DebugTarget::NativeBuild { label: b.label, command: b.command, cwd: b.cwd, program: b.program, search: b.search });
                }
                _ => {}
            }
        }
        // No debuggable file open: the project's own kind.
        if let Some(d) = tasks::find_up(&root, None, "pubspec.yaml") {
            let main = ["lib/main.dart", "bin/main.dart"].iter().map(|m| d.join(m)).find(|m| m.exists());
            if let Some(m) = main {
                return Some(self.dart_target(&m));
            }
        }
        if root.join("go.mod").exists() {
            return Some(DebugTarget::Go { package: root.clone(), test: false, cwd: root.clone() });
        }
        // Rust: build first, then debug what the build wrote.
        if let Some(t) = self.dbg_rust_target() {
            return Some(t);
        }
        dap::find_default_program(&root).map(|program| DebugTarget::Native { program })
    }

    /// Delve target for a Go file: its package, or its tests for `_test.go`.
    fn go_target(&self, file: &Path) -> DebugTarget {
        let root = &self.workspace_root;
        let package = file.parent().unwrap_or(root).to_path_buf();
        let cwd = tasks::find_up(root, Some(file), "go.mod").unwrap_or_else(|| package.clone());
        let test = file.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.ends_with("_test.go"));
        DebugTarget::Go { package, test, cwd }
    }

    /// Dart / Flutter target for a `.dart` file. A Flutter app always runs
    /// from its entry point (`lib/main.dart`) unless the file is a test or
    /// has its own `main`.
    fn dart_target(&self, file: &Path) -> DebugTarget {
        let root = &self.workspace_root;
        let pubspec = tasks::find_up(root, Some(file), "pubspec.yaml");
        let cwd = pubspec.clone().unwrap_or_else(|| file.parent().unwrap_or(root).to_path_buf());
        let flutter = pubspec.as_deref().is_some_and(tasks::is_flutter);
        let name = file.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let test = name.ends_with("_test.dart");
        let has_main = std::fs::read_to_string(file).is_ok_and(|t| t.contains("void main(") || t.contains("main() {") || t.contains("main(List<String>"));
        let program = if flutter && !test && !has_main { cwd.join("lib/main.dart") } else { file.to_path_buf() };
        let device = if flutter && !test { self.flutter_device() } else { None };
        DebugTarget::Dart { program, cwd, flutter, test, device }
    }

    /// The device Flutter runs on: the one picked in the status bar, else a
    /// sensible default (a connected phone/emulator, else this Mac).
    fn flutter_device(&self) -> Option<tools::FlutterDevice> {
        let devs = self.flutter_devices.as_ref()?;
        if let Some(id) = &self.flutter_device_id {
            if let Some(d) = devs.iter().find(|d| &d.id == id) {
                return Some(d.clone());
            }
        }
        devs.iter()
            .find(|d| d.platform.starts_with("ios") || d.platform.starts_with("android"))
            .or_else(|| devs.iter().find(|d| d.id == "macos"))
            .or_else(|| devs.first())
            .cloned()
    }

    /// Debug targets for the picker: the active file, the project's scripts
    /// and apps, the Rust binary.
    fn debug_targets(&self) -> Vec<DebugTarget> {
        let root = self.workspace_root.clone();
        let mut out: Vec<DebugTarget> = Vec::new();
        if let Some(t) = self.default_debug_target() {
            if !matches!(t, DebugTarget::Native { .. }) {
                out.push(t);
            }
        }
        let file = self.active_path();
        for t in tasks::detect(&root, file.as_deref()) {
            match t.source {
                "npm" if !t.label.ends_with(" install") => {
                    let mut it = t.label.split_whitespace();
                    let pm = it.next().unwrap_or("npm").to_string();
                    let script = it.last().unwrap_or("").to_string();
                    out.push(DebugTarget::NpmScript { pm, script, cwd: t.cwd.clone() });
                }
                "python" if t.label.starts_with("uvicorn ") || t.label.starts_with("Django") || t.label == "pytest" => {
                    let python = tools::project_python(&root, Some(&t.cwd));
                    let (module, args): (String, Vec<String>) = if let Some(rest) = t.label.strip_prefix("uvicorn ") {
                        ("uvicorn".into(), rest.split_whitespace().filter(|a| *a != "--reload").map(str::to_string).collect())
                    } else if t.label == "pytest" {
                        ("pytest".into(), Vec::new())
                    } else {
                        ("django".into(), vec!["runserver".into(), "--noreload".into()])
                    };
                    let (file, module) = if module == "django" { (Some(t.cwd.join("manage.py")), None) } else { (None, Some(module)) };
                    out.push(DebugTarget::Python { file, module, args, python, cwd: t.cwd.clone() });
                }
                _ => {}
            }
        }
        // Go: the package and its tests.
        if let Some(gomod) = tasks::find_up(&root, file.as_deref(), "go.mod") {
            let pkg = file.as_deref().filter(|f| f.extension().is_some_and(|e| e == "go")).and_then(Path::parent).map(Path::to_path_buf).unwrap_or_else(|| gomod.clone());
            for test in [false, true] {
                let t = DebugTarget::Go { package: pkg.clone(), test, cwd: gomod.clone() };
                if !out.iter().any(|o| o.label() == t.label()) {
                    out.push(t);
                }
            }
        }
        // Flutter: the app on every device.
        if let Some(d) = tasks::find_up(&root, file.as_deref(), "pubspec.yaml") {
            if tasks::is_flutter(&d) && d.join("lib/main.dart").exists() {
                let program = d.join("lib/main.dart");
                for dev in self.flutter_devices.clone().unwrap_or_default() {
                    let t = DebugTarget::Dart { program: program.clone(), cwd: d.clone(), flutter: true, test: false, device: Some(dev) };
                    if !out.iter().any(|o| o.label() == t.label()) {
                        out.push(t);
                    }
                }
            } else if let Some(m) = ["bin/main.dart", "lib/main.dart"].iter().map(|m| d.join(m)).find(|m| m.exists()) {
                let t = self.dart_target(&m);
                if !out.iter().any(|o| o.label() == t.label()) {
                    out.push(t);
                }
            }
        }
        // Programs already built (Rust, CMake, make).
        for program in native::find_programs(&root).into_iter().take(12) {
            out.push(DebugTarget::Native { program });
        }
        out
    }

    fn open_debug_picker(&mut self) {
        let targets = self.debug_targets();
        // `launch.json` configurations come first.
        let (mut items, mut details) = self.dbg_config_pick_items();
        if targets.is_empty() && items.is_empty() {
            self.toast(ToastKind::Info, "Nothing to debug here: open a Python, JS/TS, Go, Dart, C or C++ file, or build a program");
            return;
        }
        items.extend(targets.iter().map(|t| t.label()));
        details.extend(targets
            .iter()
            .map(|t| match t {
                DebugTarget::Native { program } => format!("lldb · {}", program.strip_prefix(&self.workspace_root).unwrap_or(program).display()),
                DebugTarget::NativeBuild { command, .. } => format!("lldb · {}", command.split(" && ").last().unwrap_or(command)),
                DebugTarget::Python { .. } => "debugpy".to_string(),
                DebugTarget::Go { .. } => "Delve".to_string(),
                DebugTarget::Dart { flutter: true, .. } => "flutter debug_adapter".to_string(),
                DebugTarget::Dart { .. } => "dart debug_adapter".to_string(),
                _ => "js-debug".to_string(),
            }));
        self.pick_debug = targets;
        self.open_pick(PickKind::DebugTarget, "Start debugging…", items, details, None);
    }

    /// F5 with no session: debug the obvious target, or ask.
    fn start_debug(&mut self) {
        // The `launch.json` configuration used last (or its first one).
        if self.dbg_f5() {
            return;
        }
        match self.default_debug_target() {
            Some(t) => self.start_debug_target(t),
            None => self.open_debug_picker(),
        }
    }

    /// Start debugging `target`: build it first (C / C++), pick a device
    /// (Flutter), then start the session.
    fn start_debug_target(&mut self, target: DebugTarget) {
        match &target {
            DebugTarget::NativeBuild { .. } => {
                self.build_then_debug(target);
                return;
            }
            DebugTarget::Dart { flutter: true, test: false, device: None, .. } => {
                if let Some(d) = self.flutter_device() {
                    let DebugTarget::Dart { program, cwd, flutter, test, .. } = target else { return };
                    self.start_debug_session(DebugTarget::Dart { program, cwd, flutter, test, device: Some(d) });
                } else {
                    // Ask Flutter which devices there are; launch when it answers.
                    self.pending_flutter = Some(target);
                    self.refresh_flutter_devices();
                    self.toast(ToastKind::Info, "Looking for Flutter devices…");
                }
                return;
            }
            _ => {}
        }
        self.start_debug_session(target);
    }

    /// Build a C / C++ program on a worker thread; `DebugBuilt` starts the
    /// session (or shows the compiler's errors in the Debug Console).
    fn build_then_debug(&mut self, target: DebugTarget) {
        if self.run_after_save(debug_ui::AfterSave::BuildDebug(target.clone())) {
            return;
        }
        let DebugTarget::NativeBuild { label, command, cwd, program, search } = target.clone() else { return };
        if let Some(d) = self.dap.take() {
            d.terminate();
        }
        self.debug = None;
        self.debug_target = Some(target);
        self.sidebar_view = SidebarView::Debug;
        self.save_all();
        self.debug_console.clear();
        self.debug_console.push(dap::ConsoleKind::Input, &format!("{command}\n"));
        self.show_debug_console(false);
        self.toast(ToastKind::Info, format!("Building ({label})…"));
        let proxy = self.proxy.clone();
        std::thread::spawn(move || {
            let started = std::time::SystemTime::now();
            let out = std::process::Command::new("/bin/sh").arg("-c").arg(&command).current_dir(&cwd).stdin(std::process::Stdio::null()).output();
            let (output, result) = match out {
                Err(e) => (String::new(), Err(format!("could not run the build: {e}"))),
                Ok(o) => {
                    let mut text = String::from_utf8_lossy(&o.stdout).into_owned();
                    text.push_str(&String::from_utf8_lossy(&o.stderr));
                    if !o.status.success() {
                        (text, Err(format!("`{label}` exited with {}", o.status.code().map(|c| c.to_string()).unwrap_or_else(|| "a signal".into()))))
                    } else {
                        let found = program.filter(|p| p.exists()).or_else(|| {
                            // The executable the build just wrote, else the newest.
                            let all = native::executables_in(&search, 4);
                            let fresh = all.iter().find(|p| std::fs::metadata(p).and_then(|m| m.modified()).is_ok_and(|t| t >= started)).cloned();
                            fresh.or_else(|| all.first().cloned())
                        });
                        (text, found.ok_or_else(|| format!("the build produced no executable under {}", search.display())))
                    }
                }
            };
            let _ = proxy.send_event(UserEvent::DebugBuilt { output, result });
        });
    }

    /// Show the bottom panel on the Debug Console (`focus` gives its input
    /// the keyboard).
    fn show_debug_console(&mut self, focus: bool) {
        self.terminal_visible = true;
        self.bottom_tab = BottomTab::DebugConsole;
        if focus {
            self.focus_editor();
            self.terminal_focused = true;
        } else if self.terminal_focused {
            self.terminal_focused = false;
        }
        self.request_redraw();
    }

    /// Ask `flutter devices` on a worker thread.
    fn refresh_flutter_devices(&mut self) {
        if self.flutter_devices_loading {
            return;
        }
        self.flutter_devices_loading = true;
        let proxy = self.proxy.clone();
        std::thread::spawn(move || {
            let result = tools::flutter_devices();
            let _ = proxy.send_event(UserEvent::FlutterDevices { result });
        });
    }

    /// Whether the workspace (or the active file's package) is a Flutter app.
    fn in_flutter_project(&self) -> bool {
        let file = self.active_path();
        if let Some((p, v)) = self.flutter_cache.borrow().as_ref() {
            if *p == file {
                return *v;
            }
        }
        let v = tasks::find_up(&self.workspace_root, file.as_deref(), "pubspec.yaml").is_some_and(|d| tasks::is_flutter(&d));
        *self.flutter_cache.borrow_mut() = Some((file, v));
        v
    }

    fn open_flutter_device_picker(&mut self) {
        let Some(devs) = self.flutter_devices.clone() else {
            self.refresh_flutter_devices();
            self.toast(ToastKind::Info, "Looking for Flutter devices…");
            return;
        };
        if devs.is_empty() {
            self.toast(ToastKind::Info, "No Flutter devices found");
            self.flutter_devices = None;
            return;
        }
        let items: Vec<String> = devs.iter().map(|d| d.name.clone()).collect();
        let details: Vec<String> = devs.iter().map(|d| format!("{} · {}{}", d.id, d.platform, if d.emulator { " · emulator" } else { "" })).collect();
        let current = self.flutter_device().map(|d| d.name);
        self.pick_devices = devs;
        self.open_pick(PickKind::FlutterDevice, "Select a device to run on", items, details, current);
        // Refresh in the background for next time (phones come and go).
        self.flutter_devices_loading = false;
        self.refresh_flutter_devices();
    }

    /// Hot reload (or restart) the Flutter app being debugged. `explicit`:
    /// say so when there is nothing to reload.
    fn flutter_reload(&mut self, restart: bool, explicit: bool) {
        let flutter = matches!(self.debug_target, Some(DebugTarget::Dart { flutter: true, test: false, .. }));
        match (self.dap.as_ref(), self.debug.is_some() && flutter) {
            (Some(dap), true) => {
                let cmd = if restart { "hotRestart" } else { "hotReload" };
                dap.custom_request(self.proxy.clone(), cmd, serde_json::json!({ "reason": if explicit { "manual" } else { "save" } }));
                self.toast(ToastKind::Info, if restart { "Hot restart" } else { "Hot reload" });
            }
            _ if explicit => self.toast(ToastKind::Info, "No Flutter app is being debugged (F5 starts one)"),
            _ => {}
        }
    }

    /// Start a session for `target`, installing its debug adapter first
    /// if needed (the session starts when the install finishes).
    fn start_debug_session(&mut self, target: DebugTarget) {
        self.sidebar_view = SidebarView::Debug;
        if self.run_after_save(debug_ui::AfterSave::Debug(target.clone())) {
            return;
        }
        if self.dbg_dry_run(&target) {
            return;
        }
        // One session at a time: end the previous one and its adapter.
        if let Some(d) = self.dap.take() {
            d.terminate();
        }
        self.debug = None;
        let spec = match &target {
            DebugTarget::Native { .. } => match DapBridge::lldb_spec() {
                Some(s) => s,
                None => {
                    self.toast(ToastKind::Info, "No debug adapter found — install Xcode's command line tools (lldb-dap) or codelldb");
                    return;
                }
            },
            DebugTarget::Python { .. } => match tools::debugpy_python() {
                Some(py) => dap::AdapterSpec::Stdio {
                    id: "debugpy".into(),
                    command: py.to_string_lossy().to_string(),
                    args: vec!["-m".into(), "debugpy.adapter".into()],
                },
                None => {
                    self.install_then_debug(target, "debugpy", || tools::install_debugpy().map(|_| ()));
                    return;
                }
            },
            DebugTarget::Node { .. } | DebugTarget::NpmScript { .. } => {
                if tools::which("node").is_none() {
                    self.toast(ToastKind::Error, "Node.js is not installed (node not found on PATH)");
                    return;
                }
                match tools::js_debug_server() {
                    Some(server_js) => dap::AdapterSpec::NodeServer { server_js },
                    None => {
                        self.install_then_debug(target, "the JavaScript debugger (vscode-js-debug)", || tools::install_js_debug().map(|_| ()));
                        return;
                    }
                }
            }
            DebugTarget::NativeBuild { .. } => {
                self.build_then_debug(target);
                return;
            }
            DebugTarget::Go { cwd, .. } => {
                if lsp::find_go().is_none() {
                    self.toast(ToastKind::Error, "Go is not installed (go not found) — get it from go.dev");
                    return;
                }
                match tools::dlv() {
                    Some(dlv) => dap::AdapterSpec::TcpServer {
                        id: "go".into(),
                        command: dlv.to_string_lossy().to_string(),
                        args: vec!["dap".into(), "--listen".into(), "127.0.0.1:{port}".into()],
                        cwd: Some(cwd.clone()),
                    },
                    None => {
                        self.install_then_debug(target, "the Go debugger (Delve)", || tools::install_dlv().map(|_| ()));
                        return;
                    }
                }
            }
            DebugTarget::Dart { flutter, test, .. } => {
                let tool = if *flutter { "flutter" } else { "dart" };
                let Some(bin) = tools::dart_tool(tool) else {
                    self.toast(ToastKind::Error, format!("{tool} not found — install the {} SDK", if *flutter { "Flutter" } else { "Dart" }));
                    return;
                };
                let mut args = vec!["debug_adapter".to_string()];
                if *test {
                    args.push("--test".into());
                }
                dap::AdapterSpec::Stdio { id: "dart".into(), command: bin.to_string_lossy().to_string(), args }
            }
            DebugTarget::Config(_) => match self.dbg_adapter_spec(&target) {
                Some(s) => s,
                None => return,
            },
        };
        let bridge = match DapBridge::start(self.proxy.clone(), spec) {
            Ok(b) => b,
            Err(e) => {
                self.toast(ToastKind::Error, format!("Debugger failed to start: {e:#}"));
                return;
            }
        };
        self.save_all();
        self.dbg_bridge_ready(&bridge);
        let bps = self.collect_breakpoints();
        let root = self.workspace_root.clone();
        let label = target.label();
        // Output of these comes through DAP, not a terminal: show it.
        let console_out = matches!(target, DebugTarget::Native { .. } | DebugTarget::Go { .. } | DebugTarget::Dart { .. })
            || matches!(&target, DebugTarget::Config(r) if r.cfg.get("console").and_then(|c| c.as_str()).is_none_or(|c| c == "internalConsole"));
        if !matches!(self.debug_target, Some(DebugTarget::NativeBuild { .. })) || !matches!(target, DebugTarget::Native { .. }) {
            self.debug_console.clear();
        }
        self.debug_console.push(dap::ConsoleKind::Info, &format!("{label}\n"));
        // lldb and Delve need macOS's permission to control the program.
        if matches!(target, DebugTarget::Native { .. } | DebugTarget::Go { .. }) && tools::dev_tools_enabled() == Some(false) {
            let msg = "macOS Developer Mode is off, so the system asks for your password before the debugger can start the program. \
                       To stop being asked, run once in a terminal:  sudo DevToolsSecurity -enable";
            self.debug_console.push(dap::ConsoleKind::Err, &format!("{msg}\n"));
            self.toast(ToastKind::Info, "Approve the macOS “Developer Tools Access” prompt to start debugging (or run `sudo DevToolsSecurity -enable` once)");
        }
        if console_out {
            self.show_debug_console(false);
        }
        self.debug_target = Some(target.clone());
        self.timeline_debug_started(target.label());
        let program = match &target {
            DebugTarget::Native { program } => {
                bridge.launch_program(self.proxy.clone(), program.clone(), root.clone(), bps);
                program.clone()
            }
            DebugTarget::Python { file, module, args, python, cwd } => {
                let mut cfg = serde_json::json!({
                    "type": "python",
                    "name": label,
                    "request": "launch",
                    "python": python.to_string_lossy(),
                    "cwd": cwd.to_string_lossy(),
                    "args": args,
                    "console": "integratedTerminal",
                    "justMyCode": true,
                    "subProcess": true,
                    "redirectOutput": false,
                });
                match (file, module) {
                    (_, Some(m)) => cfg["module"] = serde_json::Value::String(m.clone()),
                    (Some(f), None) => cfg["program"] = serde_json::Value::String(f.to_string_lossy().to_string()),
                    _ => {}
                }
                if module.as_deref() == Some("django") || file.as_ref().is_some_and(|f| f.ends_with("manage.py")) {
                    cfg["django"] = serde_json::Value::Bool(true);
                }
                self.claude_debug_patch_launch(&bridge, &mut cfg);
                bridge.launch("launch", cfg, bps);
                file.clone().unwrap_or_else(|| cwd.clone())
            }
            DebugTarget::Node { file, ts, cwd } => {
                let mut cfg = serde_json::json!({
                    "type": "pwa-node",
                    "name": label,
                    "request": "launch",
                    "program": file.to_string_lossy(),
                    "cwd": cwd.to_string_lossy(),
                    "console": "integratedTerminal",
                    "sourceMaps": true,
                    "skipFiles": ["<node_internals>/**"],
                    "resolveSourceMapLocations": ["**", "!**/node_modules/**"],
                });
                if *ts {
                    // Run TypeScript through tsx (the project's, else npx's);
                    // js-debug follows it into the node process it starts.
                    let local = cwd.join("node_modules/.bin/tsx");
                    if local.exists() {
                        cfg["runtimeExecutable"] = serde_json::Value::String(local.to_string_lossy().to_string());
                    } else {
                        cfg["runtimeExecutable"] = serde_json::Value::String("npx".into());
                        cfg["runtimeArgs"] = serde_json::json!(["--yes", "tsx"]);
                    }
                }
                self.claude_debug_patch_launch(&bridge, &mut cfg);
                bridge.launch("launch", cfg, bps);
                file.clone()
            }
            DebugTarget::NpmScript { pm, script, cwd } => {
                let mut cfg = serde_json::json!({
                    "type": "pwa-node",
                    "name": label,
                    "request": "launch",
                    "runtimeExecutable": pm,
                    "runtimeArgs": ["run", script],
                    "cwd": cwd.to_string_lossy(),
                    "console": "integratedTerminal",
                    "sourceMaps": true,
                    "skipFiles": ["<node_internals>/**"],
                    "resolveSourceMapLocations": ["**", "!**/node_modules/**"],
                });
                self.claude_debug_patch_launch(&bridge, &mut cfg);
                bridge.launch("launch", cfg, bps);
                cwd.clone()
            }
            DebugTarget::NativeBuild { .. } => return,
            DebugTarget::Config(r) => {
                let mut cfg = r.cfg.clone();
                self.claude_debug_patch_launch(&bridge, &mut cfg);
                bridge.launch(&r.request, cfg, bps);
                r.program.clone()
            }
            DebugTarget::Go { package, test, cwd } => {
                let cfg = serde_json::json!({
                    "type": "go",
                    "name": label,
                    "request": "launch",
                    "mode": if *test { "test" } else { "debug" },
                    "program": package.to_string_lossy(),
                    "cwd": cwd.to_string_lossy(),
                    "stopOnEntry": false,
                    "showLog": false,
                });
                bridge.launch("launch", cfg, bps);
                package.clone()
            }
            DebugTarget::Dart { program, cwd, flutter, device, .. } => {
                let mut cfg = serde_json::json!({
                    "type": "dart",
                    "name": label,
                    "request": "launch",
                    "program": program.to_string_lossy(),
                    "cwd": cwd.to_string_lossy(),
                    "console": "debugConsole",
                    "debugSdkLibraries": false,
                    "debugExternalPackageLibraries": false,
                    "evaluateGettersInDebugViews": true,
                    "sendLogsToClient": false,
                });
                if *flutter {
                    if let Some(d) = device {
                        cfg["toolArgs"] = serde_json::json!(["-d", d.id]);
                    }
                }
                bridge.launch("launch", cfg, bps);
                program.clone()
            }
        };
        tracing::info!("Debugging {label} with {}", bridge.adapter_name());
        self.dap = Some(bridge);
        self.debug = Some(DebugSession::new(program));
        self.claude_debug_session_started();
        self.toast(ToastKind::Info, format!("Debugging: {label}"));
        self.request_redraw();
    }

    /// Install a debug adapter on a worker thread, then start `target`.
    fn install_then_debug(&mut self, target: DebugTarget, what: &str, install: fn() -> Result<(), String>) {
        self.toast(ToastKind::Info, format!("Installing {what}… debugging starts when it is ready."));
        let proxy = self.proxy.clone();
        std::thread::spawn(move || {
            let result = install();
            let _ = proxy.send_event(UserEvent::DebugToolReady { target, result });
        });
    }

    fn debug_continue(&mut self) {
        let (Some(dap), Some(sess)) = (self.dap.as_ref(), self.debug.as_mut()) else {
            return;
        };
        if sess.state == DebugState::Stopped {
            if let Some(tid) = sess.thread_id {
                dap.continue_exec(tid);
                sess.state = DebugState::Running;
                sess.stopped_at = None;
                self.request_redraw();
            }
        }
    }
    fn debug_step_over(&self) {
        if let (Some(dap), Some(sess)) = (self.dap.as_ref(), self.debug.as_ref()) {
            if let Some(tid) = sess.thread_id {
                dap.step_over(tid);
            }
        }
    }
    fn debug_step_into(&self) {
        if let (Some(dap), Some(sess)) = (self.dap.as_ref(), self.debug.as_ref()) {
            if let Some(tid) = sess.thread_id {
                dap.step_into(tid);
            }
        }
    }
    fn debug_step_out(&self) {
        if let (Some(dap), Some(sess)) = (self.dap.as_ref(), self.debug.as_ref()) {
            if let Some(tid) = sess.thread_id {
                dap.step_out(tid);
            }
        }
    }
    fn debug_terminate(&mut self) {
        if let Some(dap) = self.dap.as_ref() {
            dap.terminate();
        }
        self.claude_debug_session_ended();
        self.debug = None;
        self.request_redraw();
    }

    /// Show the bottom panel on the Problems tab (Cmd/Ctrl+Shift+M).
    fn toggle_problems(&mut self) {
        if self.terminal_visible && self.bottom_tab == BottomTab::Problems {
            self.terminal_visible = false;
        } else {
            self.terminal_visible = true;
            self.bottom_tab = BottomTab::Problems;
        }
        self.request_redraw();
    }

    /// Toggle the terminal panel. Lazily spawns a PTY+shell the first time.
    fn toggle_terminal(&mut self) {
        // Cmd+J while the panel shows Problems just switches to the terminal.
        if self.terminal_visible && self.bottom_tab == BottomTab::Problems {
            self.bottom_tab = BottomTab::Terminal;
            if !self.terminals.is_empty() {
                // The terminal takes the keyboard from the Claude prompt,
                // the explorer, a sidebar field (as the Debug Console does).
                self.focus_editor();
                self.terminal_focused = true;
                self.request_redraw();
                return;
            }
        }
        self.bottom_tab = BottomTab::Terminal;
        if self.terminals.is_empty() {
            self.focus_editor();
            self.new_terminal(None);
        } else if self.terminal_visible && !self.terminal_focused {
            // Visible but the editor has focus: Cmd+J focuses the terminal
            // first; a second press hides it.
            self.focus_editor();
            self.terminal_focused = true;
        } else {
            self.terminal_visible = !self.terminal_visible;
            if self.terminal_visible {
                self.focus_editor();
            }
            self.terminal_focused = self.terminal_visible;
        }
        self.request_redraw();
    }

    /// The terminal on screen.
    fn term(&self) -> Option<&TerminalSession> {
        self.terminals.get(self.active_term).map(|t| &t.session)
    }

    /// Start a shell in a new tab and show it. `task` names a terminal that
    /// runs a task (shown on its tab instead of the shell name). Returns the
    /// new terminal's id.
    fn new_terminal(&mut self, task: Option<String>) -> Option<u32> {
        let id = self.next_term_id;
        let (rows, cols) = self
            .term()
            .map(|t| t.size())
            .unwrap_or((terminal::DEFAULT_TERM_ROWS, terminal::DEFAULT_TERM_COLS));
        let launch = self.term_launch();
        match TerminalSession::spawn(self.proxy.clone(), id, rows, cols, self.start_dir(), launch) {
            Ok(session) => {
                self.next_term_id += 1;
                self.terminals.push(TermTab { session, task });
                self.active_term = self.terminals.len() - 1;
                self.bottom_tab = BottomTab::Terminal;
                self.terminal_visible = true;
                self.terminal_focused = true;
                self.request_redraw();
                Some(id)
            }
            Err(e) => {
                tracing::warn!("terminal spawn failed: {e:#}");
                self.toast(ToastKind::Error, format!("Could not start a terminal: {e}"));
                None
            }
        }
    }

    /// Close terminal `idx` (its shell is killed). The panel hides when
    /// the last one goes.
    fn kill_terminal(&mut self, idx: usize) {
        if idx >= self.terminals.len() {
            return;
        }
        self.terminals.remove(idx);
        if self.terminals.is_empty() {
            self.active_term = 0;
            self.terminal_visible = false;
            self.terminal_focused = false;
        } else if self.active_term >= idx && self.active_term > 0 {
            self.active_term -= 1;
        }
        self.active_term = self.active_term.min(self.terminals.len().saturating_sub(1));
        self.request_redraw();
    }

    fn cycle_terminal(&mut self, dir: i32) {
        let n = self.terminals.len();
        if n == 0 {
            self.toggle_terminal();
            return;
        }
        self.active_term = ((self.active_term as i32 + dir).rem_euclid(n as i32)) as usize;
        self.bottom_tab = BottomTab::Terminal;
        self.terminal_visible = true;
        self.terminal_focused = true;
        self.request_redraw();
    }

    /// Run `line` in a terminal named `task`: a previous run of the same
    /// task is stopped and its tab replaced, so a long-running server
    /// doesn't swallow the new command.
    fn run_in_terminal(&mut self, task: &str, line: &str) {
        if let Some(i) = self.terminals.iter().position(|t| t.task.as_deref() == Some(task)) {
            self.kill_terminal(i);
        }
        let Some(id) = self.new_terminal(Some(task.to_string())) else { return };
        let mut line = line.to_string();
        line.push('\n');
        // Let the new shell start up and print its prompt first.
        self.pending_term_input = Some((id, line, Instant::now() + Duration::from_millis(450)));
        self.request_redraw();
    }

    /// Open files other than the active one change too (reloaded from disk
    /// after a `git checkout` or a formatter, edited by a rename or a code
    /// action): keep their servers in step, or they keep reporting on the
    /// old text.
    fn sync_background_files(&mut self) {
        for i in 0..self.files.len() {
            if i == self.active_idx {
                continue;
            }
            self.push_lsp_change(i);
        }
    }

    /// Send `files[i]`'s edits since the servers last heard of it — as one
    /// ranged change where the server allows (typing in a 600 KB file used
    /// to serialise all of it per keystroke).
    fn push_lsp_change(&mut self, i: usize) {
        // A second view of a file (split view): the servers know the first.
        if self.files[i].last_lsp_version == u64::MAX {
            self.sync_twins();
            let path = self.files[i].path.clone();
            if let Some(j) = self.files.iter().position(|f| f.path == path && f.is_doc() && f.last_lsp_version != u64::MAX) {
                self.push_lsp_change(j);
            }
            return;
        }
        let f = &self.files[i];
        let v = f.editor.buffer.version();
        if f.untitled || f.is_view() || v <= f.last_lsp_version {
            return;
        }
        let servers = self.servers_for(&f.path);
        if servers.is_empty() {
            return;
        }
        // The change from what the servers have, between ropes
        // (`lsp_sync.rs`); the whole text only for a server that wants it.
        let now = f.editor.buffer.rope().clone();
        let (change, sent) = match f.lsp_text.as_ref() {
            Some(old) => {
                let (c, s) = old.change_to(&now);
                (Some(c), s)
            }
            None => (None, lsp_sync::SentText::new(now.clone())),
        };
        let full = if change.is_none() || servers.iter().any(|b| !b.takes_ranges()) { now.to_string() } else { String::new() };
        for b in servers {
            b.notify_text_change(f.uri.clone(), v as i32, change.as_ref(), &full);
        }
        let f = &mut self.files[i];
        f.last_lsp_version = v;
        f.lsp_text = Some(sent);
    }

    /// Servers that only report diagnostics when asked (ESLint): ask for
    /// each open file they serve once its text settles.
    fn tick_pull_diagnostics(&mut self, now: Instant) {
        let stale: Vec<usize> = (0..self.files.len())
            .filter(|&i| {
                let f = &self.files[i];
                !f.untitled && f.is_doc() && f.pulled_version != Some(f.editor.buffer.version()) && self.servers_for(&f.path).iter().any(|b| b.pulls_diagnostics())
            })
            .collect();
        if stale.is_empty() {
            self.pull_due = None;
            return;
        }
        match self.pull_due {
            None => {
                self.pull_due = Some(now + Duration::from_millis(350));
                return;
            }
            Some(d) if now < d => return,
            _ => self.pull_due = None,
        }
        // The other open files of a server whose diagnostics depend on other
        // files (the native TypeScript server): an edit here can change them.
        let inter = lsp::inter_file_pulls(&stale, &self.files.iter().map(|f| (!f.untitled && f.is_doc(), self.servers_for(&f.path))).collect::<Vec<_>>());
        for i in stale {
            let (uri, version, path) = (self.files[i].uri.clone(), self.files[i].editor.buffer.version(), self.files[i].path.clone());
            if self.files[i].last_lsp_version < version {
                continue; // its didChange goes out first (next tick)
            }
            for b in self.servers_for(&path).into_iter().filter(|b| b.pulls_diagnostics()) {
                b.request_pull_diagnostics(self.proxy.clone(), uri.clone());
            }
            self.files[i].pulled_version = Some(version);
        }
        for (i, key) in inter {
            if let (Some(f), Some(b)) = (self.files.get(i), self.lsps.get(key)) {
                b.request_pull_diagnostics(self.proxy.clone(), f.uri.clone());
            }
        }
    }

    /// Ask for colour swatches when the active buffer changed (debounced by
    /// a short pause in typing, like inlay hints).
    fn tick_document_colors(&mut self, now: Instant) {
        let f = self.active_file();
        if f.is_view() || f.untitled {
            // A due time left set (the tab changed meanwhile) would be in
            // the past at every wake: the loop would spin.
            self.colors_due = None;
            return;
        }
        let version = f.editor.buffer.version();
        let asked = f.colors_version;
        if asked == Some(version) {
            self.colors_due = None;
            return;
        }
        match self.colors_due {
            None => {
                self.colors_due = Some(now + Duration::from_millis(300));
                return;
            }
            Some(due) if now < due => return,
            _ => self.colors_due = None,
        }
        let uri = self.active_file().uri.clone();
        self.sync_lsp_after_edit();
        let servers: Vec<&LspBridge> = self.active_servers().into_iter().filter(|b| b.supports("textDocument/documentColor")).collect();
        if servers.is_empty() {
            // Nobody to ask about this version: don't re-arm the timer every
            // 300 ms while idle. A server that starts later resets
            // `colors_version` for the files it opens.
            self.active_file_mut().colors_version = Some(version);
            return;
        }
        for b in servers {
            b.request_document_colors(self.proxy.clone(), uri.clone(), version);
        }
        self.active_file_mut().colors_version = Some(version);
    }

    fn tick_inlay_hints(&mut self, now: Instant) {
        if !self.user_settings.inlay_hints {
            // A settle retry left pending would be a past due time at
            // every wake: the loop would spin.
            self.inlay_due = None;
            if self.active_file().inlays.iter().any(|h| h.color.is_none()) {
                // Colour swatches are not inlay hints; they stay.
                self.active_file_mut().inlays.retain(|h| h.color.is_some());
                self.inlay_requested = None;
                self.request_redraw();
            }
            return;
        }
        if self.active_server_with("textDocument/inlayHint").is_none() {
            // A pending refresh has nobody to ask (the server stopped):
            // left set, its past due time would wake the loop non-stop.
            self.inlay_due = None;
            return;
        }
        const MARGIN: u32 = 80;
        let (cursor_line, version, top, rows, total) = {
            let f = self.active_file();
            let buf = &f.editor.buffer;
            let line = buf.offset_to_line_col(buf.selections.primary().head).0 as u32;
            (line, buf.version(), f.editor.viewport.top_line, f.editor.viewport.height_rows, buf.line_count() as u32)
        };
        // An edit: move the hints we have, and plan a refresh.
        if self.active_file().inlay_version != version {
            self.active_file_mut().shift_inlays_after_edit(cursor_line);
        }
        let uri = self.active_file().uri.clone();
        if matches!(&self.inlay_requested, Some((u, ..)) if *u != uri) {
            self.inlay_retries = 0;
        }
        let covered = matches!(&self.inlay_requested, Some((u, v, a, b)) if *u == uri && *v == version && top >= *a && (top + rows).min(total) <= *b);
        // A refresh is wanted soon; a far-off "settle" retry that is
        // already pending must not hold it back (after an edit away from
        // the caret the hints would sit at their old columns for seconds).
        // The settle retry itself (nothing changed since it was planned)
        // keeps its time: it is spaced out on purpose.
        let soon = now + Duration::from_millis(280);
        let settling = self.inlay_due.is_some() && self.inlay_settle_at == Some((version, top));
        if !covered && !settling && self.inlay_due.is_none_or(|due| due > soon) {
            self.inlay_due = Some(soon);
        }
        if !covered && matches!(self.inlay_due, Some(due) if now >= due) {
            self.inlay_due = None;
            self.inlay_settle_at = None;
            let start = top.saturating_sub(MARGIN);
            let end = (top + rows + MARGIN).min(total.max(1));
            // Where the range stops: the start of line `end`, or the end of
            // the last line when that is past the document.
            let end_pos = if end < total {
                (end, 0)
            } else {
                let last = total.saturating_sub(1);
                let len = self.active_file().editor.buffer.line(last as usize).map(|l| l.trim_end_matches(['\n', '\r']).encode_utf16().count()).unwrap_or(0);
                (last, len as u32)
            };
            if let Some(lsp) = self.active_server_with("textDocument/inlayHint") {
                lsp.request_inlay_hints(self.proxy.clone(), uri.clone(), version, start, end, end_pos);
            }
            self.inlay_requested = Some((uri, version, start, end));
        }
    }

    /// Run `cargo <sub>` for the package the active file belongs to, in the
    /// integrated terminal (so output, colours and Ctrl+C all just work).
    /// Modified files are saved first, as every build button does.
    fn run_cargo(&mut self, sub: &str) {
        if self.run_after_save(debug_ui::AfterSave::Cargo(sub.to_string())) {
            return;
        }
        // Nearest manifest at or above the active file, inside the workspace.
        let start = self.active_file().path.parent().map(Path::to_path_buf).unwrap_or_else(|| self.workspace_root.clone());
        let mut manifest = None;
        for dir in start.ancestors() {
            if dir.join("Cargo.toml").is_file() {
                manifest = Some(dir.join("Cargo.toml"));
                break;
            }
            if dir == self.workspace_root {
                break;
            }
        }
        let manifest = manifest.or_else(|| Some(self.workspace_root.join("Cargo.toml")).filter(|m| m.is_file()));
        let Some(manifest) = manifest else {
            self.toast(ToastKind::Error, "No Cargo.toml found for this file");
            return;
        };
        self.save_all();
        let mut line = format!("cargo {sub}");
        // In a workspace, target the member the file lives in.
        let is_root = manifest.parent() == Some(self.workspace_root.as_path());
        if !is_root {
            if let Some(name) = cargo_package_name(&manifest) {
                line.push_str(" -p ");
                line.push_str(&name);
            }
        }
        self.run_in_terminal(&format!("cargo {sub}"), &line);
    }

    fn open_palette(&mut self, mode: PaletteMode) {
        let mut p = CommandPalette::new(mode, &self.workspace_files, &self.recent_files);
        p.root = self.workspace_root.clone();
        p.ext_commands = self.host_palette_commands();
        if mode == PaletteMode::Commands && !p.ext_commands.is_empty() {
            p.refilter(&self.workspace_files, &self.recent_files);
        }
        self.palette = Some(p);
        self.dismiss_overlays_keep_palette();
        self.request_redraw();
    }

    fn palette_refilter(&mut self) {
        let Some(mut p) = self.palette.take() else { return };
        // Mode prefixes typed into the file finder, VS Code style.
        if p.mode == PaletteMode::Files {
            if let Some(rest) = p.query.strip_prefix('>') {
                p.mode = PaletteMode::Commands;
                p.query = rest.to_string();
            } else if let Some(rest) = p.query.strip_prefix(':') {
                p.mode = PaletteMode::Line;
                p.query = rest.to_string();
            }
        }
        p.refilter(&self.workspace_files, &self.recent_files);
        self.palette = Some(p);
    }

    /// Open the palette listing local branches (status-bar branch click,
    /// `Git: Switch Branch…`). Typing a new name offers to create it.
    fn open_branch_picker(&mut self) {
        if self.git.is_none() {
            self.toast(ToastKind::Info, "Not a git repository");
            return;
        }
        match git::list_branches(&self.workspace_root) {
            Ok((items, current)) => {
                let mut p = CommandPalette::new(PaletteMode::Branches, &[], &[]);
                p.items = items;
                p.current_item = current;
                p.refilter(&[], &[]);
                self.dismiss_overlays();
                self.palette = Some(p);
                self.request_redraw();
            }
            Err(e) => self.toast(ToastKind::Error, format!("Could not list branches: {}", e.message())),
        }
    }

    /// Show a pick list: `items` with optional `details`; `current` is
    /// tagged and preselected.
    fn open_pick(&mut self, kind: PickKind, placeholder: &str, items: Vec<String>, details: Vec<String>, current: Option<String>) {
        let mut p = CommandPalette::new(PaletteMode::Pick, &[], &[]);
        p.pick = Some(kind);
        p.items = items;
        p.details = details;
        p.placeholder = placeholder.to_string();
        p.current_item = current;
        p.refilter(&[], &[]);
        if let Some(cur) = p.current_item.as_ref() {
            if let Some(pos) = p.matches.iter().position(|&i| p.items.get(i) == Some(cur)) {
                p.selected = pos;
            }
        }
        // A colour theme being previewed in the list this one replaces
        // goes back to the saved theme.
        if self.palette.as_ref().is_some_and(|old| old.pick == Some(PickKind::Theme)) {
            if let Some(r) = self.renderer.as_mut() {
                r.apply_settings(&self.user_settings);
            }
        }
        self.dismiss_overlays();
        self.palette = Some(p);
        self.request_redraw();
    }

    /// Enter on a pick-list row.
    fn pick_accept(&mut self, kind: PickKind, _idx: usize, item: String) {
        match kind {
            PickKind::Stash(3) => {
                // Show: its changes in a diff tab (`diff_tab.rs`).
                if let Some(name) = item.split_whitespace().next() {
                    self.diff_open_stash(name);
                }
            }
            PickKind::Stash(op) => {
                if let Some(name) = item.split_whitespace().next() {
                    self.git_job(GitJob::StashOp { op, name: name.trim_end_matches(':').to_string() });
                }
            }
            PickKind::Commit => {
                if let Some(hash) = item.split_whitespace().next() {
                    self.git_job(GitJob::Show { hash: hash.to_string() });
                }
            }
            PickKind::ImageZoom => self.image_zoom_pick(&item),
            PickKind::HostAsk => self.host_pick_accept(_idx),
            PickKind::RunArgs(_) => {}
            PickKind::GitBranch(op) => self.git_branch_pick(op, &item),
            PickKind::Location => self.location_pick_accept(_idx),
            PickKind::Language => self.language_pick_accept(_idx),
            PickKind::Theme => self.theme_pick(&item),
            PickKind::IconTheme => {
                if let Some(key) = self.pick_icon_themes.get(_idx).cloned() {
                    self.set_icon_theme(&key);
                }
            }
            PickKind::ReopenEncoding => {
                let Some(enc) = encoding::parse_choice(&item) else { return };
                if self.active_file().untitled {
                    return;
                }
                if self.active_file().editor.buffer.is_modified() {
                    self.toast(ToastKind::Error, "Save or revert your changes before reopening with another encoding.");
                    return;
                }
                self.active_file_mut().encoding = enc;
                self.reload_active_file();
            }
            PickKind::SaveEncoding => {
                let Some(enc) = encoding::parse_choice(&item) else { return };
                self.active_file_mut().encoding = enc;
                self.save_active_file();
            }
            PickKind::EndOfLine | PickKind::Indentation | PickKind::TabSize(_) => self.text_pick_accept(kind, &item),
            PickKind::RunTask => {
                if let Some(t) = self.pick_tasks.get(_idx).cloned() {
                    self.run_task(t);
                }
            }
            PickKind::DebugTarget => {
                let n = self.dbg.pick_configs.len();
                if let Some(name) = self.dbg.pick_configs.get(_idx).cloned() {
                    self.dbg_start_config(&name);
                } else if let Some(t) = self.pick_debug.get(_idx - n).cloned() {
                    self.dbg_note_target_pick();
                    self.start_debug_target(t);
                }
            }
            PickKind::Debug(which) => self.dbg_picked(which, _idx),
            PickKind::Coverage => self.tests_coverage_picked(_idx),
            PickKind::FlutterDevice => {
                if let Some(d) = self.pick_devices.get(_idx).cloned() {
                    self.flutter_device_id = Some(d.id.clone());
                    // A launch was waiting on this choice.
                    if let Some(DebugTarget::Dart { program, cwd, flutter, test, .. }) = self.pending_flutter.take() {
                        self.start_debug_target(DebugTarget::Dart { program, cwd, flutter, test, device: Some(d) });
                    } else {
                        self.toast(ToastKind::Info, format!("Flutter device: {}", d.name));
                    }
                }
            }
        }
    }

    /// Run a task in its own terminal tab (saving first, like VS Code).
    fn run_task(&mut self, task: tasks::Task) {
        if self.run_after_save(debug_ui::AfterSave::Task(task.clone())) {
            return;
        }
        self.save_all();
        // `${file}`, `${lineNumber}`… from the editor (`tasks_ui.rs`).
        let task = self.task_expand(task);
        self.task_note_run(&task);
        let line = task.line(&self.workspace_root);
        let term = self.task_terminal_label(&task);
        self.run_in_terminal(&term, &line);
        self.timeline_task(&term, &line);
        self.last_task = Some(task);
    }

    fn active_path(&self) -> Option<PathBuf> {
        let f = self.active_file();
        (!f.untitled).then(|| f.path.clone())
    }

    /// ⌘R: run the active file.
    fn run_active(&mut self) {
        let root = self.workspace_root.clone();
        // With the arguments last given for this file (Run with Arguments…).
        let task = self.active_path().and_then(|p| tasks::run_file(&root, &p).map(|t| self.with_run_args(&p, t)));
        match task {
            Some(t) => self.run_task(t),
            None => self.open_task_picker(),
        }
    }

    /// ⇧⌘R: run the project's tests.
    fn run_tests(&mut self) {
        let root = self.workspace_root.clone();
        let file = self.active_path();
        match tasks::test_task(&root, file.as_deref()) {
            Some(t) => self.run_task(t),
            None => self.toast(ToastKind::Info, "No test runner found for this project"),
        }
    }

    fn open_task_picker(&mut self) {
        let root = self.workspace_root.clone();
        let file = self.active_path();
        // Recently run first, one-shot commands among them (`tasks_ui.rs`).
        let tasks = self.tasks_ordered(tasks::detect(&root, file.as_deref()));
        let items: Vec<String> = tasks.iter().map(|t| t.label.clone()).collect();
        let details: Vec<String> = tasks
            .iter()
            .map(|t| {
                let rel = t.cwd.strip_prefix(&root).ok().map(|p| p.to_string_lossy().to_string()).filter(|s| !s.is_empty());
                match rel {
                    Some(r) => format!("{} · {r}", t.source),
                    None => t.source.to_string(),
                }
            })
            .collect();
        let current = self.last_task.as_ref().map(|t| t.label.clone());
        self.pick_tasks = tasks;
        self.open_pick(PickKind::RunTask, "Run a task… (or type any command: Enter runs it when nothing matches, ⌥Enter always)", items, details, current);
    }

    fn open_encoding_picker(&mut self, kind: PickKind) {
        let current = self.active_file().encoding;
        let items: Vec<String> = encoding::CHOICES.iter().map(|s| s.to_string()).collect();
        let details: Vec<String> = items
            .iter()
            .map(|c| encoding::parse_choice(c).map(|e| e.label()).filter(|l| l != c).unwrap_or_default())
            .collect();
        let cur = items.iter().find(|c| encoding::parse_choice(c) == Some(current)).cloned();
        let prompt = if kind == PickKind::ReopenEncoding { "Reopen the file with encoding…" } else { "Save the file with encoding…" };
        self.open_pick(kind, prompt, items, details, cur);
    }

    /// After a branch switch, files on disk changed under the open buffers:
    /// reload every unmodified buffer whose file content differs.
    fn reload_clean_buffers(&mut self) {
        for i in 0..self.files.len() {
            let f = &self.files[i];
            if f.untitled || f.is_view() || f.editor.buffer.is_modified() {
                continue;
            }
            let Ok((disk, _)) = encoding::read_text_file(&f.path, Some(f.encoding)) else { continue };
            if f.editor.buffer.matches_disk(&disk) {
                continue;
            }
            let f = &mut self.files[i];
            // Carets and selections stay on their text: a change above them
            // (Claude's edit at the top of the file) moves them with it
            // instead of leaving them at the same offset, lines away.
            let old = f.editor.buffer.rope().clone();
            let sels: Vec<ide_buffer::selection::Selection> = f.editor.buffer.selections.all().to_vec();
            f.editor.buffer.reload_from_disk(&disk);
            let len = f.editor.buffer.len_chars();
            let moved = ide_buffer::rope::diff_chars(&old, f.editor.buffer.rope());
            let shift = |o: usize| -> usize {
                let o = match moved {
                    Some((_, old_end, new_end)) if o >= old_end => o + new_end - old_end,
                    Some((pre, _, new_end)) if o > pre => pre + (o - pre).min(new_end - pre),
                    _ => o,
                };
                o.min(len)
            };
            f.editor.buffer.selections.set_all(sels.into_iter().map(|s| ide_buffer::selection::Selection::new(shift(s.anchor), shift(s.head))).collect());
            let path = f.path.clone();
            self.agent_review_reloaded(&path);
        }
        self.sync_lsp_after_edit();
        self.refresh_git_diff();
    }

    /// Enter in the palette.
    fn palette_accept(&mut self) {
        let Some(p) = self.palette.take() else { return };
        self.request_redraw();
        match p.mode {
            PaletteMode::Files => {
                let (_, loc) = CommandPalette::line_suffix(&p.query);
                let path = p.matches.get(p.selected).and_then(|&i| self.workspace_files.get(i).cloned());
                if let Some(path) = path {
                    self.record_nav();
                    if loc.is_none() {
                        self.open_file_bg(path);
                    } else {
                        self.open_file(path);
                    }
                    if let Some((line, col)) = loc {
                        self.goto_line_col(line.saturating_sub(1), col.unwrap_or(1).saturating_sub(1));
                    }
                } else if loc.is_some() && p.matches.is_empty() {
                    // `:12` typed with no file part → go to line in this file.
                    if let Some((line, col)) = loc {
                        self.record_nav();
                        self.goto_line_col(line.saturating_sub(1), col.unwrap_or(1).saturating_sub(1));
                    }
                }
            }
            PaletteMode::Commands => match p.matches.get(p.selected).copied() {
                Some(i) if i >= PALETTE_EXT && i != PALETTE_CREATE => {
                    if let Some(c) = p.ext_commands.get(i - PALETTE_EXT) {
                        let id = c.id.clone();
                        self.host_run_command(&id, serde_json::json!([]));
                    }
                }
                Some(i) => {
                    if let Some(cmd) = p.commands.get(i).copied() {
                        self.run_command(cmd);
                    }
                }
                None => {}
            },
            PaletteMode::Branches => {
                let Some(g) = self.git.as_ref() else { return };
                match p.matches.get(p.selected).copied() {
                    Some(PALETTE_CREATE) => g.create_branch(p.query.trim().to_string()),
                    Some(i) => {
                        if let Some(b) = p.items.get(i) {
                            if Some(b) != p.current_item.as_ref() {
                                g.checkout(b.clone());
                            }
                        }
                    }
                    None => {}
                }
            }
            // A number typed into the zoom list is the percentage wanted,
            // not a search for a row that happens to contain those digits.
            PaletteMode::Pick if p.pick == Some(PickKind::ImageZoom) && p.query.trim().trim_end_matches('%').trim().parse::<f32>().is_ok_and(|n| n > 0.0) => {
                let typed = p.query.clone();
                self.image_zoom_pick(&typed);
            }
            // Run with Arguments…: Enter runs the file with what was typed.
            PaletteMode::Pick if matches!(p.pick, Some(PickKind::RunArgs(_))) => {
                let (profile, typed) = (p.pick == Some(PickKind::RunArgs(true)), p.query.clone());
                self.run_args_accept(profile, &typed);
            }
            // Run Task…: a command nothing matches (or ⌥Enter) runs as a
            // one-shot task.
            PaletteMode::Pick if p.pick == Some(PickKind::RunTask) && !p.query.trim().is_empty() && (p.matches.is_empty() || self.modifiers.alt_key()) => {
                let typed = p.query.clone();
                self.run_oneshot(&typed);
            }
            // Rename Branch…: Enter renames to what was typed.
            PaletteMode::Pick if p.pick == Some(PickKind::GitBranch(1)) => {
                let typed = p.query.clone();
                self.git_branch_pick(1, &typed);
            }
            // An extension's input box: Enter returns the text typed.
            PaletteMode::Pick if p.pick == Some(PickKind::HostAsk) && self.host_asking_input() => {
                let typed = p.query.clone();
                self.host_input_accept(&typed);
            }
            PaletteMode::Pick => {
                if let (Some(kind), Some(&i)) = (p.pick, p.matches.get(p.selected)) {
                    if let Some(item) = p.items.get(i).cloned() {
                        self.pick_accept(kind, i, item);
                    }
                } else if p.pick == Some(PickKind::ImageZoom) {
                    // Not in the list: a percentage typed by hand.
                    let typed = p.query.clone();
                    self.image_zoom_pick(&typed);
                }
            }
            PaletteMode::Line => {
                let mut it = p.query.split([':', ',']).map(|s| s.trim().parse::<u32>().ok());
                let line = it.next().flatten();
                let col = it.next().flatten();
                if let Some(line) = line {
                    self.record_nav();
                    self.goto_line_col(line.saturating_sub(1), col.unwrap_or(1).saturating_sub(1));
                    let f = self.active_file_mut();
                    f.editor.scroll_cursor(ide_editor::editor::ScrollTo::Center);
                }
            }
        }
    }

    fn close_palette(&mut self) {
        // A theme being previewed gives way to the saved one.
        if self.palette.as_ref().is_some_and(|p| p.pick == Some(PickKind::Theme)) {
            if let Some(r) = self.renderer.as_mut() {
                r.apply_settings(&self.user_settings);
            }
        }
        self.palette = None;
        self.request_redraw();
    }

    fn dismiss_overlays_keep_palette(&mut self) {
        self.hover = None;
        self.completion = None;
    }

    /// Translate a key event into PTY-input bytes and send them to the
    /// shell. Returns true if anything was sent.
    fn handle_terminal_key(&mut self, ev: &KeyInput) -> bool {
        if ev.state != ElementState::Pressed {
            return false;
        }
        let Some(term) = self.term() else {
            return false;
        };
        match terminal_key_bytes(ev, self.modifiers, term.app_cursor()) {
            Some(bytes) => {
                // Typing replaces whatever was selected for copying.
                term.clear_selection();
                term.write_input(&bytes);
                true
            }
            None => false,
        }
    }

    /// Handle a key while the command palette is the active focus. Returns
    /// `true` if the event was consumed.
    fn handle_palette_key(&mut self, ev: &KeyInput) -> bool {
        if ev.state != ElementState::Pressed {
            return false;
        }
        if let Key::Named(named) = &ev.logical_key {
            match named {
                // The list takes ↑/↓ and Tab; the query field gets the rest.
                NamedKey::ArrowDown | NamedKey::ArrowUp | NamedKey::Tab if !self.modifiers.super_key() => {
                    if let Some(p) = &mut self.palette {
                        if !p.matches.is_empty() {
                            let n = p.matches.len();
                            let up = *named == NamedKey::ArrowUp || (*named == NamedKey::Tab && self.modifiers.shift_key());
                            p.selected = if up { (p.selected + n - 1) % n } else { (p.selected + 1) % n };
                        }
                    }
                    self.theme_preview();
                    self.request_redraw();
                    return true;
                }
                NamedKey::Backspace => {
                    // Backspace on an empty `>`/`:` query returns to files.
                    if let Some(p) = &mut self.palette {
                        if p.query.is_empty() && !matches!(p.mode, PaletteMode::Files | PaletteMode::Branches | PaletteMode::Pick) {
                            p.mode = PaletteMode::Files;
                            self.palette_refilter();
                            self.request_redraw();
                            return true;
                        }
                    }
                }
                _ => {}
            }
        }
        // Cmd+P again while open: cycle selection (Zed/VS Code habit);
        // Cmd+Shift+P switches to commands.
        if let Some(cmd) = commands::lookup(ev, self.modifiers) {
            let mode = match cmd {
                commands::Command::FileFinder => Some(PaletteMode::Files),
                commands::Command::CommandPalette => Some(PaletteMode::Commands),
                commands::Command::GoToLine => Some(PaletteMode::Line),
                _ => None,
            };
            if let (Some(mode), Some(p)) = (mode, self.palette.as_mut()) {
                if mode == PaletteMode::Files && p.mode == PaletteMode::Files && !p.matches.is_empty() {
                    p.selected = (p.selected + 1) % p.matches.len();
                    self.request_redraw();
                    return true;
                }
                p.mode = mode;
                p.query.clear();
                self.palette_refilter();
                self.request_redraw();
                return true;
            }
        }
        let Some(p) = self.palette.as_mut() else { return true };
        match p.field.key(&mut p.query, ev, self.modifiers, false) {
            FieldEvent::Cancel => self.close_palette(),
            FieldEvent::Submit => self.palette_accept(),
            FieldEvent::Edited => {
                self.palette_refilter();
                self.theme_preview();
            }
            // The palette is modal: other shortcuts wait until it closes.
            FieldEvent::Moved | FieldEvent::Ignored => {}
        }
        self.request_redraw();
        true
    }

    /// Show the Search view and focus its input. A single-line selection in
    /// the editor seeds the query.
    fn open_search(&mut self) {
        // Find in Files is text search (Structural Search has its own command).
        self.search.ssr.active = false;
        if let Some(sel) = self.active_file().editor.selected_text() {
            if !sel.contains('\n') && !sel.is_empty() {
                self.search.query = sel;
            }
        }
        self.search.query_field.select_all(&self.search.query);
        self.sidebar_view = SidebarView::Search;
        self.search_focused = true;
        self.git_panel.focused = false;
        self.run_search();
        self.request_redraw();
    }

    /// Switch the sidebar view (activity bar click). Re-clicking the active
    /// view is a no-op rather than a toggle so the panel can't vanish.
    fn set_sidebar_view(&mut self, view: SidebarView) {
        self.sidebar_view = view;
        if view != SidebarView::Extensions {
            self.ext.focused = false;
        }
        self.search_focused = view == SidebarView::Search && self.search.query.is_empty();
        if view != SidebarView::SourceControl {
            self.git_panel.focused = false;
        }
        if view == SidebarView::SourceControl {
            if let Some(g) = self.git.as_ref() {
                g.refresh();
            }
        }
        self.request_redraw();
    }

    /// Ask the language server to format the active document. Edits arrive
    /// asynchronously as `UserEvent::FormattingResult`.
    fn format_document(&mut self) {
        let uri = self.active_file().uri.clone();
        // Prettier / Ruff / Black where the project uses them (unless an
        // extension's formatter, Prettier's own, was installed for this).
        if let Some(path) = self.active_path().filter(|_| !self.host_formats_active()) {
            let f = format::pick(&self.workspace_root, &path, self.user_settings.lsp_auto_install);
            if f != format::Formatter::Lsp {
                if f == format::Formatter::InstallRuff {
                    self.toast(ToastKind::Info, "Installing Ruff to format Python…");
                }
                let text = self.active_file().editor.buffer.text();
                let version = self.active_file().editor.buffer.version();
                self.formatting.insert(uri.clone(), version);
                let (root, proxy) = (self.workspace_root.clone(), self.proxy.clone());
                std::thread::spawn(move || {
                    let result = format::run(&f, &root, &path, &text);
                    let _ = proxy.send_event(UserEvent::ExternalFormatted { uri, version, result });
                });
                return;
            }
        }
        let ind = self.active_file().editor.indent;
        let (tab_size, insert_spaces) = (ind.size, !ind.hard_tabs);
        let version = self.active_file().editor.buffer.version();
        if let (Some(lsp), Some(proxy)) = (self.formatting_server(), Some(self.proxy.clone())) {
            lsp.request_formatting(proxy, uri, tab_size, insert_spaces, version);
        } else {
            tracing::info!("format: no language server for this file");
            if self.save_after_format.as_deref() == Some(uri.as_str()) {
                self.save_after_format = None;
                self.write_active_file();
            } else {
                self.toast(ToastKind::Info, "No formatter for this file");
            }
        }
    }

    /// Whether Format Document can do anything for the active file.
    fn can_format(&self) -> bool {
        self.active_server_with("textDocument/formatting").is_some()
            || self.active_path().is_some_and(|p| format::pick(&self.workspace_root, &p, self.user_settings.lsp_auto_install) != format::Formatter::Lsp)
    }

    /// Apply a set of LSP text edits to the buffer of `file_uri`.
    ///
    /// Edits are applied last-position-first: LSP ranges all refer to the
    /// document's *original* coordinates, so mutating from the end backwards
    /// keeps every remaining range valid.
    fn apply_text_edits(&mut self, file_uri: &str, edits: &[lsp::TextEdit]) {
        if edits.is_empty() {
            return;
        }
        let Some(idx) = self.files.iter().position(|f| f.uri == file_uri) else {
            return;
        };
        let buf = &mut self.files[idx].editor.buffer;

        // Resolve every range to char offsets against the unmodified buffer
        // (LSP columns are UTF-16 code units).
        let col = |buf: &ide_buffer::Buffer, line: u32, c: u32| -> usize {
            let text = buf.line(line as usize).unwrap_or_default();
            lsp::utf16_to_char_col(&text, c) as usize
        };
        let mut resolved: Vec<(usize, usize, &str, usize)> = edits
            .iter()
            .enumerate()
            .filter_map(|(i, e)| {
                let start = buf.line_col_to_offset(e.start_line as usize, col(buf, e.start_line, e.start_col))?;
                let end = buf.line_col_to_offset(e.end_line as usize, col(buf, e.end_line, e.end_col))?;
                (start <= end).then_some((start, end, e.new_text.as_str(), i))
            })
            .collect();
        if resolved.len() != edits.len() {
            tracing::warn!(
                "format: {} of {} edits had out-of-range positions and were skipped",
                edits.len() - resolved.len(),
                edits.len()
            );
        }
        // Last first; edits starting at the same place (an insert, then a
        // delete of the old line: TypeScript's "Move to a new file") go in
        // reverse order too, so the delete doesn't eat the inserted text.
        resolved.sort_by(|a, b| b.0.cmp(&a.0).then(b.3.cmp(&a.3)));
        for (start, end, text, _) in resolved {
            // The buffer holds `\n`; a server that read a CRLF file from
            // disk may answer with `\r\n`.
            buf.replace(start, end, &ide_buffer::normalize_line_endings(text));
        }

        // The cursor may now sit past the end of a shortened document.
        let len = buf.len_chars();
        let cursor = buf.selections.primary().head.min(len);
        self.files[idx].editor.move_cursor_to(cursor);
        // `sync_lsp_after_edit` works on the active buffer, so only push the
        // didChange when the edited file is the one on screen.
        if idx == self.active_idx {
            self.sync_lsp_after_edit();
        }
        self.request_redraw();
    }

    /// Open the Go to Symbol overlay and request the outline.
    fn open_symbols(&mut self) {
        // On the outline: tree-sitter's symbols at once, the server's when
        // it answers (`outline_ui.rs`).
        self.outline_open_picker();
    }

    fn close_symbols(&mut self) {
        // A previewed symbol: the editor goes back (Esc).
        self.outline_picker_closing();
        self.symbols = None;
        self.request_redraw();
    }

    /// Jump to the selected symbol and dismiss the overlay.
    fn accept_symbol(&mut self) {
        if self.symbols.as_ref().is_some_and(|s| s.workspace) {
            self.ws_symbol_accept();
            return;
        }
        let target = self.symbols.as_ref().and_then(|sp| {
            let &i = sp.matches.get(sp.selected)?;
            sp.all.get(i).map(|s| (s.line, s.col))
        });
        self.outline_picker_accepting();
        if let Some((line, col)) = target {
            self.goto_line_col(line, col);
        }
        self.close_symbols();
    }

    /// Key handling for the Go to Symbol overlay. Returns true if consumed.
    fn handle_symbols_key(&mut self, ev: &KeyInput) -> bool {
        if self.symbols.is_none() || ev.state != ElementState::Pressed {
            return self.symbols.is_some();
        }
        if let Key::Named(named @ (NamedKey::ArrowDown | NamedKey::ArrowUp | NamedKey::Tab)) = &ev.logical_key {
            if let Some(sp) = &mut self.symbols {
                if !sp.matches.is_empty() {
                    let n = sp.matches.len();
                    sp.selected = if *named == NamedKey::ArrowUp { (sp.selected + n - 1) % n } else { (sp.selected + 1) % n };
                }
            }
            self.outline_picker_preview();
            self.request_redraw();
            return true;
        }
        let Some(sp) = self.symbols.as_mut() else { return true };
        match sp.field.key(&mut sp.query, ev, self.modifiers, false) {
            FieldEvent::Cancel => self.close_symbols(),
            FieldEvent::Submit => self.accept_symbol(),
            FieldEvent::Edited if sp.workspace => self.ws_symbols_edited(),
            FieldEvent::Edited => {
                sp.refilter();
                self.outline_picker_preview();
            }
            FieldEvent::Moved | FieldEvent::Ignored => {}
        }
        self.request_redraw();
        true
    }

    /// Open the inline rename box over the word at the cursor.
    fn open_rename_box(&mut self) {
        if self.active_server_with("textDocument/rename").is_none() {
            self.toast(ToastKind::Info, "Rename needs a language server");
            return;
        }
        let f = self.active_file();
        let off = f.editor.buffer.selections.primary().head;
        let (ws, we) = word_bounds(&f.editor.buffer, off);
        let word: String = f
            .editor
            .buffer
            .text()
            .chars()
            .skip(ws)
            .take(we - ws)
            .collect();
        let (line, col) = f.editor.buffer.offset_to_line_col(ws);
        self.dismiss_overlays();
        // The current name starts out selected: type to replace it, or
        // arrow in to tweak it.
        let mut field = FieldState::default();
        field.select_all(&word);
        self.rename_box = Some(RenameBox {
            line: line as u32,
            col: col as u32,
            text: word,
            field,
        });
        // The server says what can be renamed (`prepareRename`, `lsp_ui.rs`).
        self.prepare_rename_check();
        self.request_redraw();
    }

    fn handle_rename_key(&mut self, ev: &KeyInput) -> bool {
        if ev.state != ElementState::Pressed {
            return true;
        }
        let Some(rb) = self.rename_box.as_mut() else { return true };
        match rb.field.key(&mut rb.text, ev, self.modifiers, false) {
            FieldEvent::Cancel => self.rename_box = None,
            FieldEvent::Submit => {
                let rb = self.rename_box.take();
                if let (Some(rb), Some(lsp)) = (rb, self.active_server_with("textDocument/rename")) {
                    let new_name = rb.text.trim().to_string();
                    if !new_name.is_empty() {
                        let uri = self.active_file().uri.clone();
                        let text = self.active_file().editor.buffer.line(rb.line as usize).unwrap_or_default();
                        lsp.request_rename(self.proxy.clone(), uri, rb.line, lsp::char_to_utf16_col(&text, rb.col as usize), new_name);
                    }
                }
            }
            FieldEvent::Edited => {
                // Identifiers have no whitespace (a paste may bring some).
                if rb.text.contains(char::is_whitespace) {
                    rb.text.retain(|c| !c.is_whitespace());
                    rb.field.to_end(&rb.text);
                }
            }
            // Rename is modal: nothing else gets the key.
            FieldEvent::Moved | FieldEvent::Ignored => {}
        }
        self.request_redraw();
        true
    }

    /// Ask for code actions at the cursor and show the menu.
    fn open_code_actions(&mut self) {
        if self.active_server_with("textDocument/codeAction").is_none() {
            self.toast(ToastKind::Info, "Code actions need a language server");
            return;
        }
        let (line, col) = self.cursor_lsp();
        let uri = self.active_file().uri.clone();
        self.dismiss_overlays();
        self.code_actions = Some(CodeActionMenu {
            anchor_line: line,
            anchor_col: col,
            actions: Vec::new(),
            selected: 0,
            loading: true,
        });
        // Each server gets back its own diagnostics on the cursor line,
        // exactly as it sent them: quick fixes are keyed off them.
        for lsp in self.active_servers().into_iter().filter(|b| b.supports("textDocument/codeAction")) {
            let diags: Vec<serde_json::Value> = self
                .active_file()
                .diagnostics
                .iter()
                .filter(|d| d.server == lsp.key() && d.start_line <= line && line <= d.end_line)
                .map(|d| (*d.raw).clone())
                .collect();
            lsp.request_code_actions(self.proxy.clone(), uri.clone(), line, col, serde_json::Value::Array(diags));
        }
        self.request_redraw();
    }

    fn handle_code_actions_key(&mut self, ev: &KeyInput) -> bool {
        if ev.state != ElementState::Pressed {
            return true;
        }
        match &ev.logical_key {
            Key::Named(NamedKey::Escape) => {
                self.code_actions = None;
            }
            Key::Named(NamedKey::ArrowDown) => {
                if let Some(m) = &mut self.code_actions {
                    if !m.actions.is_empty() {
                        m.selected = (m.selected + 1) % m.actions.len();
                    }
                }
            }
            Key::Named(NamedKey::ArrowUp) => {
                if let Some(m) = &mut self.code_actions {
                    if !m.actions.is_empty() {
                        m.selected = if m.selected == 0 {
                            m.actions.len() - 1
                        } else {
                            m.selected - 1
                        };
                    }
                }
            }
            Key::Named(NamedKey::Enter) => {
                self.apply_selected_code_action();
            }
            _ => {
                // Any other key dismisses, like the completion popup.
                self.code_actions = None;
                return false;
            }
        }
        self.request_redraw();
        true
    }

    fn apply_selected_code_action(&mut self) {
        let Some(m) = self.code_actions.take() else { return };
        let Some(action) = m.actions.get(m.selected).cloned() else { return };
        self.apply_code_action(action);
    }

    /// Carry out a code action: its edit, then its command (run on the
    /// server that offered it, which may send more edits back). An action
    /// that came without either is resolved first.
    fn apply_code_action(&mut self, action: lsp::CodeAction) {
        if let Some(reason) = &action.disabled {
            self.toast(ToastKind::Info, reason.clone());
            return;
        }
        let Some(lsp) = self.lsps.get(action.server) else {
            if !action.edits.is_empty() {
                self.apply_workspace_edits(&action.edits, &action.title);
            }
            return;
        };
        if action.edits.is_empty() && action.command.is_none() {
            if action.raw.get("data").is_some() && lsp.supports("codeAction/resolve") {
                lsp.resolve_code_action(self.proxy.clone(), action.raw.clone());
            } else {
                self.toast(ToastKind::Info, "Nothing to change");
            }
            return;
        }
        let command = action.command.clone();
        if !action.edits.is_empty() {
            let label = action.title.clone();
            self.apply_workspace_edits(&action.edits, &label);
            self.sync_lsp_after_edit();
        }
        if let Some((cmd, args)) = command {
            if let Some(lsp) = self.lsps.get(action.server) {
                lsp.execute_command(self.proxy.clone(), cmd, args);
            }
        }
        self.request_redraw();
    }

    /// Apply edits across documents. Open buffers are edited in place; other
    /// files are edited on disk (parsed into a scratch buffer so the same
    /// position math applies).
    fn apply_workspace_edits(&mut self, edits: &lsp::WorkspaceEdits, label: &str) {
        let mut files_touched = 0usize;
        for (uri, list) in edits {
            if list.is_empty() {
                continue;
            }
            files_touched += 1;
            if self.files.iter().any(|f| &f.uri == uri) {
                self.apply_text_edits(uri, list);
                continue;
            }
            // Not open: round-trip through disk.
            let Some(path) = lsp::file_uri_to_path(uri) else {
                tracing::warn!("workspace edit: unsupported uri {uri}");
                continue;
            };
            let Ok(text) = std::fs::read_to_string(&path) else {
                tracing::warn!("workspace edit: cannot read {}", path.display());
                continue;
            };
            // LSP columns are UTF-16 units: converted per line, as for
            // open buffers.
            let out = lsp_ui::apply_lsp_edits_to_text(&text, list);
            match std::fs::write(&path, &out) {
                Ok(()) => self.timeline_saved(&path, out.as_bytes()),
                Err(e) => tracing::warn!("workspace edit: cannot write {}: {e}", path.display()),
            }
        }
        if files_touched > 0 {
            self.toast(
                ToastKind::Success,
                format!("{label} ({files_touched} file{})", if files_touched == 1 { "" } else { "s" }),
            );
            if let Some(g) = self.git.as_ref() {
                g.refresh();
            }
        }
    }

    /// Show references in the Search view — it already knows how to list
    /// file/line hits and jump to them.
    fn show_references(&mut self, locations: Vec<lsp::Location>) {
        if locations.is_empty() {
            self.toast(ToastKind::Info, "No references found");
            return;
        }
        let mut hits = Vec::with_capacity(locations.len());
        let mut cache: std::collections::HashMap<PathBuf, Vec<String>> = Default::default();
        for loc in &locations {
            let Some(path) = lsp::file_uri_to_path(&loc.uri) else { continue };
            // Prefer the live buffer for open files; else read from disk once.
            let line_text = if let Some(f) = self.files.iter().find(|f| f.path == path) {
                f.editor.buffer.line(loc.line as usize).unwrap_or_default()
            } else {
                let lines = cache.entry(path.clone()).or_insert_with(|| {
                    std::fs::read_to_string(&path)
                        .map(|t| t.lines().map(str::to_string).collect())
                        .unwrap_or_default()
                });
                lines.get(loc.line as usize).cloned().unwrap_or_default()
            };
            hits.push(SearchHit {
                path,
                line: loc.line,
                col: loc.col,
                text: line_text.trim_end().to_string(),
            });
        }
        let n = hits.len();
        self.search_show_hits(hits);
        self.sidebar_view = SidebarView::Search;
        self.search_focused = false;
        self.toast(ToastKind::Info, format!("{n} reference{}", if n == 1 { "" } else { "s" }));
        self.request_redraw();
    }

    /// Ask for signature help when the cursor is inside a call.
    fn maybe_request_signature_help(&mut self, trigger: char) {
        if trigger != '(' && trigger != ',' {
            return;
        }
        // The server has to have the `(` before it can describe the call.
        self.sync_lsp_after_edit();
        let Some(lsp) = self.active_server_with("textDocument/signatureHelp") else { return };
        let (line, col) = self.cursor_lsp();
        let uri = self.active_file().uri.clone();
        lsp.request_signature_help(self.proxy.clone(), uri, line, col);
    }

    /// Apply the in-memory settings to the renderer and write them to disk.
    /// Click on a settings-page control: toggle (`dir == 0`) or step a
    /// number/choice. Applies side effects, then persists.
    fn apply_setting_action(&mut self, idx: usize, dir: i32) {
        let Some(def) = settings::SCHEMA.get(idx) else { return };
        if self.settings_set_by_project(def.id) {
            return;
        }
        let fonts = match def.control {
            settings::Control::Font(code) => self.renderer.as_mut().map(|r| r.font_options(code)).unwrap_or_default(),
            _ => Vec::new(),
        };
        let was_on = self.user_settings.is_on(def.id);
        if def.id == "theme" && dir != 0 {
            // The arrows walk the built-in themes and then the ones from
            // installed extensions.
            let mut all: Vec<String> = settings::THEMES.iter().map(|(id, _)| id.to_string()).collect();
            all.extend(self.ext_registry.themes().into_iter().map(|t| t.label));
            let cur = all.iter().position(|t| t.eq_ignore_ascii_case(&self.user_settings.theme)).unwrap_or(0) as i32;
            self.user_settings.theme = all[(cur + dir).rem_euclid(all.len() as i32) as usize].clone();
        } else if dir == 0 {
            self.user_settings.toggle(def.id);
        } else {
            self.user_settings.step(def, dir, &fonts);
        }
        match def.id {
            "vim_mode" => {
                // `set_vim_mode` flips the setting itself; undo our flip first.
                self.user_settings.vim_mode = was_on;
                self.set_vim_mode(!was_on);
            }
            "inline_blame" if self.user_settings.inline_blame => self.request_blame(),
            "live_values" => self.live_values_setting_changed(),
            "claude_review_in_editor" => self.agent_review_setting_changed(),
            id if id.starts_with("timeline_") => self.timeline_setting_changed(id),
            "sidebar_visible" => {
                self.user_settings.sidebar_visible = was_on;
                self.toggle_sidebar();
            }
            _ => {}
        }
        self.persist_settings();
    }

    fn persist_settings(&mut self) {
        // Extensions read some of these (tab size, format on save…), and
        // "run extension code" may just have been switched.
        if self.lsps.contains_key(exthost::KEY) != self.host_wanted() {
            self.host_extensions_changed();
        } else {
            self.host_settings_changed();
        }
        if let Some(r) = &mut self.renderer {
            r.apply_settings(&self.user_settings);
            // Font size changes the visible row/col count.
            if let Some(w) = &self.window {
                let sz = w.inner_size();
                let editor = &mut self.files[self.active_idx].editor;
                r.resize(sz.width, sz.height, editor);
            }
        }
        if let Err(e) = self.user_settings.save() {
            self.toast(ToastKind::Error, format!("Could not save settings: {e}"));
        }
        self.request_redraw();
    }

    /// Show a toast for a few seconds. Errors linger longer.
    fn toast(&mut self, kind: ToastKind, text: impl Into<String>) {
        let secs = if kind == ToastKind::Error { 6 } else { 3 };
        let text = text.into();
        // Test runs: error toasts in the log too (`qa/app` sweep).
        if kind == ToastKind::Error && background_launch() {
            eprintln!("TOAST error: {}", text.replace('\n', " ⏎ "));
        }
        let until = Instant::now() + std::time::Duration::from_secs(secs);
        // The same message again (a server repeating itself) refreshes the
        // toast already shown instead of stacking a copy.
        if let Some(t) = self.toasts.iter_mut().find(|t| t.text == text && t.kind == kind) {
            t.until = until;
            self.request_redraw();
            return;
        }
        self.toasts.push(Toast { text, kind, until, button: None });
        // Keep the stack short; the newest matter most.
        while self.toasts.len() > 4 {
            self.toasts.remove(0);
        }
        self.request_redraw();
    }

    /// Drop expired toasts. Returns true if any were removed.
    fn expire_toasts(&mut self) -> bool {
        let before = self.toasts.len();
        let now = Instant::now();
        self.toasts.retain(|t| t.until > now);
        before != self.toasts.len()
    }

    /// Stage or unstage everything / one path, then let the worker refresh.
    fn git_stage(&mut self, paths: Vec<PathBuf>) {
        if let Some(g) = self.git.as_ref() {
            g.stage(paths);
        }
    }
    fn git_unstage(&mut self, paths: Vec<PathBuf>) {
        if let Some(g) = self.git.as_ref() {
            g.unstage(paths);
        }
    }

    /// Commit with the panel's message (`git commit`: hooks, signing;
    /// see `git_ui.rs`).
    fn git_commit(&mut self) {
        self.git_commit_cli();
    }

    /// Keys for the commit message box. Enter commits (Shift+Enter inserts a
    /// newline); Esc drops focus.
    fn handle_git_panel_key(&mut self, ev: &KeyInput) -> bool {
        if ev.state != ElementState::Pressed {
            return false;
        }
        let g = &mut self.git_panel;
        match g.commit_field.key(&mut g.commit_msg, ev, self.modifiers, true) {
            FieldEvent::Submit => self.git_commit(),
            FieldEvent::Cancel => self.git_panel.focused = false,
            FieldEvent::Edited | FieldEvent::Moved => {}
            FieldEvent::Ignored => self.field_fallthrough(ev),
        }
        self.request_redraw();
        true
    }

    /// Drop keyboard focus from the search input (the view stays open).
    fn close_search(&mut self) {
        self.search_focused = false;
        self.request_redraw();
    }

    /// Keys for the Debug Console's expression field: Enter evaluates,
    /// ↑/↓ walk history, Esc gives the keyboard back to the editor.
    fn handle_debug_console_key(&mut self, ev: &KeyInput) -> bool {
        if ev.state != ElementState::Pressed {
            return false;
        }
        // Global shortcuts (F5, ⇧⌘Y, …) still work from the field.
        if let Some(cmd) = commands::lookup(ev, self.modifiers) {
            if cmd.allowed_while_typing() || matches!(cmd, commands::Command::ToggleDebugConsole | commands::Command::DebugRestart) {
                self.run_command(cmd);
                return true;
            }
        }
        if let Key::Named(named) = &ev.logical_key {
            match named {
                NamedKey::ArrowUp | NamedKey::ArrowDown if !self.modifiers.super_key() => {
                    self.debug_console.history_step(if *named == NamedKey::ArrowUp { -1 } else { 1 });
                    self.request_redraw();
                    return true;
                }
                NamedKey::PageUp | NamedKey::PageDown => {
                    let page = 10;
                    let c = &mut self.debug_console;
                    c.scroll = if *named == NamedKey::PageUp { (c.scroll + page).min(c.lines.len()) } else { c.scroll.saturating_sub(page) };
                    self.request_redraw();
                    return true;
                }
                _ => {}
            }
        }
        if self.modifiers.super_key() {
            if let Key::Character(ch) = &ev.logical_key {
                if ch.as_str() == "k" {
                    self.debug_console.clear();
                    self.request_redraw();
                    return true;
                }
            }
        }
        let c = &mut self.debug_console;
        match c.field.key(&mut c.input, ev, self.modifiers, false) {
            FieldEvent::Cancel => self.terminal_focused = false,
            FieldEvent::Submit => {
                let expr = std::mem::take(&mut self.debug_console.input);
                self.debug_console.field = Default::default();
                self.debug_console.hist_pos = None;
                self.debug_console.scroll = 0;
                if !expr.trim().is_empty() {
                    if self.debug_console.history.last() != Some(&expr) {
                        self.debug_console.history.push(expr.clone());
                    }
                    self.debug_console.push(dap::ConsoleKind::Input, &format!("{expr}\n"));
                    match (self.dap.as_ref(), self.debug.as_ref()) {
                        (Some(dap), Some(sess)) => {
                            let frame = sess.frame_id.or_else(|| sess.stack_frames.first().map(|f| f.id));
                            dap.evaluate(self.proxy.clone(), expr, frame);
                        }
                        _ => self.debug_console.push(dap::ConsoleKind::Err, "Nothing is being debugged (F5 starts a session)\n"),
                    }
                }
            }
            FieldEvent::Edited | FieldEvent::Moved | FieldEvent::Ignored => {}
        }
        self.request_redraw();
        true
    }

    /// Move the active editor's cursor to a (0-based) line/col and reveal it.
    fn goto_line_col(&mut self, line: u32, col: u32) {
        let f = self.active_file_mut();
        if let Some(off) = f
            .editor
            .buffer
            .line_col_to_offset(line as usize, col as usize)
        {
            f.editor.move_cursor_to(off);
            f.editor.reveal_cursor();
        }
    }

    /// Safe accessor — clamps `active_idx` if it's drifted past the file
    /// list (can happen during workspace swaps with concurrent async events).
    fn active_file(&self) -> &OpenFile {
        let idx = self.active_idx.min(self.files.len().saturating_sub(1));
        &self.files[idx]
    }
    fn active_file_mut(&mut self) -> &mut OpenFile {
        let idx = self.active_idx.min(self.files.len().saturating_sub(1));
        self.active_idx = idx;
        &mut self.files[idx]
    }

    /// The language server serving the active file, if one is running:
    /// its main server (for a Vue file, the TypeScript server, which answers
    /// for the script blocks).
    fn active_lsp(&self) -> Option<&LspBridge> {
        self.active_servers().into_iter().next()
    }

    /// The main running server for `path`'s language.
    fn lsp_for(&self, path: &Path) -> Option<&LspBridge> {
        self.servers_for(path).into_iter().next()
    }

    fn addon_prefs(&self) -> webdev::AddonPrefs {
        webdev::AddonPrefs { eslint: self.user_settings.eslint, tailwind: self.user_settings.tailwind, emmet: self.user_settings.emmet }
    }

    /// Every server for `path`, main one first, then the add-ons the
    /// project uses (ESLint, Tailwind CSS, Emmet).
    fn lsp_keys_for(&self, path: &Path) -> Vec<&'static str> {
        let mut v: Vec<&'static str> = lsp_key_for(path).into_iter().collect();
        let addons = webdev::addon_servers(path, &self.webproj, self.addon_prefs());
        for k in addons {
            // The TypeScript side of a Vue file only works with the Vue
            // plugin, which is set up for Vue projects; it leads, since it
            // answers definition / rename / references for the script.
            if k == "typescript" && v.first() == Some(&"vue") {
                if self.webproj.vue {
                    v.insert(0, k);
                }
                continue;
            }
            if !v.contains(&k) {
                v.push(k);
            }
        }
        // One copy of a server: an extension that runs it replaces the add-on.
        v.retain(|k| !self.host_replaces_builtin(k));
        // Extensions with code see every text file; last, so a real
        // language server answers first where both can.
        if self.host_wanted() {
            v.push(exthost::KEY);
        }
        v
    }

    /// Running servers for `path`, main one first.
    fn servers_for(&self, path: &Path) -> Vec<&LspBridge> {
        self.lsp_keys_for(path).into_iter().filter_map(|k| self.lsps.get(k)).collect()
    }

    /// Running servers for the active file (none for a diff tab).
    fn active_servers(&self) -> Vec<&LspBridge> {
        let f = self.active_file();
        if f.is_view() {
            return Vec::new();
        }
        self.servers_for(&f.path)
    }

    /// The first running server for the active file that provides `method`.
    fn active_server_with(&self, method: &str) -> Option<&LspBridge> {
        self.active_servers().into_iter().find(|b| b.supports(method))
    }

    /// Who formats the active file: an extension that registered a
    /// formatter for its language (installing one is a choice), else the
    /// language server.
    fn formatting_server(&self) -> Option<&LspBridge> {
        const METHOD: &str = "textDocument/formatting";
        if let Some(host) = self.lsps.get(exthost::KEY).filter(|b| b.supports(METHOD)) {
            let f = self.active_file();
            let lang = ide_lsp_client::registry::document_language_id_for_path(&f.path);
            let ext_lang = self.ext_registry.language_for(&f.path).map(|l| l.id.clone());
            let serves = host.registered_languages(METHOD).is_none_or(|langs| langs.iter().any(|l| l == "*" || *l == lang || Some(l) == ext_lang.as_ref()));
            if serves && f.is_doc() {
                return Some(host);
            }
        }
        self.active_server_with(METHOD)
    }

    /// Short name of an add-on server for the status bar.
    fn server_label(b: &LspBridge) -> String {
        match b.key() {
            "eslint" => "ESLint".into(),
            "tailwindcss" => "Tailwind CSS".into(),
            "emmet" => "Emmet".into(),
            _ => b.server_name().to_string(),
        }
    }

    /// Status-bar text for the active file's language servers, and how they
    /// are doing: 0 running, 1 busy (installing / starting / indexing), 2
    /// not available.
    fn lsp_status_line(&self) -> Option<(String, u8)> {
        let f = self.active_file();
        if f.untitled {
            return None;
        }
        let mut keys = self.lsp_keys_for(&f.path);
        keys.retain(|k| *k != exthost::KEY);
        let main = *keys.first()?;
        for k in &keys {
            if let Some(text) = self.lsp_progress.get(k) {
                return Some((text.clone(), 1));
            }
        }
        // Asleep (Resource Meter): state 3, not "unavailable".
        if let Some(text) = self.res_sleep_status(main).or_else(|| self.res_held_status(main)) {
            return Some((text, 3));
        }
        let running: Vec<String> = keys.iter().filter_map(|k| self.lsps.get(k)).map(Self::server_label).collect();
        if !running.is_empty() {
            return Some((running.join(" · "), 0));
        }
        if keys.iter().any(|k| self.lsp_starting.contains(k)) {
            return Some(("Starting language server…".to_string(), 1));
        }
        if self.lsp_unavailable.contains(main) && lsp_is_primary(main) {
            return Some(("No language server".to_string(), 2));
        }
        None
    }

    /// Stop every language server and start the ones the open files need
    /// again — after installing one, or when one misbehaves.
    fn restart_language_servers(&mut self) {
        // Restarting every server wakes the sleeping ones too.
        self.res.sleeping.clear();
        self.lsps.clear();
        self.host_stopped();
        self.lsp_unavailable.clear();
        self.lsp_starting.clear();
        self.lsp_progress.clear();
        // The project may have gained ESLint or Tailwind since.
        self.webproj = webdev::WebProject::detect(&self.workspace_root);
        self.diag_gen += 1;
        for f in self.files.iter_mut() {
            f.diagnostics.clear();
            f.colors.clear();
            f.colors_version = None;
            f.inlays.retain(|h| h.color.is_none());
        }
        let paths: Vec<PathBuf> = self.files.iter().filter(|f| !f.untitled).map(|f| f.path.clone()).collect();
        let mut any = false;
        for p in paths {
            if !self.lsp_keys_for(&p).is_empty() {
                any = true;
                self.ensure_lsp_for(&p);
            }
        }
        self.toast(ToastKind::Info, if any { "Restarting language servers…" } else { "No open file uses a language server" });
    }

    /// Make sure every server for `path` is running. Returns whether they
    /// all are *now*. Missing ones are started on a background thread
    /// (spawning one and the `initialize` handshake can take seconds, and
    /// used to freeze the window); when one is ready, `on_lsp_started`
    /// announces every open file it serves.
    fn ensure_lsp_for(&mut self, path: &Path) -> bool {
        let keys = self.lsp_keys_for(path);
        if keys.is_empty() {
            return false;
        }
        let mut all = true;
        for lang in keys {
            if self.lsps.contains_key(lang) {
                continue;
            }
            all = false;
            if self.lsp_unavailable.contains(lang) || self.lsp_starting.contains(lang) {
                continue;
            }
            // Asleep (Resource Meter): only `res_wake_for` wakes it, for a
            // user action on its files — not the extension host starting,
            // a file being renamed, or another feature asking in passing.
            if self.res.sleeping.contains_key(lang) {
                continue;
            }
            // Not needed yet (a background tab, a first-use helper): the
            // Resource Meter lists it; `res_wake_for` starts it.
            if self.res_hold_start(lang, path) {
                continue;
            }
            self.lsp_starting.insert(lang);
            let proxy = self.proxy.clone();
            let root = self.workspace_root.clone();
            let tx = self.lsp_ready_tx.clone();
            let auto_install = self.user_settings.lsp_auto_install;
            let setup = webdev::server_setup(lang, &self.webproj, &lsp::managed_npm_root(), &self.user_settings);
            let host_options = (lang == exthost::KEY).then(|| self.host_init_options());
            let spawned = std::thread::Builder::new().name("ide2-lsp-start".into()).spawn(move || {
                let res = match host_options {
                    Some(options) => {
                        // Real extension sets need a few hundred MB (GitLens, Vim,
                        // Import Cost… measured 350 MB); at 256 the host sat at
                        // its limit, collecting garbage without getting anywhere.
                        let limit = std::env::var("IDE2_EXTHOST_MEMORY_MB").ok().and_then(|v| v.parse().ok()).unwrap_or(1024);
                        LspBridge::start_extension_host(proxy.clone(), &root, options, limit)
                    }
                    None => LspBridge::start(proxy.clone(), &root, lang, auto_install, setup),
                };
                let _ = tx.send((lang, root, res));
                let _ = proxy.send_event(UserEvent::LspStarted);
            });
            if spawned.is_err() {
                self.lsp_starting.remove(lang);
            }
        }
        all
    }

    /// Announce `self.files[idx]` to every running server for it.
    fn open_in_servers(&mut self, idx: usize) {
        let Some(f) = self.files.get(idx) else { return };
        if f.untitled || f.is_view() || f.last_lsp_version == u64::MAX {
            return;
        }
        let (uri, text, version) = (f.uri.clone(), f.editor.buffer.text(), f.editor.buffer.version());
        for b in self.servers_for(&f.path) {
            b.notify_did_open(uri.clone(), text.clone());
        }
        self.files[idx].last_lsp_version = version;
        self.files[idx].lsp_text = Some(lsp_sync::SentText::new(self.files[idx].editor.buffer.rope().clone()));
        let _ = text;
    }

    /// Install language servers that finished starting and open the files
    /// that were waiting for them.
    fn on_lsp_started(&mut self) {
        while let Ok((lang, root, res)) = self.lsp_ready_rx.try_recv() {
            if root != self.workspace_root {
                continue; // the workspace changed while it was starting
            }
            self.lsp_starting.remove(lang);
            self.lsp_progress.remove(lang);
            match res {
                Ok(bridge) => {
                    let waiting: Vec<usize> = (0..self.files.len())
                        .filter(|&i| {
                            let f = &self.files[i];
                            !f.untitled && f.is_doc() && f.last_lsp_version != u64::MAX && self.lsp_keys_for(&f.path).contains(&lang)
                        })
                        .collect();
                    for i in waiting {
                        // Servers already running get the edits they missed
                        // first, so all of them agree on `lsp_text`.
                        self.push_lsp_change(i);
                        // Its sub-project (monorepo) as a workspace folder.
                        if let Some(root) = subproject_root(&self.workspace_root, &self.files[i].path) {
                            bridge.add_folder(&root);
                        }
                        let f = &mut self.files[i];
                        let text = f.editor.buffer.text();
                        bridge.notify_did_open(f.uri.clone(), text.clone());
                        f.last_lsp_version = f.editor.buffer.version();
                        f.lsp_text = Some(lsp_sync::SentText::new(f.editor.buffer.rope().clone()));
                        // New colours and diagnostics may come from this server.
                        f.colors_version = None;
                        f.pulled_version = None;
                    }
                    tracing::info!("language server ready: {}", bridge.server_name());
                    self.lsps.insert(lang, bridge);
                    if lang == exthost::KEY {
                        self.host_started();
                    }
                }
                Err(lsp::StartError::Missing { server, hint }) => {
                    self.lsp_unavailable.insert(lang);
                    // Only for languages people write code in: nobody wants
                    // a message for opening a JSON file.
                    if lsp_is_primary(lang) {
                        let msg = if hint.is_empty() {
                            format!("{server} is not installed — no code intelligence for these files")
                        } else {
                            format!("{server} is not installed — {hint}")
                        };
                        self.toast(ToastKind::Info, msg);
                    }
                }
                Err(lsp::StartError::Failed(e)) => {
                    self.lsp_unavailable.insert(lang);
                    self.toast(ToastKind::Error, format!("Language server failed: {e}"));
                }
            }
        }
        self.request_redraw();
    }

    /// A server's process ended on its own: forget it (its diagnostics
    /// too) and say so. Restart Language Server brings it back.
    fn on_lsp_exited(&mut self, lang: &'static str) {
        let Some(b) = self.lsps.get(lang) else { return };
        if !b.has_exited() {
            return;
        }
        let name = b.server_name().to_string();
        self.lsps.remove(lang);
        self.lsp_unavailable.insert(lang);
        self.lsp_progress.remove(lang);
        if lang == exthost::KEY {
            self.host_stopped();
            // Restarted after a pause, unless it keeps dying (`exthost.rs`).
            self.host_crashed();
            self.request_redraw();
            return;
        }
        self.diag_gen += 1;
        for f in self.files.iter_mut() {
            f.diagnostics.retain(|d| d.server != lang);
        }
        self.toast(ToastKind::Error, format!("{name} stopped. Run “Restart Language Server” to start it again."));
        self.request_redraw();
    }

    /// Build and show the right-click menu for whatever is under the pointer.
    fn open_context_menu(&mut self, x: f32, y: f32) {
        self.ctx_menu = None;
        // A tab (`tabs.rs`).
        if self.tabs_context_menu(x, y) {
            return;
        }
        // The debugger's: Run and Debug rows (variables, watches,
        // breakpoints) and the gutter (the breakpoint menu).
        // A run mark: Run / Debug / Run with Coverage (`test_ui.rs`).
        if self.tests_gutter_menu(x, y) {
            return;
        }
        if (self.sidebar_view == SidebarView::Debug && self.dbg_view_menu(x, y)) || self.dbg_gutter_menu(x, y) {
            return;
        }
        let Some(r) = self.renderer.as_ref() else { return };
        // Browser Console / Network rows.
        if self.browser.visible {
            match r.hit_test_overlay(x, y) {
                Some(OverlayHit::BrowserConsoleRow(id)) => {
                    self.browser.selected = Some(id);
                    let items = vec![CtxAction::BrowserCopy, CtxAction::BrowserCopyAll, CtxAction::Separator, CtxAction::BrowserClearTab];
                    self.ctx_menu = Some(CtxMenu { x, y, items, path: None });
                    self.request_redraw();
                    return;
                }
                Some(OverlayHit::BrowserNetRow(id)) => {
                    self.browser.net_hover = Some(id);
                    let items = vec![CtxAction::BrowserCopyUrl, CtxAction::BrowserCopyCurl, CtxAction::BrowserCopyResponse, CtxAction::Separator, CtxAction::BrowserCopyAll, CtxAction::BrowserClearTab];
                    self.ctx_menu = Some(CtxMenu { x, y, items, path: None });
                    self.request_redraw();
                    return;
                }
                Some(h) if r.in_browser_strip(x, y) || matches!(h, OverlayHit::BrowserTab(_)) => {
                    let items = vec![CtxAction::BrowserCopyAll, CtxAction::BrowserClearTab];
                    self.ctx_menu = Some(CtxMenu { x, y, items, path: None });
                    self.request_redraw();
                    return;
                }
                _ => {}
            }
        }
        // Sidebar file tree?
        if self.sidebar_view == SidebarView::Explorer && x >= renderer::ACTIVITY_W && x < r.sidebar_w {
            let tree_top = 28.0 + 28.0; // SIDEBAR_TOP + TREE_HEADER_H
            if y >= tree_top {
                // Items: `App::explorer_menu_items`.
                self.explorer_context_menu(x, y);
            }
            return;
        }
        // Editor body?
        let (w, h) = r.window_dims();
        let chat_w = if self.right_panel_open() { r.chat_panel_w } else { 0.0 };
        if x >= r.sidebar_w && x < w - chat_w && y >= r.ed_top() && y < r.editor_bottom(h) {
            // A picture: what can be done with the file (there is no text
            // to cut or paste).
            if self.active_file().image.is_some() {
                let path = self.active_file().path.clone();
                self.ctx_menu = Some(CtxMenu { x, y, items: vec![CtxAction::CopyPath, CtxAction::CopyRelativePath, CtxAction::RevealInFinder], path: Some(path) });
                self.request_redraw();
                return;
            }
            // (A sleeping server's file still offers them: choosing one wakes it.)
            let has_lsp = !self.active_servers().is_empty() || self.res_active_asleep();
            let mut items = vec![CtxAction::Cut, CtxAction::Copy, CtxAction::Paste, CtxAction::SelectAll];
            if self.git.is_some() {
                if self.active_file().is_view() {
                    items = vec![CtxAction::Copy, CtxAction::SelectAll, CtxAction::Separator, CtxAction::GitOpenFile];
                } else if !self.active_file().untitled && self.git_status.files.contains_key(&self.active_file().path) {
                    items.extend([CtxAction::Separator, CtxAction::GitOpenChanges, CtxAction::GitRevertChange, CtxAction::Git(git_ui::GitMenuItem::StageHunk), CtxAction::Git(git_ui::GitMenuItem::ToggleHunk)]);
                }
            }
            if has_lsp {
                items.extend([CtxAction::Separator, CtxAction::GoToDefinition]);
                // The other "go to"s that a server of this file answers (all
                // of them while it sleeps: choosing one wakes it).
                let asleep = self.active_servers().is_empty();
                for (a, method) in [
                    (CtxAction::GoToTypeDefinition, "textDocument/typeDefinition"),
                    (CtxAction::GoToImplementation, "textDocument/implementation"),
                    (CtxAction::GoToDeclaration, "textDocument/declaration"),
                ] {
                    if asleep || self.active_servers().iter().any(|b| b.provides(method)) {
                        items.push(a);
                    }
                }
                items.extend([
                    CtxAction::FindReferences,
                    CtxAction::RenameSymbol,
                    CtxAction::Separator,
                    CtxAction::CodeActions,
                    CtxAction::FormatDocument,
                ]);
            }
            // Move the caret to the click point first (if no selection), the
            // way every editor does, so "Rename Symbol" acts on what was
            // right-clicked.
            if self.active_file().editor.buffer.selections.primary().is_empty() {
                if let Some(rm) = self.renderer.as_mut() {
                    if let Some((line, col)) = rm.pixel_to_buffer_pos(&self.files[self.active_idx].editor, &self.files[self.active_idx].inlays, x, y) {
                        let f = self.active_file_mut();
                        if let Some(off) = f.editor.buffer.line_col_to_offset(line as usize, col as usize) {
                            f.editor.move_cursor_to(off);
                        }
                    }
                }
            }
            if !self.active_file().is_view() {
                items.extend([CtxAction::Separator, CtxAction::Assist(0), CtxAction::Assist(1), CtxAction::Assist(2)]);
            }
            self.dbg_editor_items(&mut items);
            self.ctx_menu = Some(CtxMenu { x, y, items, path: None });
            self.request_redraw();
        }
    }

    /// A bottom-panel tab chosen on the strip (or from its "…" menu).
    fn show_bottom_tab(&mut self, tab: BottomTab) {
        self.bottom_tab = tab;
        if tab == BottomTab::Timeline {
            self.timeline_shown();
        }
        if tab == BottomTab::Resources {
            self.res_show();
        }
        if tab == BottomTab::DebugConsole {
            self.focus_editor();
            self.terminal_focused = true;
        }
        if tab == BottomTab::Terminal && self.terminals.is_empty() {
            // First visit spawns the shell.
            self.new_terminal(None);
        }
    }

    fn run_ctx_action(&mut self, a: CtxAction, path: Option<PathBuf>) {
        // Its language server sleeps (Resource Meter): wake it, and run the
        // action once it is up, as the same command from the keyboard does.
        let lsp_cmd = match a {
            CtxAction::GoToDefinition => Some(commands::Command::GoToDefinition),
            CtxAction::GoToTypeDefinition => Some(commands::Command::GoToTypeDefinition),
            CtxAction::GoToImplementation => Some(commands::Command::GoToImplementation),
            CtxAction::GoToDeclaration => Some(commands::Command::GoToDeclaration),
            CtxAction::FindReferences => Some(commands::Command::FindReferences),
            CtxAction::RenameSymbol => Some(commands::Command::RenameSymbol),
            CtxAction::FormatDocument => Some(commands::Command::FormatDocument),
            CtxAction::CodeActions => Some(commands::Command::CodeActions),
            _ => None,
        };
        if lsp_cmd.is_some_and(|c| self.res_wake_for_command(c)) {
            return;
        }
        match a {
            CtxAction::BrowserCopy | CtxAction::BrowserCopyAll | CtxAction::BrowserCopyUrl | CtxAction::BrowserCopyCurl | CtxAction::BrowserCopyResponse | CtxAction::BrowserClearTab => {
                self.browser_ctx_action(a);
                return;
            }
            CtxAction::ShowPanel(tab) => {
                self.ctx_menu = None;
                self.show_bottom_tab(tab);
            }
            CtxAction::GitOpenChanges => self.run_command(commands::Command::GitOpenChanges),
            CtxAction::GitRevertChange => self.run_command(commands::Command::GitRevertChange),
            CtxAction::GitOpenFile => self.run_command(commands::Command::GitOpenFile),
            CtxAction::Git(i) => self.git_menu(i),
            CtxAction::Dbg(a) => self.dbg_ctx_action(a),
            CtxAction::Test(a) => self.tests_ctx_action(a),
            CtxAction::Cut => self.clipboard_copy(true),
            CtxAction::Copy => self.clipboard_copy(false),
            CtxAction::Paste => self.clipboard_paste(),
            CtxAction::SelectAll => {
                let len = self.active_file().editor.buffer.len_chars();
                self.active_file_mut()
                    .editor
                    .buffer
                    .selections
                    .set_primary(ide_buffer::selection::Selection::new(0, len));
            }
            CtxAction::GoToDefinition => self.request_definition(),
            CtxAction::GoToTypeDefinition => self.goto_kind(lsp_ui::NavKind::TypeDefinition),
            CtxAction::GoToImplementation => self.goto_kind(lsp_ui::NavKind::Implementation),
            CtxAction::GoToDeclaration => self.goto_kind(lsp_ui::NavKind::Declaration),
            CtxAction::FindReferences => {
                if let Some(lsp) = self.active_server_with("textDocument/references") {
                    let (line, col) = self.cursor_lsp();
                    let uri = self.active_file().uri.clone();
                    lsp.request_references(self.proxy.clone(), uri, line, col);
                }
            }
            CtxAction::RenameSymbol => self.open_rename_box(),
            CtxAction::FormatDocument => self.format_document(),
            CtxAction::CodeActions => self.open_code_actions(),
            CtxAction::Assist(0) => self.inline_assist_open(None),
            CtxAction::Assist(n) => self.assist_explain_fix(n == 2),
            CtxAction::NewFileHere | CtxAction::NewFolderHere => {
                // In place, inside the right-clicked folder (or beside the
                // right-clicked file).
                let dir = path.map(|p| if p.is_dir() { p } else { p.parent().map(Path::to_path_buf).unwrap_or_else(|| self.workspace_root.clone()) });
                self.explorer_start_new(a == CtxAction::NewFolderHere, dir);
            }
            CtxAction::RenameFile | CtxAction::DeleteFile => {
                if let Some(p) = path.filter(|p| p.exists()) {
                    if a == CtxAction::RenameFile {
                        self.explorer_start_rename(p);
                    } else {
                        self.explorer_trash_selection(Some(p));
                    }
                }
            }
            CtxAction::TreeCut | CtxAction::TreeCopy | CtxAction::TreePaste | CtxAction::TreeDuplicate | CtxAction::OpenInTerminal | CtxAction::CollapseAll | CtxAction::RefreshTree => self.explorer_ctx_action(a, path),
            CtxAction::CopyPath | CtxAction::CopyRelativePath => {
                let p = path.unwrap_or_else(|| self.active_file().path.clone());
                let text = if a == CtxAction::CopyRelativePath {
                    p.strip_prefix(&self.workspace_root)
                        .unwrap_or(&p)
                        .to_string_lossy()
                        .to_string()
                } else {
                    p.to_string_lossy().to_string()
                };
                // A test run never touches the real pasteboard.
                if external_suppressed(format!("pasteboard text {text}")) {
                    self.toast(ToastKind::Info, "Path copied");
                } else if let Ok(mut cb) = crate::clip::Clipboard::new() {
                    let _ = cb.set_text(text);
                    self.toast(ToastKind::Info, "Path copied");
                }
            }
            CtxAction::RevealInFinder => {
                let p = path.unwrap_or_else(|| self.active_file().path.clone());
                reveal_in_file_manager(&p);
            }
            CtxAction::Tab(t) => self.run_tab_act(t),
            CtxAction::FindInFolder => {
                if let Some(p) = path {
                    // On a file: the folder it is in.
                    let dir = if p.is_dir() { p } else { p.parent().map(Path::to_path_buf).unwrap_or(p) };
                    self.search_in_folder(&dir);
                }
            }
            CtxAction::SelectForCompare | CtxAction::CompareWithSelected => self.diff_ctx_compare(a == CtxAction::CompareWithSelected, path),
            CtxAction::Separator => {}
        }
        self.request_redraw();
    }

    /// Ask Copilot for ghost text at the cursor, if signed in and the buffer
    /// hasn't moved since the debounce was armed — and only for a file the
    /// settings allow to be sent (`inline_policy`).
    fn request_ghost(&mut self) {
        if !self.inline_completions_ready() {
            return;
        }
        let Some(bridge) = self.ai.as_ref() else { return };
        let f = self.active_file();
        // Only when the cursor is a plain caret (no selection) and not mid-popup.
        let sel = *f.editor.buffer.selections.primary();
        if !sel.is_empty() || self.completion.is_some() || !f.is_doc() {
            return;
        }
        let lang = language_id_for(&f.path).unwrap_or("plaintext");
        let text = f.editor.buffer.text();
        let Some(req) = inline_policy::build_request(&f.path, &text, sel.head, lang, Vec::new(), |p| self.inline_completions_allowed(p)) else {
            inline_policy::record(false);
            return;
        };
        bridge.copilot_inline_complete(self.proxy.clone(), f.uri.clone(), f.editor.buffer.version(), sel.head, req);
    }

    /// Insert the ghost text at the cursor.
    fn accept_ghost(&mut self) -> bool {
        if !self.ghost_is_current() {
            self.ghost = None;
            return false;
        }
        let Some(g) = self.ghost.take() else { return false };
        let f = self.active_file_mut();
        if f.editor.buffer.selections.primary().head != g.offset {
            return false;
        }
        f.editor.type_text(&g.text);
        f.editor.reveal_cursor();
        self.sync_lsp_after_edit();
        self.request_redraw();
        true
    }

    fn touched_input(&mut self) {
        // Editing invalidates any suggestion and re-arms the debounce.
        self.ghost = None;
        if self.inline_completions_ready() {
            self.ghost_due = Some(Instant::now() + std::time::Duration::from_millis(350));
        }
        let now = Instant::now();
        self.cursor_visible = true;
        self.force_visible_until = now + CURSOR_SOLID_AFTER_INPUT;
        self.blink_due = now + CURSOR_BLINK_PERIOD + CURSOR_SOLID_AFTER_INPUT;
        self.last_activity = now;
    }

    /// The user did something (a key, a click, a scroll): the caret may
    /// blink again.
    fn note_activity(&mut self) {
        let now = Instant::now();
        self.last_activity = now;
        if self.blink_due < now {
            self.blink_due = now + CURSOR_BLINK_PERIOD;
        }
    }

    /// Someone is using the window: it has the keyboard and saw input
    /// within the last half minute. Updates that are merely nice to have
    /// (a status-bar figure) wait for the next frame otherwise.
    pub(crate) fn user_present(&self) -> bool {
        self.window_focused && self.last_activity.elapsed() < Duration::from_secs(30)
    }

    /// Whether the caret blinks right now. When it doesn't it stays solid
    /// and nothing wakes the app.
    fn caret_blinks(&self, now: Instant) -> bool {
        let idle = self.user_settings.cursor_blink_idle_secs;
        self.user_settings.cursor_blink
            && self.window_focused
            && !self.canvas.visible
            && (idle == 0 || now.duration_since(self.last_activity) < Duration::from_secs(idle as u64))
    }

    /// Size the active editor's viewport to the space actually visible:
    /// below the tabs, above the status bar and the bottom panel when it is
    /// open. Runs every frame and before input, so opening the terminal or
    /// switching tabs never leaves rows hidden behind a panel.
    fn sync_viewport(&mut self) {
        self.sync_twins();
        self.normalize_groups();
        self.sync_pane_renderer();
        let focused = self.focused_group();
        // Every other pane's editor is sized for its own rect.
        for g in (0..self.group_count).filter(|&g| g != focused) {
            if let Some(oi) = self.group_active_idx(g) {
                self.size_editor_for_group(oi, g);
            }
        }
        let idx = self.active_idx.min(self.files.len().saturating_sub(1));
        self.size_editor_for_group(idx, focused);
        self.refresh_conflicts(idx);
    }

    /// Size `files[idx]`'s viewport (rows, columns, soft-wrap width) for
    /// editor group `group`.
    fn size_editor_for_group(&mut self, idx: usize, group: usize) {
        let terminal_open = self.terminal_visible;
        let right_open = self.right_panel_open();
        let focused = self.focused_group();
        let Some(r) = self.renderer.as_mut() else { return };
        r.set_right_layout(self.chat.visible, self.browser.visible);
        r.set_bottom_panel_open(terminal_open);
        r.set_focused_group(group);
        let rows = r.editor_rows();
        let cols = r.editor_cols();
        let wrap_cols = r.wrap_cols(right_open);
        r.set_focused_group(focused);
        let inlays_on = self.user_settings.inlay_hints;
        let wrap = self.files.get(idx).is_some_and(|f| self.settings_for(&f.path).wraps(&f.path));
        if let Some(f) = self.files.get_mut(idx) {
            // Expanded hunks take rows between the lines.
            let rows = rows.saturating_sub(hunks::block_rows(&f.inline_blocks)).max(1);
            f.editor.viewport.resize(cols, rows);
            // Soft wrap follows the setting and the text area's width.
            let tab = f.editor.tab_size();
            f.editor.set_soft_wrap(wrap.then_some(wrap_cols), tab);
            if wrap {
                // With inlay hints off only colour swatches are left.
                let _ = inlays_on;
                let hints = f.inlays.iter().map(|h| (h.line, h.col, h.text.chars().count() as u32)).collect();
                f.editor.set_wrap_inlays(hints);
            }
        }
    }

    /// Scrollable extent of the active editor: display rows with soft wrap
    /// on, else lines.
    fn scroll_total(&self) -> u32 {
        let e = &self.active_file().editor;
        if e.soft_wrap() { e.total_rows() } else { e.buffer.line_count() as u32 }
    }

    /// Scroll the active editor so scroll unit `top` (see `scroll_total`)
    /// is at the top.
    fn set_scroll_top(&mut self, top: u32) {
        let e = &mut self.active_file_mut().editor;
        if e.soft_wrap() {
            e.set_top_row(top);
        } else {
            e.viewport.top_line = top;
        }
    }

    fn scroll_by(&mut self, lines: i32) {
        if lines == 0 {
            return;
        }
        self.sync_viewport();
        let f = self.active_file_mut();
        if !f.editor.folds.is_empty() || f.editor.soft_wrap() {
            // Folded regions count as one row each; wrapped lines as many.
            f.editor.scroll_rows(lines);
            self.request_redraw();
            return;
        }
        let total = f.editor.buffer.line_count() as i32;
        // Scroll until the last line reaches the top, like VS Code, so the
        // end of a file is always reachable whatever covers the bottom.
        let max_top = (total - 1).max(0);
        let cur = f.editor.viewport.top_line as i32;
        let new_top = (cur + lines).clamp(0, max_top);
        f.editor.viewport.top_line = new_top as u32;
        self.request_redraw();
    }

    /// Scroll the active editor by pixels (`dy > 0` moves towards the end
    /// of the file). Whole lines go to the viewport; the remainder is kept
    /// as a sub-line offset so the text glides instead of stepping.
    fn scroll_editor_px(&mut self, dy: f32) {
        self.scroll_direct(self.active_idx);
        let lh = line_height().max(1.0);
        let top = |me: &Self| me.active_file().editor.top_row();
        if self.scroll_sub_anchor != (self.active_idx, top(self)) {
            self.scroll_sub_px = 0.0;
        }
        let mut sub = self.scroll_sub_px + dy;
        let lines = (sub / lh).floor() as i32;
        sub -= lines as f32 * lh;
        if lines != 0 {
            let before = top(self);
            self.scroll_by(lines);
            if top(self) == before {
                // Pinned at the start or the end: nothing left to glide.
                sub = 0.0;
            }
        }
        let last = self.scroll_total().saturating_sub(1);
        if top(self) >= last {
            sub = 0.0;
        }
        self.scroll_sub_px = sub;
        self.scroll_sub_anchor = (self.active_idx, top(self));
        self.request_redraw();
    }

    #[track_caller]
    fn request_redraw(&self) {
        // `IDE2_LOG=trace`: who keeps asking for frames.
        tracing::trace!(target: "ide2::redraw", "redraw from {}", std::panic::Location::caller());
        self.redraw_asks.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if let Some(w) = &self.window {
            w.request_redraw();
        }
    }

    fn cursor_lc(&self) -> (u32, u32) {
        let f = self.active_file();
        let head = f.editor.buffer.selections.primary().head;
        let (l, c) = f.editor.buffer.offset_to_line_col(head);
        (l as u32, c as u32)
    }

    /// The caret as an LSP position: the column in UTF-16 code units, as
    /// servers count (differs from characters after an emoji).
    fn cursor_lsp(&self) -> (u32, u32) {
        let (l, c) = self.cursor_lc();
        let text = self.active_file().editor.buffer.line(l as usize).unwrap_or_default();
        (l, lsp::char_to_utf16_col(&text, c as usize))
    }

    fn dismiss_overlays(&mut self) {
        self.hover = None;
        self.completion = None;
        self.signature = None;
        self.code_actions = None;
    }

    /// Open a file: if already open, switch to its tab; else load and add.
    fn open_file(&mut self, path: PathBuf) {
        // Opening a file (even one already in front) means "I want to be in
        // the editor": the Extensions search box lets go of the keyboard.
        self.ext.focused = false;
        // Pictures open in the image viewer, not as text; PDFs in a web view.
        if imgdecode::is_image_path(&path) {
            self.open_image(path, false);
            return;
        }
        if pdf::is_pdf_path(&path) {
            self.open_pdf(path);
            return;
        }
        self.note_recent(&path);
        let g = self.focused_group();
        let existing = self.files.iter().position(|f| f.path == path && f.is_doc() && f.group == g).or_else(|| self.files.iter().position(|f| f.path == path && f.is_doc()));
        if let Some(idx) = existing {
            self.switch_tab(idx);
            self.request_redraw();
            return;
        }
        let open_t = Instant::now();
        let (content, enc) = match encoding::read_text_file(&path, self.charset_for(&path)) {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!("failed to open {}: {e:?}", path.display());
                let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| path.display().to_string());
                self.toast(ToastKind::Error, e.message(&name));
                return;
            }
        };

        let id = self.next_buffer_id;
        self.next_buffer_id += 1;
        let mut f = OpenFile::new(path, content, id);
        f.encoding = enc;
        self.install_file(f);
        tracing::debug!("opened in {:.1} ms", open_t.elapsed().as_secs_f64() * 1e3);
    }

    /// Open a file the user picked: like `open_file`, but a large one is
    /// read and decoded on a worker thread so the window stays responsive;
    /// it becomes the active tab when it arrives. Callers that act on the
    /// opened file right away (go to line…) must use `open_file`.
    fn open_file_bg(&mut self, path: PathBuf) {
        self.ext.focused = false;
        if imgdecode::is_image_path(&path) {
            self.open_image(path, false);
            return;
        }
        if pdf::is_pdf_path(&path) {
            self.open_pdf(path);
            return;
        }
        let already = self.files.iter().any(|f| f.path == path && f.is_doc());
        let big = !already && std::fs::metadata(&path).is_ok_and(|m| m.is_file() && m.len() >= BG_OPEN_BYTES);
        if !big {
            self.open_file(path);
            return;
        }
        if self.opening.contains_key(&path) {
            return;
        }
        self.opening.insert(path.clone(), Instant::now());
        self.note_recent(&path);
        if let Some(name) = path.file_name() {
            self.toast(ToastKind::Info, format!("Opening {}…", name.to_string_lossy()));
        }
        let proxy = self.proxy.clone();
        let _ = std::thread::Builder::new().name("ide2-open".into()).spawn(move || {
            let text = encoding::read_text_file(&path, None).map(|(text, enc)| (Buffer::from_text(BufferId(0), &text), enc));
            let _ = proxy.send_event(UserEvent::FileLoaded { path, text: Handoff::new(text) });
        });
        self.request_redraw();
    }

    /// A file from `open_file_bg` arrived.
    fn on_file_loaded(&mut self, path: PathBuf, text: LoadedText) {
        if let Some(t) = self.opening.remove(&path) {
            tracing::info!("opened {} in the background in {:.1} ms", path.display(), t.elapsed().as_secs_f64() * 1e3);
        }
        if let Some(name) = path.file_name() {
            let note = format!("Opening {}…", name.to_string_lossy());
            self.toasts.retain(|t| t.text != note);
        }
        if let Some(idx) = self.files.iter().position(|f| f.path == path && f.is_doc()) {
            self.switch_tab(idx);
            self.request_redraw();
            return;
        }
        match text {
            Ok((mut buffer, enc)) => {
                buffer.id = BufferId(self.next_buffer_id);
                self.next_buffer_id += 1;
                let mut f = OpenFile::from_buffer(path, buffer);
                f.encoding = enc;
                self.install_file(f);
            }
            Err(e) => {
                let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| path.display().to_string());
                self.toast(ToastKind::Error, e.message(&name));
            }
        }
    }

    /// Make a freshly loaded file the active tab and tell everyone.
    fn install_file(&mut self, mut f: OpenFile) {
        f.group = self.focused_group();
        // Start (or reuse) the servers for this file and announce it to the
        // running ones; the others announce it when they are ready.
        let fpath = f.path.clone();
        if f.is_doc() && !f.untitled {
            self.timeline_opened(&fpath);
            // No extension: a `#!` line may say what it is.
            self.detect_language_from_content(&fpath, &f.editor.buffer);
        }
        self.files.push(f);
        self.active_idx = self.files.len() - 1;
        // Where it was left last time; a preview replaces the old one.
        self.tabs_after_install();
        self.ensure_lsp_for(&fpath);
        self.announce_subproject(&fpath);
        self.open_in_servers(self.active_idx);
        self.refresh_git_diff();
        self.dismiss_overlays();
        self.on_active_file_changed();
        self.save_session();
        self.request_redraw();
    }

    /// Track MRU order for Cmd+P and session restore.
    fn note_recent(&mut self, path: &Path) {
        self.recent_files.retain(|p| p != path);
        self.recent_files.push(path.to_path_buf());
        if self.recent_files.len() > 50 {
            self.recent_files.remove(0);
        }
    }

    /// Whatever must happen when a different buffer becomes active: reveal
    /// it in the tree, reset vim visual state, request blame.
    fn on_active_file_changed(&mut self) {
        // A file coming to the front takes the keyboard from the
        // Extensions search box, and ends any snippet being filled in.
        self.ext.focused = false;
        self.resolve_text_prefs();
        self.dbg_adopt_files();
        self.snippet_stops = None;
        self.tabs_note_active();
        let path = self.active_file().path.clone();
        if self.sidebar_view == SidebarView::Explorer && self.user_settings.explorer_auto_reveal {
            self.tree.reveal(&path);
            self.scroll_tree_to(&path);
        }
        if let Some(v) = self.vim.as_mut() {
            v.on_buffer_switch(&mut self.files[self.active_idx].editor);
        }
        if self.user_settings.inline_blame && self.active_file().blame.is_none() {
            self.request_blame();
        }
        // A file whose language server sleeps came to the front: wake it.
        self.res_wake_for_active(resources::Retry::None);
    }

    /// Re-scan the workspace file list and rebuild the tree after a file op.
    fn refresh_workspace(&mut self) {
        self.spawn_workspace_scan();
        self.tree.rebuild();
    }

    /// Rebuild `workspace_files` on a background thread; the result arrives
    /// as `UserEvent::WorkspaceScanned`.
    fn spawn_workspace_scan(&self) {
        let root = self.workspace_root.clone();
        let proxy = self.proxy.clone();
        let _ = std::thread::Builder::new().name("ide2-scan".into()).spawn(move || {
            let t = Instant::now();
            let (files, truncated) = scan_workspace_files(&root);
            tracing::info!("scanned {} workspace files in {} ms", files.len(), t.elapsed().as_millis());
            let _ = proxy.send_event(UserEvent::WorkspaceScanned { root, files, truncated });
        });
    }

    /// A second view of `files[src]` for group `group`: same text, saved
    /// state, encoding and diagnostics; its own cursor and scroll.
    fn make_view_of(&mut self, src: usize, group: usize) -> OpenFile {
        let id = self.next_buffer_id;
        self.next_buffer_id += 1;
        let s = &self.files[src];
        let mut f = OpenFile::new(s.path.clone(), s.editor.buffer.text(), id);
        f.untitled = s.untitled;
        f.encoding = s.encoding;
        f.diagnostics = s.diagnostics.clone();
        f.git_diff = s.git_diff.clone();
        f.group = group;
        f.editor.buffer.set_line_ending(s.editor.buffer.line_ending());
        f.editor.indent = s.editor.indent;
        f.editor.buffer.set_saved_state(s.editor.buffer.saved_state());
        let head = s.editor.buffer.selections.primary().head;
        f.editor.move_cursor_to(head);
        f.editor.viewport.top_line = s.editor.viewport.top_line;
        f.twin_seen = f.editor.buffer.version();
        f.last_lsp_version = u64::MAX;
        // A picture's second view is a picture too, with its own zoom (it
        // is decoded when it first shows: `tick_images`).
        if let Some(v) = s.image.as_ref() {
            let key = self.next_image_key;
            self.next_image_key += 1;
            f.image = Some(Box::new(imageview::ImageView::loading(key, v.preview)));
        }
        // A PDF's second view is a PDF too, never an empty text file that
        // Save would write over the document (`pdf.rs`).
        if s.pdf.is_some() {
            let path = s.path.clone();
            f.pdf = Some(self.pdf_view_for(&path));
        }
        // A diff tab's second view is the same diff (`diff_tab.rs`).
        if self.files[src].diff.is_some() {
            self.diff_tab_view_of(src, &mut f);
        }
        f
    }

    /// The first open view of `files[i]`'s file is the one the language
    /// servers know; the others are twins.
    fn is_twin(&self, i: usize) -> bool {
        let f = &self.files[i];
        f.is_doc() && !f.untitled && self.files[..i].iter().any(|o| o.is_doc() && !o.untitled && o.path == f.path)
    }

    /// Copy edits between views of the same file (split view): whichever
    /// changed since they were last equal is copied into the others, as one
    /// ranged edit so their cursors stay put. Also shares the saved state.
    fn sync_twins(&mut self) {
        if self.group_count < 2 {
            return;
        }
        let n = self.files.len();
        for a in 0..n {
            let fa = &self.files[a];
            if fa.is_view() || fa.untitled || fa.editor.buffer.version() == fa.twin_seen {
                continue;
            }
            let path = fa.path.clone();
            let twins: Vec<usize> = (0..n).filter(|&b| b != a && self.files[b].path == path && self.files[b].is_doc() && !self.files[b].untitled).collect();
            if twins.is_empty() {
                let v = self.files[a].editor.buffer.version();
                self.files[a].twin_seen = v;
                continue;
            }
            // Ropes, compared chunk by chunk: nothing is copied but the
            // changed text (two whole copies and two char vectors per
            // keystroke before).
            let text = self.files[a].editor.buffer.rope().clone();
            let saved = (!self.files[a].editor.buffer.is_modified()).then(|| self.files[a].editor.buffer.saved_state());
            for b in twins {
                let other = self.files[b].editor.buffer.rope().clone();
                if let Some((pre, old_end, new_end)) = ide_buffer::rope::diff_chars(&other, &text) {
                    let ins: String = text.slice(pre..new_end).into();
                    let buf = &mut self.files[b].editor.buffer;
                    let sels: Vec<ide_buffer::selection::Selection> = buf.selections.all().to_vec();
                    buf.replace(pre, old_end, &ins);
                    let shift = |o: usize| -> usize {
                        if o >= old_end {
                            o + new_end - old_end
                        } else if o > pre {
                            pre + (o - pre).min(new_end - pre)
                        } else {
                            o
                        }
                    };
                    buf.selections.set_all(sels.into_iter().map(|s| ide_buffer::selection::Selection::new(shift(s.anchor), shift(s.head))).collect());
                }
                if let Some(st) = saved {
                    self.files[b].editor.buffer.set_saved_state(st);
                }
                let v = self.files[b].editor.buffer.version();
                self.files[b].twin_seen = v;
            }
            let v = self.files[a].editor.buffer.version();
            self.files[a].twin_seen = v;
        }
        // A save through either view clears the other's dirty mark.
        for a in 0..n {
            if self.files[a].is_view() || self.files[a].untitled || self.files[a].editor.buffer.is_modified() {
                continue;
            }
            let st = self.files[a].editor.buffer.saved_state();
            for b in 0..n {
                if b != a && self.files[b].path == self.files[a].path && self.files[b].is_doc() && self.files[b].editor.buffer.is_modified() && self.files[b].editor.buffer.version() == self.files[b].twin_seen {
                    self.files[b].editor.buffer.set_saved_state(st);
                }
            }
        }
    }

    /// Claude wants to edit a file (Edit / MultiEdit / Write waiting for
    /// permission): show the change as a diff tab, as the VS Code extension
    /// does, with Accept / Reject. Anything else stays a chat prompt.
    fn open_claude_review(&mut self, request_id: &str, input: &serde_json::Value) {
        let Some(path) = input["file_path"].as_str().map(PathBuf::from) else { return };
        // With `\n` line breaks, as buffers hold them: Claude's strings for
        // a CRLF file match whichever way it wrote them.
        let current = self.files.iter().find(|f| f.path == path && f.is_doc()).map(|f| f.editor.buffer.text()).or_else(|| std::fs::read_to_string(&path).ok().map(|t| ide_buffer::normalize_line_endings(&t).into_owned()));
        let apply = |text: &str, old: &str, new: &str, all: bool| -> Option<String> {
            let (old_n, new_n) = (ide_buffer::normalize_line_endings(old), ide_buffer::normalize_line_endings(new));
            let (old, new) = (&*old_n, &*new_n);
            if old.is_empty() {
                return None;
            }
            if !text.contains(old) {
                return None;
            }
            Some(if all { text.replace(old, new) } else { text.replacen(old, new, 1) })
        };
        let proposed = if let Some(content) = input["content"].as_str() {
            Some(ide_buffer::normalize_line_endings(content).into_owned())
        } else if let Some(edits) = input["edits"].as_array() {
            let mut t = current.clone().unwrap_or_default();
            let mut ok = true;
            for e in edits {
                match apply(&t, e["old_string"].as_str().unwrap_or(""), e["new_string"].as_str().unwrap_or(""), e["replace_all"].as_bool().unwrap_or(false)) {
                    Some(n) => t = n,
                    None => ok = false,
                }
            }
            ok.then_some(t)
        } else if let (Some(old), Some(new)) = (input["old_string"].as_str(), input["new_string"].as_str()) {
            current.as_deref().and_then(|t| apply(t, old, new, input["replace_all"].as_bool().unwrap_or(false)))
        } else {
            None
        };
        let Some(proposed) = proposed else { return };
        let doc = git::diff_doc_for_texts(current.as_deref().unwrap_or(""), &proposed);
        self.close_review_tabs(request_id);
        let id = self.next_buffer_id;
        self.next_buffer_id += 1;
        let mut f = OpenFile::new(path.clone(), doc.text.clone(), id);
        f.uri = format!("ide2-review://{request_id}{}", lsp::path_to_file_uri(&path).trim_start_matches("file://"));
        f.diff = Some(DiffView { doc, staged: false, review: Some(request_id.to_string()), commit: None });
        f.group = self.focused_group();
        self.files.push(f);
        self.active_idx = self.files.len() - 1;
        self.dismiss_overlays();
        self.on_active_file_changed();
        self.jump_to_first_change();
        self.request_redraw();
    }

    /// Close the diff tabs showing Claude's change `request_id`.
    fn close_review_tabs(&mut self, request_id: &str) {
        while let Some(i) = self.files.iter().position(|f| f.diff.as_ref().is_some_and(|d| d.review.as_deref() == Some(request_id))) {
            self.close_tab(i);
        }
    }

    /// Accept / Reject on a review tab: answers Claude's permission request
    /// (as the chat card's buttons do) and closes the tab.
    fn decide_active_review(&mut self, allow: bool) {
        let Some(rid) = self.active_file().diff.as_ref().and_then(|d| d.review.clone()) else { return };
        // A conversation in the background asked (`threads.rs`).
        if self.threads_review_elsewhere(&rid, allow) {
            self.close_review_tabs(&rid);
            self.toast(ToastKind::Info, if allow { "Accepted Claude's change" } else { "Rejected Claude's change" });
            return;
        }
        let slot = self.chat.asks.iter().find(|(_, a)| a.request_id == rid && a.state == ai::AskState::Pending).map(|(i, _)| *i);
        if let Some(i) = slot {
            let a = &self.chat.asks[&i];
            self.claude.respond_permission(&a.request_id, allow, &a.input, None);
            if let Some(a) = self.chat.asks.get_mut(&i) {
                a.state = if allow { ai::AskState::Allowed } else { ai::AskState::Denied };
            }
        }
        self.close_review_tabs(&rid);
        self.toast(ToastKind::Info, if allow { "Accepted Claude's change" } else { "Rejected Claude's change" });
        self.request_redraw();
    }

    /// (Re)load keybindings.json; with `report`, say what happened
    /// (`keymap_app.rs`).
    fn reload_keybindings(&mut self, report: bool) {
        self.keymap_reload(report);
    }

    /// Run a git command on a worker thread (`GitJob`); the result comes
    /// back as `UserEvent::GitJobDone`.
    fn git_job(&mut self, job: GitJob) {
        if self.git.is_none() {
            self.toast(ToastKind::Info, "Not a git repository");
            return;
        }
        if matches!(job, GitJob::Stash { .. } | GitJob::StashOp { .. }) {
            // A stash takes what's on disk: save first, as VS Code does.
            self.save_all();
            if self.git_after_save(git_ui::AfterSave::Job(job.clone())) {
                return;
            }
        }
        let (root, proxy) = (self.workspace_root.clone(), self.proxy.clone());
        std::thread::spawn(move || {
            let r = |args: &[&str]| git::git_cmd(&root, args);
            let result = match &job {
                GitJob::Stash { untracked } => {
                    let mut args = vec!["stash", "push"];
                    if *untracked {
                        args.push("--include-untracked");
                    }
                    r(&args).map(|o| if o.contains("No local changes") { "No local changes to stash".to_string() } else { "Stashed your changes".to_string() })
                }
                GitJob::StashOp { op, name } => {
                    let verb = match op {
                        0 => "apply",
                        1 => "pop",
                        _ => "drop",
                    };
                    r(&["stash", verb, name]).map(|_| match op {
                        0 => format!("Applied {name}"),
                        1 => format!("Popped {name}"),
                        _ => format!("Dropped {name}"),
                    })
                }
                GitJob::ListStashes { .. } => r(&["stash", "list", "--format=%gd%x09%s%x09%cr"]),
                GitJob::Log { file } => {
                    let mut args: Vec<String> = ["log", "-n", "500", "--format=%h%x09%s%x09%an%x09%cr"].iter().map(|s| s.to_string()).collect();
                    if let Some(f) = file {
                        args.push("--follow".into());
                        args.push("--".into());
                        args.push(f.to_string_lossy().to_string());
                    }
                    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
                    r(&refs)
                }
                GitJob::Show { hash } => r(&["show", "--stat", "--patch", "--format=commit %H%nAuthor: %an <%ae>%nDate:   %ad%n%n    %s%n%n%b", hash]),
            };
            let _ = proxy.send_event(UserEvent::GitJobDone { job, result });
        });
    }

    fn on_git_job_done(&mut self, job: GitJob, result: Result<String, String>) {
        let out = match result {
            Ok(o) => o,
            Err(e) => {
                self.toast(ToastKind::Error, format!("Git: {e}"));
                return;
            }
        };
        match job {
            GitJob::Stash { .. } | GitJob::StashOp { .. } => {
                self.timeline_git(format!("Git: {out}"), true);
                self.toast(ToastKind::Success, out);
                self.reload_clean_buffers();
                self.refresh_workspace();
                if let Some(g) = self.git.as_ref() {
                    g.refresh();
                }
            }
            GitJob::ListStashes { op } => {
                let rows: Vec<(String, String)> = out
                    .lines()
                    .filter_map(|l| {
                        let mut p = l.split('\t');
                        let (name, msg, when) = (p.next()?, p.next().unwrap_or(""), p.next().unwrap_or(""));
                        Some((format!("{name}  {msg}"), when.to_string()))
                    })
                    .collect();
                if rows.is_empty() {
                    self.toast(ToastKind::Info, "There are no stashes");
                    return;
                }
                let title = match op {
                    0 => "Apply a stash…",
                    1 => "Pop a stash…",
                    3 => "Show a stash's changes…",
                    _ => "Drop a stash…",
                };
                let (items, details) = rows.into_iter().unzip();
                self.open_pick(PickKind::Stash(op), title, items, details, None);
            }
            GitJob::Log { file } => {
                let rows: Vec<(String, String)> = out
                    .lines()
                    .filter_map(|l| {
                        let mut p = l.split('\t');
                        let (hash, subject, author, when) = (p.next()?, p.next().unwrap_or(""), p.next().unwrap_or(""), p.next().unwrap_or(""));
                        Some((format!("{hash}  {subject}"), format!("{author}, {when}")))
                    })
                    .collect();
                if rows.is_empty() {
                    self.toast(ToastKind::Info, "No commits yet");
                    return;
                }
                let title = match &file {
                    Some(f) => format!("History of {}…", f.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()),
                    None => "Pick a commit to show…".to_string(),
                };
                let (items, details) = rows.into_iter().unzip();
                self.open_pick(PickKind::Commit, &title, items, details, None);
            }
            GitJob::Show { hash } => {
                let summary = out.lines().find(|l| l.starts_with("    ")).map(|l| l.trim().to_string()).unwrap_or_default();
                let doc = git::diff_doc_for_patch(&out);
                let path = self.workspace_root.join(format!("{hash}.diff"));
                if let Some(i) = self.files.iter().position(|f| f.path == path && f.diff.as_ref().is_some_and(|d| d.commit.is_some())) {
                    self.switch_tab(i);
                    return;
                }
                let id = self.next_buffer_id;
                self.next_buffer_id += 1;
                let mut f = OpenFile::new(path, doc.text.clone(), id);
                f.uri = format!("ide2-commit://{hash}");
                f.diff = Some(DiffView { doc, staged: false, review: None, commit: Some(format!("{hash}  {summary}")) });
                f.group = self.focused_group();
                self.files.push(f);
                self.active_idx = self.files.len() - 1;
                self.dismiss_overlays();
                self.on_active_file_changed();
            }
        }
        self.request_redraw();
    }

    /// Find the merge conflicts in `files[idx]` when its text changed.
    fn refresh_conflicts(&mut self, idx: usize) {
        let Some(f) = self.files.get_mut(idx) else { return };
        let v = f.editor.buffer.version();
        if f.conflicts_version == v || f.is_view() {
            return;
        }
        f.conflicts_version = v;
        // Cheap test first: most files never have a marker.
        let len = f.editor.buffer.len_chars();
        if len > 8 << 20 {
            f.conflicts.clear();
            return;
        }
        // Looked for in the rope: since a marker-free version, only where
        // the text changed (a marker anywhere else was there before); the
        // text is copied only when a marker is there. (It was copied and
        // scanned whole on every keystroke.)
        const MARK: &str = "<<<<<<<";
        let rope = f.editor.buffer.rope().clone();
        let clean_still = match f.conflicts_clean.as_ref().map(|clean| ide_buffer::rope::diff_bytes(clean, &rope)) {
            Some(None) => true,
            Some(Some((pre, _, new_end))) => {
                let region = ide_buffer::rope::byte_string(&rope, pre.saturating_sub(MARK.len())..(new_end + MARK.len()).min(rope.len_bytes()));
                !region.contains(MARK)
            }
            None => !ide_buffer::rope::contains(&rope, MARK),
        };
        if clean_still {
            f.conflicts.clear();
            f.conflicts_clean = Some(rope);
            return;
        }
        f.conflicts_clean = None;
        let text = f.editor.buffer.text();
        f.conflicts = git::find_conflicts(&text);
    }

    /// Replace conflict `c` (by its `<<<<<<<` line) of the active file with
    /// one side (0 current, 1 incoming) or both (2), as one undo step.
    fn accept_conflict(&mut self, start_line: u32, which: u8) {
        self.refresh_conflicts(self.active_idx);
        let Some(c) = self.active_file().conflicts.iter().copied().find(|c| c.start == start_line) else { return };
        let text = self.active_file().editor.buffer.text();
        let lines: Vec<&str> = text.lines().collect();
        if (c.end as usize) >= lines.len() {
            return;
        }
        let replacement = git::resolve_conflict(&lines, c, which);
        let buf = &self.active_file().editor.buffer;
        let a = buf.line_col_to_offset(c.start as usize, 0).unwrap_or(0);
        let b = buf.line_col_to_offset(c.end as usize + 1, 0).unwrap_or_else(|| buf.len_chars());
        let f = self.active_file_mut();
        f.editor.buffer.replace(a, b, &replacement);
        f.editor.move_cursor_to(a);
        self.after_buffer_edit();
        self.sync_lsp_after_edit();
        self.request_redraw();
    }

    /// The conflict under (or after) the cursor.
    fn accept_conflict_at_cursor(&mut self, which: u8) {
        self.refresh_conflicts(self.active_idx);
        let line = self.cursor_lc().0;
        let f = self.active_file();
        let c = f.conflicts.iter().find(|c| line >= c.start && line <= c.end).or_else(|| f.conflicts.iter().find(|c| c.start >= line)).copied();
        match c {
            Some(c) => self.accept_conflict(c.start, which),
            None => self.toast(ToastKind::Info, "No merge conflicts in this file"),
        }
    }

    fn next_conflict(&mut self) {
        self.refresh_conflicts(self.active_idx);
        let line = self.cursor_lc().0;
        let f = self.active_file();
        let next = f.conflicts.iter().find(|c| c.start > line).or(f.conflicts.first()).copied();
        match next {
            Some(c) => {
                self.goto_line_col(c.start, 0);
                self.active_file_mut().editor.scroll_cursor(ide_editor::editor::ScrollTo::Center);
            }
            None => self.toast(ToastKind::Info, "No merge conflicts in this file"),
        }
    }

    /// The Problems panel's rows: every known diagnostic — open files'
    /// (current positions) and the rest of the project's — errors first.
    /// Monorepos: tell the file's servers about the sub-project it belongs
    /// to (nearest `Cargo.toml` / `package.json` / `pyproject.toml` /
    /// `go.mod` / `pubspec.yaml` … under the opened folder), so imports and
    /// settings resolve from that project.
    fn announce_subproject(&mut self, path: &Path) {
        let Some(root) = subproject_root(&self.workspace_root, path) else { return };
        for b in self.servers_for(path) {
            b.add_folder(&root);
        }
    }

    /// TypeScript: type-check the whole project with `tsc --noEmit` (the
    /// language server only reports open files) and list the errors in
    /// Problems.
    fn ts_check_project(&mut self) {
        if self.ts_checking {
            return;
        }
        // The active file's project (nearest tsconfig.json), else the root.
        let mut root = self.workspace_root.clone();
        if let Some(mut dir) = self.active_file().path.parent().map(Path::to_path_buf) {
            while dir.starts_with(&self.workspace_root) {
                if dir.join("tsconfig.json").is_file() {
                    root = dir;
                    break;
                }
                if !dir.pop() {
                    break;
                }
            }
        }
        let local = [root.join("node_modules/typescript/bin/tsc"), self.workspace_root.join("node_modules/typescript/bin/tsc")].into_iter().find(|p| p.is_file()).unwrap_or_default();
        let managed = lsp::managed_npm_root().join("node_modules/typescript/bin/tsc");
        let tsc = if local.is_file() { local } else { managed };
        let Some(node) = lsp::find_node_tool("node") else {
            self.toast(ToastKind::Error, "TypeScript check: node wasn't found");
            return;
        };
        if !tsc.is_file() {
            self.toast(ToastKind::Error, "TypeScript check: no TypeScript install found (open a .ts file first)");
            return;
        }
        self.ts_checking = true;
        self.terminal_visible = true;
        self.bottom_tab = BottomTab::Problems;
        let proxy = self.proxy.clone();
        std::thread::spawn(move || {
            let out = std::process::Command::new(node).arg(tsc).args(["--noEmit", "--pretty", "false"]).current_dir(&root).output();
            let mut found: HashMap<PathBuf, Vec<Diagnostic>> = HashMap::new();
            if let Ok(o) = &out {
                let text = String::from_utf8_lossy(&o.stdout);
                // `src/a.ts(12,5): error TS2322: Type 'x' is not assignable…`
                for l in text.lines() {
                    let Some((loc, rest)) = l.split_once("): ") else { continue };
                    let Some((file, lc)) = loc.rsplit_once('(') else { continue };
                    let mut it = lc.split(',');
                    let (Some(Ok(line)), Some(Ok(col))) = (it.next().map(str::parse::<u32>), it.next().map(str::parse::<u32>)) else { continue };
                    let (sev, msg) = match rest.split_once(": ") {
                        Some((kind, m)) => (if kind.starts_with("error") { 1 } else { 2 }, format!("{m} ({})", kind.split_whitespace().last().unwrap_or(""))),
                        None => (1, rest.to_string()),
                    };
                    let path = root.join(file);
                    found.entry(path).or_default().push(Diagnostic {
                        start_line: line.saturating_sub(1),
                        start_col: col.saturating_sub(1),
                        end_line: line.saturating_sub(1),
                        end_col: col,
                        severity: sev,
                        message: msg,
                        server: "tsc",
                        source: Some("tsc".into()),
                        code: None,
                        unnecessary: false,
                        raw: Default::default(),
                    });
                }
            }
            let _ = proxy.send_event(UserEvent::TsCheckDone { found: found.into_iter().collect(), failed: out.err().map(|e| e.to_string()) });
        });
        self.toast(ToastKind::Info, "Checking the TypeScript project…");
        self.request_redraw();
    }

    /// Give the keyboard to the explorer tree, selecting the active file
    /// (or the first row) if nothing is selected yet.
    fn focus_explorer(&mut self) {
        self.focus_editor();
        self.explorer_focused = true;
        if !self.sidebar_visible {
            self.sidebar_visible = true;
        }
        if self.tree.selected_index().is_none() {
            let active = self.active_file().path.clone();
            self.tree.selected = if self.tree.rows.iter().any(|r| r.path == active) { Some(active) } else { self.tree.rows.first().map(|r| r.path.clone()) };
        }
        self.request_redraw();
    }

    /// Scroll the tree so row `idx` is visible (minimal scroll).
    fn scroll_tree_to_index(&mut self, idx: usize) {
        let row_h = 22.0;
        let visible_h = self.renderer.as_ref().map(|r| r.window_dims().1 - 28.0 - renderer::STATUS_BAR_H - 28.0).unwrap_or(400.0).max(row_h);
        let y = idx as f32 * row_h;
        if y < self.sidebar_scroll {
            self.sidebar_scroll = y;
        } else if y + row_h > self.sidebar_scroll + visible_h {
            self.sidebar_scroll = ((y + row_h - visible_h) / row_h).ceil() * row_h;
        }
        let max_scroll = (self.tree.rows.len() as f32 * row_h - visible_h).max(0.0);
        self.sidebar_scroll = self.sidebar_scroll.clamp(0.0, max_scroll);
    }

    fn select_tree_row(&mut self, idx: usize) {
        if let Some(row) = self.tree.rows.get(idx).filter(|r| !r.placeholder) {
            self.tree.selected = Some(row.path.clone());
            self.scroll_tree_to_index(idx);
        }
    }

    /// Keys while the explorer has focus. Returns false for what it leaves
    /// to the rest of the app (shortcuts with ⌘/Ctrl).
    fn handle_explorer_key(&mut self, ev: &KeyInput) -> bool {
        // Clipboard, multi-selection and undo keys (`explorer.rs`).
        if let Some(handled) = self.explorer_key(ev) {
            return handled;
        }
        if self.modifiers.super_key() || self.modifiers.control_key() {
            // App shortcuts (⌘⌫ to the Trash and ⌘↓ to open are context
            // bindings, `explorerFocus`, `keymap.rs`).
            return false;
        }
        let n = self.tree.rows.len();
        if n == 0 {
            return matches!(ev.logical_key, Key::Character(_));
        }
        let cur = self.tree.selected_index();
        let page = self.renderer.as_ref().map(|r| ((r.window_dims().1 - 120.0) / 22.0).max(1.0) as usize).unwrap_or(10);
        match &ev.logical_key {
            Key::Named(NamedKey::ArrowDown) => self.select_tree_row(cur.map(|i| (i + 1).min(n - 1)).unwrap_or(0)),
            Key::Named(NamedKey::ArrowUp) => self.select_tree_row(cur.map(|i| i.saturating_sub(1)).unwrap_or(0)),
            Key::Named(NamedKey::PageDown) => self.select_tree_row(cur.map(|i| (i + page).min(n - 1)).unwrap_or(0)),
            Key::Named(NamedKey::PageUp) => self.select_tree_row(cur.map(|i| i.saturating_sub(page)).unwrap_or(0)),
            Key::Named(NamedKey::Home) => self.select_tree_row(0),
            Key::Named(NamedKey::End) => self.select_tree_row(n - 1),
            Key::Named(NamedKey::ArrowRight) => {
                if let Some(i) = cur {
                    let row = self.tree.rows[i].clone();
                    if row.is_dir {
                        if !self.tree.expanded.contains(&row.path) {
                            self.tree.toggle(&row.path);
                        } else if self.tree.rows.get(i + 1).is_some_and(|r| r.depth > row.depth) {
                            self.select_tree_row(i + 1);
                        }
                    }
                }
            }
            Key::Named(NamedKey::ArrowLeft) => {
                if let Some(i) = cur {
                    let row = self.tree.rows[i].clone();
                    if row.is_dir && self.tree.expanded.contains(&row.path) {
                        self.tree.toggle(&row.path);
                    } else if row.depth > 0 {
                        // To the parent folder's row.
                        if let Some(p) = (0..i).rev().find(|&j| self.tree.rows[j].depth < row.depth) {
                            self.select_tree_row(p);
                        }
                    }
                }
            }
            Key::Named(NamedKey::Enter) | Key::Named(NamedKey::Space) => {
                let space = matches!(ev.logical_key, Key::Named(NamedKey::Space));
                if let Some(i) = cur {
                    let row = self.tree.rows[i].clone();
                    if row.is_dir {
                        self.tree.toggle(&row.path);
                    } else if space {
                        // Space only shows it: in the preview tab (`tabs.rs`).
                        self.open_preview(row.path.clone(), false);
                    } else {
                        // Enter goes to the file, kept.
                        self.open_file_bg(row.path.clone());
                        self.focus_editor();
                    }
                }
            }
            Key::Named(NamedKey::F2) => {
                if let Some(p) = self.tree.selected.clone() {
                    self.explorer_start_rename(p);
                }
            }
            Key::Named(NamedKey::Delete) => {
                if let Some(p) = self.tree.selected.clone() {
                    self.explorer_trash(p);
                }
            }
            Key::Named(NamedKey::Escape) => self.focus_editor(),
            // Type-ahead: jump to the next row starting with the letter.
            Key::Character(ch) => {
                let needle = ch.to_lowercase();
                let start = cur.map(|i| i + 1).unwrap_or(0);
                if let Some(j) = (0..n).map(|k| (start + k) % n).find(|&j| !self.tree.rows[j].placeholder && self.tree.rows[j].name.to_lowercase().starts_with(&needle)) {
                    self.select_tree_row(j);
                }
            }
            _ => return matches!(ev.logical_key, Key::Named(NamedKey::Tab | NamedKey::Backspace)),
        }
        self.request_redraw();
        true
    }

    /// New File / New Folder typed into the tree: a placeholder row opens
    /// in `dir` (default: the selected folder, or the selected file's
    /// folder, or the workspace root).
    fn explorer_start_new(&mut self, is_dir: bool, dir: Option<PathBuf>) {
        self.explorer_cancel_edit();
        let dir = dir.or_else(|| {
            self.tree.selected.clone().filter(|_| self.explorer_focused).map(|p| if p.is_dir() { p } else { p.parent().map(Path::to_path_buf).unwrap_or_default() })
        });
        let dir = dir.filter(|d| d.is_dir() && d.starts_with(&self.workspace_root)).unwrap_or_else(|| self.workspace_root.clone());
        self.show_sidebar_view(SidebarView::Explorer);
        self.sidebar_visible = true;
        self.tree.reveal(&dir.join("x"));
        self.tree.expanded.insert(dir.clone());
        self.tree.pending_new = Some((dir.clone(), is_dir));
        self.tree.rebuild();
        if let Some(i) = self.tree.placeholder_index() {
            self.scroll_tree_to_index(i);
        }
        self.focus_editor();
        self.explorer_focused = true;
        self.tree_edit = Some(TreeEdit { kind: TreeEditKind::New { dir, is_dir }, text: String::new(), field: Default::default(), error: None });
        self.request_redraw();
    }

    /// Rename in place: the name becomes an input with the part before the
    /// extension selected.
    fn explorer_start_rename(&mut self, path: PathBuf) {
        self.explorer_cancel_edit();
        if path == self.workspace_root {
            return;
        }
        self.show_sidebar_view(SidebarView::Explorer);
        self.sidebar_visible = true;
        self.tree.reveal(&path);
        self.tree.selected = Some(path.clone());
        if let Some(i) = self.tree.selected_index() {
            self.scroll_tree_to_index(i);
        }
        let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let stem_chars = match name.rfind('.') {
            Some(dot) if dot > 0 && !path.is_dir() => name[..dot].chars().count(),
            _ => name.chars().count(),
        };
        self.focus_editor();
        self.explorer_focused = true;
        self.tree_edit = Some(TreeEdit { kind: TreeEditKind::Rename { path }, text: name, field: field::FieldState { cursor: stem_chars, anchor: Some(0) }, error: None });
        self.request_redraw();
    }

    fn explorer_cancel_edit(&mut self) {
        if self.tree_edit.take().is_some() {
            if self.tree.pending_new.take().is_some() {
                self.tree.rebuild();
            }
            self.request_redraw();
        }
    }

    /// Whether a click at (x, y) lands on the row being edited.
    fn explorer_click_hits_edit(&self, x: f32, y: f32) -> bool {
        let Some(r) = self.renderer.as_ref() else { return false };
        let idx = match self.tree_edit.as_ref().map(|e| &e.kind) {
            Some(TreeEditKind::New { .. }) => self.tree.placeholder_index(),
            Some(TreeEditKind::Rename { path }) => self.tree.rows.iter().position(|row| &row.path == path),
            None => None,
        };
        let tree_top = 28.0 + 28.0;
        idx.is_some_and(|i| {
            let top = tree_top + i as f32 * 22.0 - self.sidebar_scroll;
            x >= renderer::ACTIVITY_W && x < r.sidebar_w && y >= top && y < top + 22.0
        })
    }

    /// Enter in the tree's input (or a click elsewhere): create or rename.
    /// Leaves the input open with a message when the name can't be used.
    fn explorer_commit_edit(&mut self) {
        let Some(edit) = self.tree_edit.as_ref() else { return };
        let name = edit.text.trim().to_string();
        let kind = edit.kind.clone();
        if name.is_empty() {
            self.explorer_cancel_edit();
            return;
        }
        if name.split('/').any(|p| p == ".." ) || name.starts_with('/') {
            self.tree_edit_error("A name can't leave this folder");
            return;
        }
        match kind {
            TreeEditKind::New { dir, is_dir } => {
                let target = dir.join(&name);
                if target.exists() {
                    self.tree_edit_error(&format!("{name} already exists here"));
                    return;
                }
                let made = if is_dir || name.ends_with('/') {
                    std::fs::create_dir_all(&target)
                } else {
                    target.parent().map(std::fs::create_dir_all).unwrap_or(Ok(())).and_then(|_| std::fs::write(&target, ""))
                };
                if let Err(e) = made {
                    self.tree_edit_error(&format!("Couldn't create {name}: {e}"));
                    return;
                }
                self.tree_edit = None;
                self.tree.pending_new = None;
                self.tree.reveal(&target);
                self.tree.rebuild();
                self.tree.selected = Some(target.clone());
                if let Some(i) = self.tree.selected_index() {
                    self.scroll_tree_to_index(i);
                }
                self.spawn_workspace_scan();
                if target.is_file() {
                    self.open_file(target);
                    self.focus_editor();
                }
            }
            TreeEditKind::Rename { path } => {
                let Some(parent) = path.parent() else { return };
                let target = parent.join(&name);
                if target == path {
                    self.explorer_cancel_edit();
                    return;
                }
                // A case-only rename on a case-insensitive disk "exists".
                let case_only = target.to_string_lossy().to_lowercase() == path.to_string_lossy().to_lowercase();
                if target.exists() && !case_only {
                    self.tree_edit_error(&format!("{name} already exists here"));
                    return;
                }
                // Every rename / move goes through `rename_path`.
                if let Err(e) = self.rename_path(&path, &target) {
                    self.tree_edit_error(&format!("Couldn't rename: {e}"));
                    return;
                }
                self.tree_edit = None;
                self.explorer_record_move(vec![(path.clone(), target.clone())]);
                self.tree.selected = Some(target.clone());
                self.tree.reveal(&target);
                self.tree.rebuild();
                if let Some(i) = self.tree.selected_index() {
                    self.scroll_tree_to_index(i);
                }
                self.spawn_workspace_scan();
            }
        }
        self.request_redraw();
    }

    fn tree_edit_error(&mut self, msg: &str) {
        if let Some(e) = self.tree_edit.as_mut() {
            e.error = Some(msg.to_string());
        }
        self.request_redraw();
    }

    /// Open tabs (and expanded folders) under `old` follow a rename/move
    /// to `new`; the language servers see the old document close and the
    /// new one open.
    fn after_path_moved(&mut self, old: &Path, new: &Path) {
        self.chat_edits_moved(old, new);
        self.agent_review_sync();
        for i in 0..self.files.len() {
            let f = &self.files[i];
            if f.diff.is_some() || !f.path.starts_with(old) {
                continue;
            }
            let moved = explorer::moved_path(&f.path, old, new);
            let old_uri = f.uri.clone();
            for b in self.servers_for(&f.path.clone()) {
                b.notify_did_close(old_uri.clone());
            }
            let f = &mut self.files[i];
            f.path = moved.clone();
            f.uri = lsp::path_to_file_uri(&moved);
            f.diagnostics.clear();
            self.diag_gen += 1;
            self.ensure_lsp_for(&moved);
            self.open_in_servers(i);
        }
        let expanded: Vec<PathBuf> = self.tree.expanded.iter().filter(|p| p.starts_with(old)).cloned().collect();
        for p in expanded {
            self.tree.expanded.remove(&p);
            self.tree.expanded.insert(explorer::moved_path(&p, old, new));
        }
        for p in self.recent_files.iter_mut() {
            if p.starts_with(old) {
                *p = explorer::moved_path(p, old, new);
            }
        }
        // Breakpoints follow the file (`debug_ui.rs`).
        self.dbg_path_moved(old, new);
        self.save_session();
    }

    /// Move a file or folder to the Trash (after a confirmation), closing
    /// its tabs. Unsaved edits in those tabs are given up — the dialog
    /// says so.
    fn explorer_trash(&mut self, path: PathBuf) {
        if path == self.workspace_root || !path.exists() {
            return;
        }
        let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let dirty = self.files.iter().any(|f| f.path.starts_with(&path) && f.editor.buffer.is_modified());
        if dialogs_enabled() {
            let what = if path.is_dir() { format!("the folder '{name}' and its contents") } else { format!("'{name}'") };
            let mut desc = format!("Move {what} to the Trash?\nYou can restore it from the Trash.");
            if dirty {
                desc.push_str("\nUnsaved changes in its open tabs will be lost.");
            }
            let ok = rfd::MessageDialog::new().set_title("Move to Trash").set_description(desc).set_buttons(rfd::MessageButtons::OkCancelCustom("Move to Trash".into(), "Cancel".into())).show();
            if !matches!(ok, rfd::MessageDialogResult::Custom(ref s) if s == "Move to Trash") && ok != rfd::MessageDialogResult::Ok {
                return;
            }
        }
        // Next selection: the row after, else the one before.
        let next = self.tree.selected_index().and_then(|i| {
            let depth = self.tree.rows[i].depth;
            let after = (i + 1..self.tree.rows.len()).find(|&j| self.tree.rows[j].depth <= depth);
            after.or(i.checked_sub(1)).map(|j| self.tree.rows[j].path.clone())
        });
        if let Err(e) = tree::move_to_trash(&path) {
            self.toast(ToastKind::Error, format!("Couldn't move {name} to the Trash: {e}"));
            return;
        }
        // Close its tabs without asking again.
        while let Some(i) = self.files.iter().position(|f| f.path.starts_with(&path) && f.diff.is_none()) {
            self.files[i].editor.buffer.mark_saved();
            self.close_tab(i);
        }
        self.tree.selected = next;
        self.tree.rebuild();
        self.spawn_workspace_scan();
        self.toast(ToastKind::Info, format!("Moved {name} to the Trash"));
        self.request_redraw();
    }

    /// Keys for the explorer's in-place input.
    fn handle_tree_edit_key(&mut self, ev: &KeyInput) -> bool {
        let Some(e) = self.tree_edit.as_mut() else { return false };
        match e.field.key(&mut e.text, ev, self.modifiers, false) {
            FieldEvent::Submit => self.explorer_commit_edit(),
            FieldEvent::Cancel => self.explorer_cancel_edit(),
            FieldEvent::Edited => e.error = None,
            _ => {}
        }
        self.request_redraw();
        true
    }

    /// Create a new on-disk file via a native dialog, then open it.
    fn new_file_dialog(&mut self) {
        let start = self
            .files
            .get(self.active_idx)
            .and_then(|f| f.path.parent().map(|p| p.to_path_buf()))
            .unwrap_or_else(|| self.workspace_root.clone());
        if dialog_suppressed("file dialog: New File") {
            return;
        }
        if let Some(path) = rfd::FileDialog::new()
            .set_title("New File")
            .set_directory(&start)
            .save_file()
        {
            if !path.exists() {
                if let Err(e) = std::fs::write(&path, "") {
                    tracing::warn!("create {} failed: {e}", path.display());
                    return;
                }
            }
            self.refresh_workspace();
            self.open_file(path);
        }
    }

    /// Create a new folder via a native dialog (pick a name/location), then
    /// refresh the tree.
    fn new_folder_dialog(&mut self) {
        let start = self
            .files
            .get(self.active_idx)
            .and_then(|f| f.path.parent().map(|p| p.to_path_buf()))
            .unwrap_or_else(|| self.workspace_root.clone());
        if dialog_suppressed("file dialog: New Folder") {
            return;
        }
        if let Some(path) = rfd::FileDialog::new()
            .set_title("New Folder")
            .set_directory(&start)
            .save_file()
        {
            if let Err(e) = std::fs::create_dir_all(&path) {
                tracing::warn!("create dir {} failed: {e}", path.display());
                return;
            }
            self.refresh_workspace();
            self.request_redraw();
        }
    }

    /// Rename / move the active file on disk via a native dialog.
    fn rename_active_file(&mut self) {
        let old = self.active_file().path.clone();
        let dir = old
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| self.workspace_root.clone());
        let name = old.file_name().and_then(|n| n.to_str()).unwrap_or("untitled");
        if dialog_suppressed(format!("file dialog: Rename / Move File {name}")) {
            return;
        }
        let Some(new_path) = rfd::FileDialog::new()
            .set_title("Rename / Move File")
            .set_directory(&dir)
            .set_file_name(name)
            .save_file()
        else {
            return;
        };
        if new_path == old {
            return;
        }
        if let Err(e) = std::fs::rename(&old, &new_path) {
            tracing::warn!("rename {} failed: {e}", old.display());
            return;
        }
        let new_uri = lsp::path_to_file_uri(&new_path);
        for lsp in self.active_servers() {
            lsp.notify_did_close(self.active_file().uri.clone());
        }
        {
            let f = self.active_file_mut();
            f.path = new_path.clone();
            f.uri = new_uri.clone();
            f.diagnostics.clear();
        }
        self.diag_gen += 1;
        self.ensure_lsp_for(&new_path);
        self.open_in_servers(self.active_idx);
        self.refresh_workspace();
        self.request_redraw();
    }

    /// Delete the active file from disk after a confirmation dialog.
    fn delete_active_file(&mut self) {
        let path = self.active_file().path.clone();
        if dialog_suppressed(format!("dialog: Delete File {}", path.display())) {
            return;
        }
        let confirmed = rfd::MessageDialog::new()
            .set_title("Delete File")
            .set_description(format!("Delete {}?\nThis cannot be undone.", path.display()))
            .set_buttons(rfd::MessageButtons::YesNo)
            .show();
        if confirmed != rfd::MessageDialogResult::Yes {
            return;
        }
        if let Err(e) = std::fs::remove_file(&path) {
            tracing::warn!("delete {} failed: {e}", path.display());
            return;
        }
        self.close_tab(self.active_idx);
        self.refresh_workspace();
    }

    fn close_tab(&mut self, idx: usize) {
        if idx >= self.files.len() {
            return;
        }
        // An inline answer never accepted goes first (`inline_assist.rs`).
        self.assist_closing(Some(idx));
        if self.save_after_format.as_deref() == Some(self.files[idx].uri.as_str()) {
            self.flush_pending_save();
        }
        // Dirty buffers: ask before discarding.
        if self.files[idx].editor.buffer.is_modified() && dialogs_enabled() {
            let name = self.files[idx].display_name();
            let res = rfd::MessageDialog::new()
                .set_title("Unsaved changes")
                .set_description(format!("Save changes to {name} before closing?"))
                .set_buttons(rfd::MessageButtons::YesNoCancel)
                .show();
            match res {
                rfd::MessageDialogResult::Yes => {
                    let prev = self.active_idx;
                    self.active_idx = idx;
                    let ok = self.save_active_file();
                    self.active_idx = prev;
                    if !ok {
                        return;
                    }
                }
                rfd::MessageDialogResult::No => {}
                _ => return,
            }
        }
        self.tabs_before_close(idx);
        let was_active = idx == self.active_idx;
        let mut closed = self.files.remove(idx);
        self.release_image(&closed);
        if let Some((id, _)) = closed.webview.as_ref() {
            self.surface_tab_closed(*id);
        }
        // Another view of the same file stays open (split view): it takes
        // over as the one the servers know, and nothing is closed for them.
        let other_view = (closed.is_doc() && !closed.untitled).then(|| self.files.iter().position(|f| f.path == closed.path && f.is_doc())).flatten();
        if let Some(j) = other_view {
            if closed.last_lsp_version != u64::MAX {
                self.files[j].last_lsp_version = closed.last_lsp_version;
                self.files[j].lsp_text = closed.lsp_text.take();
            }
        }
        if !closed.untitled {
            self.closed_tabs.push(closed.path.clone());
            if self.closed_tabs.len() > 20 {
                self.closed_tabs.remove(0);
            }
        }
        // Route by the closed file's own language, not the active file's.
        if closed.is_doc() && !closed.untitled && other_view.is_none() {
            for lsp in self.servers_for(&closed.path) {
                lsp.notify_did_close(closed.uri.clone());
            }
        }
        if self.files.is_empty() {
            // The editor is never empty: leave an untitled buffer.
            self.untitled_counter += 1;
            let id = self.next_buffer_id;
            self.next_buffer_id += 1;
            let mut f = OpenFile::new(self.workspace_root.join("untitled"), String::new(), id);
            f.untitled = true;
            self.files.push(f);
            self.active_idx = 0;
        } else if self.active_idx >= self.files.len() {
            self.active_idx = self.files.len() - 1;
        } else if idx < self.active_idx {
            self.active_idx -= 1;
        }
        // The pane keeps the focus while it has tabs (`panes_app.rs`).
        if was_active {
            self.panes_pick_after_close(closed.group, idx);
        }
        self.dismiss_overlays();
        self.on_active_file_changed();
        self.save_session();
        self.request_redraw();
    }

    fn switch_tab(&mut self, idx: usize) {
        if idx < self.files.len() && idx != self.active_idx {
            self.active_idx = idx;
            let p = self.files[idx].path.clone();
            self.note_recent(&p);
            self.dismiss_overlays();
            self.on_active_file_changed();
            self.request_redraw();
        }
    }

    /// Start column of the identifier that ends at the caret.
    fn word_start_at_cursor(&self) -> (usize, usize, usize) {
        let buf = &self.active_file().editor.buffer;
        let head = buf.selections.primary().head;
        let (line, col) = buf.offset_to_line_col(head);
        let chars: Vec<char> = buf.line(line).unwrap_or_default().chars().collect();
        let mut start = col.min(chars.len());
        // Identifier characters: `$` in JS-family files, `-` in stylesheets
        // (`background-color`).
        let ext = self.active_file().path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
        let dash = matches!(ext.as_str(), "css" | "scss" | "less" | "sass");
        let dollar = matches!(ext.as_str(), "js" | "jsx" | "mjs" | "cjs" | "ts" | "tsx" | "mts" | "cts" | "vue" | "svelte" | "astro" | "php");
        while start > 0 && {
            let c = chars[start - 1];
            c.is_alphanumeric() || c == '_' || (dash && c == '-') || (dollar && c == '$')
        } {
            start -= 1;
        }
        (line, start, col)
    }

    fn request_completion(&mut self) {
        self.request_completion_from(None);
    }

    /// Ask the active file's servers for completions at the caret: all of
    /// them, or (`trigger`) only those for which that character opens
    /// completion (Tailwind on a space inside `class=""`, TypeScript on `.`).
    fn request_completion_from(&mut self, trigger: Option<char>) {
        self.sync_lsp_after_edit();
        let (line, col) = self.cursor_lsp();
        let uri = self.active_file().uri.clone();
        let mut sent = false;
        for lsp in self.active_servers().into_iter().filter(|b| b.supports("textDocument/completion")) {
            if let Some(ch) = trigger {
                let mut buf = [0u8; 4];
                let s = &*ch.encode_utf8(&mut buf);
                // `.` and `::` always (member / path completion).
                if ch != '.' && ch != ':' && !lsp.completion_triggers().iter().any(|t| t == s) {
                    continue;
                }
            }
            lsp.request_completion(self.proxy.clone(), uri.clone(), line, col);
            sent = true;
        }
        let _ = sent;
    }

    /// Emmet runs for this file and the text before the caret (back to
    /// whitespace) looks like an abbreviation that has some structure.
    fn emmet_abbreviation_at_cursor(&self) -> bool {
        if !self.active_servers().iter().any(|b| b.key() == "emmet") {
            return false;
        }
        let (line, col) = self.cursor_lc();
        let text = self.active_file().editor.buffer.line(line as usize).unwrap_or_default();
        let before: Vec<char> = text.chars().take(col as usize).collect();
        let start = before.iter().rposition(|c| c.is_whitespace() || matches!(c, '"' | '\'' | '`' | '{' | '(' | ';')).map(|i| i + 1).unwrap_or(0);
        let tok: String = before[start..].iter().collect();
        tok.chars().count() >= 2
            && tok.chars().next().is_some_and(|c| c.is_alphabetic() || c == '.' || c == '#')
            && tok.chars().any(|c| ">+*.#^[{".contains(c))
            && !tok.contains("://")
    }

    /// Whether any of the active file's servers opens completion on `ch`.
    fn is_completion_trigger(&self, ch: char) -> bool {
        let mut buf = [0u8; 4];
        let s = &*ch.encode_utf8(&mut buf);
        self.active_servers().iter().any(|b| b.completion_triggers().iter().any(|t| t == s))
    }

    /// Completion follows typing: an identifier character opens the list (or
    /// narrows the one that's open), `.` and `::` open it for members, a
    /// server's own trigger characters (`"`, `-`, `<`, `/`, space in a class
    /// list) open it for that server, and anything else closes it.
    fn completion_after_typing(&mut self, ch: char) {
        // Not in a comment, nor opened by a word typed in a string (`lsp_ui.rs`).
        if self.completion_blocked_here(ch) {
            self.completion = None;
            // Words still help there (`word_complete.rs`).
            self.words_after_typing(ch, true);
            return;
        }
        // Its server is waking (this edit woke it): ask again once it's up.
        self.res_retry_completion(ch);
        // Snippets from extensions complete in every file, with or without
        // a language server.
        self.offer_snippets();
        self.words_after_typing(ch, false);
        if self.active_servers().is_empty() {
            self.refilter_completion();
            return;
        }
        // Emmet: an abbreviation (`ul>li.item*3`, `.card>h2+p`) is made of
        // characters that aren't identifiers; keep asking Emmet as it grows.
        if self.emmet_abbreviation_at_cursor() && (ch.is_alphanumeric() || ">+*.#^$@-[]{}()=:!".contains(ch)) {
            let only_emmet = !(ch.is_alphanumeric() || ch == '_') || ch.is_ascii_digit();
            if only_emmet {
                self.sync_lsp_after_edit();
                let (line, col) = self.cursor_lsp();
                let uri = self.active_file().uri.clone();
                if let Some(e) = self.active_servers().into_iter().find(|b| b.key() == "emmet") {
                    e.request_completion(self.proxy.clone(), uri, line, col);
                }
                // Keep the other servers' items that still match.
                self.refilter_completion();
                return;
            }
        }
        let word_char = {
            let (_, start, col) = self.word_start_at_cursor();
            col > start && (ch.is_alphanumeric() || ch == '_' || ch == '$' || ch == '-')
        };
        if word_char {
            let (_, start, _) = self.word_start_at_cursor();
            // Numbers aren't worth a popup.
            let buf = &self.active_file().editor.buffer;
            let (line, _) = buf.offset_to_line_col(buf.selections.primary().head);
            let first = buf.line(line).unwrap_or_default().chars().nth(start);
            if first.is_some_and(|c| c.is_ascii_digit()) {
                self.completion = None;
                return;
            }
            match self.completion.as_ref().map(|c| c.incomplete) {
                Some(incomplete) => {
                    self.refilter_completion();
                    if incomplete || self.completion.is_none() {
                        self.request_completion();
                    }
                }
                None => self.request_completion(),
            }
        } else {
            let (line, col) = self.cursor_lc();
            let text = self.active_file().editor.buffer.line(line as usize).unwrap_or_default();
            let before: Vec<char> = text.chars().take(col as usize).collect();
            let member = ch == '.' && before.len() >= 2 && !before[before.len() - 2].is_ascii_digit();
            let path = ch == ':' && before.len() >= 2 && before[before.len() - 2] == ':';
            let server_trigger = self.is_completion_trigger(ch);
            // A list whose items cover what was just typed (an Emmet
            // abbreviation `ul>li`, a class `bg-`) narrows instead.
            if !member && !path && !server_trigger {
                self.refilter_completion();
                return;
            }
            self.completion = None;
            if member || path {
                self.request_completion();
            } else {
                self.request_completion_from(Some(ch));
            }
        }
    }

    /// Close tags as they are typed: `>` finishing `<div class="x">` adds
    /// `</div>` after the caret; `</` fills in the innermost open element's
    /// name. HTML-like files use the text; JSX uses the syntax tree (so a
    /// `<` comparison or a generic never gets a closing tag).
    fn auto_close_tag(&mut self, ch: char) {
        let f = self.active_file();
        if f.is_view() || f.editor.buffer.selections.all().len() != 1 || !f.editor.buffer.selections.primary().is_empty() {
            return;
        }
        let ext = f.path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
        let markup = webdev::is_markup_ext(&ext);
        let jsx = matches!(ext.as_str(), "jsx" | "tsx" | "js" | "mjs");
        if !markup && !jsx {
            return;
        }
        let Some(lang) = syntax::Lang::from_path(&f.path) else { return };
        let buf = &f.editor.buffer;
        let head = buf.selections.primary().head;
        let before_start = head.saturating_sub(if ch == '/' { 20_000 } else { 2_000 });
        let before: String = buf.rope().slice(before_start..head).to_string();
        // The checks below parse the whole file (60-90 ms at 20,000 lines),
        // so first what makes them pointless: an arrow (`=>`) or `->` can't
        // end a tag, and a tag needs a `<` before it.
        if ch == '>' && (before.ends_with("=>") || before.ends_with("->") || !before.contains('<')) {
            return;
        }
        if ch == '/' && !before.ends_with("</") {
            return;
        }
        // Not inside a <script>/<style> block (or Astro frontmatter); a
        // document without either needs no parse to know.
        let embeds = lang == syntax::Lang::Astro || ["<script", "<style", "<SCRIPT", "<STYLE"].iter().any(|t| ide_buffer::rope::contains(buf.rope(), t));
        let text = if markup && embeds || (!markup && ch == '>') { buf.text() } else { String::new() };
        if markup && embeds && syntax::embedded_at(lang, &text, head.saturating_sub(1)) != lang {
            return;
        }
        let (line, col) = buf.offset_to_line_col(head);
        let line_text = buf.line(line).unwrap_or_default();
        let after: String = line_text.chars().skip(col).collect();
        let insert = match ch {
            '>' => {
                let name = if markup {
                    webdev::html_close_tag(&before, !matches!(ext.as_str(), "xml" | "svg"))
                } else {
                    syntax::jsx_close_tag(lang, &text, head)
                };
                name.map(|n| format!("</{n}>")).filter(|close| !after.trim_start().starts_with(close.as_str()))
            }
            '/' => {
                if !before.ends_with("</") {
                    return;
                }
                // Already closed right after the caret (an auto-inserted
                // `</p>`): nothing to complete.
                let ahead: String = buf.rope().slice(head..(head + 400).min(buf.len_chars())).to_string();
                webdev::html_close_on_slash(&before)
                    .filter(|n| !ahead.trim_start().starts_with(&format!("</{n}")))
                    .map(|n| if after.starts_with('>') { n } else { format!("{n}>") })
            }
            _ => None,
        };
        let Some(insert) = insert else { return };
        let f = self.active_file_mut();
        f.editor.buffer.insert(head, &insert);
        if ch == '>' {
            f.editor.move_cursor_to(head);
        } else {
            let n = insert.chars().count() + if after.starts_with('>') { 1 } else { 0 };
            f.editor.move_cursor_to(head + n);
        }
        self.after_buffer_edit();
        self.sync_lsp_after_edit();
    }

    /// Look for dev-server addresses (`Local: http://localhost:5173/`) in
    /// the terminals' recent output, a moment after output arrives.
    fn tick_dev_urls(&mut self, now: Instant) {
        let Some(due) = self.dev_url_scan_due else { return };
        if now < due {
            return;
        }
        self.dev_url_scan_due = None;
        let mut found: Vec<String> = Vec::new();
        for t in &self.terminals {
            for line in t.session.recent_lines(60) {
                if let Some(url) = webdev::find_local_url(&line) {
                    if !found.contains(&url) {
                        found.push(url);
                    }
                }
            }
        }
        let new: Vec<String> = found.iter().filter(|u| !self.dev_urls.contains(u)).cloned().collect();
        if new.is_empty() {
            return;
        }
        for u in &new {
            self.dev_urls.retain(|x| x != u);
            self.dev_urls.push(u.clone());
        }
        if self.dev_urls.len() > 8 {
            let n = self.dev_urls.len() - 8;
            self.dev_urls.drain(..n);
        }
        let url = new.last().cloned().unwrap_or_default();
        if std::mem::take(&mut self.dev_open_pending) {
            self.open_in_browser_panel(&url);
        } else {
            self.toast(ToastKind::Info, format!("Dev server running at {url} — click it in the status bar to open it"));
        }
        self.request_redraw();
    }

    /// The column each item's filter text starts at: where its server said
    /// the completed text starts (when that is on the caret's line, at or
    /// before the caret), else the start of the word.
    fn item_start(item: &CompletionItem, line: usize, word_start: usize, col: usize) -> usize {
        match item.replace_start {
            Some((l, c)) if l as usize == line && (c as usize) <= col => c as usize,
            _ => word_start,
        }
    }

    /// Re-rank the open list against what is now typed between each item's
    /// start and the caret. Closes the popup when the caret has left the
    /// word or nothing matches.
    fn refilter_completion(&mut self) {
        let (line, start, col) = self.word_start_at_cursor();
        let text: Vec<char> = self.active_file().editor.buffer.line(line).unwrap_or_default().chars().collect();
        let Some(c) = self.completion.as_mut() else { return };
        if line as u32 != c.anchor_line || (col as u32) < c.anchor_col {
            self.completion = None;
            return;
        }
        let typed = |from: usize| -> String { text.get(from.min(col)..col.min(text.len())).map(|s| s.iter().collect()).unwrap_or_default() };
        let word_prefix = typed(start);
        let mut ranked: Vec<(u32, &CompletionItem)> = c
            .all
            .iter()
            .filter_map(|it| {
                let from = Self::item_start(it, line, start, col);
                // Items without a range of their own follow the word; the
                // list is stale once the word has moved.
                if it.replace_start.is_none() && start as u32 != c.anchor_col {
                    return None;
                }
                let prefix = if from == start { word_prefix.clone() } else { typed(from) };
                completion_rank(&prefix, &it.filter_text).map(|r| (r, it))
            })
            .collect();
        ranked.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.sort_text.cmp(&b.1.sort_text)).then_with(|| a.1.label.cmp(&b.1.label)));
        Self::words_last(&mut ranked);
        c.items = ranked.into_iter().take(200).map(|(_, it)| it.clone()).collect();
        c.selected = 0;
        if c.items.is_empty() {
            self.completion = None;
        } else {
            self.resolve_selected_completion();
        }
    }

    /// Fetch documentation / auto-import edits for the highlighted item
    /// when its server resolves items lazily.
    fn resolve_selected_completion(&mut self) {
        let Some(c) = self.completion.as_mut() else { return };
        let Some(item) = c.items.get(c.selected).cloned() else { return };
        let Some(raw) = item.raw.clone() else { return };
        if item.documentation.is_some() && !item.additional_edits.is_empty() {
            return;
        }
        // Once per item: moving back and forth must not re-ask.
        if !c.resolve_sent.insert((item.server, item.label.clone())) {
            return;
        }
        if !self.lsps.get(item.server).is_some_and(|l| l.supports("completionItem/resolve")) {
            return;
        }
        let uri = self.active_file().uri.clone();
        if let Some(lsp) = self.lsps.get(item.server) {
            lsp.resolve_completion(self.proxy.clone(), uri, raw, false);
        }
    }

    /// Tab inside a freshly inserted snippet: go to its next tab stop,
    /// selecting the placeholder there. False when there is none (Tab then
    /// indents as usual).
    fn snippet_next_stop(&mut self) -> bool {
        let Some(mut session) = self.snippet_stops.take() else { return false };
        let f = self.active_file_mut();
        if f.editor.buffer.id.0 != session.buffer_id || session.stops.is_empty() {
            return false;
        }
        // The caret has left the snippet: it is finished with.
        let head = f.editor.buffer.selections.primary().head;
        let (from, to) = (f.editor.buffer.resolve(session.range.0), f.editor.buffer.resolve(session.range.1));
        if head < from || head > to || f.editor.buffer.selections.all().len() != 1 {
            return false;
        }
        let (a, b) = session.stops.remove(0);
        let len = f.editor.buffer.len_chars();
        let (start, end) = (f.editor.buffer.resolve(a).min(len), f.editor.buffer.resolve(b).min(len));
        if end > start {
            f.editor.set_selections(vec![ide_buffer::selection::Selection::new(start, end)]);
        } else {
            f.editor.move_cursor_to(start);
        }
        f.editor.reveal_cursor();
        self.completion = None;
        self.snippet_stops = (!session.stops.is_empty()).then_some(session);
        true
    }

    fn accept_completion(&mut self, item: &CompletionItem) {
        let (line, word_start, col) = self.word_start_at_cursor();
        // Replace from where the server said the completed text starts
        // (when that is on this line, at or before the caret), else from
        // the start of the word.
        let start_col = Self::item_start(item, line, word_start, col);
        let uri = self.active_file().uri.clone();
        // Multi-line text (an Emmet expansion, a snippet) follows the
        // current line's indentation and the editor's indent unit, as
        // VS Code's "adjust indentation" does.
        let (text, caret, stops) = if item.insert_text.contains('\n') {
            let line_text = self.active_file().editor.buffer.line(line).unwrap_or_default();
            let base: String = line_text.chars().take_while(|c| *c == ' ' || *c == '\t').collect();
            let unit = self.active_file().editor.indent_unit();
            let (text, caret) = adjust_indentation(&item.insert_text, item.caret, &base, &unit);
            // Each later tab stop moves with the re-indented text too.
            let stops: Vec<(usize, usize)> = item.stops.iter().filter_map(|s| adjust_indentation(&item.insert_text, Some(*s), &base, &unit).1).collect();
            (text, caret, stops)
        } else {
            (item.insert_text.clone(), item.caret, item.stops.clone())
        };
        let f = self.active_file_mut();
        let head = f.editor.buffer.selections.primary().head;
        let start = f.editor.buffer.line_col_to_offset(line, start_col).unwrap_or(head).min(head);
        f.editor.buffer.begin_transaction();
        if start < head {
            f.editor.buffer.delete(start, head);
        }
        f.editor.buffer.insert(start, &text);
        let inserted = text.chars().count();
        match caret {
            // A snippet's first placeholder: caret there, placeholder
            // selected so typing replaces it.
            Some((at, len)) if at + len <= inserted => {
                if len > 0 {
                    f.editor.set_selections(vec![ide_buffer::selection::Selection::new(start + at, start + at + len)]);
                } else {
                    f.editor.move_cursor_to(start + at);
                }
            }
            _ => f.editor.move_cursor_to(start + inserted),
        }
        // A snippet with more places to fill in: Tab walks through them.
        // The anchors follow the text as the earlier ones are typed into.
        let anchors: Vec<_> = stops
            .iter()
            .filter(|(at, len)| at + len <= inserted)
            .map(|(at, len)| (f.editor.buffer.anchor_at(start + at, ide_buffer::anchor::Bias::Right), f.editor.buffer.anchor_at(start + at + len, ide_buffer::anchor::Bias::Right)))
            .collect();
        let buffer_id = f.editor.buffer.id.0;
        // The end is left-biased: text typed after the snippet is outside it.
        let range = (f.editor.buffer.anchor_at(start, ide_buffer::anchor::Bias::Left), f.editor.buffer.anchor_at(start + inserted, ide_buffer::anchor::Bias::Left));
        self.snippet_stops = (!anchors.is_empty()).then_some(SnippetSession { buffer_id, stops: anchors, range });
        // Edits that come with the item — typically the import line for an
        // auto-import, above the caret.
        if !item.additional_edits.is_empty() {
            self.apply_additional_edits(&uri, &item.additional_edits);
        }
        self.active_file_mut().editor.buffer.end_transaction();
        self.active_file_mut().editor.reveal_cursor();
        // Not resolved yet: the server sends the auto-import edit (and
        // only then) on resolve; apply it when it arrives.
        if item.additional_edits.is_empty() {
            if let Some(raw) = item.raw.clone() {
                self.sync_lsp_after_edit();
                if let Some(lsp) = self.lsps.get(item.server) {
                    lsp.resolve_completion(self.proxy.clone(), uri.clone(), raw, true);
                }
            }
        }
        // Commands that come with an item: re-open the list (CSS after
        // `color: `) or show signature help; real server commands run there.
        if let Some((cmd, args)) = item.command.clone() {
            match cmd.as_str() {
                "editor.action.triggerSuggest" => self.request_completion(),
                "editor.action.triggerParameterHints" => self.maybe_request_signature_help('('),
                c if c.starts_with("editor.") || c.starts_with("_typescript.") && !c.contains("applyCompletion") => {}
                _ => {
                    if let Some(lsp) = self.lsps.get(item.server) {
                        lsp.execute_command(self.proxy.clone(), cmd, args);
                    }
                }
            }
        }
    }

    /// Apply edits elsewhere in the active file (an import at the top) and
    /// keep the caret/selection on the same text.
    fn apply_additional_edits(&mut self, uri: &str, edits: &[lsp::TextEdit]) {
        let sel = *self.active_file().editor.buffer.selections.primary();
        let (cl, _) = self.active_file().editor.buffer.offset_to_line_col(sel.head);
        let mut shift = 0i64;
        for e in edits {
            if (e.end_line as usize) < cl || (e.end_line as usize == cl && e.start_line as usize != cl) {
                let added = e.new_text.matches('\n').count() as i64;
                shift += added - (e.end_line as i64 - e.start_line as i64);
            }
        }
        let (hl, hc) = self.active_file().editor.buffer.offset_to_line_col(sel.head);
        let (al, ac) = self.active_file().editor.buffer.offset_to_line_col(sel.anchor);
        self.apply_text_edits(uri, edits);
        let f = self.active_file_mut();
        let at = |f: &OpenFile, l: usize, c: usize| f.editor.buffer.line_col_to_offset((l as i64 + shift).max(0) as usize, c);
        if let (Some(h), Some(a)) = (at(f, hl, hc), at(f, al, ac)) {
            if h == a {
                f.editor.move_cursor_to(h);
            } else {
                f.editor.set_selections(vec![ide_buffer::selection::Selection::new(a, h)]);
            }
        }
    }

    fn handle_key(&mut self, ev: &KeyInput) -> bool {
        if ev.state != ElementState::Pressed {
            return false;
        }
        // The Timeline's restore confirmation is modal.
        if self.timeline_key(ev) {
            return true;
        }
        // The keymap: chords, and bindings with a `when` (or the user's to
        // an extension command) — `keymap_app.rs`.
        if self.keymap_key(ev) {
            return true;
        }
        // A shortcut an extension contributes (and whose `when` holds)
        // comes before the built-in ones, as in VS Code.
        if self.palette.is_none() && self.menu_bar.open.is_none() && self.onb.sheet.is_none() && self.surface_key(ev) {
            return true;
        }

        // An open menu owns the keyboard: arrows move, Enter runs, Esc
        // closes — and nothing typed lands in the file behind it.
        if let Some(open) = self.menu_bar.open {
            let count = menu::MENUS.len();
            match &ev.logical_key {
                Key::Named(NamedKey::Escape) => self.menu_bar.close(),
                Key::Named(NamedKey::ArrowDown) => self.menu_bar.step(1),
                Key::Named(NamedKey::ArrowUp) => self.menu_bar.step(-1),
                Key::Named(NamedKey::ArrowRight) => {
                    self.menu_bar.switch_to((open + 1) % count);
                    self.menu_bar.step(1);
                }
                Key::Named(NamedKey::ArrowLeft) => {
                    self.menu_bar.switch_to((open + count - 1) % count);
                    self.menu_bar.step(1);
                }
                Key::Named(NamedKey::Enter | NamedKey::Space) => {
                    if let Some(i) = self.menu_bar.selected {
                        let action = menu::MENUS[open].items[i];
                        self.menu_bar.close();
                        self.run_command(action);
                    }
                }
                _ => {}
            }
            self.request_redraw();
            return true;
        }

        // Palette steals focus while it's open.
        if self.palette.is_some() {
            return self.handle_palette_key(ev);
        }
        // ⌃Tab switcher and Open Recent (`tabs.rs`).
        if self.tabs_key(ev) {
            return true;
        }
        // So does the quick text finder (`search_ui.rs`).
        if self.search.quick.is_some() {
            return self.quick_key(ev);
        }
        // The debugger's inline field (breakpoint condition, watch, value).
        if self.dbg.edit.is_some() {
            return self.dbg_field_key(ev);
        }
        // The Test Explorer's filter box.
        if self.tests.ex.focused && self.tests_filter_key(ev) {
            return true;
        }
        // The Problems panel's filter box (`problems_filter.rs`).
        if self.problems_filter.focused && self.problems_filter_key(ev) {
            return true;
        }
        // The inline assistant's field (`inline_assist.rs`). (⌘I in a
        // focused terminal is a context binding, `keymap.rs`.)
        if self.assist_key(ev) {
            return true;
        }
        // Esc leaves Inspect to Source mode (the page's own Esc is handled in it).
        if self.browser.inspect.on && matches!(ev.logical_key, Key::Named(NamedKey::Escape)) && self.modifiers.is_empty() && !self.chat.focused && !self.terminal_focused && self.completion.is_none() {
            self.inspect_set(false);
            return true;
        }

        // The extension sheet is modal: Esc closes it, the arrows and Page
        // keys scroll its README.
        if self.ext.detail.is_some() && self.palette.is_none() {
            if ev.state == ElementState::Pressed {
                let max = self.renderer.as_ref().map(|r| r.ext_readme_max_scroll()).unwrap_or(0);
                if let (Key::Named(k), Some(d)) = (&ev.logical_key, self.ext.detail.as_mut()) {
                    match k {
                        NamedKey::Escape => self.ext.detail = None,
                        NamedKey::ArrowDown => d.scroll = (d.scroll + 1).min(max),
                        NamedKey::ArrowUp => d.scroll = d.scroll.saturating_sub(1),
                        NamedKey::PageDown | NamedKey::Space => d.scroll = (d.scroll + 15).min(max),
                        NamedKey::PageUp => d.scroll = d.scroll.saturating_sub(15),
                        NamedKey::Home => d.scroll = 0,
                        NamedKey::End => d.scroll = max,
                        _ => {}
                    }
                }
            }
            return true;
        }
        if self.sidebar_visible && self.sidebar_view == SidebarView::Extensions && self.ext.focused && !self.chat.focused && !self.terminal_focused && self.palette.is_none() && !self.settings_panel.visible {
            // Shortcuts still work from the search box.
            if let Some(cmd) = commands::lookup(ev, self.modifiers).filter(|c| !c.allowed_while_typing()) {
                let _ = cmd;
            } else if let Some(cmd) = commands::lookup(ev, self.modifiers) {
                self.run_command(cmd);
                return true;
            }
            if ev.state == ElementState::Pressed && self.ext_key(ev) {
                return true;
            }
        }
        // (The settings page, a modal, keeps the keys while it is open.)
        // (Only while the sidebar shows them: ⌘B hides it, keys go back to the editor.)
        if self.sidebar_visible && self.sidebar_view == SidebarView::Search && self.search_focused && !self.settings_panel.visible {
            return self.handle_search_key(ev);
        }
        if self.sidebar_visible && self.sidebar_view == SidebarView::SourceControl && self.git_panel.focused {
            return self.handle_git_panel_key(ev);
        }
        // Go to Symbol steals focus while it's open.
        if self.symbols.is_some() {
            return self.handle_symbols_key(ev);
        }
        // The breadcrumb drop-down, the Outline view while focused.
        if self.outline_key(ev) {
            return true;
        }
        if self.rename_box.is_some() {
            return self.handle_rename_key(ev);
        }
        if self.browser.visible && self.browser.url_focused {
            return self.handle_browser_key(ev);
        }
        if self.browser.visible && self.browser.repl_focused {
            return self.handle_browser_repl_key(ev);
        }
        if self.browser.visible && self.browser.filter_focused {
            return self.handle_browser_filter_key(ev);
        }
        if self.code_actions.is_some() {
            return self.handle_code_actions_key(ev);
        }
        // The terminal's find bar, while it has the keyboard.
        if self.term_find_wants_keys() {
            return self.term_find_key(ev);
        }
        // Find bar steals focus while visible (but its option toggles are
        // global shortcuts), unless the chat prompt, the terminal or the
        // explorer was clicked since: ⌘F or a click on the bar takes it back.
        if self.find.visible && !self.find_lost_keyboard() {
            // (⌥⌘C, Copy Path elsewhere, toggles case here: a context
            // binding, `findInputFocussed`, `keymap.rs`.)
            if let Some(cmd) = commands::lookup(ev, self.modifiers) {
                if matches!(
                    cmd,
                    commands::Command::ToggleFindCase
                        | commands::Command::ToggleFindWholeWord
                        | commands::Command::ToggleFindRegex
                        | commands::Command::ToggleFindInSelection
                        | commands::Command::FindNext
                        | commands::Command::FindPrev
                        | commands::Command::Replace
                        | commands::Command::Find
                        | commands::Command::FindInFiles
                        | commands::Command::CommandPalette
                        | commands::Command::FileFinder
                ) {
                    self.run_command(cmd);
                    return true;
                }
            }
            return self.handle_find_key(ev);
        }

        if self.tree_edit.is_some() {
            return self.handle_tree_edit_key(ev);
        }
        if self.explorer_focused && self.sidebar_visible && self.sidebar_view == SidebarView::Explorer {
            if self.handle_explorer_key(ev) {
                return true;
            }
        }
        // Chat input takes keys only while focused (click it, or open the
        // panel); the editor keeps working with the panel open otherwise.
        if self.chat.visible && self.chat.focused {
            return self.handle_chat_key(ev);
        }
        // (⌘Y / ⌥⌘Y / ⌥⌘Z on a waiting Claude approval are context
        // bindings: `chatApprovalPending`, `keymap.rs`.)

        // Debug Console input: takes keys while focused.
        if self.terminal_visible && self.terminal_focused && self.bottom_tab == BottomTab::DebugConsole {
            return self.handle_debug_console_key(ev);
        }

        // Terminal: takes keys while it has focus (opened, or clicked).
        if self.terminal_visible && self.terminal_focused && self.bottom_tab == BottomTab::Terminal && self.term().is_some() {
            // ⌘← / ⌘→ / ⌘⌫ and Option as Meta, before the shortcuts.
            if self.term_shell_key(ev) {
                return true;
            }
            // ⌃ + a letter is the shell's (⌃R, ⌃K, ⌃L, ⌃T, ⌃J …), not the
            // editor command bound to it (`term_ui.rs`).
            if term_ui::ctrl_key_for_shell(ev, self.modifiers) && self.handle_terminal_key(ev) {
                self.request_redraw();
                return true;
            }
            // ⌘C / ⌘V / ⌘F / ⌘G / ⌘K and tab cycling are context bindings
            // (`terminalFocus`, `keymap.rs`), run before this. Only commands
            // that make sense while typing run from the terminal (VS Code's
            // commandsToSkipShell): the others' bindings carry an implied
            // `!terminalFocus`, so an editing key (⌥⌫, ⌃K, ⌃T, ⌘Z, ⌘/…)
            // never changes the file behind it and goes to the shell.
            if let Some(cmd) = commands::lookup(ev, self.modifiers) {
                self.run_command(cmd);
                return true;
            }
            // Other ⌘ shortcuts: nothing (never typed into the shell).
            if self.modifiers.super_key() && keymap::stroke_of(ev, self.modifiers).is_some_and(keymap::bound_anywhere) {
                return true;
            }
            if self.handle_terminal_key(ev) {
                self.request_redraw();
                return true;
            }
        }

        if self.completion.is_some() {
            let typing = !(self.modifiers.super_key() || self.modifiers.control_key());
            match &ev.logical_key {
                Key::Named(named @ (NamedKey::ArrowDown | NamedKey::ArrowUp)) => {
                    if let Some(c) = &mut self.completion {
                        if !c.items.is_empty() {
                            let n = c.items.len();
                            c.selected = if *named == NamedKey::ArrowDown { (c.selected + 1) % n } else { (c.selected + n - 1) % n };
                        }
                    }
                    // The docs panel shows the highlighted item's details.
                    self.resolve_selected_completion();
                    return true;
                }
                // Inside a snippet being filled in, Tab means "next
                // placeholder" even with the list open (Enter accepts).
                Key::Named(NamedKey::Tab) if !self.modifiers.shift_key() && self.snippet_stops.is_some() && self.snippet_next_stop() => {
                    return true;
                }
                Key::Named(NamedKey::Tab | NamedKey::Enter) => {
                    let item = self.completion.as_ref().and_then(|c| c.items.get(c.selected).cloned());
                    self.completion = None;
                    if let Some(item) = item {
                        self.accept_completion(&item);
                        self.after_buffer_edit();
                    }
                    return true;
                }
                Key::Named(NamedKey::Escape) => {
                    self.completion = None;
                    // In vim's insert mode the same Esc also goes back to
                    // normal mode (as in Vim and Zed), below.
                    if self.vim.as_ref().is_none_or(|v| v.mode != ide_editor::vim::Mode::Insert) {
                        return true;
                    }
                }
                // Typing and Backspace narrow or widen the list; the edit
                // happens below and the popup is re-filtered after it.
                Key::Named(NamedKey::Backspace) => {}
                Key::Character(_) if typing => {}
                _ => self.completion = None,
            }
        }

        // The settings page owns the keyboard while open: typing searches,
        // Esc clears the search, then closes.
        if self.settings_panel.visible {
            let p = &mut self.settings_panel;
            match &ev.logical_key {
                Key::Named(NamedKey::Escape) => {
                    if p.query.is_empty() {
                        p.visible = false;
                    } else {
                        p.query.clear();
                    }
                    p.scroll = 0;
                }
                Key::Named(NamedKey::ArrowDown) => p.scroll += 1,
                Key::Named(NamedKey::ArrowUp) => p.scroll = p.scroll.saturating_sub(1),
                // A page at a time, the ends (`settings_list`: rows shown last frame).
                Key::Named(NamedKey::PageDown) => p.scroll += self.renderer.as_ref().map_or(1, |r| r.settings_list.0.saturating_sub(1).max(1)),
                Key::Named(NamedKey::PageUp) => p.scroll = p.scroll.saturating_sub(self.renderer.as_ref().map_or(1, |r| r.settings_list.0.saturating_sub(1).max(1))),
                Key::Named(NamedKey::Home) if p.query.is_empty() => p.scroll = 0,
                Key::Named(NamedKey::End) if p.query.is_empty() => p.scroll = usize::MAX,
                // ⌘, and ⌘W close the page.
                Key::Character(c) if (self.modifiers.super_key() || self.modifiers.control_key()) && matches!(c.as_str(), "," | "w") => {
                    p.visible = false;
                }
                _ => match p.query_field.key(&mut p.query, ev, self.modifiers, false) {
                    FieldEvent::Edited => p.scroll = 0,
                    // The palette, Go to File, Save and the sidebar still
                    // work over the page (they did nothing).
                    FieldEvent::Ignored => {
                        use commands::Command as C;
                        if let Some(cmd) = commands::lookup(ev, self.modifiers).filter(|c| matches!(c, C::CommandPalette | C::FileFinder | C::Save | C::SaveAll | C::ToggleSidebar | C::ZoomIn | C::ZoomOut | C::ZoomReset)) {
                            self.run_command(cmd);
                        }
                    }
                    _ => {}
                },
            }
            // Never past the last screenful (it was unbounded).
            let max = self.renderer.as_ref().map_or(usize::MAX, |r| r.settings_list.1);
            self.settings_panel.scroll = self.settings_panel.scroll.min(max);
            self.request_redraw();
            return true;
        }

        // A picture has the focus: arrows move it, + / − zoom, shortcuts
        // work, and typing goes nowhere.
        // The Code Canvas has the keyboard while it is up.
        if let Some(handled) = self.canvas_key(ev) {
            return handled;
        }
        // So does the Welcome page.
        if let Some(handled) = self.onb_page_key(ev) {
            return handled;
        }
        if let Some(handled) = self.image_key(ev) {
            return handled;
        }
        if let Some(handled) = self.diff_tab_key(ev) {
            return handled;
        }
        // Vim gets every non-Cmd key first (Cmd/global shortcuts still
        // work in every mode). Insert-mode typing comes back as
        // PassThrough and continues down the normal path.
        // ⌃⇧ + a key with a shortcut of its own (⌃⇧M Resource Meter, ⌃⇧T
        // Timeline) is that shortcut: Vim would take it as plain ⌃M / ⌃T.
        let ctrl_shift_bound = self.modifiers.control_key() && self.modifiers.shift_key() && commands::lookup(ev, self.modifiers).is_some();
        if self.vim.is_some() && !(cfg!(target_os = "macos") && self.modifiers.super_key()) && !self.modifiers.alt_key() && !ctrl_shift_bound {
            if let Some(vk) = vim_key_of(ev, self.modifiers) {
                let outcome = self.vim_handle(vk);
                if outcome == ide_editor::vim::Outcome::Handled {
                    return true;
                }
            }
        }

        // Global keymap.
        if let Some(cmd) = commands::lookup(ev, self.modifiers) {
            // An editing key reaching here from a panel (the Outline view…)
            // must not edit the file behind it (`keymap::edits_editor`).
            if keymap::edits_editor(cmd) && !matches!(self.key_focus(), keymap::Focus::Editor | keymap::Focus::Image | keymap::Focus::Canvas) {
                return true;
            }
            self.run_command(cmd);
            return true;
        }

        if self.hover.is_some() {
            self.hover = None;
        }

        if let Key::Named(named) = &ev.logical_key {
            let primary = self.modifiers.super_key() || self.modifiers.control_key();
            match named {
                NamedKey::Tab if self.ghost.is_some() && !self.modifiers.shift_key() => {
                    if self.accept_ghost() {
                        return true;
                    }
                }
                // A snippet's next placeholder.
                NamedKey::Tab if !self.modifiers.shift_key() && self.snippet_next_stop() => return true,
                NamedKey::Escape if self.snippet_stops.is_some() => {
                    // Leaves the snippet; Esc then does whatever else it does.
                    self.snippet_stops = None;
                }
                NamedKey::Escape if self.ghost.is_some() => {
                    self.ghost = None;
                    self.request_redraw();
                    return true;
                }
                NamedKey::Escape => {
                    if self.settings_panel.visible {
                        self.settings_panel.visible = false;
                        self.request_redraw();
                        return true;
                    }
                    if self.active_file().editor.has_multiple_cursors() {
                        self.active_file_mut().editor.collapse_to_primary();
                    } else if !self.active_file().editor.buffer.selections.primary().is_empty() && self.vim.is_none() {
                        let head = self.active_file().editor.buffer.selections.primary().head;
                        self.active_file_mut().editor.move_cursor_to(head);
                    }
                    self.dismiss_overlays();
                    return true;
                }
                _ => {}
            }

            let extend = self.modifiers.shift_key();
            // Word motion on Alt (macOS) or Ctrl (Win/Linux); document jump
            // on Cmd/Super. Cmd+Left/Right = line start/end (macOS).
            let word = self.modifiers.alt_key() || (self.modifiers.control_key() && !cfg!(target_os = "macos"));
            let cmd_line = cfg!(target_os = "macos") && self.modifiers.super_key();
            let doc = self.modifiers.super_key();
            let para = self.modifiers.control_key() && cfg!(target_os = "macos");
            let tab_w = self.active_file().editor.tab_size() as usize;
            let tab = self.active_file().editor.indent_unit();
            let f = self.active_file_mut();
            let handled = match named {
                NamedKey::Backspace => {
                    f.editor.backspace_smart();
                    true
                }
                NamedKey::Delete => {
                    f.editor.delete_forward();
                    true
                }
                NamedKey::Enter => {
                    if extend {
                        // Shift+Enter: plain newline without auto-indent tricks.
                        f.editor.type_text("\n");
                    } else {
                        f.editor.insert_newline(&tab);
                    }
                    true
                }
                NamedKey::Tab => {
                    if extend {
                        f.editor.dedent(tab_w);
                    } else {
                        f.editor.indent(&tab);
                    }
                    true
                }
                NamedKey::ArrowLeft => {
                    if cmd_line {
                        f.editor.move_home(extend);
                    } else if word {
                        f.editor.move_word_left(extend);
                    } else {
                        f.editor.move_left(extend);
                    }
                    true
                }
                NamedKey::ArrowRight => {
                    if cmd_line {
                        f.editor.move_end(extend);
                    } else if word {
                        f.editor.move_word_right(extend);
                    } else {
                        f.editor.move_right(extend);
                    }
                    true
                }
                NamedKey::ArrowUp => {
                    if doc {
                        f.editor.move_doc_start(extend);
                    } else if para {
                        f.editor.move_paragraph(false, extend);
                    } else {
                        f.editor.move_up(extend);
                    }
                    true
                }
                NamedKey::ArrowDown => {
                    if doc {
                        f.editor.move_doc_end(extend);
                    } else if para {
                        f.editor.move_paragraph(true, extend);
                    } else {
                        f.editor.move_down(extend);
                    }
                    true
                }
                NamedKey::PageUp => {
                    f.editor.move_page_up(extend);
                    true
                }
                NamedKey::PageDown => {
                    f.editor.move_page_down(extend);
                    true
                }
                NamedKey::Home => {
                    if primary {
                        f.editor.move_doc_start(extend);
                    } else {
                        f.editor.move_home(extend);
                    }
                    true
                }
                NamedKey::End => {
                    if primary {
                        f.editor.move_doc_end(extend);
                    } else {
                        f.editor.move_end(extend);
                    }
                    true
                }
                NamedKey::Space if !primary => {
                    f.editor.type_text(" ");
                    if let Some(v) = self.vim.as_mut() {
                        v.observe_inserted_text(" ");
                    }
                    true
                }
                _ => false,
            };
            if handled {
                let f = self.active_file_mut();
                f.editor.reveal_cursor();
                let is_edit = matches!(
                    named,
                    NamedKey::Backspace | NamedKey::Delete | NamedKey::Enter | NamedKey::Tab | NamedKey::Space
                );
                if is_edit {
                    self.after_buffer_edit();
                    if *named == NamedKey::Backspace && self.completion.is_some() {
                        self.sync_lsp_after_edit();
                        self.refilter_completion();
                    }
                } else {
                    // Motions end an undo group.
                    self.active_file_mut().editor.undo_boundary();
                    if let Some(v) = self.vim.as_mut() {
                        let _ = v;
                    }
                }
                return true;
            }
        }

        if let Some(filtered) = commands::typed_text(ev, self.modifiers) {
            let mut chars = filtered.chars();
            let first = chars.next().unwrap();
            if chars.next().is_none() {
                // Single character — apply bracket/quote auto-pairing.
                self.active_file_mut().editor.type_char_autopair(first);
            } else {
                self.active_file_mut().editor.type_text(&filtered);
            }
            if let Some(v) = self.vim.as_mut() {
                v.observe_inserted_text(&filtered);
            }
            self.active_file_mut().editor.reveal_cursor();
            self.after_buffer_edit();
            // The server must see the edit before any request about it.
            self.sync_lsp_after_edit();
            // Entering or moving within a call refreshes signature help;
            // leaving it dismisses.
            match first {
                '(' | ',' => self.maybe_request_signature_help(first),
                ')' => self.signature = None,
                _ => {}
            }
            if matches!(first, '>' | '/') && self.active_settings().auto_close_tags {
                self.auto_close_tag(first);
            }
            self.completion_after_typing(first);
            return true;
        }

        false
    }

    /// Route one key to the vim layer and act on whatever it asked for.
    fn vim_handle(&mut self, key: ide_editor::vim::VimKey) -> ide_editor::vim::Outcome {
        let Some(mut vim) = self.vim.take() else {
            return ide_editor::vim::Outcome::PassThrough;
        };
        let mut host = AppVimHost {
            comment: self.comment_prefix(),
            tab: self.active_file().editor.indent_unit(),
            cmds: Vec::new(),
            lang: syntax::Lang::from_path(&self.active_file().path),
            path: (!self.active_file().untitled).then(|| self.active_file().path.display().to_string()),
            width: self.active_settings().preferred_line_length.max(10) as usize,
        };
        let idx = self.active_idx.min(self.files.len().saturating_sub(1));
        let version_before = self.files[idx].editor.buffer.version();
        if key == ide_editor::vim::VimKey::Esc {
            self.dismiss_overlays();
            self.ghost = None;
        }
        let outcome = vim.handle_key(&mut self.files[idx].editor, key, &mut host);
        if let Some(m) = vim.message.clone() {
            self.vim_message = Some((m, Instant::now() + Duration::from_secs(4)));
        }
        let rel = vim.relative_numbers;
        self.vim = Some(vim);
        if rel != self.user_settings.relative_line_numbers {
            self.user_settings.relative_line_numbers = rel;
            let _ = self.user_settings.save();
        }
        for cmd in host.cmds {
            self.run_host_command(cmd);
        }
        if outcome == ide_editor::vim::Outcome::Handled {
            let f = self.active_file_mut();
            f.editor.reveal_cursor();
            if f.editor.buffer.version() != version_before {
                self.after_buffer_edit();
            }
        }
        outcome
    }

    fn run_host_command(&mut self, cmd: ide_editor::vim::HostCommand) {
        use commands::Command as C;
        use ide_editor::vim::HostCommand as H;
        match cmd {
            H::Save => {
                self.save_active_file();
            }
            H::SaveAll => self.save_all(),
            // Split: `:q` closes the group, like a Vim window.
            H::Quit { .. } if self.group_count > 1 => self.vim_close_window(),
            H::Quit { force } => {
                if force {
                    // Discard changes: mark clean so close_tab won't prompt.
                    self.active_file_mut().editor.buffer.mark_saved();
                }
                if self.active_file().editor.buffer.is_modified() && !force {
                    self.vim_message = Some(("E37: No write since last change (add ! to override)".into(), Instant::now() + Duration::from_secs(4)));
                    return;
                }
                self.close_tab(self.active_idx);
            }
            H::QuitAll { force } => {
                if force {
                    for f in &mut self.files {
                        f.editor.buffer.mark_saved();
                    }
                }
                if !force && self.files.iter().any(|f| f.editor.buffer.is_modified()) {
                    self.vim_message = Some(("E37: No write since last change (add ! to override)".into(), Instant::now() + Duration::from_secs(4)));
                    return;
                }
                self.request_quit();
            }
            H::SaveAndQuit => {
                if self.save_active_file() {
                    if self.group_count > 1 {
                        self.vim_close_window();
                    } else {
                        self.close_tab(self.active_idx);
                    }
                }
            }
            H::Edit(path) => {
                let p = PathBuf::from(&path);
                let p = if p.is_absolute() { p } else { self.workspace_root.join(p) };
                if p.is_file() {
                    self.record_nav();
                    self.open_file_bg(p);
                } else if let Some(parent) = p.parent().filter(|d| d.is_dir()) {
                    let _ = parent;
                    if std::fs::write(&p, "").is_ok() {
                        self.refresh_workspace();
                        self.open_file(p);
                    }
                } else {
                    self.vim_message = Some((format!("E212: Can't open file for writing: {path}"), Instant::now() + Duration::from_secs(4)));
                }
            }
            H::NextTab => self.cycle_tab(1),
            H::PrevTab => self.cycle_tab(-1),
            H::GoToDefinition => self.run_command(C::GoToDefinition),
            H::Hover => self.run_command(C::ShowHover),
            H::References => self.run_command(C::FindReferences),
            H::Rename => self.run_command(C::RenameSymbol),
            H::CodeActions => self.run_command(C::CodeActions),
            H::Format => self.run_command(C::FormatDocument),
            H::NavBack => self.nav_back(),
            H::NavForward => self.nav_forward(),
            H::ToggleTerminal => self.toggle_terminal(),
            H::CommandPalette => self.open_palette(PaletteMode::Commands),
            H::GoToSymbol => self.open_symbols(),
            H::FileFinder => self.open_palette(PaletteMode::Files),
            H::SetOption { name, on } => match name.as_str() {
                "relativenumber" => {
                    self.user_settings.relative_line_numbers = on;
                    self.persist_settings();
                }
                "number" | "wrap" => self.vim_set_option(&name, on),
                "ignorecase" | "hlsearch" | "list" => {
                    self.vim_message = Some((format!(":set {name} — not supported yet"), Instant::now() + Duration::from_secs(3)));
                }
                _ => {
                    self.vim_message = Some((format!("E518: Unknown option: {name}"), Instant::now() + Duration::from_secs(3)));
                }
            },
            H::Message(m) => self.vim_message = Some((m, Instant::now() + Duration::from_secs(4))),
            H::Error(m) => self.vim_message = Some((m, Instant::now() + Duration::from_secs(4))),
            H::Shell(cmd) => {
                self.run_in_terminal(&format!("!{cmd}"), &cmd);
            }
            // Windows, Problems, changes, jumps… (`vim_app.rs`).
            other => self.vim_host_command(other),
        }
    }

    /// Copy every selection (or the whole current line if nothing is
    /// selected) to the system clipboard. When `cut` is set, also delete it.
    fn clipboard_copy(&mut self, cut: bool) {
        let (text, linewise) = self.active_file().editor.copy_text();
        if text.is_empty() {
            return;
        }
        if let Ok(mut cb) = crate::clip::Clipboard::new() {
            let _ = cb.set_text(text);
        }
        self.clipboard_linewise = linewise;
        let f = self.active_file_mut();
        if cut {
            if linewise {
                f.editor.delete_line();
            } else {
                f.editor.backspace();
            }
            f.editor.reveal_cursor();
            self.after_buffer_edit();
        }
    }

    /// Insert the system clipboard text at every cursor (replacing any
    /// selection). Text copied linewise (no selection) pastes as whole
    /// lines above the cursor line, like VS Code/Zed.
    fn clipboard_paste(&mut self) {
        let text = match crate::clip::Clipboard::new().and_then(|mut c| c.get_text()) {
            Ok(t) => t,
            Err(_) => return,
        };
        if text.is_empty() {
            return;
        }
        let linewise = self.clipboard_linewise && text.ends_with('\n');
        self.active_file_mut().editor.paste(&text, linewise);
        self.active_file_mut().editor.reveal_cursor();
        self.after_buffer_edit();
    }

    /// If the active buffer's version advanced past its `last_lsp_version`,
    /// push a `didChange` to the LSP.
    fn sync_lsp_after_edit(&mut self) {
        // The git gutter tracks the same edits, so piggyback on this hook.
        // Cheap when nothing changed: `diff_file` is coalesced by the worker.
        if self.active_file().editor.buffer.version() > self.active_file().last_lsp_version {
            self.refresh_git_diff();
            // An edit: its servers are not idle (and wake if they sleep).
            self.res_note_edit();
        }
        if self.active_file().is_doc() {
            self.push_lsp_change(self.active_idx);
        }
        // Breakpoints move with the lines they are on.
        self.dbg_follow_edits(self.active_idx);
    }

    /// Route a left-click hit. Returns whether anything happened (caller can
    /// trigger a redraw).
    fn handle_left_click(&mut self, x: f32, y: f32) -> bool {
        // A click outside the explorer takes the keyboard away from it, and
        // finishes an in-place rename / new file (as VS Code does on blur).
        let in_explorer = self.sidebar_visible
            && self.sidebar_view == SidebarView::Explorer
            && x >= renderer::ACTIVITY_W
            && self.renderer.as_ref().is_some_and(|r| x < r.sidebar_w);
        if !in_explorer {
            self.explorer_focused = false;
        }
        if self.tree_edit.is_some() && !self.explorer_click_hits_edit(x, y) {
            self.explorer_commit_edit();
        }
        // Editor panes (`panes_app.rs`): a divider drags; a click in
        // another pane's text, gutter or breadcrumbs focuses that pane
        // first (its tabs focus it by switching). (Not through the Code
        // Canvas drawn over them: that would switch files and fly the map.)
        let on_canvas = (self.canvas.visible && self.canvas_view().contains(x, y)) || self.onb_page_under_mouse() || self.onb.sheet.is_some();
        if self.group_count > 1 && self.menu_bar.open.is_none() && self.palette.is_none() && !on_canvas {
            let (div, g) = match self.renderer.as_ref() {
                Some(r) => (r.pane_divider_at(x, y), r.pane_at(x, y).filter(|&g| y >= r.pane_rect(g).1 + renderer::TAB_H)),
                None => (None, None),
            };
            if let Some(d) = div {
                self.pane_divider_drag = Some(d);
                self.dragging_splitter = Some(DragSplitter::Groups);
                return true;
            }
            if let Some(g) = g.filter(|&g| g != self.focused_group()) {
                self.focus_group(g);
                self.focus_editor();
                self.sync_viewport();
            }
        }
        // An open menu is modal: the click picks an item or another menu,
        // or just dismisses it. It never reaches whatever is underneath.
        if self.menu_bar.open.is_some() {
            let hit = self.renderer.as_mut().and_then(|r| r.hit_test_menu(x, y, &self.menu_bar));
            match hit {
                Some(HitTarget::MenuLabel(i)) => self.menu_bar.toggle(i),
                Some(HitTarget::MenuItem(m, i)) => {
                    let action = menu::MENUS[m].items[i];
                    self.menu_bar.close();
                    self.run_command(action);
                }
                _ => self.menu_bar.close(),
            }
            self.request_redraw();
            return true;
        }
        // Overlays are drawn last, so they are hit-tested first. This is also
        // what stops a click on an open modal from reaching the editor behind
        // it and moving the cursor.
        let overlay_hit = self
            .renderer
            .as_ref()
            .and_then(|r| r.hit_test_overlay(x, y));
        // A click anywhere but on the chat popup (or the button that opened
        // it) dismisses the popup.
        if self.chat.menu.is_some() && !matches!(overlay_hit, Some(OverlayHit::ChatMenuPick(_) | OverlayHit::ChatMenuOpen(_) | OverlayHit::ChatMenuBody)) {
            self.chat.menu = None;
            self.request_redraw();
        }
        self.dbg_click_outside(overlay_hit);
        self.outline_click_outside(x, overlay_hit);
        self.tests_click_outside(overlay_hit);
        self.problems_filter_click_outside(overlay_hit);
        self.assist_click_outside(overlay_hit);
        if let Some(hit) = overlay_hit {
            tracing::debug!("overlay click {:?} at ({x:.0},{y:.0})", hit);
            match hit {
                OverlayHit::ChatMenuBody => {}
                OverlayHit::ToastButton(id) => self.toast_button(id),
                OverlayHit::TabPopup(h) => self.tabs_popup_click(h),
                OverlayHit::CtxItem(i) => {
                    let (action, path) = match self.ctx_menu.take() {
                        Some(m) => (m.items.get(i).copied(), m.path),
                        None => (None, None),
                    };
                    if let Some(a) = action {
                        self.run_ctx_action(a, path);
                    }
                }
                OverlayHit::Lightbulb(line) => self.lightbulb_click(line),
                OverlayHit::StickyLine(line) => {
                    self.record_nav();
                    let indent = self.active_file().editor.buffer.line(line as usize).map(|l| l.chars().take_while(|c| c.is_whitespace() && *c != '\n').count()).unwrap_or(0);
                    self.goto_line_col(line, indent as u32);
                    let ed = &mut self.active_file_mut().editor;
                    ed.viewport.top_line = line.saturating_sub(2);
                }
                OverlayHit::BranchPicker => self.open_branch_picker(),
                OverlayHit::ChatToolToggle(i) => {
                    if let Some(c) = self.chat.tools.get_mut(&i) {
                        c.expanded = !c.expanded;
                    }
                }
                OverlayHit::ChatPermission(i, decision) => {
                    let rid = self.chat.asks.get(&i).filter(|a| a.state == ai::AskState::Pending).map(|a| a.request_id.clone());
                    if let Some(rid) = rid {
                        self.close_review_tabs(&rid);
                    }
                    if let Some(a) = self.chat.asks.get_mut(&i) {
                        if a.state == ai::AskState::Pending {
                            let allow = decision > 0;
                            let always = if decision == 2 { a.suggestion.as_ref() } else { None };
                            self.claude.respond_permission(&a.request_id, allow, &a.input, always);
                            a.state = match decision {
                                0 => ai::AskState::Denied,
                                2 => ai::AskState::AlwaysAllowed,
                                _ => ai::AskState::Allowed,
                            };
                            // "Always" for edits switches the session to
                            // auto-accept; reflect it in the mode chip.
                            if let Some(m) = always.and_then(|s| s["mode"].as_str()) {
                                self.chat.claude_mode = m.to_string();
                            }
                        }
                    }
                    self.chat_awake_sync();
                }
                OverlayHit::ChatX(h) => {
                    self.chat_extras_click(h);
                    // Keep / Reject in the bar change what the editor shows.
                    self.agent_review_sync();
                }
                OverlayHit::ChatCopyMessage(i) => {
                    if let Some(m) = self.chat.messages.get(i) {
                        let text = m.content.clone();
                        self.set_clipboard(&text);
                        self.toast(ToastKind::Info, "Copied reply");
                    }
                }
                OverlayHit::ChatCopyCode(i, n) => {
                    let code = self.chat.messages.get(i).and_then(|m| renderer::markdown_code_block(&m.content, n));
                    if let Some(code) = code {
                        self.set_clipboard(&code);
                        self.toast(ToastKind::Info, "Copied code");
                    }
                }
                OverlayHit::RestartLsp => {
                    // Asleep or not started: start it rather than restart
                    // everything.
                    if !self.res_start_active_now() {
                        self.restart_language_servers();
                    }
                }
                OverlayHit::Resource(h) => self.res_click(h),
                OverlayHit::StatusResources => self.res_toggle(),
                OverlayHit::HostStatus(i) => self.host_status_click(i),
                OverlayHit::ActivityExt(i) => self.surface_show_container(i, true),
                OverlayHit::ExtViewTab(i) => self.surface_pick_view(i),
                OverlayHit::ExtTreeRow(i) => self.surface_tree_click(i, false),
                OverlayHit::ExtTreeTwistie(i) => self.surface_tree_click(i, true),
                OverlayHit::ExtTitleBtn(i) => self.surface_button(i, false),
                OverlayHit::ExtViewBtn(i) => self.surface_button(i, true),
                OverlayHit::OutputChannel(i) => {
                    self.host.channel = i;
                    self.host.output_scroll = 0;
                    self.request_redraw();
                }
                OverlayHit::StatusEncoding => self.open_encoding_picker(PickKind::ReopenEncoding),
                OverlayHit::StatusInlineCompletions => self.toggle_inline_completions(),
                OverlayHit::StatusEndOfLine => self.run_command(commands::Command::ChangeEndOfLine),
                OverlayHit::StatusIndentation => self.run_command(commands::Command::ChangeIndentation),
                OverlayHit::StatusFlutterDevice => self.open_flutter_device_picker(),
                OverlayHit::StatusWebServer => {
                    if self.dev_urls.is_empty() {
                        self.open_live_preview();
                    } else {
                        self.open_dev_server();
                    }
                }
                OverlayHit::StatusHotReload => self.flutter_reload(false, true),
                OverlayHit::MarkdownPreview => self.open_markdown_preview(),
                OverlayHit::SvgPreview => self.open_svg_preview(),
                OverlayHit::ImageAct(idx, act) => self.image_act(idx, act),
                OverlayHit::DiffTab(h) => self.diff_tab_hit(h),
                OverlayHit::Canvas(hit) => self.canvas_click(hit, x, y),
                OverlayHit::Onb(hit) => self.onb_click(hit),
                OverlayHit::StatusImageZoom => self.open_image_zoom_picker(),
                OverlayHit::ReviewDecision(allow) => self.decide_active_review(allow),
                OverlayHit::ConflictAction(line, which) => self.accept_conflict(line, which),
                OverlayHit::LineNote(line, idx) => self.line_note_clicked(line, idx),
                OverlayHit::LiveValuesChip => self.toggle_live_values(),
                OverlayHit::Profile(h) => self.profile_click(h),
                OverlayHit::Tests(h) => self.tests_click(h),
                OverlayHit::Inspect(h) => self.inspect_click(h),
                OverlayHit::ChatMenuOpen(kind) => self.chat_open_menu(kind),
                OverlayHit::ChatMenuPick(i) => self.chat_menu_pick(i),
                OverlayHit::ChatRemoveImage(i) => {
                    if i < self.chat.images.len() {
                        self.chat.images.remove(i);
                    }
                }
                OverlayHit::CommandCenter => self.open_palette(PaletteMode::Files),
                OverlayHit::AskClaudeToDebug => self.claude_debug_ask(),
                OverlayHit::ClaudeDebug(k) => self.claude_debug_click(k),
                OverlayHit::Dbg(h) => self.dbg_click(h),
                OverlayHit::ToggleSidebarBtn => self.run_command(commands::Command::ToggleSidebar),
                OverlayHit::ToggleBottomBtn => self.run_command(commands::Command::ToggleTerminal),
                OverlayHit::ToggleRightBtn => self.run_command(commands::Command::ToggleChat),
                OverlayHit::ClosePalette => self.close_palette(),
                OverlayHit::CloseSearch => self.close_search(),
                OverlayHit::CloseSymbols => self.close_symbols(),
                OverlayHit::CloseSettings => self.settings_panel.visible = false,
                OverlayHit::CloseChat => self.chat.visible = false,
                OverlayHit::CloseTerminal => self.terminal_visible = false,
                OverlayHit::Timeline(h) => self.timeline_click(h),
                OverlayHit::BottomTabMore(mask) => {
                    // The tabs the strip left out, as a menu under the "…".
                    let items: Vec<CtxAction> = renderer::BOTTOM_TABS.iter().enumerate().filter(|(i, _)| mask & (1 << i) != 0).map(|(_, t)| CtxAction::ShowPanel(*t)).collect();
                    self.ctx_menu = Some(CtxMenu { x, y: y + 8.0, items, path: None });
                }
                OverlayHit::BottomTab(tab) => self.show_bottom_tab(tab),
                OverlayHit::TerminalTab(i) => {
                    if i < self.terminals.len() {
                        self.active_term = i;
                        self.bottom_tab = BottomTab::Terminal;
                        self.focus_editor();
                        self.terminal_focused = true;
                    }
                }
                OverlayHit::TerminalTabClose(i) => self.kill_terminal(i),
                OverlayHit::NewTerminal => {
                    self.new_terminal(None);
                }
                OverlayHit::KillTerminal => self.kill_terminal(self.active_term),
                OverlayHit::SettingAct(idx, dir) => self.apply_setting_action(idx, dir as i32),
                OverlayHit::SettingCat(c) => {
                    self.settings_panel.category = c;
                    self.settings_panel.query.clear();
                    self.settings_panel.scroll = 0;
                }
                OverlayHit::SettingsOpenJson => {
                    self.settings_panel.visible = false;
                    let _ = self.user_settings.save();
                    self.open_file(Settings::path());
                }
                OverlayHit::SettingsOpenProjectJson => self.open_project_settings(),
                OverlayHit::CodeAction(i) => {
                    if let Some(m) = &mut self.code_actions {
                        m.selected = i;
                    }
                    self.apply_selected_code_action();
                }
                OverlayHit::ProblemsFilter(k) => self.problems_filter_click(Some(k)),
                OverlayHit::ProblemsFilterField => self.problems_filter_click(None),
                OverlayHit::ProblemOpen(row, _) => {
                    if let Some(p) = self.problem_rows_shown().get(row).cloned() {
                        self.open_file(p.path.clone());
                        self.goto_line_col(p.line, p.col);
                        self.active_file_mut().editor.scroll_cursor(ide_editor::editor::ScrollTo::Center);
                    }
                }
                OverlayHit::CloseFind => self.close_find(),
                OverlayHit::FindToggleCase => self.run_command(commands::Command::ToggleFindCase),
                OverlayHit::FindToggleWord => self.run_command(commands::Command::ToggleFindWholeWord),
                OverlayHit::FindToggleRegex => self.run_command(commands::Command::ToggleFindRegex),
                OverlayHit::FindToggleSelection => self.run_command(commands::Command::ToggleFindInSelection),
                OverlayHit::FindToggleReplace => {
                    self.find.replace_mode = !self.find.replace_mode;
                    if !self.find.replace_mode {
                        self.find.focus_replace = false;
                    }
                }
                OverlayHit::FindNext => self.find_next(),
                OverlayHit::FindPrev => self.find_prev(),
                OverlayHit::PaletteRow(i) => {
                    if let Some(p) = self.palette.as_mut() {
                        p.selected = i;
                    }
                    self.palette_accept();
                }
                OverlayHit::ModalBackdrop => {
                    // Clicking outside a modal dismisses it, innermost first.
                    if self.ctx_menu.is_some() {
                        self.ctx_menu = None;
                    } else if self.palette.is_some() {
                        self.close_palette();
                    } else if self.symbols.is_some() {
                        self.close_symbols();
                    } else if self.settings_panel.visible {
                        self.settings_panel.visible = false;
                    }
                }
                OverlayHit::Activity(SidebarView::Extensions) => self.show_extensions(),
                OverlayHit::Activity(view) => self.set_sidebar_view(view),
                OverlayHit::ExtFocusSearch => {
                    self.focus_editor();
                    self.ext.focused = true;
                }
                OverlayHit::ExtCategory(i) => {
                    if let Some(cat) = ext::market::Category::ALL.get(i as usize) {
                        self.ext_set_category(*cat);
                    }
                }
                OverlayHit::ExtOpen(i) => self.ext_open_item(i),
                OverlayHit::ExtRowAct(i, act) => {
                    if let Some(ext_ui::ExtItem::Row(row)) = self.ext.items.get(i) {
                        let id = row.id.clone();
                        self.ext_act(&id, act);
                    }
                }
                OverlayHit::ExtLoadMore => self.ext_load_more(),
                OverlayHit::ExtDetailClose => self.ext_close_detail(),
                OverlayHit::ExtDetailAct(act) => {
                    if let Some(id) = self.ext.detail.as_ref().map(|d| d.id.clone()) {
                        self.ext_act(&id, act);
                    }
                }
                OverlayHit::ExtLink(i) => {
                    if let Some((_, url)) = self.ext.detail.as_ref().and_then(|d| ext_ui::detail_links(d).into_iter().nth(i as usize)) {
                        open_in_browser(&url);
                    }
                }
                OverlayHit::ActivityChat => self.toggle_chat(),
                OverlayHit::ActivityBrowser => self.toggle_browser(),
                OverlayHit::BrowserFocusUrl => {
                    self.browser.repl_focused = false;
                    self.browser.filter_focused = false;
                    self.browser.url_focused = true;
                    self.search_focused = false;
                    self.git_panel.focused = false;
                }
                OverlayHit::BrowserGo => self.browser_go(),
                OverlayHit::BrowserBack => self.web.back(),
                OverlayHit::BrowserForward => self.web.forward(),
                OverlayHit::BrowserReload => self.web.reload(),
                OverlayHit::BrowserDevtools => {
                    let opening = !self.web.devtools_open();
                    self.web.devtools();
                    if opening {
                        // Into a window of its own once it has loaded,
                        // rather than docked over the IDE.
                        let now = Instant::now();
                        self.devtools_detach = vec![now + Duration::from_millis(500), now + Duration::from_millis(1200), now + Duration::from_millis(2500)];
                    }
                }
                OverlayHit::BrowserStop => {
                    self.web.run_js("window.stop()");
                    self.browser.loading = false;
                }
                OverlayHit::BrowserExternal => self.open_in_default_browser(),
                OverlayHit::BrowserDevice => {
                    self.browser.device = self.browser.device.next();
                    let msg = match self.browser.device.width() {
                        Some(w) => format!("Page width {w:.0} px"),
                        None => "Page fills the panel".to_string(),
                    };
                    self.browser.status.clear();
                    self.toast(ToastKind::Info, msg);
                }
                OverlayHit::BrowserTab(t) => {
                    if self.browser.tab != t {
                        self.browser.tab = t;
                        self.browser.filter.clear();
                        self.browser.filter_field = FieldState::default();
                    }
                    self.browser.strip_collapsed = false;
                }
                OverlayHit::BrowserClear => {
                    let tab = self.browser.tab;
                    self.browser.clear_tab(tab);
                }
                OverlayHit::BrowserStripToggle => self.browser.strip_collapsed = !self.browser.strip_collapsed,
                OverlayHit::BrowserStripResize => self.dragging_splitter = Some(DragSplitter::BrowserStrip),
                OverlayHit::BrowserLevel(i) => {
                    self.browser.level_filter = LogFilter::ALL[i as usize % LogFilter::ALL.len()];
                    self.browser.console_scroll = 0;
                }
                OverlayHit::BrowserNetFilter(i) => {
                    self.browser.net_filter = NetFilter::ALL[i as usize % NetFilter::ALL.len()];
                    self.browser.network_scroll = 0;
                }
                OverlayHit::BrowserFilterFocus => {
                    self.focus_editor();
                    self.browser.filter_focused = true;
                }
                OverlayHit::BrowserReplFocus => {
                    self.focus_editor();
                    self.browser.repl_focused = true;
                }
                OverlayHit::BrowserConsoleRow(id) => {
                    let b = &mut self.browser;
                    if b.selected == Some(id) {
                        // A second click on a long entry opens / closes it.
                        if !b.expanded.remove(&id) {
                            b.expanded.insert(id);
                        }
                    } else {
                        b.selected = Some(id);
                        if b.console.iter().find(|m| m.id == id).is_some_and(|m| m.text.contains('\n')) && !b.expanded.contains(&id) {
                            b.expanded.insert(id);
                        }
                    }
                }
                OverlayHit::BrowserNetRow(id) => {
                    self.browser.net_selected = Some(id);
                    self.browser.detail_scroll = 0;
                }
                OverlayHit::BrowserDetailBack => {
                    self.browser.net_selected = None;
                    self.browser.detail_scroll = 0;
                }
                OverlayHit::CloseBrowser => self.set_browser_visible(false),
                OverlayHit::ActivitySettings => self.toggle_settings(),
                OverlayHit::Search(hit) => self.search_click(hit),
                OverlayHit::Quick(hit) => self.quick_click(hit),
                OverlayHit::Ssr(hit) => self.ssr_click(hit),
                OverlayHit::Keymap(hit) => self.keymap_editor_click(hit),
                OverlayHit::TermFind(hit) => self.term_find_click(hit),
                OverlayHit::Lsp(hit) => self.lsp_click(hit),
                OverlayHit::Outline(hit) => self.outline_click(hit),
                OverlayHit::GitFocusCommit => {
                    self.git_panel.focused = true;
                    self.search_focused = false;
                }
                OverlayHit::GitCommit => self.git_commit(),
                OverlayHit::GitMore(h) => self.git_hit(h, x, y),
                OverlayHit::Review(h) => self.agent_review_hit(h),
                OverlayHit::Assist(h) => self.assist_click(h),
                OverlayHit::GitStageAll => self.git_stage(Vec::new()),
                OverlayHit::GitUnstageAll => self.git_unstage(Vec::new()),
                OverlayHit::GitStage(i) => {
                    if let Some(e) = self.git_status.entries.get(i) {
                        let p = e.path.clone();
                        self.git_stage(vec![p]);
                    }
                }
                OverlayHit::GitUnstage(i) => {
                    if let Some(e) = self.git_status.entries.get(i) {
                        let p = e.path.clone();
                        self.git_unstage(vec![p]);
                    }
                }
                OverlayHit::GitOpen(i) => {
                    // Like VS Code: a changed file opens as its diff.
                    if let Some(e) = self.git_status.entries.get(i) {
                        let (p, staged) = (e.path.clone(), e.staged);
                        self.open_diff(p, staged);
                    }
                }
                OverlayHit::GitOpenFileAt(i) => {
                    if let Some(e) = self.git_status.entries.get(i) {
                        let p = e.path.clone();
                        if p.is_file() {
                            self.open_file_bg(p);
                        }
                    }
                }
                OverlayHit::GitDiscardAt(i) => {
                    if let Some(e) = self.git_status.entries.get(i) {
                        let p = e.path.clone();
                        self.git_discard(vec![p]);
                    }
                }
                OverlayHit::GitDiscardAllBtn => self.git_discard(Vec::new()),
                OverlayHit::GitRemote(op) => self.git_remote(op),
                OverlayHit::ChatFocusInput => {
                    self.focus_editor();
                    self.chat.focused = true;
                    self.chat_forms_blur();
                }
                OverlayHit::ChatStop => self.chat_stop(),
                OverlayHit::ChatSend => self.chat_send(),
                OverlayHit::ChatToggleContext => {
                    self.chat.include_context = !self.chat.include_context;
                }
                // A new conversation beside the others (`/clear` resets this one).
                OverlayHit::ChatNew => self.threads_new(),
                OverlayHit::Threads(h) => self.threads_click(h),
                OverlayHit::ToggleAiProvider => {
                    self.chat.provider = self.chat.provider.next();
                    self.chat.model_picker_open = false;
                    self.chat.menu = None;
                    self.chat_warm_up();
                    // Fetch models the first time Copilot is selected while
                    // already signed in.
                    if matches!(self.chat.provider, ai::Provider::Copilot)
                        && matches!(self.chat.copilot_auth, ai::CopilotAuth::SignedIn { .. })
                        && self.chat.copilot_models.is_empty()
                    {
                        if let Some(bridge) = self.ai.as_ref() {
                            bridge.copilot_list_models(self.proxy.clone());
                        }
                    }
                }
                OverlayHit::ToggleModelPicker => {
                    self.chat.model_picker_open = !self.chat.model_picker_open;
                }
                OverlayHit::ChatScroll(delta) => {
                    self.chat.scroll_lines = (self.chat.scroll_lines as i64 + delta as i64).max(0) as usize;
                }
                OverlayHit::SelectModel(i) => {
                    if let Some(m) = self.chat.copilot_models.get(i) {
                        self.chat.copilot_model = Some(m.id.clone());
                    }
                    self.chat.model_picker_open = false;
                }
                OverlayHit::CopilotSignIn => {
                    if let Some(bridge) = self.ai.as_ref() {
                        bridge.copilot_sign_in(self.proxy.clone());
                    }
                }
                OverlayHit::CopilotSignOut => {
                    if let Some(bridge) = self.ai.as_ref() {
                        bridge.copilot_sign_out(self.proxy.clone());
                    }
                }
                OverlayHit::CopilotOpenVerification => {
                    // Copy the code and open the page — the two things the
                    // user has to do next, in one click.
                    if let ai::CopilotAuth::AwaitingUser {
                        user_code,
                        verification_uri,
                    } = self.chat.copilot_auth.clone()
                    {
                        if let Ok(mut cb) = crate::clip::Clipboard::new() {
                            let _ = cb.set_text(user_code);
                        }
                        open_in_browser(&verification_uri);
                    }
                }
                OverlayHit::TerminalBody => {
                    // ⌘-click opens the link under the pointer.
                    if self.modifiers.super_key() && self.term_link_click(x, y) {
                        self.request_redraw();
                        return true;
                    }
                    // The find bar lets go of the keyboard.
                    self.term_ui.find.focused = false;
                    // Focus the terminal and start a selection: one click
                    // by character, two by word, three by line. (Every
                    // panel lets go: the commit box kept the typing.)
                    self.focus_editor();
                    self.terminal_focused = true;
                    let cell = self.renderer.as_ref().and_then(|r| r.terminal_cell_at(x, y));
                    if let (Some((row, col)), true) = (cell, self.term().is_some()) {
                        let now = Instant::now();
                        let count = match self.term_last_click {
                            Some((at, r0, c0, n)) if now.duration_since(at) < Duration::from_millis(400) && r0 == row && c0.abs_diff(col) <= 1 => (n % 3) + 1,
                            _ => 1,
                        };
                        self.term_last_click = Some((now, row, col, count));
                        let Some(t) = self.term() else { return true };
                        let kind = match count {
                            2 => terminal::SelectKind::Word,
                            3 => terminal::SelectKind::Line,
                            _ => terminal::SelectKind::Simple,
                        };
                        if self.modifiers.shift_key() && count == 1 && t.selection_text().is_some() {
                            t.select_update(row, col);
                        } else {
                            t.select_start(row, col, kind);
                        }
                        self.dragging_terminal = true;
                    }
                }
                // Body click: consumed so it cannot fall through, no action.
                OverlayHit::Consume => return false,
                OverlayHit::FindBarBody => self.find_take_keyboard(),
            }
            self.request_redraw();
            return true;
        }

        // Menu bar gets first crack — labels at the top + open dropdowns.
        if let Some(r) = self.renderer.as_mut() {
            if let Some(hit) = r.hit_test_menu(x, y, &self.menu_bar) {
                match hit {
                    HitTarget::MenuLabel(i) => {
                        self.menu_bar.toggle(i);
                        self.request_redraw();
                        return true;
                    }
                    HitTarget::MenuItem(m, i) => {
                        let action = menu::MENUS[m].items[i];
                        self.menu_bar.close();
                        self.run_command(action);
                        return true;
                    }
                    HitTarget::None => {
                        // Click in menu strip background — close any open
                        // dropdown.
                        if self.menu_bar.open.is_some() {
                            self.menu_bar.close();
                            self.request_redraw();
                            return true;
                        }
                        // Empty title-bar space moves the window; a
                        // double-click zooms it, as in any macOS title bar.
                        if let Some(win) = self.window.as_ref() {
                            let now = Instant::now();
                            let double = self.last_title_click.is_some_and(|t| now.duration_since(t) < Duration::from_millis(400));
                            if double {
                                win.set_maximized(!win.is_maximized());
                                self.last_title_click = None;
                            } else {
                                self.last_title_click = Some(now);
                                let _ = win.drag_window();
                            }
                        }
                        return false;
                    }
                    _ => {}
                }
            } else if self.menu_bar.open.is_some() {
                // Clicked anywhere outside the menu — close dropdown.
                self.menu_bar.close();
                self.request_redraw();
            }
        }
        // Clicks that fall inside the visible terminal panel focus it —
        // don't move the editor cursor.
        if self.terminal_visible && self.is_in_terminal_panel(x, y) {
            self.focus_editor();
            self.terminal_focused = true;
            self.request_redraw();
            return false;
        }
        // Keep the minimap's own hover repaint live and out of the editor's
        // click path — handled via `HitTarget::Minimap` below.
        // Same for the chat / browser panel.
        if self.right_panel_open() {
            if let Some(r) = self.renderer.as_ref() {
                let (w, _) = r.window_dims();
                if renderer::is_in_chat_panel(x, w, r.chat_panel_w) {
                    return false;
                }
            }
        }

        // A diff tab maps its own rows (`diff_tab.rs`).
        if self.diff_tab_mouse_down(x, y) {
            return true;
        }
        let active_idx = self.active_idx;
        // A folded region's `⋯` marker unfolds it.
        if let Some(header) = self.renderer.as_ref().and_then(|r| r.hit_fold_pill(x, y)) {
            self.files[active_idx].editor.unfold_line(header);
            return true;
        }
        let top_line = self.files[active_idx].editor.viewport.top_line;
        let line_count = self.files[active_idx].editor.buffer.line_count() as u32;
        // The scrollbar works in display rows when lines wrap.
        let scroll_total = self.scroll_total();
        let debug_frames = self
            .debug
            .as_ref()
            .filter(|d| d.state == DebugState::Stopped)
            .map(|d| d.stack_frames.len())
            .unwrap_or(0);
        let debug_var_flat = self
            .debug
            .as_ref()
            .filter(|d| d.state == DebugState::Stopped)
            .map(|d| dap::flatten_var_tree(&d.variables).len())
            .unwrap_or(0);
        let right_open = self.right_panel_open();
        let Some(renderer) = self.renderer.as_mut() else {
            return false;
        };
        // Only the view actually on screen gets its rows hit-tested; the
        // others report zero rows so a click can't land on hidden content.
        let (tree_rows, debug_frames, debug_var_flat) = match self.sidebar_view {
            SidebarView::Explorer => (self.tree.rows.len(), 0, 0),
            SidebarView::Debug => (0, debug_frames, debug_var_flat),
            _ => (0, 0, 0),
        };
        let hit = renderer.hit_test(
            x,
            y,
            self.files.len(),
            tree_rows,
            self.sidebar_scroll,
            top_line,
            line_count.max(scroll_total),
            debug_frames,
            debug_var_flat,
            self.terminal_visible,
            right_open,
        );
        // A picture fills the whole editor area of its tab: no gutter,
        // scrollbar or minimap to hit; pressing on it drags it.
        if self.files[self.active_idx].image.is_some() && matches!(hit, HitTarget::Editor | HitTarget::Gutter(_) | HitTarget::Scrollbar | HitTarget::Minimap) {
            return self.image_mouse_down(x, y);
        }
        match hit {
            HitTarget::SplitterSidebar => {
                self.dragging_splitter = Some(DragSplitter::Sidebar);
                true
            }
            HitTarget::SplitterTerminal => {
                self.dragging_splitter = Some(DragSplitter::Terminal);
                true
            }
            HitTarget::SplitterChat => {
                self.dragging_splitter = Some(DragSplitter::Chat);
                true
            }
            HitTarget::Minimap => {
                self.dragging_minimap = true;
                // The minimap spans the same track as the scrollbar, so the
                // same y-to-line mapping applies.
                if let Some(top) =
                    renderer.scrollbar_y_to_top_line(y, scroll_total, right_open)
                {
                    self.set_scroll_top(top);
                }
                true
            }
            HitTarget::Scrollbar => {
                self.dragging_scrollbar = true;
                // Jump immediately so a click on the track scrolls there.
                if let Some(top) =
                    renderer.scrollbar_y_to_top_line(y, scroll_total, right_open)
                {
                    self.set_scroll_top(top);
                }
                true
            }
            HitTarget::Tab(idx) => {
                self.focus_editor();
                self.tabs_tab_clicked(idx);
                self.switch_tab(idx);
                self.dragging_tab = Some((idx, x));
                self.tab_drag_moved = false;
                true
            }
            HitTarget::TabClose(idx) => {
                // A pinned tab's button unpins it.
                if !self.tabs_close_button(idx) {
                    self.close_tab(idx);
                }
                true
            }
            HitTarget::FileTree(idx) => {
                // Selection now (⌘ / ⇧ extend it); open or expand on
                // release, unless it became a drag (`explorer.rs`).
                self.explorer_mouse_down(idx, x, y);
                true
            }
            HitTarget::NewFileButton => {
                self.explorer_start_new(false, None);
                true
            }
            HitTarget::NewFolderButton => {
                self.explorer_start_new(true, None);
                true
            }
            HitTarget::CollapseAllButton => {
                self.tree.collapse_all();
                self.request_redraw();
                true
            }
            HitTarget::Gutter(naive_line) => {
                self.focus_editor();
                // The hit test maps rows as if nothing were folded; map the
                // row through the display lines instead.
                let ed = &self.files[active_idx].editor;
                let row = naive_line.saturating_sub(ed.viewport.top_line) as usize;
                // Rows of expanded hunks are not lines.
                let Ok(row) = self.renderer.as_ref().map_or(Ok(row), |r| r.text_row_of(row)) else { return true };
                let disp = ed.display_rows(row + 1);
                let line = disp.get(row).map(|r| r.line).unwrap_or(naive_line);
                let on_fold_col = self.renderer.as_ref().is_some_and(|r| r.is_fold_column(x));
                if on_fold_col {
                    self.files[active_idx].editor.toggle_fold(line);
                } else {
                    self.files[active_idx].toggle_breakpoint(line);
                    self.sync_breakpoints(active_idx);
                }
                self.touched_input();
                true
            }
            HitTarget::DebugVariable(idx) => {
                // Resolve the flat index → tree path → toggle expand. If
                // expanding and we don't have children yet, fetch them.
                let Some(sess) = self.debug.as_mut() else {
                    return false;
                };
                let flat = dap::flatten_var_tree(&sess.variables);
                let Some((path, _depth, _node)) = flat.get(idx).map(|t| (t.0.clone(), t.1, t.2))
                else {
                    return false;
                };
                let Some(node) = find_var_node_mut(&mut sess.variables, &path) else {
                    return false;
                };
                if node.variables_reference == 0 {
                    return false; // leaf
                }
                if node.expanded {
                    node.expanded = false;
                } else if let Some(_) = &node.children {
                    node.expanded = true;
                } else {
                    let vref = node.variables_reference;
                    if let Some(dap) = self.dap.as_ref() {
                        dap.request_variable_children(self.proxy.clone(), vref, path);
                    }
                    return true;
                }
                true
            }
            HitTarget::DebugFrame(idx) => {
                if let (Some(dap), Some(sess)) = (self.dap.as_ref(), self.debug.as_ref()) {
                    if let Some(frame) = sess.stack_frames.get(idx) {
                        let frame_id = frame.id;
                        // Also auto-jump to that frame's source location.
                        let path = frame.source.as_ref().and_then(|s| s.path.clone());
                        let line = frame.line.saturating_sub(1);
                        dap.request_variables_for_frame(self.proxy.clone(), frame_id);
                        if let Some(p) = path {
                            if let Some(fidx) = self.find_open_file_by_path(&p) {
                                self.active_idx = fidx;
                                if let Some(off) = self.files[fidx]
                                    .editor
                                    .buffer
                                    .line_col_to_offset(line as usize, 0)
                                {
                                    self.files[fidx].editor.move_cursor_to(off);
                                    self.files[fidx].editor.reveal_cursor();
                                }
                            }
                        }
                    }
                }
                true
            }
            HitTarget::Editor => {
                // (Inline rather than `focus_editor()`: `renderer` is borrowed.)
                self.search_focused = false;
                self.git_panel.focused = false;
                self.chat.focused = false;
                self.terminal_focused = false;
                self.browser.url_focused = false;
                self.browser.repl_focused = false;
                self.browser.filter_focused = false;
                // Move cursor to clicked position. Shift extends; otherwise
                // a fresh cursor + anchor. We also start dragging so a
                // following CursorMoved updates the selection head.
                let Some((line, col)) =
                    renderer.pixel_to_buffer_pos(&self.files[active_idx].editor, &self.files[active_idx].inlays, x, y)
                else {
                    return false;
                };
                // Cmd+click (Ctrl+click elsewhere): go to definition.
                let primary_click = if cfg!(target_os = "macos") { self.modifiers.super_key() } else { self.modifiers.control_key() };
                if primary_click && !self.modifiers.alt_key() {
                    if let Some(off) = self.files[active_idx].editor.buffer.line_col_to_offset(line as usize, col as usize) {
                        self.files[active_idx].editor.move_cursor_to(off);
                    }
                    self.request_definition();
                    return true;
                }
                // Cmd+Alt+click: the definition in the pane to the right.
                if primary_click && self.modifiers.alt_key() && !self.modifiers.shift_key() {
                    if let Some(off) = self.files[active_idx].editor.buffer.line_col_to_offset(line as usize, col as usize) {
                        self.files[active_idx].editor.move_cursor_to(off);
                    }
                    self.open_definition_to_side();
                    return true;
                }
                // Alt+click: add (or remove) a cursor.
                if self.modifiers.alt_key() && !self.modifiers.shift_key() {
                    if let Some(off) = self.files[active_idx].editor.buffer.line_col_to_offset(line as usize, col as usize) {
                        self.files[active_idx].editor.toggle_cursor_at(off);
                        self.files[active_idx].editor.undo_boundary();
                    }
                    self.touched_input();
                    return true;
                }
                // Alt+Shift+drag: column selection.
                if self.modifiers.alt_key() && self.modifiers.shift_key() {
                    let anchor = self.files[active_idx].editor.buffer.selections.primary().anchor;
                    let (al, ac) = self.files[active_idx].editor.buffer.offset_to_line_col(anchor);
                    self.dragging_column = Some((al, ac));
                    self.dragging_editor = true;
                    self.apply_column_selection(line as usize, col as usize);
                    return true;
                }

                // Count rapid same-spot clicks: 2 = word, 3 = line.
                const MULTI_CLICK_MS: u128 = 400;
                const MULTI_CLICK_SLOP: f32 = 4.0;
                let now = Instant::now();
                let count = match self.last_click {
                    Some((t, lx, ly, n))
                        if now.duration_since(t).as_millis() <= MULTI_CLICK_MS
                            && (lx - x).abs() <= MULTI_CLICK_SLOP
                            && (ly - y).abs() <= MULTI_CLICK_SLOP =>
                    {
                        (n % 3) + 1
                    }
                    _ => 1,
                };
                self.last_click = Some((now, x, y, count));

                let f = &mut self.files[active_idx];
                let Some(off) = f
                    .editor
                    .buffer
                    .line_col_to_offset(line as usize, col as usize)
                else {
                    return false;
                };

                if count == 2 {
                    // Select the word under the click.
                    let (ws, we) = word_bounds(&f.editor.buffer, off);
                    f.editor.set_selection(ide_buffer::selection::Selection::new(ws, we));
                    if let Some(v) = self.vim.as_mut() {
                        v.on_mouse(&mut self.files[active_idx].editor);
                    }
                    self.request_redraw();
                    return true;
                }
                if count == 3 {
                    f.editor.move_cursor_to(off);
                    f.editor.select_line();
                    if let Some(v) = self.vim.as_mut() {
                        v.on_mouse(&mut self.files[active_idx].editor);
                    }
                    self.request_redraw();
                    return true;
                }

                if self.modifiers.shift_key() {
                    // Extend: keep current anchor, move head to click.
                    let primary = *f.editor.buffer.selections.primary();
                    f.editor.set_selection(ide_buffer::selection::Selection::new(primary.anchor, off));
                } else {
                    f.editor.move_cursor_to(off);
                }
                f.editor.undo_boundary();
                if let Some(v) = self.vim.as_mut() {
                    v.on_mouse(&mut self.files[active_idx].editor);
                }
                self.dragging_editor = true;
                self.dismiss_overlays();
                self.touched_input();
                true
            }
            HitTarget::None => false,
            // Menu + splitter hits are intercepted earlier; cover them so
            // the match is total.
            HitTarget::MenuLabel(_) | HitTarget::MenuItem(_, _) => false,
            HitTarget::SplitterSidebar
            | HitTarget::SplitterTerminal
            | HitTarget::SplitterChat => false,
        }
    }

    /// Returns true when (x,y) is inside the visible terminal panel area.
    /// Used to suppress editor-cursor moves on terminal clicks.
    fn is_in_terminal_panel(&self, x: f32, y: f32) -> bool {
        let Some(r) = self.renderer.as_ref() else {
            return false;
        };
        let (w, h) = r.window_dims();
        let y0 = h - renderer::STATUS_BAR_H - r.terminal_panel_h;
        let y1 = h - renderer::STATUS_BAR_H;
        let x1 = w - if self.right_panel_open() { r.chat_panel_w } else { 0.0 };
        x >= r.sidebar_w && x < x1 && y >= y0 && y < y1
    }

    /// Quit gracefully: save any dirty files (so we don't lose edits the
    /// way `std::process::exit(0)` would), then close the window. Beats the
    /// "lost work" surprise the audit flagged.
    fn request_quit(&mut self) {
        if !self.confirm_discard_or_save_all("quitting") {
            return;
        }
        self.flush_pending_save();
        self.save_session();
        if let Some(w) = &self.window {
            w.set_visible(false);
        }
        std::process::exit(0);
    }

    /// Unsaved buffers stand between the user and `what` (quitting, opening
    /// another folder). Ask once: save them all, discard them, or cancel.
    /// Returns false when the user cancelled (or a save failed), so the
    /// caller must not go ahead. Nothing is ever written without the user
    /// choosing "Save".
    fn confirm_discard_or_save_all(&mut self, what: &str) -> bool {
        // Hot exit keeps them for the next launch: nothing to ask.
        if self.hot_exit_takes_over() {
            return true;
        }
        let dirty: Vec<usize> = (0..self.files.len()).filter(|&i| self.files[i].editor.buffer.is_modified()).collect();
        if dirty.is_empty() {
            return true;
        }
        if !dialogs_enabled() {
            // Scripted test runs can't answer a dialog: discard.
            return true;
        }
        let names: Vec<String> = dirty.iter().take(6).map(|&i| self.files[i].display_name()).collect();
        let mut list = names.join(", ");
        if dirty.len() > names.len() {
            list.push_str(&format!(" and {} more", dirty.len() - names.len()));
        }
        let res = rfd::MessageDialog::new()
            .set_title("Unsaved changes")
            .set_description(format!("Save changes to {list} before {what}?\n\nChoosing No discards them."))
            .set_buttons(rfd::MessageButtons::YesNoCancel)
            .show();
        match res {
            rfd::MessageDialogResult::No => true,
            rfd::MessageDialogResult::Yes => {
                let active = self.active_idx;
                let mut ok = true;
                for i in dirty {
                    // `save_active_file` asks for a location for untitled
                    // buffers; cancelling that cancels the whole thing.
                    self.active_idx = i;
                    if !self.save_active_file() {
                        ok = false;
                        break;
                    }
                }
                self.active_idx = active.min(self.files.len().saturating_sub(1));
                ok
            }
            _ => false,
        }
    }

    /// Translate the current hover position into the OS cursor icon — text
    /// I-beam over editable code, resize handles over splitters, pointer
    /// over clickables, default otherwise. Called from CursorMoved so the
    /// cursor reacts immediately as the user moves around.
    fn update_cursor_icon(&self, x: f32, y: f32) {
        let Some(window) = self.window.as_ref() else { return };
        let Some(r) = self.renderer.as_ref() else { return };

        let debug_frames = self
            .debug
            .as_ref()
            .filter(|d| d.state == DebugState::Stopped)
            .map(|d| d.stack_frames.len())
            .unwrap_or(0);
        let debug_var_flat = self
            .debug
            .as_ref()
            .filter(|d| d.state == DebugState::Stopped)
            .map(|d| dap::flatten_var_tree(&d.variables).len())
            .unwrap_or(0);

        // Floating UI (settings, palette, popups, panels, title-bar buttons)
        // is hit-tested first, exactly like clicks are — otherwise the cursor
        // comes from whatever sits underneath (the editor's I-beam).
        if let Some(hit) = r.hit_test_overlay(x, y) {
            let icon = match hit {
                OverlayHit::BrowserFocusUrl
                | OverlayHit::Search(search_ui::SearchZone::Focus(_))
                | OverlayHit::Ssr(ssr_ui::SsrHit::Focus(_))
                | OverlayHit::GitFocusCommit
                | OverlayHit::ChatFocusInput => CursorIcon::Text,
                OverlayHit::Consume if self.terminal_visible && self.is_in_terminal_panel(x, y) => CursorIcon::Text,
                OverlayHit::TerminalBody if self.term_ui.link.is_some() => CursorIcon::Pointer,
                OverlayHit::TerminalBody | OverlayHit::TermFind(term_ui::TermFindHit::Field) => CursorIcon::Text,
                OverlayHit::Consume | OverlayHit::ModalBackdrop | OverlayHit::FindBarBody => CursorIcon::Default,
                OverlayHit::Canvas(canvas::CanvasHit::Body) if self.canvas.panning => CursorIcon::Grabbing,
                OverlayHit::Canvas(canvas::CanvasHit::Body) => CursorIcon::Default,
                OverlayHit::Onb(onboarding::OnbHit::CloneUrl | onboarding::OnbHit::CloneDir) => CursorIcon::Text,
                OverlayHit::Onb(onboarding::OnbHit::Page | onboarding::OnbHit::Backdrop | onboarding::OnbHit::Consume) => CursorIcon::Default,
                _ => CursorIcon::Pointer,
            };
            window.set_cursor(Cursor::Icon(icon));
            return;
        }

        // A divider between panes (`panes_app.rs`).
        if let Some(d) = r.pane_divider_at(x, y).filter(|_| self.group_count > 1) {
            window.set_cursor(Cursor::Icon(if d.axis == panes::Axis::Row { CursorIcon::EwResize } else { CursorIcon::NsResize }));
            return;
        }
        // Splitters first (cheapest hit-test, matches the priority in
        // handle_left_click).
        let icon = if let Some(menu_hit) = {
            // Borrow as &mut isn't possible from &self; hit_test_menu needs
            // &mut self because of font metric caching. Skip the menu hit
            // here and rely on label rectangles being inside the bar y range.
            None::<HitTarget>
        } {
            let _ = menu_hit;
            CursorIcon::Default
        } else {
            let hit = r.hit_test(
                x,
                y,
                self.files.len(),
                self.tree.rows.len(),
                self.sidebar_scroll,
                self.files[self.active_idx].editor.viewport.top_line,
                self.files[self.active_idx].editor.buffer.line_count() as u32,
                debug_frames,
                debug_var_flat,
                self.terminal_visible,
                self.right_panel_open(),
            );
            let image_cursor = self.image_cursor();
            match hit {
                HitTarget::Editor | HitTarget::Gutter(_) | HitTarget::Scrollbar | HitTarget::Minimap if image_cursor.is_some() => match image_cursor {
                    Some((_, true)) => CursorIcon::Grabbing,
                    Some((true, false)) => CursorIcon::Grab,
                    _ => CursorIcon::Default,
                },
                HitTarget::SplitterSidebar | HitTarget::SplitterChat => CursorIcon::EwResize,
                HitTarget::SplitterTerminal => CursorIcon::NsResize,
                HitTarget::Tab(_)
                | HitTarget::TabClose(_)
                | HitTarget::FileTree(_)
                | HitTarget::DebugFrame(_)
                | HitTarget::DebugVariable(_)
                | HitTarget::Gutter(_)
                | HitTarget::MenuLabel(_)
                | HitTarget::MenuItem(_, _)
                | HitTarget::NewFileButton
                | HitTarget::NewFolderButton
                | HitTarget::CollapseAllButton => CursorIcon::Pointer,
                HitTarget::Scrollbar | HitTarget::Minimap => CursorIcon::Default,
                HitTarget::Editor => CursorIcon::Text,
                // Another pane's text (a click focuses it there).
                HitTarget::None if r.pane_at(x, y).is_some_and(|g| g != self.focused_group() && x >= r.pane_rect(g).0 + r.gutter_of(g) && y >= r.pane_rect(g).1 + renderer::TAB_H + renderer::BREADCRUMB_H) => CursorIcon::Text,
                HitTarget::None => CursorIcon::Default,
            }
        };
        window.set_cursor(Cursor::Icon(icon));
    }

    /// Resize a panel as the user drags its splitter. Sidebar follows mouse
    /// X directly; terminal panel-top follows mouse Y inverted (drag up =
    /// taller panel); chat panel-left follows mouse X inverted.
    fn update_splitter_drag(&mut self, kind: DragSplitter, x: f32, y: f32) {
        let Some(r) = self.renderer.as_mut() else { return };
        let (w, h) = r.window_dims();
        match kind {
            DragSplitter::Sidebar => r.set_sidebar_w(x),
            DragSplitter::Groups => {
                let _ = r;
                self.drag_pane_divider(x, y);
            }
            DragSplitter::Terminal => {
                let new_h = h - renderer::STATUS_BAR_H - y;
                r.set_terminal_h(new_h);
            }
            DragSplitter::Chat => {
                let new_w = w - x;
                r.set_chat_w(new_w);
            }
            DragSplitter::BrowserStrip => {
                let _ = (w, h);
                if let Some((top, bottom)) = r.browser_panel_span() {
                    self.browser.strip_collapsed = false;
                    self.browser.strip_h = (bottom - y).clamp(64.0, (bottom - top - 120.0).max(64.0));
                }
            }
        }
        self.request_redraw();
    }

    /// Scroll the active editor to match the scrollbar thumb dragged to `y`.
    fn update_scrollbar_drag(&mut self, y: f32) {
        self.scroll_direct(self.active_idx);
        let line_count = self.scroll_total();
        let chat_visible = self.right_panel_open();
        let Some(r) = self.renderer.as_ref() else { return };
        if let Some(top) = r.scrollbar_y_to_top_line(y, line_count, chat_visible) {
            self.set_scroll_top(top);
            self.request_redraw();
        }
    }

    /// Update selection head while dragging in the editor (called from
    /// CursorMoved when `dragging_editor` is true).
    fn update_drag_selection(&mut self, x: f32, y: f32) {
        let active_idx = self.active_idx;
        self.scroll_direct(active_idx);
        let Some(renderer) = self.renderer.as_mut() else {
            return;
        };
        let Some((line, col)) =
            renderer.pixel_to_buffer_pos(&self.files[active_idx].editor, &self.files[active_idx].inlays, x, y)
        else {
            return;
        };
        if self.dragging_column.is_some() {
            self.apply_column_selection(line as usize, col as usize);
            self.request_redraw();
            return;
        }
        let f = &mut self.files[active_idx];
        let Some(off) = f
            .editor
            .buffer
            .line_col_to_offset(line as usize, col as usize)
        else {
            return;
        };
        let primary = *f.editor.buffer.selections.primary();
        if primary.head != off {
            f.editor.set_selection(ide_buffer::selection::Selection::new(primary.anchor, off));
            if let Some(v) = self.vim.as_mut() {
                v.on_mouse(&mut self.files[active_idx].editor);
            }
            self.request_redraw();
        }
    }

    /// Alt+Shift+drag: one selection per line between the anchor and the
    /// pointer, all spanning the same columns.
    fn apply_column_selection(&mut self, line: usize, col: usize) {
        let Some((al, ac)) = self.dragging_column else { return };
        let f = &mut self.files[self.active_idx];
        let (l0, l1) = (al.min(line), al.max(line));
        let mut sels = Vec::new();
        for l in l0..=l1 {
            let len = f
                .editor
                .buffer
                .line(l)
                .map(|s| s.trim_end_matches(['\n', '\r']).chars().count())
                .unwrap_or(0);
            let a = f.editor.buffer.line_col_to_offset(l, ac.min(len)).unwrap_or(0);
            let h = f.editor.buffer.line_col_to_offset(l, col.min(len)).unwrap_or(a);
            sels.push(ide_buffer::selection::Selection::new(a, h));
        }
        // Primary = the line under the pointer.
        if line >= l0 {
            let idx = line - l0;
            let p = sels.remove(idx.min(sels.len() - 1));
            sels.push(p);
        }
        f.editor.set_selections(sels);
    }
}

impl ApplicationHandler<UserEvent> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }

        let title = onboarding::window_title(&self.workspace_root);
        // `IDE2_WINDOW_SIZE=WxH` (test hook) overrides the initial size.
        let size = std::env::var("IDE2_WINDOW_SIZE")
            .ok()
            .and_then(|v| {
                let (w, h) = v.split_once('x')?;
                Some(LogicalSize::new(w.parse::<f64>().ok()?, h.parse::<f64>().ok()?))
            })
            .unwrap_or(INITIAL_SIZE);
        let attrs = Window::default_attributes()
            .with_title(title)
            .with_inner_size(size)
            // Below this the panels no longer have room to stand side by
            // side.
            .with_min_inner_size(LogicalSize::new(880.0, 520.0))
            .with_active(!background_launch());
        // One unified title bar (like VS Code / Zed): the app's top row is the
        // title bar, the traffic lights sit inside it.
        #[cfg(target_os = "macos")]
        let attrs = {
            use winit::platform::macos::WindowAttributesExtMacOS;
            attrs
                .with_titlebar_transparent(true)
                .with_title_hidden(true)
                .with_fullsize_content_view(true)
        };
        // Where this folder's window was last time (`tabs.rs`).
        let attrs = self.tabs_window_attrs(attrs, event_loop);
        startup_mark("resumed");
        let window = match event_loop.create_window(attrs) {
            Ok(w) => Arc::new(w),
            Err(e) => {
                tracing::error!("create_window failed: {e}");
                event_loop.exit();
                return;
            }
        };

        #[cfg(target_os = "macos")]
        if background_launch() {
            hide_background_window(&window);
        }
        startup_mark("window");
        let mut renderer = match pollster::block_on(Renderer::new(window.clone())) {
            Ok(r) => r,
            Err(e) => {
                tracing::error!("renderer init failed: {e:#}");
                event_loop.exit();
                return;
            }
        };
        renderer.apply_settings(&self.user_settings);
        // The file icon theme chosen from an installed extension, and the
        // grammars of extension languages.
        if let Some(Ok(theme)) = self.ext_registry.load_icon_theme() {
            renderer.set_icon_theme(Some(theme));
        }
        let (langs, sources) = self.ext_registry.grammar_setup();
        renderer.set_grammars(langs, sources);
        // The macOS menu bar (the in-window menus are then hidden); built
        // right after the first frame, which it would otherwise delay.
        #[cfg(target_os = "macos")]
        if std::env::var_os("IDE2_IN_WINDOW_MENUS").is_none() {
            renderer.native_menus = true;
            self.native_menu_due = true;
        }
        let proxy = self.proxy.clone();
        renderer.set_syntax_waker(std::sync::Arc::new(move || {
            let _ = proxy.send_event(UserEvent::Redraw);
        }));
        startup_mark("renderer");

        // Dead keys (⌥E E → é) and CJK input methods arrive as
        // `WindowEvent::Ime`; plain typing still comes as key presses.
        window.set_ime_allowed(true);
        self.window = Some(window);
        self.renderer = Some(renderer);
        self.zen_after_window();

        // Reload a cached Copilot token so sign-in survives a restart. The
        // `window.is_some()` guard above means this runs once per launch.
        if let Some(bridge) = self.ai.as_ref() {
            bridge.restore_copilot_auth(self.proxy.clone());
        }
    }

    fn user_event(&mut self, _event_loop: &ActiveEventLoop, event: UserEvent) {
        let _probe = perf_probe::span("user_event", perf_probe::label(&event), false);
        let _trace = perf_probe::event_trace(&self.redraw_asks, &event);
        match event {
            UserEvent::Diagnostics {
                file_uri,
                server,
                diagnostics,
            } => {
                // One publication, kept for the Problems panel (columns as
                // sent) and in each open view of the file (columns in
                // chars). The event's own list is moved into the last place
                // that needs it, so a file that isn't open costs no copy.
                self.diag_gen += 1;
                let views: Vec<usize> = (0..self.files.len()).filter(|&i| self.files[i].is_doc() && lsp::same_uri(&self.files[i].uri, &file_uri)).collect();
                let mut diagnostics = Some(diagnostics);
                if let Some(path) = lsp::file_uri_to_path(&file_uri) {
                    let e = self.project_diags.entry(file_uri.clone()).or_insert_with(|| (path, Vec::new()));
                    e.1.retain(|d| d.server != server);
                    let list = diagnostics.as_ref().map(|d| d.len()).unwrap_or(0);
                    if views.is_empty() {
                        e.1.extend(diagnostics.take().into_iter().flatten());
                    } else if list > 0 {
                        e.1.extend(diagnostics.iter().flatten().cloned());
                    }
                    if e.1.is_empty() {
                        self.project_diags.remove(&file_uri);
                    }
                }
                // Route by URI to the matching open file; replace only what
                // this server reported (TypeScript's and ESLint's coexist).
                // No `break`: the same file open in both groups shows the
                // diagnostics in each.
                for (k, &i) in views.iter().enumerate() {
                    let f = &mut self.files[i];
                    f.diagnostics.retain(|d| d.server != server);
                    let mut diagnostics = if k + 1 == views.len() { diagnostics.take().unwrap_or_default() } else { diagnostics.clone().unwrap_or_default() };
                    // UTF-16 columns → characters; an ASCII line needs
                    // no conversion (nor a copy of the line). Lines repeat
                    // (sorted publications): the last answer is reused.
                    let rope = f.editor.buffer.rope();
                    let mut last: Option<(u32, bool)> = None;
                    let mut to_char = |line: u32, col: u32| -> u32 {
                        let l = line as usize;
                        if l >= rope.len_lines() {
                            return col;
                        }
                        let ascii = match last {
                            Some((ln, a)) if ln == line => a,
                            _ => {
                                let s = rope.line(l);
                                let a = s.len_bytes() == s.len_chars();
                                last = Some((line, a));
                                a
                            }
                        };
                        if ascii { col } else { lsp::utf16_to_char_col(&rope.line(l).to_string(), col) }
                    };
                    for d in &mut diagnostics {
                        d.start_col = to_char(d.start_line, d.start_col);
                        d.end_col = to_char(d.end_line, d.end_col);
                    }
                    let was_sorted = f.diagnostics.is_empty();
                    f.diagnostics.extend(diagnostics);
                    // Servers publish in order: sort only when needed.
                    if !(was_sorted && f.diagnostics.windows(2).all(|w| (w[0].start_line, w[0].start_col) <= (w[1].start_line, w[1].start_col))) {
                        f.diagnostics.sort_by_key(|d| (d.start_line, d.start_col));
                    }
                }
                self.host_forward_diagnostics(&file_uri, server);
                self.request_redraw();
            }
            UserEvent::InlayHints { file_uri, version, start_line, end_line, hints } => {
                if let Some(f) = self.files.iter_mut().find(|f| f.uri == file_uri) {
                    // Only if the buffer hasn't moved on since we asked.
                    if f.editor.buffer.version() == version {
                        // A settle re-ask that changed nothing draws nothing
                        // (the retries run while the window is idle).
                        let mut changed = false;
                        if let Some(mut hints) = hints {
                            let before = f.inlays.clone();
                            // The server's columns are UTF-16 units (an
                            // emoji is two): char columns, as drawn.
                            for h in &mut hints {
                                if let Some(t) = f.editor.buffer.line(h.line as usize).filter(|t| !t.is_ascii()) {
                                    h.col = lsp::utf16_to_char_col(&t, h.col);
                                }
                            }
                            // Replace what we had for that range, keep the rest.
                            f.inlays.retain(|h| h.color.is_some() || h.line < start_line || h.line >= end_line);
                            f.inlays.extend(hints);
                            f.inlays.sort_by_key(|h| (h.line, h.col));
                            f.drop_inlays_on_long_lines();
                            f.inlay_version = version;
                            f.inlay_lines = f.editor.buffer.line_count();
                            changed = f.inlays != before;
                        }
                        // A server that is still indexing answers with
                        // nothing, or with half the types unknown. Ask
                        // again a few times, backing off, so the hints
                        // settle without the user having to edit the file.
                        const SETTLE_MS: [u64; 5] = [1200, 2500, 5000, 10_000, 20_000];
                        if let Some(&ms) = SETTLE_MS.get(self.inlay_retries as usize) {
                            self.inlay_retries += 1;
                            self.inlay_requested = None;
                            self.inlay_due = Some(Instant::now() + Duration::from_millis(ms));
                            self.inlay_settle_at = Some((version, f.editor.viewport.top_line));
                        }
                        if changed {
                            self.request_redraw();
                        }
                    }
                }
            }
            UserEvent::HoverResult {
                file_uri,
                line,
                col,
                contents,
                seq,
                server,
            } => {
                // Only show hover if it's still on the active file, and only
                // the latest request's answers; several servers' answers to
                // it are shown together.
                if lsp::same_uri(&self.active_file().uri, &file_uri) && seq == self.hover_seq {
                    match self.hover.as_mut() {
                        // Problems shown already: the text goes under them.
                        Some(h) if h.seq == seq && h.contents.trim().is_empty() => {
                            h.contents = contents;
                            h.servers.push(server);
                        }
                        Some(h) if h.seq == seq => {
                            if !h.servers.contains(&server) && !h.contents.contains(contents.trim()) {
                                // The file's main server's answer goes first.
                                let main = self.lsp_keys_for(&self.active_file().path).first().copied();
                                let h = self.hover.as_mut().expect("hover");
                                h.contents = if main == Some(server) { format!("{contents}\n\n---\n\n{}", h.contents) } else { format!("{}\n\n---\n\n{contents}", h.contents) };
                                h.servers.push(server);
                            }
                        }
                        _ => {
                            self.hover = Some(HoverPopup { line, col, contents, seq, servers: vec![server], diags: Vec::new() });
                        }
                    }
                    self.request_redraw();
                }
            }
            UserEvent::CompletionResult { file_uri, server, anchor_line, anchor_col, mut items, incomplete } => {
                // LSP columns → characters.
                let line_text = self.active_file().editor.buffer.line(anchor_line as usize).unwrap_or_default();
                let anchor_col = lsp::utf16_to_char_col(&line_text, anchor_col);
                for it in &mut items {
                    if let Some((l, c)) = it.replace_start {
                        if l == anchor_line {
                            it.replace_start = Some((l, lsp::utf16_to_char_col(&line_text, c)));
                        }
                    }
                }
                // Still relevant? Same file, same line, and the caret has
                // only moved forward through the word since we asked.
                let (line, start, col) = self.word_start_at_cursor();
                let relevant = lsp::same_uri(&self.active_file().uri, &file_uri) && line as u32 == anchor_line && col as u32 >= anchor_col && start as u32 <= anchor_col;
                if relevant {
                    let answered = items.len();
                    // Merge with what other servers already answered (one
                    // list for TypeScript, Tailwind and Emmet); a server's
                    // new answer replaces its old one.
                    match self.completion.as_mut() {
                        Some(c) if c.anchor_line == anchor_line && c.anchor_col == start as u32 => {
                            c.all.retain(|i| i.server != server);
                            c.all.extend(items);
                            c.incomplete |= incomplete;
                        }
                        _ if items.is_empty() => {}
                        _ => {
                            self.completion = Some(CompletionPopup {
                                anchor_line,
                                anchor_col: start as u32,
                                items: Vec::new(),
                                selected: 0,
                                all: items,
                                incomplete,
                                resolve_sent: Default::default(),
                            });
                        }
                    }
                    if self.completion.is_some() {
                        let before = self.completion.as_ref().and_then(|c| c.items.get(c.selected)).map(|i| (i.server, i.label.clone()));
                        self.refilter_completion();
                        // Keep the highlighted item when a slower server's
                        // answer arrives under the user's eyes.
                        if let (Some((sv, label)), Some(c)) = (before, self.completion.as_mut()) {
                            if let Some(i) = c.items.iter().position(|i| i.server == sv && i.label == label) {
                                c.selected = i;
                            }
                        }
                        self.resolve_selected_completion();
                    }
                    // A server with few items: words below them (`word_complete.rs`).
                    self.words_after_answer(server, answered);
                    self.request_redraw();
                }
            }
            UserEvent::CompletionResolved { file_uri, server, label, documentation, detail, additional_edits, apply } => {
                if !lsp::same_uri(&self.active_file().uri, &file_uri) {
                    // A different file is showing now.
                } else if apply {
                    if !additional_edits.is_empty() {
                        self.apply_additional_edits(&file_uri, &additional_edits);
                        self.sync_lsp_after_edit();
                    }
                } else if let Some(c) = self.completion.as_mut() {
                    for it in c.items.iter_mut().chain(c.all.iter_mut()).filter(|i| i.server == server && i.label == label) {
                        if documentation.is_some() {
                            it.documentation = documentation.clone();
                        }
                        if detail.is_some() {
                            it.detail = detail.clone();
                        }
                        if !additional_edits.is_empty() {
                            it.additional_edits = additional_edits.clone();
                        }
                        // Resolved: no need to ask again on accept.
                        it.raw = None;
                    }
                }
                self.request_redraw();
            }
            UserEvent::CodeActionResolved { action } => {
                self.apply_code_action(action);
            }
            UserEvent::SourceActionResult { file_uri, server, action, then_save } => {
                let is_active = lsp::same_uri(&self.active_file().uri, &file_uri);
                match action {
                    Some(a) if is_active => {
                        let _ = server;
                        self.apply_code_action(a);
                    }
                    None if !then_save => self.toast(ToastKind::Info, "Nothing to change"),
                    _ => {}
                }
                if then_save && self.save_after_format.as_deref() == Some(file_uri.as_str()) {
                    self.sync_lsp_after_edit();
                    if let Some(i) = self.files.iter().position(|f| f.uri == file_uri) {
                        let prev = self.active_idx;
                        self.active_idx = i;
                        self.save_active_after_fixes();
                        self.active_idx = prev;
                    }
                }
            }
            UserEvent::DocumentColors { file_uri, server, version, mut colors } => {
                if let Some(f) = self.files.iter_mut().find(|f| lsp::same_uri(&f.uri, &file_uri)) {
                    if f.editor.buffer.version() == version {
                        for h in &mut colors {
                            h.col = lsp::utf16_to_char_col(&f.editor.buffer.line(h.line as usize).unwrap_or_default(), h.col);
                        }
                        f.colors.retain(|(s, _)| *s != server);
                        if !colors.is_empty() {
                            f.colors.push((server, colors));
                        }
                        f.rebuild_color_hints();
                        self.request_redraw();
                    }
                }
            }
            UserEvent::LspApplyEdit { edits, label, reply } => {
                if edits.iter().all(|(_, e)| e.is_empty()) {
                    reply.send(serde_json::json!({ "applied": true }));
                } else {
                    let label = if label.is_empty() { "Applied edits".to_string() } else { label };
                    self.apply_workspace_edits(&edits, &label);
                    self.sync_lsp_after_edit();
                    reply.send(serde_json::json!({ "applied": true }));
                }
                self.request_redraw();
            }
            UserEvent::LspExited { lang } => self.on_lsp_exited(lang),
            UserEvent::LspDiagnosticRefresh { lang } => {
                let _ = lang;
                for f in self.files.iter_mut() {
                    f.pulled_version = None;
                }
            }
            UserEvent::TsserverRequest { from, id, command, args } => {
                match (self.lsps.get("typescript"), self.lsps.get(from)) {
                    (Some(ts), Some(vue)) => ts.forward_tsserver_request(vue, id, command, args),
                    (None, Some(vue)) => vue.notify("tsserver/response", serde_json::json!([[id, serde_json::Value::Null]])),
                    _ => {}
                }
            }
            UserEvent::LspStarted => {
                self.on_lsp_started();
                self.canvas_lsp_ready();
                self.res_after_lsp_started();
            }
            UserEvent::Resources(ev) => self.res_event(ev),
            UserEvent::LspProgress { lang, text } => {
                // Indexing sends dozens of these a second; the status-bar
                // text only needs ~8 redraws a second (each one redraws
                // the whole window). Appearing/disappearing shows at once.
                let shown_before = self.lsp_progress.contains_key(lang);
                match text {
                    Some(t) => {
                        self.lsp_progress.insert(lang, t);
                    }
                    None => {
                        self.lsp_progress.remove(lang);
                    }
                }
                let now = Instant::now();
                if shown_before != self.lsp_progress.contains_key(lang) || now >= self.progress_redraw_at {
                    self.progress_redraw_at = now + PROGRESS_REDRAW_EVERY;
                    self.progress_redraw_due = None;
                    self.request_redraw();
                } else if self.progress_redraw_due.is_none() {
                    self.progress_redraw_due = Some(self.progress_redraw_at);
                }
            }
            UserEvent::Ssr(ev) => self.ssr_event(ev),
            UserEvent::Search(ev) => self.search_event(ev),
            UserEvent::LspUi(ev) => self.lsp_ui_event(ev),
            UserEvent::Outline(ev) => self.outline_event(ev),
            UserEvent::Redraw => self.request_redraw(),
            UserEvent::GitJobDone { job, result } => self.on_git_job_done(job, result),
            UserEvent::Explorer(ev) => self.explorer_event(ev),
            UserEvent::TsCheckDone { found, failed } => {
                self.ts_checking = false;
                self.diag_gen += 1;
                // Replace the last check's results.
                for (_, (_, d)) in self.project_diags.iter_mut() {
                    d.retain(|x| x.server != "tsc");
                }
                self.project_diags.retain(|_, (_, d)| !d.is_empty());
                let n: usize = found.iter().map(|(_, d)| d.len()).sum();
                for (path, diags) in found {
                    let uri = lsp::path_to_file_uri(&path);
                    self.project_diags.entry(uri).or_insert_with(|| (path, Vec::new())).1.extend(diags);
                }
                match failed {
                    Some(e) => self.toast(ToastKind::Error, format!("TypeScript check failed: {e}")),
                    None if n == 0 => self.toast(ToastKind::Success, "TypeScript: no errors in the project"),
                    None => self.toast(ToastKind::Info, format!("TypeScript: {n} problem{} in the project", if n == 1 { "" } else { "s" })),
                }
                self.request_redraw();
            }
            #[cfg(target_os = "macos")]
            UserEvent::NativeMenu(choice) => {
                // Chosen by its shortcut: handled as that key press, so a
                // focused text field gets it first (see native_menu.rs).
                let key = choice.from_key.then(|| commands::combo_for(choice.command)).flatten().and_then(|c| c.spec()).and_then(|s| KeyInput::parse(&s));
                match key {
                    Some((ev, mods)) => {
                        let saved = std::mem::replace(&mut self.modifiers, mods);
                        self.on_key(&ev);
                        self.modifiers = saved;
                    }
                    None => self.run_command(choice.command),
                }
                self.request_redraw();
            }
            UserEvent::FileLoaded { path, text } => {
                if let Some(text) = text.take() {
                    self.on_file_loaded(path, text);
                }
            }
            UserEvent::Ext(ev) => self.on_ext_event(ev),
            UserEvent::ExtHost(ev) => self.on_host_event(ev),
            UserEvent::ExtWebview { id, body } => self.surface_on_ipc(id, &body),
            UserEvent::Canvas(ev) => self.on_canvas_event(ev),
            UserEvent::Onboard(ev) => self.on_onb_event(ev),
            UserEvent::ImageLoaded { key, svg_scale, image } => {
                if let Some(loaded) = image.take() {
                    self.on_image_loaded(key, svg_scale, loaded);
                }
            }
            UserEvent::SvgRaster { key, scale, image } => {
                if let Some(d) = image.take() {
                    self.on_svg_raster(key, scale, d);
                }
            }
            UserEvent::WorkspaceScanned { root, files, truncated } => {
                if root == self.workspace_root {
                    if truncated && self.workspace_files.len() < files.len() {
                        self.toast(
                            ToastKind::Error,
                            format!(
                                "This folder has more than {} files; Go to File and search only cover the first {}. Open a project folder instead, or add a .gitignore.",
                                scan::MAX_WORKSPACE_FILES, scan::MAX_WORKSPACE_FILES
                            ),
                        );
                    }
                    self.workspace_files = Arc::new(files);
                    let files = self.workspace_files.clone();
                    self.timeline_scanned(&files);
                    file_filter::files_changed();
                    self.canvas_files_changed();
                    if self.palette.is_some() {
                        self.palette_refilter();
                    }
                    self.request_redraw();
                }
            }
            UserEvent::Timeline(ev) => {
                // A test run's command started / ended (`test_ui.rs`).
                if let timeline::TlEvent::Shell { term, mark } = &ev {
                    self.tests_shell_mark(*term, mark);
                }
                self.timeline_on_event(ev);
                self.chat_edits_sync();
                self.threads_edits_sync_parked();
                self.agent_review_sync();
            }
            UserEvent::SettingsFileChanged => self.settings_user_file_changed(),
            UserEvent::KeybindingsFileChanged => self.keymap_reload(false),
            UserEvent::FsChanged { paths, structure, git } => {
                self.timeline_fs_changed(&paths);
                self.settings_paths_changed(&paths);
                self.canvas_paths_changed(&paths);
                self.tests_paths_changed(&paths);
                for p in &paths {
                    self.live_values_file_changed(p);
                    self.profile_file_changed(p);
                }
                // Tell the servers (ESLint re-reads a changed config, gopls
                // and others notice new and deleted files).
                {
                    let changes: Vec<serde_json::Value> = paths
                        .iter()
                        .filter(|p| !p.components().any(|c| matches!(c.as_os_str().to_str(), Some("node_modules" | ".git" | "target" | "dist" | ".next" | "build"))))
                        .take(500)
                        .map(|p| {
                            let kind = if !p.exists() { 3 } else if structure { 1 } else { 2 };
                            serde_json::json!({ "uri": lsp::path_to_file_uri(p), "type": kind })
                        })
                        .collect();
                    if !changes.is_empty() {
                        for b in self.lsps.values() {
                            b.notify("workspace/didChangeWatchedFiles", serde_json::json!({ "changes": changes }));
                        }
                    }
                }
                // Open files that changed underneath us: reload the ones
                // with no unsaved edits; say so for the ones with.
                let conflicted: Vec<String> = self
                    .files
                    .iter()
                    .filter(|f| !f.untitled && f.is_doc() && f.editor.buffer.is_modified() && paths.contains(&f.path))
                    // Changed: neither what was last loaded / saved (a move
                    // or a touch fires events too) nor the unsaved text.
                    .filter(|f| encoding::read_text_file(&f.path, Some(f.encoding)).is_ok_and(|(disk, _)| !f.editor.buffer.matches_disk(&disk) && !f.editor.buffer.disk_is_saved(&disk)))
                    .map(|f| f.display_name())
                    .collect();
                self.reload_clean_buffers();
                for p in &paths {
                    self.reload_images_for(p);
                }
                for name in conflicted {
                    let msg = format!("{name} changed on disk. Your unsaved edits are kept; saving will overwrite the other change.");
                    if !self.toasts.iter().any(|t| t.text == msg) {
                        self.toast(ToastKind::Error, msg);
                    }
                }
                if structure {
                    self.refresh_workspace();
                }
                if structure || git || !paths.is_empty() {
                    if let Some(g) = self.git.as_ref() {
                        g.refresh();
                    }
                    self.refresh_git_diff();
                }
                self.request_redraw();
            }
            UserEvent::TerminalExited { id } => {
                self.timeline_term_exited(id);
                if let Some(i) = self.terminals.iter().position(|t| t.session.id == id) {
                    self.kill_terminal(i);
                }
            }
            UserEvent::CliRequest(req) => self.cli_request(req),
            UserEvent::TerminalChanged => {
                if self.terminal_visible {
                    self.request_redraw();
                }
                self.term_on_output();
                // Dev servers print their address once they are up.
                if self.dev_url_scan_due.is_none() {
                    self.dev_url_scan_due = Some(Instant::now() + Duration::from_millis(400));
                }
            }
            UserEvent::DebugStopped { thread_id, reason } => {
                tracing::info!("debug stopped: thread {} reason={}", thread_id, reason);
                if let Some(sess) = &mut self.debug {
                    sess.state = DebugState::Stopped;
                    sess.thread_id = Some(thread_id);
                }
                if let Some(dap) = self.dap.as_ref() {
                    dap.resolve_stopped_location(self.proxy.clone(), thread_id);
                }
                self.claude_debug_on_stopped(thread_id, &reason);
                self.request_redraw();
            }
            UserEvent::DebugStoppedAt {
                thread_id,
                file_path,
                line,
            } => {
                // An answer that arrives after the program resumed (the
                // Dart adapter pauses isolates briefly at start) is stale.
                if let Some(sess) = self.debug.as_mut().filter(|s| s.state == DebugState::Stopped) {
                    sess.thread_id = Some(thread_id);
                    if let Some(p) = file_path.as_ref() {
                        sess.stopped_at = Some((lsp::path_to_file_uri(Path::new(p)), line));
                        // Show the stopped line: its tab, or the file opened
                        // (stepping into another module) (`debug_ui.rs`).
                        self.dbg_reveal_stop(p, line);
                    } else {
                        sess.stopped_at = None;
                    }
                }
                self.request_redraw();
            }
            UserEvent::DebugUi(ev) => self.dbg_event(ev),
            UserEvent::DebugContinued => {
                self.dbg_on_continued();
                if let Some(sess) = &mut self.debug {
                    sess.state = DebugState::Running;
                    sess.stopped_at = None;
                    sess.stack_frames.clear();
                    sess.variables.clear();
                    sess.frame_id = None;
                }
                self.request_redraw();
            }
            UserEvent::DebugToolReady { target, result } => match result {
                Ok(()) => self.start_debug_target(target),
                Err(e) => {
                    self.claude_debug_failed(&format!("could not install the debugger: {e}"));
                    self.toast(ToastKind::Error, format!("Could not install the debugger: {e}"))
                }
            },
            UserEvent::DebugBuilt { output, result } => {
                let kind = if result.is_ok() { dap::ConsoleKind::Out } else { dap::ConsoleKind::Err };
                self.debug_console.push(kind, &output);
                match result {
                    Ok(program) => {
                        self.debug_console.push(dap::ConsoleKind::Info, &format!("Built {}\n", program.display()));
                        let keep = self.debug_target.clone();
                        self.start_debug_session(DebugTarget::Native { program });
                        // Restart rebuilds.
                        if keep.is_some() {
                            self.debug_target = keep;
                        }
                    }
                    Err(e) => {
                        self.debug_console.push(dap::ConsoleKind::Err, &format!("{e}\n"));
                        self.show_debug_console(false);
                        self.toast(ToastKind::Error, format!("Build failed: {e}"));
                    }
                }
                self.request_redraw();
            }
            UserEvent::DebugOutput { category, text } => {
                self.debug_console.push_output(&category, &text);
                self.claude_debug_output(&category, &text);
                self.request_redraw();
            }
            UserEvent::DebugEvalResult { expression: _, result } => {
                match result {
                    Ok(v) => self.debug_console.push(dap::ConsoleKind::Result, &format!("{v}\n")),
                    Err(e) => self.debug_console.push(dap::ConsoleKind::Err, &format!("{e}\n")),
                }
                self.request_redraw();
            }
            UserEvent::FlutterDevices { result } => {
                self.flutter_devices_loading = false;
                match result {
                    Ok(devs) => {
                        self.flutter_devices = Some(devs.clone());
                        if let Some(DebugTarget::Dart { program, cwd, flutter, test, .. }) = self.pending_flutter.clone() {
                            let chosen = self.flutter_device_id.as_ref().and_then(|id| devs.iter().find(|d| &d.id == id).cloned());
                            match (chosen, devs.len()) {
                                (_, 0) => {
                                    self.pending_flutter = None;
                                    self.toast(ToastKind::Error, "No Flutter devices found: connect a phone, start an emulator, or enable desktop support");
                                }
                                (Some(d), _) => {
                                    self.pending_flutter = None;
                                    self.start_debug_target(DebugTarget::Dart { program, cwd, flutter, test, device: Some(d) });
                                }
                                (None, 1) => {
                                    self.pending_flutter = None;
                                    let d = devs[0].clone();
                                    self.flutter_device_id = Some(d.id.clone());
                                    self.start_debug_target(DebugTarget::Dart { program, cwd, flutter, test, device: Some(d) });
                                }
                                // Several: ask (the launch resumes on pick).
                                _ => self.open_flutter_device_picker(),
                            }
                        }
                    }
                    Err(e) => {
                        self.pending_flutter = None;
                        self.toast(ToastKind::Error, format!("Could not list Flutter devices: {e}"));
                    }
                }
                self.request_redraw();
            }
            UserEvent::DebugFailed { message } => {
                self.dbg_on_ended();
                self.claude_debug_failed(&message);
                self.timeline_debug_ended(Some(&message));
                self.toast(ToastKind::Error, format!("Debugging failed: {message}"));
                self.debug = None;
                self.dap = None;
                self.request_redraw();
            }
            UserEvent::DebugRunInTerminal { title, cwd, args, env } => {
                // The program runs in a terminal tab of its own; set its
                // environment, then type the command.
                let mut line = String::new();
                for (k, v) in &env {
                    match v {
                        Some(v) => line.push_str(&format!("export {k}={}; ", tools::shell_quote(v))),
                        None => line.push_str(&format!("unset {k}; ")),
                    }
                }
                if let Some(c) = &cwd {
                    line.push_str(&format!("cd {} && ", tools::shell_quote(&c.to_string_lossy())));
                }
                line.push_str(&args.iter().map(|a| tools::shell_quote(a)).collect::<Vec<_>>().join(" "));
                let task = format!("Debug: {title}");
                self.run_in_terminal(&task, &line);
                // Keep the editor in charge of the keyboard.
                self.terminal_focused = false;
            }
            UserEvent::DebugExitCode { code } => self.claude_debug_exit_code(code),
            UserEvent::DebugTerminated => {
                self.dbg_on_ended();
                self.claude_debug_on_terminated();
                self.timeline_debug_ended(None);
                if self.debug.is_some() {
                    self.debug_console.push(dap::ConsoleKind::Info, "Debugging ended.\n");
                }
                self.debug = None;
                // The adapter (and js-debug's server) go with the session.
                self.dap = None;
                self.request_redraw();
            }
            UserEvent::DebugStackFrames { frames } => {
                if let Some(sess) = self.debug.as_mut().filter(|s| s.state == DebugState::Stopped) {
                    sess.stack_frames = frames;
                }
                self.request_redraw();
            }
            UserEvent::DebugVariables { frame_id, vars } => {
                if let Some(sess) = self.debug.as_mut().filter(|s| s.state == DebugState::Stopped) {
                    sess.variables = vars.into_iter().map(dap::VarNode::from).collect();
                    sess.frame_id = Some(frame_id);
                    // Watches and inline values follow the frame.
                    self.dbg_on_frame();
                }
                self.request_redraw();
            }
            UserEvent::DebugVariableChildren { path, vars } => {
                if let Some(sess) = &mut self.debug {
                    if let Some(node) = find_var_node_mut(&mut sess.variables, &path) {
                        node.children = Some(
                            vars.into_iter().map(dap::VarNode::from).collect(),
                        );
                        node.expanded = true;
                    }
                }
                self.request_redraw();
            }
            UserEvent::ChatAssistantReply { content } => {
                self.chat.messages.push(ai::ChatMessage {
                    role: ai::ChatRole::Assistant,
                    content,
                });
                self.request_redraw();
            }
            UserEvent::ChatAssistantDelta { content } => {
                self.chat_end_thinking();
                // A stopped turn may still drain a few chunks; drop them.
                if self.chat.stopping {
                    return;
                }
                // Append to the in-progress assistant message, or start one.
                let last_is_assistant = self.chat.streaming
                    && matches!(
                        self.chat.messages.last(),
                        Some(ai::ChatMessage { role: ai::ChatRole::Assistant, .. })
                    );
                if last_is_assistant {
                    if let Some(m) = self.chat.messages.last_mut() {
                        m.content.push_str(&content);
                    }
                } else {
                    self.chat.messages.push(ai::ChatMessage {
                        role: ai::ChatRole::Assistant,
                        content,
                    });
                    self.chat.streaming = true;
                }
                self.request_redraw();
            }
            UserEvent::ChatAssistantDone => {
                let was_stopping = self.chat.stopping;
                self.chat.streaming = false;
                self.chat.stopping = false;
                // Queue, keep-awake, a CLI that died (`chat_extras`).
                self.chat_turn_ended(was_stopping);
                self.request_redraw();
            }
            UserEvent::CopilotDeviceCode {
                user_code,
                verification_uri,
            } => {
                self.chat.copilot_auth = ai::CopilotAuth::AwaitingUser {
                    user_code,
                    verification_uri,
                };
                self.request_redraw();
            }
            UserEvent::CopilotSignedIn { username, plan } => {
                self.chat.copilot_auth = ai::CopilotAuth::SignedIn { username, plan };
                // Populate the model picker now that we can authenticate.
                if let Some(bridge) = self.ai.as_ref() {
                    bridge.copilot_list_models(self.proxy.clone());
                }
                self.request_redraw();
            }
            UserEvent::CopilotSignedOut => {
                self.chat.copilot_auth = ai::CopilotAuth::SignedOut;
                self.chat.copilot_models.clear();
                self.chat.copilot_model = None;
                self.request_redraw();
            }
            UserEvent::CopilotModels { models } => {
                self.chat.copilot_models = models;
                self.request_redraw();
            }
            UserEvent::CopilotError { message } => {
                tracing::warn!("copilot: {message}");
                self.chat.copilot_auth = ai::CopilotAuth::SignedOut;
                self.chat.messages.push(ai::ChatMessage {
                    role: ai::ChatRole::System,
                    content: message,
                });
                self.request_redraw();
            }
            UserEvent::GitStatus { status } => {
                let busy = self.git_status.busy;
                self.git_status = status;
                self.git_status.busy = busy;
                // Open diff tabs follow the repository.
                self.refresh_diff_tabs();
                self.diff_tab_repo_changed();
                self.git_status_arrived();
                self.request_redraw();
            }
            UserEvent::GitDiffDoc { path, staged, result } => match result {
                Ok(doc) => self.show_diff_doc(path, staged, doc),
                Err(e) => {
                    if self.pending_diff.as_ref() == Some(&(path.clone(), staged)) {
                        self.pending_diff = None;
                        self.toast(ToastKind::Error, format!("Can't show changes: {e}"));
                    }
                }
            },
            UserEvent::GitDiscarded { paths, result } => match result {
                Ok(n) => {
                    self.timeline_git(if n == 1 { "Git: discard changes in 1 file".to_string() } else { format!("Git: discard changes in {n} files") }, true);
                    // The files on disk went back; so do their buffers,
                    // unsaved edits included (that is what discard means).
                    for i in 0..self.files.len() {
                        let f = &self.files[i];
                        if f.untitled || f.is_view() {
                            continue;
                        }
                        if !paths.is_empty() && !paths.iter().any(|p| f.path == *p || f.path.starts_with(p)) {
                            continue;
                        }
                        if let Ok((disk, _)) = encoding::read_text_file(&f.path, Some(f.encoding)) {
                            let f = &mut self.files[i];
                            if !f.editor.buffer.matches_disk(&disk) {
                                let head = f.editor.buffer.selections.primary().head;
                                f.editor.buffer.reload_from_disk(&disk);
                                f.editor.move_cursor_to(head.min(f.editor.buffer.len_chars()));
                            }
                        }
                    }
                    self.sync_lsp_after_edit();
                    self.refresh_git_diff();
                    self.refresh_workspace();
                    self.toast(ToastKind::Info, if n == 1 { "Discarded changes in 1 file".to_string() } else { format!("Discarded changes in {n} files") });
                }
                Err(e) => self.toast(ToastKind::Error, format!("Discard failed: {e}")),
            },
            UserEvent::GitRemoteDone { op, result } => {
                self.git_status.busy = None;
                if let (Ok(msg), git::RemoteOp::Pull | git::RemoteOp::Sync) = (&result, op) {
                    self.timeline_git(format!("Git: {msg}"), true);
                }
                match result {
                    Ok(msg) => self.toast(ToastKind::Success, msg),
                    Err(e) => self.toast(ToastKind::Error, format!("Git {}: {e}", match op {
                        git::RemoteOp::Fetch => "fetch",
                        git::RemoteOp::Pull => "pull",
                        git::RemoteOp::Push => "push",
                        git::RemoteOp::Sync => "sync",
                    })),
                }
                if matches!(op, git::RemoteOp::Pull | git::RemoteOp::Sync) {
                    self.reload_clean_buffers();
                    self.refresh_workspace();
                }
                if let Some(g) = self.git.as_ref() {
                    g.refresh();
                }
                self.request_redraw();
            }
            UserEvent::GitDiff { path, diff } => {
                // Every view of the file (a split shows it twice).
                let mut views = self.files.iter_mut().filter(|f| f.path == path && f.is_doc()).peekable();
                if views.peek().is_some() {
                    for f in views {
                        f.git_diff = diff.clone();
                    }
                    self.request_redraw();
                }
                self.hunks_rebuild(&path);
            }
            UserEvent::GitBlame { path, lines } => {
                if let Some(f) = self.files.iter_mut().find(|f| f.path == path) {
                    f.blame = Some(Arc::new(lines));
                    self.request_redraw();
                }
            }
            UserEvent::GitCheckedOut { branch } => {
                self.timeline_git(format!("Git: switched to {branch}"), true);
                self.reload_clean_buffers();
                self.tree.rebuild();
                self.spawn_workspace_scan();
                self.toast(ToastKind::Info, format!("Switched to {branch}"));
                self.request_redraw();
            }
            UserEvent::GitCommitDone { result } => {
                if let Ok(id) = &result {
                    let msg = self.git_panel.commit_msg.trim().lines().next().unwrap_or("").to_string();
                    self.timeline_git(format!("Git: commit {id} {msg}"), false);
                }
                self.git_panel.committing = false;
                match result {
                    Ok(id) => {
                        self.git_panel.commit_msg.clear();
                        self.toast(ToastKind::Success, format!("Committed {id}"));
                        // Gutter marks reset now that HEAD moved.
                        self.refresh_git_diff();
                    }
                    Err(e) => self.toast(ToastKind::Error, format!("Commit failed: {e}")),
                }
            }
            UserEvent::GitMore(e) => self.git_event(e),
            UserEvent::DiffTab(e) => self.diff_tab_event(e),
            UserEvent::Assist(e) => self.assist_event(e),
            UserEvent::GitError { message } => {
                self.toast(ToastKind::Error, message);
            }
            UserEvent::ReferencesResult { locations } => {
                self.show_references(locations);
            }
            UserEvent::WorkspaceEditResult { edits, label } => {
                if edits.iter().all(|(_, e)| e.is_empty()) {
                    self.toast(ToastKind::Info, "Nothing to change");
                } else {
                    self.apply_workspace_edits(&edits, &label);
                }
            }
            UserEvent::LightbulbResult { seq, fix, other } => self.lightbulb_answer(seq, fix, other),
            UserEvent::CodeActionsResult {
                anchor_line,
                anchor_col,
                actions,
            } => {
                if let Some(m) = &mut self.code_actions {
                    if m.anchor_line == anchor_line && m.anchor_col == anchor_col {
                        // Several servers answer (TypeScript refactors,
                        // ESLint fixes): one menu, quick fixes first.
                        let server = actions.first().map(|a| a.server);
                        if let Some(sv) = server {
                            m.actions.retain(|a| a.server != sv);
                        }
                        m.actions.extend(actions);
                        m.actions.sort_by_key(|a| (!a.is_preferred, !a.kind.as_deref().is_some_and(|k| k.starts_with("quickfix")), a.kind.as_deref().is_some_and(|k| k.starts_with("source"))));
                        m.loading = false;
                        m.selected = m
                            .actions
                            .iter()
                            .position(|a| a.is_preferred)
                            .unwrap_or(0);
                        self.request_redraw();
                    }
                }
            }
            UserEvent::SignatureHelpResult {
                file_uri,
                line,
                col,
                signature,
            } => {
                if self.active_file().uri == file_uri {
                    self.signature = signature.map(|sig| SignaturePopup { line, col, sig });
                    self.request_redraw();
                }
            }
            UserEvent::LspError { message } => {
                self.toast(ToastKind::Error, message);
            }
            UserEvent::BrowserLoadFailed { url, reason } => {
                // Only if that is still where the panel is headed.
                if self.browser.requested == url {
                    if let Some((rid, rpc, _)) = self.ide_nav.take() {
                        self.claude.respond_ide_tool(&rid, &rpc, vec![serde_json::json!({"type": "text", "text": format!("Could not load {url}: {reason}")})], true);
                    }
                    self.browser.failed = Some((url, reason));
                    self.browser.loading = false;
                    self.browser.status.clear();
                    self.browser.title.clear();
                    self.request_redraw();
                }
            }
            UserEvent::WebPageLoad { url, loading, status } => {
                // A navigation Claude asked for: answer once the page it
                // started has finished loading.
                if let Some((_, _, started)) = self.ide_nav.as_mut() {
                    if loading {
                        *started = true;
                    } else if *started {
                        if let Some((rid, rpc, _)) = self.ide_nav.take() {
                            let proxy = self.proxy.clone();
                            let (r2, p2) = (rid.clone(), rpc.clone());
                            let ran = self.web.eval_with(&PAGE_SUMMARY_JS.replace("LIMIT", "1500"), move |value| {
                                let _ = proxy.send_event(UserEvent::IdeToolDone { request_id: r2.clone(), rpc_id: p2.clone(), text: format!("Loaded in the editor's browser panel.\n{}", page_value(&value)), is_error: false });
                            });
                            if !ran {
                                self.claude.respond_ide_tool(&rid, &rpc, vec![serde_json::json!({"type": "text", "text": format!("Loaded {url}")})], false);
                            }
                        }
                    }
                }
                // A page that did load settles any earlier failure.
                if !loading || self.browser.failed.as_ref().is_some_and(|(u, _)| *u != url) {
                    self.browser.failed = None;
                }
                if self.browser.failed.is_some() {
                    return;
                }
                self.browser.current_url = url.clone();
                let preview = (self.md_preview.is_some() || self.onb.help_page.is_some()) && (url.is_empty() || url.starts_with("about:"));
                if !preview {
                    self.md_preview = None;
                    self.help_page_left();
                }
                if !self.browser.url_focused && !preview {
                    self.browser.url_input = url;
                }
                self.browser.connected = true;
                self.browser.has_frame = true;
                self.browser.loading = loading;
                self.browser.status = status;
                self.browser.status_error = false;
                if loading {
                    // New page: its console starts fresh.
                    self.browser.clear_tab(BrowserTab::Console);
                    self.browser.clear_tab(BrowserTab::Network);
                    let page = self.browser.current_url.clone();
                    self.live_values_page_started(&page);
                    self.inspect_page_started();
                } else {
                    self.live_values_page_loaded();
                    self.inspect_page_loaded();
                }
                self.request_redraw();
            }
            UserEvent::WebTitle { title } => {
                self.browser.title = title;
                self.request_redraw();
            }
            UserEvent::BrowserFrame(_) => {
                self.browser.has_frame = true;
                self.browser.connected = true;
                if self.browser.visible {
                    self.request_redraw();
                }
            }
            UserEvent::BrowserActivity { url, console, network } => {
                if !url.is_empty() {
                    self.browser.current_url = url.clone();
                    if !self.browser.url_focused {
                        self.browser.url_input = url;
                    }
                }
                for m in console {
                    let source = m.url.as_ref().map(|u| format!("{}:{}", u.rsplit('/').next().unwrap_or(u), m.line_number.unwrap_or(0)));
                    self.browser.push_console(m.level, m.text, source);
                }
                for n in network {
                    self.browser.push_net(NetEntry {
                        kind: n.kind,
                        method: n.method,
                        url: n.url,
                        status: n.status,
                        mime_type: n.mime_type,
                        error_text: n.error_text,
                        timestamp_ms: n.timestamp_ms,
                        ..Default::default()
                    });
                }
                if self.browser.visible {
                    self.request_redraw();
                }
            }
            UserEvent::WebConsole { level, text, source } => {
                self.browser.push_console(level, text, source);
                if self.browser.visible {
                    self.request_redraw();
                }
            }
            UserEvent::WebConsoleCleared => {
                self.browser.clear_tab(BrowserTab::Console);
                self.browser.push_console("info".into(), "Console was cleared".into(), None);
                self.request_redraw();
            }
            UserEvent::WebReplResult { text, error } => {
                self.browser.push_console(if error { "error".into() } else { "result".into() }, text, None);
                self.browser.console_scroll = 0;
                self.request_redraw();
            }
            UserEvent::ReplValue { json } => {
                // `{text, error}` from `__ide2eval`, as WebKit serialised it.
                let v: serde_json::Value = serde_json::from_str(&json).unwrap_or(serde_json::Value::Null);
                // A promise: its value arrives as `WebReplResult`.
                let pending = v.get("pending").and_then(|p| p.as_bool()) == Some(true);
                if !pending {
                    let (text, error) = match v {
                        serde_json::Value::Object(_) => (v["text"].as_str().unwrap_or("undefined").to_string(), v["error"].as_bool().unwrap_or(false)),
                        serde_json::Value::Null => ("The page is not ready (no result)".to_string(), true),
                        other => (other.to_string(), false),
                    };
                    self.browser.push_console(if error { "error".into() } else { "result".into() }, text, None);
                    self.browser.console_scroll = 0;
                    self.request_redraw();
                }
            }
            UserEvent::WebNet(e) => {
                self.browser.push_net(*e);
                if self.browser.visible {
                    self.request_redraw();
                }
            }
            UserEvent::LiveValues(body) => self.live_values_ipc(&body),
            UserEvent::LiveValuesResolved(r) => {
                self.live_values_resolved(r);
                self.inspect_retry();
            }
            UserEvent::Inspect(m) => self.inspect_event(*m),
            UserEvent::ProfileLoaded(l) => self.profile_loaded(l),
            UserEvent::Tests(ev) => self.tests_event(ev),
            UserEvent::BrowserStatus { text, error } => {
                self.browser.status = text.clone();
                self.browser.status_error = error;
                if text == "Connected" {
                    self.browser.connected = true;
                } else if text == "Closed" {
                    self.browser.connected = false;
                    self.browser.has_frame = false;
                }
                if error {
                    self.toast(ToastKind::Error, text);
                }
                self.request_redraw();
            }
            UserEvent::BrowserEvalResult { text } => {
                self.toast(ToastKind::Info, text.lines().next().unwrap_or("").to_string());
            }
            // A conversation's event, whichever is in front (`threads.rs`).
            UserEvent::ClaudeConv { conv, ev } => self.threads_route(_event_loop, conv, *ev),
            UserEvent::ThreadsFocus { conv } => self.threads_focus(conv),
            UserEvent::ThreadsHistory(ev) => self.history_event(ev),
            UserEvent::ClaudeInit { model, mode } => {
                tracing::info!("claude session: model {model}, mode {mode}");
                if !mode.is_empty() {
                    self.chat.claude_mode = mode;
                }
                if !model.is_empty() {
                    self.chat.claude_active_model = model;
                }
                self.request_redraw();
            }
            UserEvent::ClaudeInfo { commands, models, account } => {
                tracing::info!("claude: {} commands, {} models, account {account}", commands.len(), models.len());
                self.chat.claude_commands = commands;
                self.chat.claude_models = models;
                self.chat.claude_account = account;
                self.chat_refresh_menu();
            }
            UserEvent::ClaudeCommands { commands } => {
                if !commands.is_empty() {
                    self.chat.claude_commands = commands;
                    self.chat_refresh_menu();
                }
            }
            UserEvent::ClaudeTranscript { id, entries } => {
                // Only if that conversation is still the one being resumed.
                if self.claude.session_id().as_deref() != Some(id.as_str()) {
                    return;
                }
                self.chat.messages.clear();
                self.chat.tools.clear();
                self.chat.asks.clear();
                self.chat.cards.clear();
                self.chat.shots.clear();
                let n = entries.len();
                for e in entries {
                    match e {
                        claude_cli::TranscriptEntry::User(t) => self.chat.messages.push(ai::ChatMessage { role: ai::ChatRole::User, content: t }),
                        claude_cli::TranscriptEntry::Assistant(t) => self.chat.messages.push(ai::ChatMessage { role: ai::ChatRole::Assistant, content: t }),
                        claude_cli::TranscriptEntry::Tool { id, name, input } => {
                            let card = ai::ToolCard {
                                summary: claude_cli::tool_summary(&name, &input),
                                detail: claude_cli::tool_detail(&name, &input),
                                id,
                                name: name.clone(),
                                output: String::new(),
                                status: ai::ToolStatus::Done,
                                expanded: false,
                            };
                            self.chat.messages.push(ai::ChatMessage { role: ai::ChatRole::Tool, content: name });
                            self.chat.tools.insert(self.chat.messages.len() - 1, card);
                        }
                        claude_cli::TranscriptEntry::ToolResult { id, output, is_error } => {
                            for card in self.chat.tools.values_mut().filter(|c| c.id == id) {
                                card.output = output.clone();
                                if is_error {
                                    card.status = ai::ToolStatus::Failed;
                                }
                            }
                        }
                    }
                }
                let note = if n == 0 { "This conversation has no readable history — you can still continue it.".to_string() } else { "↻ Conversation resumed — your next message continues it".to_string() };
                self.chat.messages.push(ai::ChatMessage { role: ai::ChatRole::System, content: note });
                self.chat.scroll_lines = 0;
                self.request_redraw();
            }
            UserEvent::ClaudeThinking { text } => {
                if self.chat.stopping {
                    return;
                }
                self.chat.thinking = true;
                if !text.is_empty() {
                    // The reasoning summary collects in one card per stretch
                    // of thinking, collapsed unless the user opens it.
                    let last = self.chat.messages.len().wrapping_sub(1);
                    let open = self.chat.tools.get(&last).is_some_and(|c| c.name == "Thinking" && c.status == ai::ToolStatus::Running);
                    let idx = if open {
                        last
                    } else {
                        self.chat.messages.push(ai::ChatMessage { role: ai::ChatRole::Tool, content: "Thinking".to_string() });
                        let i = self.chat.messages.len() - 1;
                        self.chat.tools.insert(
                            i,
                            ai::ToolCard { id: String::new(), name: "Thinking".to_string(), summary: String::new(), detail: Vec::new(), output: String::new(), status: ai::ToolStatus::Running, expanded: false },
                        );
                        i
                    };
                    if let Some(card) = self.chat.tools.get_mut(&idx) {
                        card.output.push_str(&text);
                        card.summary = card.output.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim().trim_matches('*').chars().take(70).collect();
                    }
                }
                self.request_redraw();
            }
            UserEvent::ClaudeSettings { model, effort } => {
                if !model.is_empty() {
                    self.chat.claude_active_model = model;
                }
                self.chat.claude_effort = effort;
                self.request_redraw();
            }
            UserEvent::ClaudeContext { total, max, percent, categories } => {
                self.chat.context_pct = Some(percent);
                if self.chat.pending_card == Some("context") {
                    self.chat.pending_card = None;
                    let k = |n: u64| if n >= 1000 { format!("{:.1}k", n as f64 / 1000.0) } else { n.to_string() };
                    let mut rows = vec![ai::InfoRow::Item {
                        label: "Used".to_string(),
                        value: format!("{} of {} · {percent}%", k(total), k(max)),
                        frac: Some(if max > 0 { total as f32 / max as f32 } else { 0.0 }),
                        tint: if percent >= 85 { 3 } else if percent >= 60 { 2 } else { 0 },
                    }];
                    // What is in the window, largest first; then what is
                    // merely reserved or loadable on demand.
                    let mut used: Vec<&(String, u64, String)> = categories.iter().filter(|c| c.2 == "used" && c.1 > 0).collect();
                    used.sort_by(|a, b| b.1.cmp(&a.1));
                    for (name, tokens, _) in used {
                        rows.push(ai::InfoRow::Item { label: name.clone(), value: k(*tokens), frac: Some(if max > 0 { *tokens as f32 / max as f32 } else { 0.0 }), tint: 0 });
                    }
                    for (name, tokens, kind) in categories.iter().filter(|c| c.2 != "used" && c.1 > 0) {
                        let tint = if kind == "free" { 1 } else { 4 };
                        rows.push(ai::InfoRow::Item { label: name.clone(), value: k(*tokens), frac: None, tint });
                    }
                    rows.push(ai::InfoRow::Note("/compact summarizes the conversation to free space · /clear starts over".to_string()));
                    self.chat_push_card(ai::InfoCard { title: "Context window".to_string(), rows });
                }
                self.request_redraw();
            }
            UserEvent::ClaudeIdeTool { request_id, rpc_id, name, args } => {
                self.ide_tool_call(request_id, rpc_id, &name, &args);
            }
            UserEvent::IdeToolDone { request_id, rpc_id, text, is_error } => {
                self.claude.respond_ide_tool(&request_id, &rpc_id, vec![serde_json::json!({"type": "text", "text": text})], is_error);
            }
            UserEvent::ClaudeDebugStop { generation, to, info } => self.claude_debug_stop_info(generation, to, info),
            UserEvent::ClaudeDebugTimeout { token } => self.claude_debug_timeout(token),
            UserEvent::IdeNavTimeout { request_id } => {
                // Still waiting on that load: report what the page shows
                // now rather than leaving the tool call hanging.
                if self.ide_nav.as_ref().is_some_and(|(rid, _, _)| *rid == request_id) {
                    if let Some((rid, rpc, _)) = self.ide_nav.take() {
                        let proxy = self.proxy.clone();
                        let (r2, p2) = (rid.clone(), rpc.clone());
                        let ran = self.web.eval_with(&PAGE_SUMMARY_JS.replace("LIMIT", "1500"), move |value| {
                            let _ = proxy.send_event(UserEvent::IdeToolDone { request_id: r2.clone(), rpc_id: p2.clone(), text: format!("The page has not finished loading after 20 s. So far:\n{}", page_value(&value)), is_error: false });
                        });
                        if !ran {
                            self.claude.respond_ide_tool(&rid, &rpc, vec![serde_json::json!({"type": "text", "text": "The page did not load within 20 s."})], true);
                        }
                    }
                }
            }
            UserEvent::IdeShotReady { request_id, rpc_id } => {
                if !self.web.is_showing() {
                    let why = "The browser panel is covered or closed, so the page can't be captured. Call browser_navigate, then try again.";
                    self.claude.respond_ide_tool(&request_id, &rpc_id, vec![serde_json::json!({"type": "text", "text": why})], true);
                    return;
                }
                let proxy = self.proxy.clone();
                self.web.snapshot(move |png| {
                    let _ = proxy.send_event(UserEvent::IdeShot { request_id: request_id.clone(), rpc_id: rpc_id.clone(), png });
                });
            }
            UserEvent::IdeShot { request_id, rpc_id, png } => match png {
                Ok(bytes) => {
                    let url = self.browser.current_url.clone();
                    let size = self.chat_show_png(&bytes, format!("Screenshot · {url}"));
                    use base64::Engine;
                    let note = match size {
                        Some((w, h)) => format!("Screenshot of {url} ({w}×{h}). It is shown to the user in the chat."),
                        None => format!("Screenshot of {url}."),
                    };
                    self.claude.respond_ide_tool(
                        &request_id,
                        &rpc_id,
                        vec![
                            serde_json::json!({"type": "image", "data": base64::engine::general_purpose::STANDARD.encode(&bytes), "mimeType": "image/png"}),
                            serde_json::json!({"type": "text", "text": note}),
                        ],
                        false,
                    );
                }
                Err(e) => self.claude.respond_ide_tool(&request_id, &rpc_id, vec![serde_json::json!({"type": "text", "text": format!("Screenshot failed: {e}")})], true),
            },
            UserEvent::ClaudeToolImage { tool_use_id, media_type, data } => {
                // The browser panel's own screenshots are already shown.
                let card = self.chat.tools.values().find(|c| c.id == tool_use_id);
                if card.is_some_and(|c| c.name == "Browser") || media_type != "image/png" {
                    return;
                }
                let caption = card.map(|c| format!("{} · {}", c.name, c.summary)).unwrap_or_else(|| "Image".to_string());
                use base64::Engine;
                if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(data.as_bytes()) {
                    self.chat_show_png(&bytes, caption);
                }
            }
            UserEvent::ClaudeMcp { servers } => {
                if self.chat.pending_card == Some("mcp") {
                    self.chat.pending_card = None;
                    let mut rows: Vec<ai::InfoRow> = servers
                        .iter()
                        .map(|(name, status, error)| {
                            let (value, tint) = match status.as_str() {
                                "connected" => ("Connected".to_string(), 1),
                                "needs-auth" => ("Needs sign-in".to_string(), 2),
                                "failed" => (if error.is_empty() { "Failed".to_string() } else { format!("Failed — {error}") }, 3),
                                "pending" => ("Connecting…".to_string(), 2),
                                "disabled" => ("Disabled".to_string(), 4),
                                other => (other.to_string(), 4),
                            };
                            ai::InfoRow::Item { label: name.clone(), value, frac: None, tint }
                        })
                        .collect();
                    if rows.is_empty() {
                        rows.push(ai::InfoRow::Note("No MCP servers are configured.".to_string()));
                    } else {
                        rows.push(ai::InfoRow::Note("Add or sign in to servers with `claude mcp` in a terminal.".to_string()));
                    }
                    self.chat_push_card(ai::InfoCard { title: format!("MCP servers ({})", servers.len()), rows });
                }
            }
            UserEvent::ClaudeTool { id, name, input } => {
                if self.chat.stopping {
                    return;
                }
                self.chat_end_thinking();
                self.chat.thinking = false;
                self.timeline_claude_tool(&id, &name, &input);
                self.agent_review_tool(&id, &name, &input);
                // Follow: the editor shows the file (`threads.rs`).
                self.threads_follow(&name, &input);
                let (summary, detail) = (claude_cli::tool_summary(&name, &input), claude_cli::tool_detail(&name, &input));
                // `mcp__server__tool` reads as "server: tool" (the editor's
                // own tools as "Browser").
                let name = claude_cli::tool_display_name(&name);
                let card = ai::ToolCard {
                    summary,
                    detail,
                    id,
                    name: name.clone(),
                    output: String::new(),
                    status: ai::ToolStatus::Running,
                    expanded: false,
                };
                self.chat.messages.push(ai::ChatMessage { role: ai::ChatRole::Tool, content: name });
                self.chat.tools.insert(self.chat.messages.len() - 1, card);
                self.request_redraw();
            }
            UserEvent::ClaudeToolResult { id, output, is_error } => {
                self.timeline_claude_tool_result(&id, is_error);
                // An edit to a file with unsaved typing goes into its buffer too.
                self.agent_review_tool_result(&id, is_error);
                let mut touched: Vec<PathBuf> = Vec::new();
                for card in self.chat.tools.values_mut().filter(|c| c.id == id) {
                    card.status = if is_error { ai::ToolStatus::Failed } else { ai::ToolStatus::Done };
                    card.output = output.clone();
                    if is_error {
                        card.expanded = true;
                    }
                    if matches!(card.name.as_str(), "Edit" | "Write" | "MultiEdit") && !is_error {
                        touched.extend(card.detail.first().map(|_| PathBuf::new()));
                    }
                }
                if !touched.is_empty() {
                    // Claude changed files on disk: pick the edits up in any
                    // open, unmodified buffer and refresh git state.
                    self.reload_clean_buffers();
                    if let Some(g) = self.git.as_ref() {
                        g.refresh();
                    }
                }
                self.request_redraw();
            }
            UserEvent::ClaudePermission { request_id, tool, tool_use_id, input, suggestion } => {
                // A plain breakpoint runs no code: no prompt (`claude_debug`).
                if self.claude_debug_permission_auto(&request_id, &tool, &input) {
                    return;
                }
                // `AskUserQuestion` is a form, not an approval.
                if self.chat_question_asked(&request_id, &tool, &tool_use_id, &input) {
                    return;
                }
                self.chat.thinking = false;
                let mut ask = ai::PermissionAsk {
                    summary: claude_cli::tool_summary(&tool, &input),
                    detail: claude_cli::tool_detail(&tool, &input),
                    request_id,
                    tool: tool.clone(),
                    input,
                    suggestion,
                    state: ai::AskState::Pending,
                };
                self.claude_debug_describe_ask(&mut ask);
                // The call usually has a card already (the tool-use message
                // arrives first). The prompt takes that card's place while
                // it waits, rather than showing the same call twice.
                let existing = self.chat.tools.iter().find(|(_, c)| !tool_use_id.is_empty() && c.id == tool_use_id).map(|(i, _)| *i);
                let slot = existing.unwrap_or_else(|| {
                    self.chat.messages.push(ai::ChatMessage { role: ai::ChatRole::Tool, content: tool });
                    self.chat.messages.len() - 1
                });
                let review_input = ask.input.clone();
                let review_id = ask.request_id.clone();
                self.chat.asks.insert(slot, ask);
                let ask_tool = self.chat.asks.get(&slot).map(|a| a.tool.clone()).unwrap_or_default();
                self.chat_notify_ask(&ask_tool, &review_input);
                // A background conversation's opens when it is shown (`threads.rs`).
                if !self.threads_bg() {
                    self.open_claude_review(&review_id, &review_input);
                }
                self.chat.scroll_lines = 0;
                if !self.chat.visible {
                    self.chat.visible = true;
                }
                self.request_redraw();
            }
            UserEvent::ClaudePermissionCancel { request_id } => {
                self.claude_debug_cancel_request(&request_id);
                for a in self.chat.asks.values_mut().filter(|a| a.request_id == request_id && a.state == ai::AskState::Pending) {
                    a.state = ai::AskState::Cancelled;
                }
                self.chat_forms_cancel(&request_id);
                self.close_review_tabs(&request_id);
                self.request_redraw();
            }
            UserEvent::ClaudeTurnDone { turns, duration_ms, cost_usd, error } => {
                let error_text = error.clone();
                self.timeline_claude_done(error.as_deref());
                // Only the conversation driving the debugger hands it back.
                if self.threads_owns_debugger() {
                    self.claude_debug_turn_done();
                }
                self.chat.thinking = false;
                // The window fills as the conversation grows: keep the
                // header's figure current.
                if turns > 0 {
                    self.claude.request_context();
                }
                let command_turn = std::mem::take(&mut self.chat.command_turn) && turns == 0;
                // `/usage` answers in terminal-formatted text; show it as
                // meters instead.
                if self.chat.pending_card == Some("usage") {
                    self.chat.pending_card = None;
                    if let Some(ai::ChatMessage { role: ai::ChatRole::Assistant, content }) = self.chat.messages.last().cloned() {
                        if let Some(card) = usage_card(&content) {
                            self.chat.messages.pop();
                            self.chat_push_card(card);
                        }
                    }
                }
                for c in self.chat.tools.values_mut().filter(|c| c.status == ai::ToolStatus::Running) {
                    c.status = ai::ToolStatus::Done;
                }
                for a in self.chat.asks.values_mut().filter(|a| a.state == ai::AskState::Pending) {
                    a.state = ai::AskState::Cancelled;
                }
                let secs = duration_ms as f64 / 1000.0;
                let _ = cost_usd; // meaningless on a subscription; not shown
                let content = match error {
                    // Interrupting a turn makes the CLI report an error;
                    // the user asked for it, so say what happened instead.
                    _ if self.chat.stopping => "■ Stopped".to_string(),
                    Some(e) => {
                        // The CLI also sends the failure as the reply's
                        // text; one copy is enough.
                        if matches!(self.chat.messages.last(), Some(m) if m.role == ai::ChatRole::Assistant && m.content.trim() == e.trim()) {
                            self.chat.messages.pop();
                        }
                        format!("✗ {e}")
                    }
                    // A command's answer needs no "done" under it.
                    None if command_turn => String::new(),
                    None => format!("✓ Done in {secs:.1} s"),
                };
                if !content.is_empty() {
                    self.chat.messages.push(ai::ChatMessage { role: ai::ChatRole::System, content });
                }
                // Retry card, notification (`chat_extras`).
                self.chat_turn_result(error_text, command_turn);
                self.request_redraw();
            }
            UserEvent::ChatToolActivity { text } => {
                // Close any streaming assistant text so the activity line
                // stands on its own, then let text resume in a new bubble.
                self.chat.messages.push(ai::ChatMessage {
                    role: ai::ChatRole::Tool,
                    content: text,
                });
                self.request_redraw();
            }
            UserEvent::InlineCompletionResult {
                file_uri,
                version,
                offset,
                text,
            } => {
                // Stale if the user typed or moved since the request.
                let f = self.active_file();
                if f.uri == file_uri
                    && f.editor.buffer.version() == version
                    && f.editor.buffer.selections.primary().head == offset
                {
                    self.ghost = Some(Ghost {
                        text,
                        offset,
                        version,
                        file_uri,
                    });
                    self.request_redraw();
                }
            }
            UserEvent::ExternalFormatted { uri, version, result } => {
                let want = self.formatting.remove(&uri);
                let idx = self.files.iter().position(|f| f.uri == uri);
                match (&result, idx) {
                    (Ok(new), Some(i)) if want == Some(version) && self.files[i].editor.buffer.version() == version => {
                        let old = self.files[i].editor.buffer.text();
                        // The buffer holds `\n`; a formatter configured for CRLF
                        // doesn't put `\r` into it (saving adds them back).
                        if let Some((a, b, rep)) = format::minimal_edit(&old, &ide_buffer::normalize_line_endings(new)) {
                            let f = &mut self.files[i];
                            let head = f.editor.buffer.selections.primary().head;
                            f.editor.buffer.begin_transaction();
                            f.editor.buffer.replace(a, b, &rep);
                            f.editor.buffer.end_transaction();
                            // A cursor after the change shifts with it.
                            let delta = rep.chars().count() as isize - (b - a) as isize;
                            let head = if head >= b { (head as isize + delta).max(0) as usize } else { head.min(a + rep.chars().count()) };
                            f.editor.move_cursor_to(head.min(f.editor.buffer.len_chars()));
                            if i == self.active_idx {
                                self.sync_lsp_after_edit();
                            }
                        }
                    }
                    (Err(e), _) => self.toast(ToastKind::Error, e.clone()),
                    _ => {}
                }
                if self.save_after_format.as_deref() == Some(uri.as_str()) {
                    self.save_after_format = None;
                    self.save_deadline = None;
                    if let Some(i) = self.files.iter().position(|f| f.uri == uri) {
                        let prev = self.active_idx;
                        self.active_idx = i;
                        self.write_active_file();
                        self.active_idx = prev;
                    }
                }
                self.request_redraw();
            }
            UserEvent::FormattingResult { file_uri, edits, version } => {
                let current = self.files.iter().find(|f| f.uri == file_uri).map(|f| f.editor.buffer.version());
                if edits.is_empty() {
                    tracing::info!("format: server returned no changes");
                } else if current != Some(version) {
                    // Typed into since: the edits would land in the wrong
                    // places.
                    tracing::info!("format: stale result dropped");
                } else {
                    self.apply_text_edits(&file_uri, &edits);
                }
                if self.save_after_format.as_deref() == Some(file_uri.as_str()) {
                    self.save_after_format = None;
                    self.save_deadline = None;
                    if let Some(idx) = self.files.iter().position(|f| f.uri == file_uri) {
                        let prev = self.active_idx;
                        self.active_idx = idx;
                        self.write_active_file();
                        self.active_idx = prev;
                    }
                }
            }
            UserEvent::SymbolsResult { file_uri, symbols } => {
                // Ignore a late reply for a file the user has navigated away
                // from, or one that arrives after the overlay was dismissed.
                if self.active_file().uri == file_uri {
                    if let Some(sp) = &mut self.symbols {
                        sp.all = symbols;
                        sp.loading = false;
                        sp.refilter();
                        self.request_redraw();
                    }
                }
            }
            UserEvent::DefinitionResult {
                target_uri,
                line,
                col,
                all,
            } => {
                // Nothing, or the asking file's own import line, from a
                // server still loading its project: asked again shortly.
                let weak = target_uri.is_empty() || (target_uri == self.active_file().uri && resources::inside_import(&|l| self.active_file().editor.buffer.line(l), line as usize));
                if self.res_lookup_answer(weak) || target_uri.is_empty() {
                    return;
                }
                // Jump; several places: a picker; on the definition
                // itself: its references (`lsp_ui.rs`).
                let all = if all.is_empty() { vec![lsp::Location { uri: target_uri, line, col }] } else { all };
                self.definition_answer(all);
            }
        }
    }

    #[allow(clippy::needless_lifetimes)]
    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        id: WindowId,
        event: WindowEvent,
    ) {
        // Only the IDE's own window: events for any other window (a web
        // inspector, a dialog) must never quit or resize the app.
        if self.window.as_ref().is_some_and(|w| w.id() != id) {
            tracing::debug!("event for another window: {event:?}");
            return;
        }
        let _probe = perf_probe::span("window_event", perf_probe::label(&event), matches!(event, WindowEvent::RedrawRequested));
        match &event {
            // (After `cmd focus:on|off` the test's choice holds: a
            // background test window still gets the odd real focus event.)
            WindowEvent::Focused(on) if !self.focus_forced => {
                tracing::info!("window focused: {on}");
                self.window_focused = *on;
                if *on {
                    self.onb_window_focused();
                }
                self.cursor_visible = true;
                self.note_activity();
                self.request_redraw();
            }
            WindowEvent::KeyboardInput { .. } | WindowEvent::MouseInput { .. } | WindowEvent::MouseWheel { .. } | WindowEvent::Ime(_) => self.note_activity(),
            _ => {}
        }
        // `IDE2_EVENT_TRACE`: real input (not the script's), so a test can
        // tell frames it caused from frames the app drew by itself.
        if perf_probe::event_trace_on() && matches!(event, WindowEvent::KeyboardInput { .. } | WindowEvent::MouseInput { .. } | WindowEvent::MouseWheel { .. } | WindowEvent::CursorMoved { .. } | WindowEvent::CursorLeft { .. } | WindowEvent::Focused(_)) {
            eprintln!("INPUT {} at {} ms", format!("{event:?}").split([' ', '(', '{']).next().unwrap_or(""), START.get().map_or(0, |t| t.elapsed().as_millis()));
        }
        match event {
            WindowEvent::CloseRequested => {
                // Same path as Cmd+Q; it exits the process itself unless
                // the user cancels over unsaved changes.
                let _ = event_loop;
                tracing::info!("window: close requested");
                eprintln!("STATE window: close requested");
                self.request_quit();
            }
            WindowEvent::Resized(size) => {
                let active_idx = self.active_idx;
                if let Some(r) = &mut self.renderer {
                    r.resize(size.width, size.height, &mut self.files[active_idx].editor);
                }
                if let Some(w) = &self.window {
                    w.request_redraw();
                }
            }
            WindowEvent::RedrawRequested => {
                self.resolve_text_prefs();
                self.sync_viewport();
                self.refresh_markdown_preview();
                // Extensions: tell the host where the caret is now, and
                // drop a question whose list was dismissed.
                self.host_tick();
                // The Code Canvas's view of the IDE's state (open, unsaved, git…).
                self.canvas_before_render();
                // The conversations strip and the status-bar summary (`threads.rs`).
                let threads_chip = self.threads_before_render();
                // Diff tabs: follow edits and the caret (`diff_tab.rs`).
                self.diff_tab_before_render();
                // Flutter projects show their run device in the status bar.
                let flutter_chip: Option<Option<String>> = if self.in_flutter_project() {
                    if self.flutter_devices.is_none() && !self.flutter_devices_loading {
                        self.refresh_flutter_devices();
                    }
                    Some(self.flutter_device().map(|d| d.name))
                } else {
                    None
                };

                for f in self.files.iter_mut() {
                    f.editor.sync_folds();
                }
                self.sync_line_notes();
                self.sync_profile_heat();
                self.sync_tests_view();
                self.agent_review_before_render();
                self.assist_before_render();
                self.onb_before_render();
                // Keep the shell's idea of the screen size in step with the
                // panel (a no-op unless it changed).
                if self.terminal_visible {
                    let right_open = self.right_panel_open();
                    if let (false, Some(r)) = (self.terminals.is_empty(), self.renderer.as_mut()) {
                        // Every tab, so switching tabs doesn't reflow.
                        let (rows, cols) = r.terminal_grid_size(right_open);
                        for t in &self.terminals {
                            t.session.resize(rows, cols);
                        }
                    }
                }
                // Newly opened files get their saved breakpoints.
                self.dbg_adopt_files();
                // The Outline view's rows (`outline_ui.rs`).
                self.outline_prepare_view();
                // Smooth scrolling: viewports drawn where their glide is
                // this frame (put back after drawing).
                let scroll_saved = self.smooth_scroll_frame();
                let mut term_snap = if self.terminal_visible {
                    self.term().map(|t| t.snapshot())
                } else {
                    None
                };
                if let Some(s) = term_snap.as_mut() {
                    self.term_decorate(s);
                }
                // Same-named shells are told apart by number: `zsh`, `zsh 2`.
                let mut term_tabs: Vec<String> = Vec::with_capacity(self.terminals.len());
                for t in &self.terminals {
                    let base = t.label();
                    let n = term_tabs.iter().filter(|l| *l == &base || l.starts_with(&format!("{base} "))).count();
                    term_tabs.push(if n == 0 { base } else { format!("{base} {}", n + 1) });
                }
                if self.terminal_visible && self.bottom_tab == BottomTab::Problems {
                    self.pf_load();
                }
                let problem_rows = if self.terminal_visible && self.bottom_tab == BottomTab::Problems { self.problem_rows_shown() } else { Default::default() };
                let problems_filter = (self.terminal_visible && self.bottom_tab == BottomTab::Problems).then(|| self.problems_filter_view());
                let (output_names, output_idx, output_text) = self.host.output_view();
                let hot_spots = self.hot_spots_parts();
                let bottom = if self.terminal_visible {
                    Some(renderer::BottomArgs {
                        tab: self.bottom_tab,
                        terminal: term_snap.as_ref(),
                        focused: self.terminal_focused,
                        terminals: &term_tabs,
                        active_terminal: self.active_term,
                        term_find: Some(&self.term_ui.find),
                        term_assist: self.assist.term_field(),
                        console: &self.debug_console,
                        debugging: self.debug.is_some(),
                        problems: &problem_rows,
                        problems_filter,
                        problems_scroll: self.problems_scroll,
                        ts_checking: self.ts_checking,
                        output: renderer::OutputView { channels: &output_names, active: output_idx, text: output_text, scroll: self.host.output_scroll },
                        timeline: &self.tl,
                        resources: &self.res,
                        hot_spots: hot_spots.map(|h| h.view(&self.profiler)),
                    })
                } else {
                    None
                };
                let chat_arg = if self.chat.visible {
                    Some(&self.chat)
                } else {
                    None
                };
                let browser_arg = if self.browser.visible {
                    Some(&self.browser)
                } else {
                    None
                };
                let settings_arg = if self.settings_panel.visible {
                    Some((&self.user_settings, &self.settings_panel))
                } else {
                    None
                };
                let find_arg = if self.find.visible && !self.canvas.visible && !self.onb.welcome {
                    Some(&self.find)
                } else {
                    None
                };
                let active_editor = &self.files[self.active_idx.min(self.files.len() - 1)].editor;
                let vim_view = self.vim.as_ref().map(|v| renderer::VimView {
                    status: v.status_text(),
                    cursor_offset: v.cursor_offset(active_editor),
                    shape: v.cursor_shape(),
                    cmdline: v.cmdline.as_ref(),
                    search: v.search_highlights(),
                    in_visual: v.mode.is_visual(),
                });
                let message = self.vim_message.as_ref().filter(|(_, until)| Instant::now() < *until).map(|(m, _)| m.as_str());
                let lsp_line = self.lsp_status_line();
                let web_server = self.web_server_label();
                let extras = renderer::ViewExtras {
                    vim: vim_view,
                    relative_numbers: self.user_settings.relative_line_numbers,
                    selection_highlight: self.user_settings.selection_highlight,
                    sticky_scroll: self.user_settings.sticky_scroll,
                    cursor_shape: match self.user_settings.cursor_style.as_str() {
                        "block" => ide_editor::vim::CursorShape::Block,
                        "underline" => ide_editor::vim::CursorShape::Underline,
                        _ => ide_editor::vim::CursorShape::Bar,
                    },
                    inline_blame: self.user_settings.inline_blame,
                    message,
                    terminal_focused: self.terminal_focused,
                    sidebar_visible: self.sidebar_visible,
                    lsp: lsp_line.as_ref().map(|(t, s)| (t.as_str(), *s)),
                    lsp_ui: lsp_ui::view(&self.lsp_ui, &self.user_settings, self.active_file()),
                    preedit: self.ime_preedit.as_deref(),
                    flutter_device: flutter_chip.as_ref().map(|d| d.as_deref()),
                    flutter_running: self.debug.is_some() && matches!(self.debug_target, Some(DebugTarget::Dart { flutter: true, test: false, .. })),
                    web_server: web_server.as_deref(),
                    ext_status: &self.host.status,
                    ext_surface: &self.host.surface,
                    timeline: &self.tl,
                    canvas: self.canvas.visible.then_some(&self.canvas),
                    onb: &self.onb,
                    no_folder: self.no_folder(),
                    line_notes: &self.line_notes,
                    live_values: self.live_values_chip(),
                    resources: (!self.res.chip.is_empty()).then_some(self.res.chip.as_str()),
                    inline_completions: self.inline_completions_chip(),
                    heat: self.profiler.view.as_ref(),
                    run_bar: self.profile_run_bar(),
                    dbg: Some(&self.dbg),
                    outline: outline_ui::view(&self.outline, self.active_file(), self.tests.view.for_path(&self.active_file().path)),
                    tests: Some(&self.tests),
                    lightbulb: self.lightbulb_view(),
                };
                let cursor_visible = self.cursor_visible || !self.user_settings.cursor_blink;
                let frame_start = Instant::now();
                // The pixel offset only holds while the viewport is where
                // the last trackpad scroll left it.
                if self.scroll_sub_anchor != (self.active_idx, self.files[self.active_idx].editor.top_row()) {
                    self.scroll_sub_px = 0.0;
                }
                let group_tabs = self.group_tabs();
                let group_active: Vec<usize> = (0..self.group_count).map(|g| self.group_active_idx(g).unwrap_or(self.active_idx)).collect();
                let groups = renderer::EditorGroups { tabs: &group_tabs, active: &group_active, focused: self.focused_group(), drop: self.pane_drop_rect() };
                let active_tab_width = self.active_settings().tab_width.max(1);
                let ghost_current = self.ghost_is_current();
                let explorer_view = self.explorer_view();
                let keymap_view = self.keymap_editor_view();
                let problem_totals = self.problem_totals();
                if let Some(r) = &mut self.renderer {
                    r.threads_draw.chip = threads_chip;
                    r.tab_width = active_tab_width;
                    r.set_right_layout(self.chat.visible, self.browser.visible);
                    r.scroll_sub_px = self.scroll_sub_px;
                    r.problem_totals = Some(problem_totals);
                    r.canvas_active = self.canvas.visible;
                    r.tab_popup = self.tabs.popup.clone();
                    r.keymap_editor = keymap_view;
                    r.render(
                        &self.files,
                        self.active_idx,
                        &self.workspace_files,
                        &self.tree,
                        self.sidebar_scroll,
                        cursor_visible,
                        self.hover.as_ref(),
                        self.completion.as_ref(),
                        self.palette.as_ref(),
                        self.symbols.as_ref(),
                        bottom,
                        self.debug.as_ref(),
                        chat_arg,
                        browser_arg,
                        settings_arg,
                        find_arg,
                        &self.menu_bar,
                        self.mouse_pos,
                        &self.git_status,
                        renderer::EditorPopups {
                            ctx_menu: self.ctx_menu.as_ref(),
                            ghost: self.ghost.as_ref().filter(|_| ghost_current),
                            rename: self.rename_box.as_ref(),
                            code_actions: self.code_actions.as_ref(),
                            signature: self.signature.as_ref(),
                        },
                        SidebarArgs {
                            ext: &self.ext,
                            ext_registry: &self.ext_registry,
                            view: self.sidebar_view,
                            search: &self.search,
                            search_focused: self.search_focused,
                            git_panel: &self.git_panel,
                            workspace_name: self.workspace_root.file_name().and_then(|n| n.to_str()).filter(|_| self.workspace_root != onboarding::no_folder_dir()),
                            explorer_focused: self.explorer_focused,
                            tree_edit: self.tree_edit.as_ref(),
                            explorer: &explorer_view,
                        },
                        &self.toasts,
                        &extras,
                        &groups,
                    );
                }
                // The scroll that shows a find match in the transcript.
                self.threads_after_render();
                self.onb_after_render();
                self.smooth_scroll_restore(scroll_saved);
                // Keep the native web view over the browser panel's page area;
                // hide it while a menu or modal would otherwise sit under it.
                // Menus only hide it when they actually reach over the page
                // (a right-click in the editor beside it leaves it shown).
                let menus_over = self.renderer.as_ref().is_some_and(|r| r.menus_over_page());
                let modal = self.palette.is_some() || self.settings_panel.visible || menus_over || self.symbols.is_some() || self.ext.detail.is_some() || self.onb.sheet.is_some();
                let page = if self.browser.visible && !modal {
                    self.renderer.as_ref().and_then(|r| r.browser_page_rect())
                } else {
                    None
                };
                let scale = self.renderer.as_ref().map(|r| r.scale).unwrap_or(1.0);
                self.web.sync(page, scale);
                // Extensions' webviews the same way: over the areas drawn
                // for them, hidden while something must show above them.
                let over_web = self.renderer.as_ref().is_some_and(|r| r.menus_over_webviews());
                self.surface_sync_webviews(self.palette.is_some() || self.settings_panel.visible || self.symbols.is_some() || self.ext.detail.is_some() || self.onb.sheet.is_some() || over_web);
                // PDF tabs' web views the same way (`pdf.rs`).
                self.pdf_sync(self.palette.is_some() || self.settings_panel.visible || self.symbols.is_some() || self.ext.detail.is_some() || self.onb.sheet.is_some() || over_web);
                // Keep the input method's candidate window at the caret.
                let caret = self.renderer.as_ref().and_then(|r| r.ime_caret);
                if caret.is_some() && caret != self.ime_area {
                    self.ime_area = caret;
                    if let (Some(w), Some((x, y, h))) = (self.window.as_ref(), caret) {
                        // Device pixels (winit converts with the window's
                        // real backing scale, which `IDE2_SCALE` overrides).
                        let s = self.renderer.as_ref().map(|r| r.scale as f64).unwrap_or(1.0);
                        w.set_ime_cursor_area(
                            winit::dpi::PhysicalPosition::new(x as f64 * s, y as f64 * s),
                            winit::dpi::PhysicalSize::new(2.0 * s, h as f64 * s),
                        );
                    }
                }
                #[cfg(target_os = "macos")]
                if std::mem::take(&mut self.native_menu_due) {
                    let proxy = std::sync::Mutex::new(self.proxy.clone());
                    native_menu::install(
                        "ide_2",
                        Box::new(move |choice| {
                            if let Ok(p) = proxy.lock() {
                                let _ = p.send_event(UserEvent::NativeMenu(choice));
                            }
                        }),
                    );
                }
                if let Some(p) = self.perf.as_mut() {
                    let total = frame_start.elapsed().as_micros().min(u32::MAX as u128) as u32;
                    let wait = self.renderer.as_ref().map(|r| r.last_acquire_us).unwrap_or(0);
                    p.push(total.saturating_sub(wait));
                }
                perf_probe::frame_wait(self.renderer.as_ref().map(|r| r.last_acquire_us).unwrap_or(0) as u64);
            }
            WindowEvent::MouseWheel { delta, .. } => {
                // Trackpad deltas are device pixels.
                let s = self.renderer.as_ref().map(|r| r.scale as f64).unwrap_or(1.0);
                let delta = match delta {
                    MouseScrollDelta::PixelDelta(p) => MouseScrollDelta::PixelDelta(winit::dpi::PhysicalPosition::new(p.x / s, p.y / s)),
                    d => d,
                };
                self.on_mouse_wheel(delta);
            }
            // Trackpad pinch and two-finger double tap: zoom the picture
            // under the pointer.
            WindowEvent::PinchGesture { delta, .. } => {
                if !self.canvas_pinch(delta) {
                    self.image_pinch(delta);
                }
            }
            WindowEvent::DoubleTapGesture { .. } => {
                if !self.canvas_smart_zoom() {
                    self.image_smart_zoom();
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                // Device → logical pixels (everything above the renderer
                // is logical).
                let s = self.renderer.as_ref().map(|r| r.scale).unwrap_or(1.0);
                self.on_cursor_moved(position.x as f32 / s, position.y as f32 / s);
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                if let Some(r) = self.renderer.as_mut() {
                    r.set_scale(scale_factor as f32);
                }
                if let Some(w) = &self.window {
                    let sz = w.inner_size();
                    if let Some(r) = self.renderer.as_mut() {
                        r.resize(sz.width, sz.height, &mut self.files[self.active_idx].editor);
                    }
                    w.request_redraw();
                }
            }
            // Files dragged in from Finder: onto the Claude panel they are
            // attached to the message; anywhere else they are opened.
            WindowEvent::DroppedFile(path) => {
                let over_chat = self.chat.visible
                    && match (self.mouse_pos, self.renderer.as_ref()) {
                        (Some((x, _)), Some(r)) => renderer::is_in_chat_panel(x, r.window_dims().0, r.chat_own_w()),
                        // No pointer position during a drag on some systems:
                        // go by where the keyboard focus is.
                        _ => self.chat.focused,
                    };
                if over_chat {
                    self.chat_attach_paths(&[path]);
                } else if self.term_drop(&path) {
                    // Typed at the terminal's prompt as a quoted path.
                } else if self.explorer_dropped_file(&path) {
                    // Onto the explorer: copied into the folder there.
                } else if path.is_file() {
                    self.open_file_bg(path);
                    self.request_redraw();
                }
            }
            WindowEvent::CursorLeft { .. } => {
                self.mouse_pos = None;
                self.hover_due = None;
                self.request_redraw();
                if self.hover.is_some() {
                    self.hover = None;
                    self.request_redraw();
                }
            }
            WindowEvent::ModifiersChanged(mods) => {
                self.modifiers = mods.state();
                self.term_link_update();
                self.tabs_modifiers_changed();
            }
            WindowEvent::MouseInput { state, button, .. } => {
                self.on_mouse_input(state, button);
            }
            WindowEvent::KeyboardInput { event, .. } => {
                self.on_key(&KeyInput::from_winit(&event));
            }
            WindowEvent::Ime(ime) => self.on_ime(ime),
            _ => {}
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_none() {
            return;
        }
        let _probe = perf_probe::span("about_to_wait", String::new(), false);
        perf_probe::count_wake();
        let now = Instant::now();

        // Test hook: `IDE2_SCREENSHOT=/path.png [IDE2_SCREENSHOT_AFTER_MS=n]`
        // dumps a frame once the app has settled, then exits when
        // `IDE2_EXIT_AFTER_SHOT=1`.
        if let Some(due) = self.startup_cmds_due {
            if now >= due {
                self.startup_cmds_due = None;
                // `IDE2_STARTUP_CMDS=CommandPalette,ToggleVimMode` runs
                // commands (by `Debug` name) once the app is up — a test hook.
                if let Ok(list) = std::env::var("IDE2_STARTUP_CMDS") {
                    for name in list.split(',').map(|s| s.trim_matches(' ')).filter(|s| !s.is_empty()) {
                        self.run_test_cmd(name);
                    }
                    self.request_redraw();
                }
            }
        }
        // Scripted input: one step per wake-up, so each gets its own frame.
        let step = match self.script.as_mut() {
            Some((steps, due)) if now >= *due => steps.pop_front(),
            _ => None,
        };
        if let Some(step) = step {
            self.sync_viewport();
            let delay = self.run_script_step(&step);
            if let Some((steps, due)) = self.script.as_mut() {
                *due = Instant::now() + Duration::from_millis(delay);
                if steps.is_empty() {
                    self.script = None;
                }
            }
        }
        if self.bench_keys_left > 0 {
            self.bench_keys_left -= 1;
            let ch = if self.bench_keys_left % 20 == 0 { '\n' } else { 'x' };
            if ch == '\n' {
                let tab = self.active_file().editor.indent_unit();
                self.active_file_mut().editor.insert_newline(&tab);
            } else {
                self.active_file_mut().editor.type_char_autopair(ch);
            }
            self.active_file_mut().editor.reveal_cursor();
            self.after_buffer_edit();
            self.sync_lsp_after_edit();
            self.request_redraw();
            if self.bench_keys_left == 0 {
                self.perf_report("typing");
            }
        }
        if let Some(due) = self.screenshot_due {
            if now >= due {
                self.screenshot_due = None;
                if let Ok(p) = std::env::var("IDE2_SCREENSHOT") {
                    if let Some(r) = self.renderer.as_mut() {
                        r.request_screenshot(PathBuf::from(p));
                    }
                    self.request_redraw();
                    if std::env::var("IDE2_EXIT_AFTER_SHOT").is_ok() {
                        self.exit_due = Some(now + Duration::from_millis(400));
                    }
                }
            }
        }
        if let Some(due) = self.exit_due {
            if now >= due {
                // As a real quit: unsaved buffers kept for next time.
                self.hot_exit_takes_over();
                self.save_session();
                event_loop.exit();
                return;
            }
        }

        if let Some(due) = self.hover_due {
            if now >= due {
                self.hover_due = None;
                // While paused, the debugger's value comes first; none over
                // jump labels.
                if !self.jump_active() && !self.pointer_on_line_note() && !self.dbg_hover_at_mouse() {
                    self.send_hover_request_at_mouse();
                }
            }
        }

        if self.expire_toasts() {
            self.request_redraw();
        }
        if let Some(due) = self.autosave_due {
            if now >= due {
                self.autosave_due = None;
                if self.user_settings.autosave_delay_ms > 0 {
                    let mut wrote = false;
                    for i in 0..self.files.len() {
                        if self.files[i].editor.buffer.is_modified() && !self.files[i].untitled && self.files[i].is_doc() {
                            let text = self.files[i].editor.buffer.text_for_save();
                            let bytes = encoding::encode(&text, self.files[i].encoding);
                            if std::fs::write(&self.files[i].path, &bytes).is_ok() {
                                self.files[i].editor.buffer.mark_saved();
                                let saved = self.files[i].path.clone();
                                self.timeline_saved(&saved, &bytes);
                                wrote = true;
                            }
                        }
                    }
                    if wrote {
                        if let Some(g) = self.git.as_ref() {
                            g.refresh();
                        }
                        self.request_redraw();
                    }
                }
            }
        }
        if let Some(due) = self.ghost_due {
            if now >= due {
                self.ghost_due = None;
                self.request_ghost();
            }
        }
        self.sync_background_files();
        self.tick_pull_diagnostics(now);
        if self.web.is_open() {
            let open = self.web.devtools_open();
            if open && !self.devtools_was_open && self.devtools_detach.is_empty() {
                self.devtools_detach = vec![now + Duration::from_millis(400), now + Duration::from_millis(1200), now + Duration::from_millis(2500)];
            }
            self.devtools_was_open = open;
        }
        if self.devtools_detach.first().is_some_and(|d| now >= *d) {
            self.devtools_detach.remove(0);
            self.web.detach_devtools();
        }
        if self.devtools_was_open {
            let project = self.workspace_root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            web_view::retitle_inspector(&project);
        }
        self.tick_inlay_hints(now);
        self.tick_document_colors(now);
        let image_wake = self.tick_images(now);
        let canvas_wake = self.tick_canvas(now);
        let ext_wake = self.tick_extensions(now);
        let ssr_wake = self.ssr_tick(now);
        let term_wake = self.term_tick(now);
        self.cli_tick();
        let search_wake = self.search_tick(now);
        let res_wake = self.res_tick(now);
        let profile_wake = self.profile_tick(now);
        let tests_wake = self.tests_tick(now);
        let explorer_wake = self.explorer_tick(now);
        let tabs_wake = self.tabs_tick(now);
        let lsp_ui_wake = self.lsp_ui_tick(now);
        let bulb_wake = self.lightbulb_tick(now);
        let outline_wake = self.outline_tick(now);
        if self.save_deadline.is_some_and(|d| now >= d) {
            tracing::warn!("save: formatter did not answer in time; writing as is");
            self.flush_pending_save();
        }
        self.git_after_save_tick();
        self.tick_dev_urls(now);
        if matches!(&self.pending_term_input, Some((_, _, due)) if now >= *due) {
            if let Some((id, text, _)) = self.pending_term_input.take() {
                if let Some(t) = self.terminals.iter().find(|t| t.session.id == id) {
                    t.session.write_input(text.as_bytes());
                }
            }
        }

        let mut next_wake = if now < self.force_visible_until {
            if !self.cursor_visible {
                self.cursor_visible = true;
                self.request_redraw();
            }
            self.force_visible_until
        } else if self.caret_blinks(now) {
            if now >= self.blink_due {
                self.cursor_visible = !self.cursor_visible;
                self.blink_due = now + CURSOR_BLINK_PERIOD;
                self.request_redraw();
            }
            self.blink_due
        } else {
            // Not blinking (unfocused, idle, or switched off): a solid
            // caret and no frames. The loop still looks in once a second
            // for the few things here that are polled.
            if !self.cursor_visible {
                self.cursor_visible = true;
                self.request_redraw();
            }
            now + IDLE_HEARTBEAT
        };

        if let Some(due) = self.hover_due {
            if due < next_wake {
                next_wake = due;
            }
        }
        if let Some(t) = self.toasts.iter().map(|t| t.until).min() {
            next_wake = next_wake.min(t);
        }
        if let Some(g) = self.ghost_due {
            next_wake = next_wake.min(g);
        }
        if let Some(a) = self.autosave_due {
            next_wake = next_wake.min(a);
        }
        if let Some(d) = self.screenshot_due {
            next_wake = next_wake.min(d);
        }
        if let Some(d) = self.startup_cmds_due {
            next_wake = next_wake.min(d);
        }
        if let Some((_, d)) = self.script.as_ref() {
            next_wake = next_wake.min(*d);
        }
        if let Some((_, _, d)) = self.pending_term_input.as_ref() {
            next_wake = next_wake.min(*d);
        }
        if let Some(d) = self.inlay_due {
            next_wake = next_wake.min(d);
        }
        if let Some(d) = self.colors_due {
            next_wake = next_wake.min(d);
        }
        if let Some(d) = self.pull_due {
            next_wake = next_wake.min(d);
        }
        if let Some(d) = self.devtools_detach.first() {
            next_wake = next_wake.min(*d);
        }
        if let Some(d) = image_wake {
            next_wake = next_wake.min(d);
        }
        if let Some(d) = canvas_wake {
            next_wake = next_wake.min(d);
        }
        if let Some(d) = ext_wake {
            next_wake = next_wake.min(d);
        }
        if let Some(d) = ssr_wake {
            next_wake = next_wake.min(d);
        }
        if let Some(d) = term_wake {
            next_wake = next_wake.min(d);
        }
        if let Some(d) = search_wake {
            next_wake = next_wake.min(d);
        }
        if let Some(d) = res_wake {
            next_wake = next_wake.min(d);
        }
        if let Some(d) = profile_wake {
            next_wake = next_wake.min(d);
        }
        if let Some(d) = tests_wake {
            next_wake = next_wake.min(d);
        }
        if let Some(d) = explorer_wake {
            next_wake = next_wake.min(d);
        }
        if let Some(d) = tabs_wake {
            next_wake = next_wake.min(d);
        }
        if let Some(d) = outline_wake {
            next_wake = next_wake.min(d);
        }
        if let Some(d) = lsp_ui_wake {
            next_wake = next_wake.min(d);
        }
        if let Some(d) = bulb_wake {
            next_wake = next_wake.min(d);
        }
        // Notice an inspector opened from inside the page within a second.
        if self.web.is_open() && self.browser.visible {
            next_wake = next_wake.min(now + Duration::from_millis(1000));
        }
        if let Some(d) = self.save_deadline {
            next_wake = next_wake.min(d);
        }
        if let Some(d) = self.dev_url_scan_due {
            next_wake = next_wake.min(d);
        }
        if let Some(d) = self.progress_redraw_due {
            if now >= d {
                self.progress_redraw_due = None;
                self.progress_redraw_at = now + PROGRESS_REDRAW_EVERY;
                self.request_redraw();
            } else {
                next_wake = next_wake.min(d);
            }
        }
        if let Some(d) = self.exit_due {
            next_wake = next_wake.min(d);
        }
        // A vim message goes when its time is up: cleared (a past due
        // time left set made the loop spin at full CPU) and drawn away.
        if let Some((_, until)) = self.vim_message {
            if now >= until {
                self.vim_message = None;
                self.request_redraw();
            } else {
                next_wake = next_wake.min(until);
            }
        }
        // Animate the browser's loading bar.
        if self.browser.visible && self.browser.loading {
            self.request_redraw();
            next_wake = next_wake.min(now + std::time::Duration::from_millis(33));
        }
        // Keep the "thinking…" indicator animating while a reply is pending.
        if self.chat.visible && self.chat.streaming {
            self.request_redraw();
            next_wake = next_wake.min(now + std::time::Duration::from_millis(120));
        }
        event_loop.set_control_flow(ControlFlow::WaitUntil(next_wake));
    }
}

/// Input entry points. `window_event` forwards here, and so does the scripted
/// test hook (`run_script_step`), so both exercise exactly the same code.
impl App {
    fn on_mouse_wheel(&mut self, delta: MouseScrollDelta) {
        // The suggestion list would be left behind by the text.
        if self.completion.take().is_some() {
            self.request_redraw();
        }
        if self.onb_wheel(delta) {
            return;
        }
        if self.canvas_wheel(delta) {
            return;
        }
        if self.keymap_editor_wheel(delta) {
            return;
        }
        // Panes: the wheel over another pane scrolls that pane's editor (or
        // its tab strip) without moving the focus.
        if self.group_count > 1 {
            let over = match (self.mouse_pos, self.renderer.as_ref()) {
                (Some((mx, my)), Some(r)) => r.pane_at(mx, my),
                _ => None,
            };
            let focused = self.focused_group();
            if let Some(g) = over.filter(|&g| g != focused) {
                if let Some(o) = self.group_active_idx(g) {
                    let prev = self.active_idx;
                    self.active_idx = o;
                    if let Some(r) = self.renderer.as_mut() {
                        r.set_focused_group(g);
                    }
                    self.on_mouse_wheel_here(delta);
                    self.active_idx = prev;
                    if let Some(r) = self.renderer.as_mut() {
                        r.set_focused_group(focused);
                    }
                    self.request_redraw();
                    return;
                }
            }
        }
        self.on_mouse_wheel_here(delta);
    }

    fn on_mouse_wheel_here(&mut self, delta: MouseScrollDelta) {
                if self.browser_strip_wheel(delta) {
                    return;
                }
                if self.timeline_wheel(delta) {
                    return;
                }
                if self.profile_wheel(delta) {
                    return;
                }
                if self.dbg_wheel(delta) {
                    return;
                }
                if self.outline_wheel(delta) {
                    return;
                }
                if self.tests_wheel(delta) {
                    return;
                }
                // Wheel over an overflowing tab strip scrolls the tabs.
                if let (Some((mx, my)), Some(r)) = (self.mouse_pos, self.renderer.as_mut()) {
                    if r.in_tab_strip(mx, my) {
                        let d = match delta {
                            MouseScrollDelta::LineDelta(dx, dy) => (if dx.abs() > dy.abs() { dx } else { dy }) * -40.0,
                            MouseScrollDelta::PixelDelta(p) => -(if p.x.abs() > p.y.abs() { p.x } else { p.y }) as f32,
                        };
                        r.scroll_tabs(d);
                        self.request_redraw();
                        return;
                    }
                }
                // An extension's tree in the side bar.
                if self.sidebar_visible && self.sidebar_view == SidebarView::Extension {
                    let over = match (self.mouse_pos, self.renderer.as_ref()) {
                        (Some((mx, my)), Some(r)) => r.ext_tree_rect.is_some_and(|(x, y, w, h)| mx >= x && mx < x + w && my >= y && my < y + h),
                        _ => false,
                    };
                    if over {
                        let rows = match delta {
                            MouseScrollDelta::LineDelta(_, dy) => -(dy * 3.0).round() as i32,
                            MouseScrollDelta::PixelDelta(p) if p.y.abs() < 4.0 => 0,
                            MouseScrollDelta::PixelDelta(p) => -((p.y / 22.0).abs().ceil() * p.y.signum()) as i32,
                        };
                        self.surface_tree_scroll(rows);
                        return;
                    }
                }
                // The settings page scrolls its own list, row by row.
                if self.settings_panel.visible {
                    let dy = match delta {
                        MouseScrollDelta::LineDelta(_, dy) => dy,
                        MouseScrollDelta::PixelDelta(p) => p.y as f32 / 24.0,
                    };
                    if dy <= -0.5 {
                        let max = self.renderer.as_ref().map_or(usize::MAX, |r| r.settings_list.1);
                        self.settings_panel.scroll = (self.settings_panel.scroll + 1).min(max);
                    } else if dy >= 0.5 {
                        self.settings_panel.scroll = self.settings_panel.scroll.saturating_sub(1);
                    }
                    self.request_redraw();
                    return;
                }
                // The extension sheet scrolls its README; the Extensions
                // list scrolls by rows.
                {
                    let rows = match delta {
                        MouseScrollDelta::LineDelta(_, dy) => -(dy.round() as i32),
                        MouseScrollDelta::PixelDelta(p) => -self.scroll.add_pixels(p.y as f32),
                    };
                    if self.ext.detail.is_some() {
                        let max = self.renderer.as_ref().map(|r| r.ext_readme_max_scroll()).unwrap_or(0);
                        if let Some(d) = self.ext.detail.as_mut() {
                            d.scroll = (d.scroll as i64 + rows as i64 * 3).clamp(0, max as i64) as usize;
                        }
                        self.request_redraw();
                        return;
                    }
                    let over_list = self.sidebar_visible
                        && self.sidebar_view == SidebarView::Extensions
                        && match (self.mouse_pos, self.renderer.as_ref()) {
                            (Some((mx, my)), Some(r)) => r.in_ext_list(mx, my),
                            _ => false,
                        };
                    if over_list {
                        self.ext_scroll(rows);
                        return;
                    }
                }
                // The structural search results.
                if self.ssr_wheel(delta) {
                    return;
                }
                // The text search results.
                if self.search_wheel(delta) {
                    return;
                }
                // Over a diff tab: its own rows (`diff_tab.rs`).
                if self.diff_tab_wheel(delta) {
                    return;
                }
                // Over a picture: zoom / pan it.
                if self.image_wheel(delta) {
                    return;
                }
                // Cmd/Ctrl + wheel zooms the editor font.
                if self.modifiers.super_key() || self.modifiers.control_key() {
                    let dy = match delta {
                        MouseScrollDelta::LineDelta(_, dy) => dy,
                        MouseScrollDelta::PixelDelta(p) => p.y as f32 / 20.0,
                    };
                    if dy.abs() >= 0.5 {
                        self.zoom_by(if dy > 0.0 { 1.0 } else { -1.0 });
                    }
                    return;
                }
                // Wheel over the Problems list.
                if self.terminal_visible && self.bottom_tab == BottomTab::Problems {
                    if let Some((mx, my)) = self.mouse_pos {
                        if self.is_in_terminal_panel(mx, my) {
                            let lines = match delta {
                                MouseScrollDelta::LineDelta(_, dy) => (dy.round() as i32) * 3,
                                MouseScrollDelta::PixelDelta(p) => self.scroll.add_pixels(p.y as f32),
                            };
                            let n = self.problem_rows_shown().len();
                            self.problems_scroll = (self.problems_scroll as i64 - lines as i64).clamp(0, n.saturating_sub(1) as i64) as usize;
                            self.request_redraw();
                            return;
                        }
                    }
                }
                // Wheel over the Resource Meter: its rows.
                if self.res_visible() {
                    if let Some((mx, my)) = self.mouse_pos {
                        if self.is_in_terminal_panel(mx, my) {
                            let lines = match delta {
                                MouseScrollDelta::LineDelta(_, dy) => (dy.round() as i32) * 3,
                                MouseScrollDelta::PixelDelta(p) => self.scroll.add_pixels(p.y as f32),
                            };
                            self.res_scroll(-lines);
                            return;
                        }
                    }
                }
                // Wheel over the Output tab: the channel's lines.
                if self.terminal_visible && self.bottom_tab == BottomTab::Output {
                    if let Some((mx, my)) = self.mouse_pos {
                        if self.is_in_terminal_panel(mx, my) {
                            let lines = match delta {
                                MouseScrollDelta::LineDelta(_, dy) => (dy.round() as i32) * 3,
                                MouseScrollDelta::PixelDelta(p) => self.scroll.add_pixels(p.y as f32),
                            };
                            let total = self.host.output_view().2.lines().count() as i64;
                            self.host.output_scroll = (self.host.output_scroll as i64 + lines as i64).clamp(0, total) as usize;
                            self.request_redraw();
                            return;
                        }
                    }
                }
                // Wheel over the Debug Console: its output.
                if self.terminal_visible && self.bottom_tab == BottomTab::DebugConsole {
                    if let Some((mx, my)) = self.mouse_pos {
                        if self.is_in_terminal_panel(mx, my) {
                            let lines = match delta {
                                MouseScrollDelta::LineDelta(_, dy) => (dy.round() as i32) * 3,
                                MouseScrollDelta::PixelDelta(p) => self.scroll.add_pixels(p.y as f32),
                            };
                            let c = &mut self.debug_console;
                            c.scroll = (c.scroll as i64 + lines as i64).clamp(0, c.lines.len() as i64) as usize;
                            self.request_redraw();
                            return;
                        }
                    }
                }
                // Wheel over the terminal: its scrollback, or — when a
                // full-screen program (less, vim, man) owns the screen —
                // arrow keys, which is what those programs scroll by.
                if self.terminal_visible && self.bottom_tab == BottomTab::Terminal {
                    if let Some((mx, my)) = self.mouse_pos {
                        if self.is_in_terminal_panel(mx, my) && self.term().is_some() {
                            let lines = match delta {
                                MouseScrollDelta::LineDelta(_, dy) => (dy.round() as i32) * 3,
                                MouseScrollDelta::PixelDelta(p) => self.scroll.add_pixels(p.y as f32),
                            };
                            if let (true, Some(t)) = (lines != 0, self.term()) {
                                if t.alt_screen() {
                                    let key: &[u8] = match (lines > 0, t.app_cursor()) {
                                        (true, true) => b"\x1bOA",
                                        (true, false) => b"\x1b[A",
                                        (false, true) => b"\x1bOB",
                                        (false, false) => b"\x1b[B",
                                    };
                                    for _ in 0..lines.unsigned_abs().min(50) {
                                        t.write_input(key);
                                    }
                                } else {
                                    t.scroll(lines);
                                }
                                self.request_redraw();
                            }
                            return;
                        }
                    }
                }
                // Trackpad over the editor: scroll by pixels.
                if let MouseScrollDelta::PixelDelta(p) = delta {
                    let (over_right, over_sidebar) = match (self.mouse_pos, self.renderer.as_ref()) {
                        (Some((x, _)), Some(r)) => {
                            let (w, _) = r.window_dims();
                            let right_open = self.chat.visible || self.browser.visible;
                            (right_open && renderer::is_in_chat_panel(x, w, r.chat_panel_w), renderer::is_in_sidebar(x, r.sidebar_w))
                        }
                        _ => (false, false),
                    };
                    if !over_right && !over_sidebar {
                        self.scroll_editor_px(-(p.y as f32));
                        let dx = -(p.x as f32) / 8.0;
                        if dx.abs() >= 1.0 {
                            let f = self.active_file_mut();
                            let cur = f.editor.viewport.left_column as i32;
                            f.editor.viewport.left_column = (cur + dx as i32).max(0) as u32;
                        }
                        return;
                    }
                }
                let lines_to_scroll = match delta {
                    MouseScrollDelta::LineDelta(_, dy) => -(dy.round() as i32) * 3,
                    MouseScrollDelta::PixelDelta(p) => -self.scroll.add_pixels(p.y as f32),
                };
                // Wheel over the chat transcript scrolls it (lines up from
                // the bottom; 0 = pinned to newest).
                if self.chat.visible {
                    let over_chat = match (self.mouse_pos, self.renderer.as_ref()) {
                        (Some((x, _)), Some(r)) => {
                            let (w, _) = r.window_dims();
                            renderer::is_in_chat_panel(x, w, r.chat_own_w())
                        }
                        _ => false,
                    };
                    // History's list scrolls itself (`threads_history.rs`).
                    if over_chat && self.history_wheel(lines_to_scroll as i64) {
                        return;
                    }
                    if over_chat {
                        // Wheel up (negative lines) = scroll back in history.
                        let cur = self.chat.scroll_lines as i64;
                        self.chat.scroll_lines = (cur - lines_to_scroll as i64).max(0) as usize;
                        self.request_redraw();
                        return;
                    }
                }
                // Route to sidebar or editor based on mouse position.
                let sidebar_w = self.renderer.as_ref().map(|r| r.sidebar_w).unwrap_or(240.0);
                let over_sidebar = self
                    .mouse_pos
                    .map(|(x, _)| renderer::is_in_sidebar(x, sidebar_w))
                    .unwrap_or(false);
                if over_sidebar {
                    let row_h: f32 = 22.0; // TREE_ROW_H in renderer
                    let tree_header_h: f32 = 28.0;
                    let (_, win_h) = self
                        .renderer
                        .as_ref()
                        .map(|r| r.window_dims())
                        .unwrap_or((0.0, 0.0));
                    let title_bar_h: f32 = 28.0; // sidebar starts under the menu bar
                    let visible_h =
                        (win_h - title_bar_h - renderer::STATUS_BAR_H - tree_header_h).max(0.0);
                    let content_h = self.tree.rows.len() as f32 * row_h;
                    let max_scroll = (content_h - visible_h).max(0.0);
                    self.sidebar_scroll = (self.sidebar_scroll
                        + lines_to_scroll as f32 * line_height())
                        .clamp(0.0, max_scroll);
                    self.request_redraw();
                } else {
                    self.scroll_by(lines_to_scroll);
                    // Horizontal wheel/trackpad → column scroll.
                    let dx = match delta {
                        MouseScrollDelta::LineDelta(dx, _) => -dx * 3.0,
                        MouseScrollDelta::PixelDelta(p) => -(p.x as f32) / 8.0,
                    };
                    if dx.abs() >= 1.0 {
                        let f = self.active_file_mut();
                        let cur = f.editor.viewport.left_column as i32;
                        f.editor.viewport.left_column = (cur + dx as i32).max(0) as u32;
                        self.request_redraw();
                    }
                }
            
    }

    fn on_cursor_moved(&mut self, x: f32, y: f32) {
                self.mouse_pos = Some((x, y));
                self.explorer_drag_to(x, y);
                if self.explorer.drag.as_ref().is_some_and(|d| matches!(d.target, explorer::DropTarget::Editor)) || self.pane_drop.is_some() && self.dragging_tab.is_none() {
                    let p = if self.explorer.drag.as_ref().is_some_and(|d| matches!(d.target, explorer::DropTarget::Editor)) { self.pane_drop_at(x, y) } else { None };
                    if p != self.pane_drop {
                        self.pane_drop = p;
                        self.request_redraw();
                    }
                }
                if let Some((idx, x0)) = self.dragging_tab {
                    // Reorder live: the dragged tab swaps into whichever
                    // slot the pointer is over. Over another pane (its
                    // strip or its body) it is dropped there on release
                    // (`panes_app.rs`).
                    if (x - x0).abs() > 4.0 {
                        self.tab_drag_moved = true;
                    }
                    let n = self.files.len();
                    let elsewhere = self.tab_drag_moved && self.panes_tab_drag_move(idx, x, y);
                    let own = self.files.get(idx).map(|f| f.group);
                    let target = self.renderer.as_ref().and_then(|r| r.tab_index_at(x, y, n)).filter(|&t| !elsewhere && self.files.get(t).map(|f| f.group) == own);
                    if let Some(t) = target.filter(|&t| self.tab_drag_moved && t != idx && idx < n) {
                        let f = self.files.remove(idx);
                        self.files.insert(t, f);
                        self.active_idx = t;
                        self.dragging_tab = Some((t, x0));
                        self.request_redraw();
                    }
                } else if self.dragging_terminal {
                    let cell = self.renderer.as_ref().and_then(|r| r.terminal_cell_at(x, y));
                    if let (Some((row, col)), Some(t)) = (cell, self.term()) {
                        t.select_update(row, col);
                        self.request_redraw();
                    }
                } else if let Some(kind) = self.dragging_splitter {
                    self.update_splitter_drag(kind, x, y);
                } else if self.dragging_scrollbar || self.dragging_minimap {
                    // Both drive the same vertical mapping.
                    self.update_scrollbar_drag(y);
                } else if self.dragging_editor {
                    self.update_drag_selection(x, y);
                } else if self.diff_tab_drag_to(x, y) {
                } else if self.image_drag.is_some() {
                    self.image_drag_to(x, y);
                } else if self.tl.dragging {
                    self.timeline_drag_to(x);
                } else if !self.canvas_drag_to(x, y) {
                    self.canvas_hover(x, y);
                }
                if self.menu_bar.open.is_some() {
                    // Sliding along the bar opens the menu under the
                    // pointer; moving the mouse hands the highlight back
                    // from the keyboard.
                    if let Some(HitTarget::MenuLabel(i)) = self.renderer.as_mut().and_then(|r| r.hit_test_menu(x, y, &self.menu_bar)) {
                        self.menu_bar.switch_to(i);
                    }
                    self.menu_bar.selected = None;
                    self.request_redraw();
                }
                self.update_cursor_icon(x, y);
                self.term_link_update();
                self.line_notes_pointer(x, y);
                self.blame_pointer(x, y);
                self.dbg_pointer_moved(x, y);
                // The pointer may move into the hover (to copy a problem).
                if self.hover.is_some() && !self.pointer_in_hover(x, y) {
                    self.hover = None;
                    self.request_redraw();
                }
                // Keep the sidebar's row/button hover highlight live.
                if let Some(r) = self.renderer.as_ref() {
                    if x < r.sidebar_w {
                        self.request_redraw();
                    }
                }
                self.hover_due = Some(Instant::now() + HOVER_DEBOUNCE);
            
    }

    fn on_mouse_input(&mut self, state: ElementState, button: MouseButton) {
                if state == ElementState::Pressed {
                    // Glides stop where shown, jump labels go (`polish.rs`).
                    self.polish_mouse_down();
                    // A click ends a waiting chord (`keymap_app.rs`).
                    self.keymap_cancel_chord();
                }
                if button == MouseButton::Right && state == ElementState::Pressed {
                    if let Some((x, y)) = self.mouse_pos.filter(|&(x, y)| !(self.canvas.visible && self.canvas_view().contains(x, y)) && !self.onb_page_under_mouse() && self.onb.sheet.is_none()) {
                        // In another pane's text: that pane first (`panes_app.rs`).
                        let other = self.renderer.as_ref().and_then(|r| r.pane_at(x, y).filter(|&g| y >= r.pane_rect(g).1 + renderer::TAB_H));
                        if let Some(g) = other.filter(|&g| g != self.focused_group() && self.ctx_menu.is_none()) {
                            self.focus_group(g);
                            self.sync_viewport();
                        }
                        // On the breadcrumbs: copy the path (`outline_ui.rs`).
                        match self.renderer.as_ref().and_then(|r| r.hit_test_overlay(x, y)) {
                            Some(OverlayHit::Outline(h @ (outline_ui::OutlineHit::CrumbPath(_) | outline_ui::OutlineHit::CrumbSym(..)))) => self.outline_crumb_right_click(h),
                            _ => self.open_context_menu(x, y),
                        }
                    }
                }
                if button == MouseButton::Middle && state == ElementState::Pressed {
                    // Middle-click on a tab closes it.
                    if let (Some((x, y)), Some(r)) = (self.mouse_pos, self.renderer.as_mut()) {
                        let n = self.files.len();
                        let hit = r.hit_test(x, y, n, 0, 0.0, 0, 0, 0, 0, false, false);
                        if let HitTarget::Tab(i) | HitTarget::TabClose(i) = hit {
                            self.close_tab(i);
                        }
                    }
                }
                if button == MouseButton::Left {
                    match state {
                        ElementState::Pressed => {
                            if let Some((x, y)) = self.mouse_pos {
                                if self.handle_left_click(x, y) {
                                    self.request_redraw();
                                }
                            }
                        }
                        ElementState::Released => {
                            self.explorer_mouse_up();
                            if let Some((idx, _)) = self.dragging_tab.take().filter(|_| self.tab_drag_moved) {
                                if !self.panes_tab_drop(idx) {
                                    self.tabs_drag_finished();
                                }
                                self.save_session();
                            }
                            self.pane_drop = None;
                            self.end_pane_divider_drag();
                            self.dragging_editor = false;
                            self.diff_tab_mouse_up();
                            if self.image_drag.take().is_some() {
                                if let Some((x, y)) = self.mouse_pos {
                                    self.update_cursor_icon(x, y);
                                }
                            }
                            self.dragging_terminal = false;
                            self.timeline_release();
                            self.dragging_column = None;
                            self.dragging_splitter = None;
                            self.dragging_scrollbar = false;
                            self.dragging_minimap = false;
                            self.canvas_mouse_up();
                        }
                    }
                }
            
    }

    /// Input-method events: composition text is shown at the caret; the
    /// committed text is typed exactly as if it came from a key press, so
    /// every focus target (editor, fields, terminal, Claude) gets it.
    fn on_ime(&mut self, ime: winit::event::Ime) {
        use winit::event::Ime;
        match ime {
            Ime::Enabled => {}
            Ime::Preedit(text, _) => {
                self.ime_preedit = (!text.is_empty()).then_some(text);
                self.request_redraw();
            }
            Ime::Commit(text) => {
                self.ime_preedit = None;
                self.type_committed_text(&text);
            }
            Ime::Disabled => {
                self.ime_preedit = None;
                self.request_redraw();
            }
        }
    }

    /// Feed text from the input method (or a test) through normal key
    /// handling.
    fn type_committed_text(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        let s = winit::keyboard::SmolStr::new(text);
        let ev = KeyInput { logical_key: Key::Character(s.clone()), text: Some(s.clone()), state: ElementState::Pressed, base: Key::Character(s) };
        // Modifiers still held from the dead-key chord (⌥) must not turn
        // the text into a shortcut.
        let mods = self.modifiers;
        self.modifiers = ModifiersState::empty();
        self.on_key(&ev);
        self.modifiers = mods;
        self.request_redraw();
    }

    fn on_key(&mut self, ev: &KeyInput) {
                self.sync_viewport();
                // Zen mode's Esc Esc, jump labels (`polish.rs`).
                if self.polish_key(ev) {
                    self.request_redraw();
                    return;
                }
                let guard = self.diff_guard();
                let handled = self.handle_key(ev);
                self.enforce_diff_readonly(guard);
                if handled {
                    self.touched_input();
                    self.sync_lsp_after_edit();
                    self.request_redraw();
                }
            
    }
}

/// Test hooks: scripted input, state dumps and the legacy startup commands.
/// None of this runs unless `IDE2_SCRIPT` / `IDE2_STARTUP_CMDS` is set.
impl App {
    /// One `IDE2_STARTUP_CMDS` entry (also the script's `cmd` step): a
    /// `Command` by its `Debug` name, or one of the `name:arg` hooks below.
    fn run_test_cmd(&mut self, name: &str) {
                        if let Some(cmd) = commands::Command::all().into_iter().find(|c| format!("{c:?}") == name) {
                            self.run_command(cmd);
                        } else if let Some(rest) = name.strip_prefix("onb:") {
                            self.onb_test_hook(rest);
                        } else if let Some(rest) = name.strip_prefix("surface:") {
                            self.surface_test_hook(rest);
                        } else if let Some(rest) = name.strip_prefix("timeline:") {
                            self.timeline_test_hook(rest);
                        } else if let Some(rest) = name.strip_prefix("res:") {
                            self.res_test_hook(rest);
                        } else if let Some(rest) = name.strip_prefix("ext:") {
                            // Extensions: `ext:install:ID`, `ext:uninstall:ID`,
                            // `ext:enable:ID`, `ext:disable:ID`, `ext:open:ID`
                            // (ID = publisher.name, from the list shown),
                            // `ext:vsix:PATH`, `ext:cat:N`.
                            let (verb, arg) = rest.split_once(':').unwrap_or((rest, ""));
                            match verb {
                                "install" => self.ext_act(arg, ext_ui::ExtAct::Install),
                                "uninstall" => self.ext_act(arg, ext_ui::ExtAct::Uninstall),
                                "enable" => self.ext_act(arg, ext_ui::ExtAct::Enable),
                                "disable" => self.ext_act(arg, ext_ui::ExtAct::Disable),
                                "open" => self.ext_open_detail(arg),
                                "vsix" => self.install_vsix_file(PathBuf::from(arg)),
                                "cat" => {
                                    if let Some(c) = arg.parse::<usize>().ok().and_then(|i| ext::market::Category::ALL.get(i)) {
                                        self.ext_set_category(*c);
                                    }
                                }
                                _ => eprintln!("SCRIPT ! unknown ext hook {rest:?}"),
                            }
                        } else if let Some(rest) = name.strip_prefix("qa:") {
                            // Whole-app QA: `qa:reset` (`qa_hooks.rs`).
                            self.qa_test_hook(rest);
                        } else if let Some(rest) = name.strip_prefix("keymap:") {
                            // Keymap: `keymap:context`, `keymap:resolve:KEYS`, `keymap:editor:…` (`keymap_app.rs`).
                            self.keymap_test_hook(rest);
                        } else if let Some(rest) = name.strip_prefix("settings:") {
                            self.settings_test_hook(rest);
                        } else if let Some(rest) = name.strip_prefix("term:") {
                            // Terminal links and find (`term_ui::term_test_hook`).
                            self.term_test_hook(rest);
                        } else if let Some(rest) = name.strip_prefix("explorer:") {
                            // Explorer: `explorer:finder-copy:…`, `explorer:drop:…`, `explorer:diag:…`.
                            self.explorer_test_hook(rest);
                        } else if let Some(rest) = name.strip_prefix("tabs:") {
                            // Tabs, switcher, recent, layout (`tabs::tabs_test_hook`).
                            self.tabs_test_hook(rest);
                        } else if let Some(rest) = name.strip_prefix("diff:") {
                            // Diff tabs: `diff:mode:unified`, `diff:hunk:0:1:stage`… (`diff_tab::diff_test_hook`).
                            self.diff_test_hook(rest);
                        } else if let Some(rest) = name.strip_prefix("polish:") {
                            // Smooth scrolling, zen mode, jump labels… (`polish.rs`).
                            self.polish_test_hook(rest);
                        } else if let Some(rest) = name.strip_prefix("panes:") {
                            // Editor panes: `panes:dragdiv:K:POS`, `panes:dragtab:NAME:X:Y`… (`panes_app::panes_test_hook`).
                            self.panes_test_hook(rest);
                        } else if let Some(rest) = name.strip_prefix("git:") {
                            // Source Control and hunks: `git:amend`, `git:hunk:N:stage`… (`git_ui::git_test_hook`).
                            self.git_test_hook(rest);
                        } else if let Some(rest) = name.strip_prefix("search:") {
                            // Project search: `search:query:TEXT`, `search:open:F:M`… (`search_ui::search_hook`).
                            self.search_hook(rest);
                        } else if let Some(rest) = name.strip_prefix("lsp:") {
                            // Language features: `lsp:hover:L:C`, `lsp:lang:EXT` (`lsp_ui_hook`).
                            self.lsp_ui_hook(rest);
                        } else if let Some(rest) = name.strip_prefix("outline:") {
                            // The Outline view: `outline:filter:TEXT`, `outline:row:N` (`outline_ui::outline_hook`).
                            self.outline_hook(rest);
                        } else if let Some(rest) = name.strip_prefix("dbg:") {
                            // The debugger's UI: `dbg:cond:LINE:EXPR`, `dbg:watch:EXPR`… (`debug_ui::dbg_hook`).
                            self.dbg_hook(rest);
                        } else if let Some(rest) = name.strip_prefix("ssr:") {
                            // Structural search: `ssr:pattern:TEXT`, `ssr:apply:F:M`… (`ssr_ui::ssr_hook`).
                            self.ssr_hook(rest);
                        } else if let Some(rest) = name.strip_prefix("canvas:") {
                            self.canvas_test_hook(rest);
                        } else if let Some(rest) = name.strip_prefix("perfh:") {
                            // Large-input speed hooks (`qa/perf`).
                            self.perf_hook(rest);
                        } else if let Some(label) = name.strip_prefix("theme:") {
                            self.theme_pick(label);
                        } else if let Some(state) = name.strip_prefix("vim:") {
                            self.set_vim_mode(state == "on");
                        } else if let Some(text) = name.strip_prefix("type:") {
                            // Feed characters through the vim/typing path.
                            for ch in text.chars() {
                                if let Some(v) = self.vim.as_mut() {
                                    let _ = v;
                                    let key = match ch {
                                        '\u{1b}' => ide_editor::vim::VimKey::Esc,
                                        '\n' => ide_editor::vim::VimKey::Enter,
                                        c => ide_editor::vim::VimKey::Char(c),
                                    };
                                    let out = self.vim_handle(key);
                                    if out == ide_editor::vim::Outcome::PassThrough {
                                        self.active_file_mut().editor.type_char_autopair(ch);
                                    }
                                } else {
                                    self.active_file_mut().editor.type_char_autopair(ch);
                                }
                            }
                        } else if name == "chatdemo" {
                            // Test hook: a representative transcript, no network.
                            self.chat.visible = true;
                            self.browser.visible = false;
                            let push = |c: &mut ai::ChatPanel, role, content: &str| c.messages.push(ai::ChatMessage { role, content: content.to_string() });
                            push(&mut self.chat, ai::ChatRole::User, "Rename `MenuBar::toggle` to `open_menu` and run the tests");
                            push(&mut self.chat, ai::ChatRole::Assistant, "I'll find the definition first.");
                            let tool = |c: &mut ai::ChatPanel, name: &str, input: serde_json::Value, out: &str, st, exp| {
                                c.messages.push(ai::ChatMessage { role: ai::ChatRole::Tool, content: name.to_string() });
                                let i = c.messages.len() - 1;
                                c.tools.insert(i, ai::ToolCard { id: format!("t{i}"), name: name.to_string(), summary: claude_cli::tool_summary(name, &input), detail: claude_cli::tool_detail(name, &input), output: out.to_string(), status: st, expanded: exp });
                            };
                            tool(&mut self.chat, "Grep", serde_json::json!({"pattern": "fn toggle"}), "crates/app/src/menu.rs:142", ai::ToolStatus::Done, false);
                            tool(&mut self.chat, "Edit", serde_json::json!({"file_path": "/x/crates/app/src/menu.rs", "old_string": "    pub fn toggle(&mut self, i: usize) {", "new_string": "    pub fn open_menu(&mut self, i: usize) {"}), "", ai::ToolStatus::Done, true);
                            push(&mut self.chat, ai::ChatRole::Assistant, "Renamed it. Callers updated:\n\n- `main.rs` — click handler\n- `commands.rs` — keymap\n\n```rust\nself.menu_bar.open_menu(i);\n```\nNow running the tests.");
                            push(&mut self.chat, ai::ChatRole::Tool, "Bash");
                            let i = self.chat.messages.len() - 1;
                            let input = serde_json::json!({"command": "cargo test -p ide-app", "description": "Run the app tests"});
                            self.chat.asks.insert(i, ai::PermissionAsk { request_id: "r1".into(), tool: "Bash".into(), summary: claude_cli::tool_summary("Bash", &input), detail: claude_cli::tool_detail("Bash", &input), input, suggestion: Some(serde_json::json!({"type": "addRules"})), state: ai::AskState::Pending });
                        } else if let Some(p) = name.strip_prefix("chatimg:") {
                            self.chat.visible = true;
                            self.chat_attach_paths(&[PathBuf::from(p)]);
                        } else if name == "chatpaste" {
                            let ok = self.chat_paste_image();
                            eprintln!("SCRIPT   chatpaste -> {ok}");
                        } else if let Some(m) = name.strip_prefix("chatmodel:") {
                            self.chat.claude_model = Some(m.to_string());
                        } else if let Some(rest) = name.strip_prefix("review:") {
                            // Per-hunk review of Claude's edits (`agent_review_hook`).
                            self.agent_review_hook(rest);
                        } else if let Some(rest) = name.strip_prefix("assist:") {
                            // The inline assistant (`assist_hook`).
                            self.assist_hook(rest);
                        } else if let Some(rest) = name.strip_prefix("chatx:") {
                            // Claude panel extras (`chat_extras_hook`).
                            self.chat_extras_hook(rest);
                        } else if let Some(rest) = name.strip_prefix("threads:") {
                            // Several conversations, History, find (`threads::threads_hook`).
                            self.threads_hook(rest);
                        } else if let Some(t) = name.strip_prefix("chatsend:") {
                            self.chat.visible = true;
                            self.chat.input = t.to_string();
                            self.chat_send();
                        } else if let Some(spec) = name.strip_prefix("idetool:") {
                            // Call an editor tool as Claude would: `idetool:debug_start:{"file":"app.py"}`.
                            self.claude_debug_harness_call(spec);
                        } else if let Some(expr) = name.strip_prefix("eval:") {
                            // Type into the Debug Console and press Enter.
                            self.show_debug_console(true);
                            self.debug_console.input = expr.to_string();
                            self.debug_console.field = FieldState::at_end(expr);
                            if let Some((enter, _)) = KeyInput::parse("enter") {
                                self.handle_debug_console_key(&enter);
                            }
                        } else if name == "nativemenu:dump" {
                            #[cfg(target_os = "macos")]
                            for l in native_menu::dump() {
                                eprintln!("STATE menu {l}");
                            }
                        } else if let Some(spec) = name.strip_prefix("nativemenu:press:") {
                            // `nativemenu:press:p:0x120000` — characters and AppKit modifier mask.
                            #[cfg(target_os = "macos")]
                            if let Some((chars, mask)) = spec.rsplit_once(':') {
                                let mask = usize::from_str_radix(mask.trim_start_matches("0x"), 16).unwrap_or(0);
                                eprintln!("STATE menu press {chars:?} {mask:#x} -> {}", native_menu::press(chars, mask));
                            }
                        } else if let Some(spec) = name.strip_prefix("claudeedit:") {
                            // Test hook: Claude asks to edit FILE, replacing
                            // its first line (`claudeedit:FILE`).
                            let path = self.workspace_root.join(spec);
                            let text = std::fs::read_to_string(&path).unwrap_or_default();
                            let first = text.lines().next().unwrap_or("").to_string();
                            let input = serde_json::json!({"file_path": path.to_string_lossy(), "old_string": first, "new_string": format!("{first} // edited by Claude")});
                            let _ = self.proxy.send_event(UserEvent::ClaudePermission { request_id: "test-req".into(), tool: "Edit".into(), tool_use_id: String::new(), input, suggestion: None });
                        } else if let Some(p) = name.strip_prefix("openbg:") {
                            // Test hook: open as the explorer does (large files load in the background).
                            let path = self.workspace_root.join(p);
                            self.open_file_bg(path);
                        } else if let Some(p) = name.strip_prefix("open:") {
                            // Test hook: open a file (path relative to the workspace).
                            let path = self.workspace_root.join(p);
                            self.open_file(path);
                        } else if name == "gpu:report" {
                            if let Some(r) = &self.renderer {
                                eprintln!("STATE gpu: {}", r.mem_report());
                            }
                        } else if let Some(rest) = name.strip_prefix("focus:") {
                            // What the window's focus events do (a test
                            // window in the background never gets them).
                            self.window_focused = rest == "on";
                            self.focus_forced = true;
                            self.cursor_visible = true;
                            self.note_activity();
                            self.request_redraw();
                        } else if let Some(rest) = name.strip_prefix("tests:") {
                            // Running tests: see `tests_test_hook`.
                            self.tests_test_hook(rest);
                        } else if let Some(rest) = name.strip_prefix("profile:") {
                            // Profiler: see `profile_test_hook`.
                            self.profile_test_hook(rest);
                        } else if let Some(rest) = name.strip_prefix("inspect:") {
                            // Inspect to Source: `inspect:on`, `inspect:pick:SEL`… (`inspect_test_hook`).
                            self.inspect_test_hook(rest);
                        } else if let Some(rest) = name.strip_prefix("livevalues:") {
                            // Live Values: `livevalues:js:CODE`, `livevalues:hover:LINE`,
                            // `livevalues:click:LINE`, `livevalues:detail:LINE`.
                            self.live_values_test_hook(rest);
                        } else if let Some(u) = name.strip_prefix("browse:") {
                            // Test hook: open the browser panel at a URL.
                            self.set_browser_visible(true);
                            self.browser.url_input = u.to_string();
                            self.browser_go();
                        } else if let Some(n) = name.strip_prefix("fold:") {
                            // Test hook: fold the region at line N (1-based).
                            if let Ok(n) = n.parse::<u32>() {
                                self.active_file_mut().editor.fold_at(n.saturating_sub(1));
                            }
                        } else if name == "devtools:close" {
                            eprintln!("STATE devtools: open={} → closing", self.web.devtools_open());
                            self.web.close_devtools();
                        } else if name == "devtools:raw" {
                            self.web.open_devtools_raw();
                        } else if name == "devtools:detach" {
                            self.web.detach_devtools();
                        } else if name == "devtools:state" {
                            eprintln!("STATE devtools: open={}", self.web.devtools_open());
                        } else if name == "windows" || name == "windows:close" {
                            // Test hook: list app windows; close the non-IDE ones.
                            web_view::debug_windows(name.ends_with(":close"));
                        } else if let Some(lc) = name.strip_prefix("goto:") {
                            // Test hook: caret to `line:col` (1-based line, 0-based column).
                            let mut it = lc.split(':');
                            let l = it.next().and_then(|x| x.parse::<u32>().ok()).unwrap_or(1);
                            let c = it.next().and_then(|x| x.parse::<u32>().ok()).unwrap_or(0);
                            self.goto_line_col(l.saturating_sub(1), c);
                        } else if name == "completion:accept" {
                            if let Some(item) = self.completion.as_ref().and_then(|c| c.items.get(c.selected)).cloned() {
                                self.completion = None;
                                self.accept_completion(&item);
                            }
                        } else if let Some(label) = name.strip_prefix("completion:pick:") {
                            // Test hook: accept the completion item with this label.
                            if let Some(item) = self.completion.as_ref().and_then(|c| c.items.iter().find(|i| i.label == label)).cloned() {
                                self.completion = None;
                                self.accept_completion(&item);
                            } else {
                                eprintln!("STATE completion: no item {label:?}");
                            }
                        } else if let Some(n) = name.strip_prefix("line:") {
                            // Test hook: cursor to line N, scrolled so N is the top row.
                            if let Ok(n) = n.parse::<u32>() {
                                self.goto_line_col(n.saturating_sub(1), 0);
                                self.active_file_mut().editor.viewport.top_line = n.saturating_sub(1);
                            }
                        } else if name == "perf:reset" {
                            // Test hooks: frame-time stats for any stretch of a script.
                            if let Some(p) = self.perf.as_mut() {
                                p.clear();
                            }
                            perf_probe::reset();
                        } else if let Some(label) = name.strip_prefix("perf:report:") {
                            let label = label.to_string();
                            self.perf_report(&label);
                        } else if let Some(n) = name.strip_prefix("bench:type") {
                            self.bench_keys_left = n.parse().unwrap_or(60);
                            if let Some(p) = self.perf.as_mut() {
                                p.clear();
                            }
                            perf_probe::reset();
                        } else if let Some(q) = name.strip_prefix("palette:") {
                            if let Some(p) = self.palette.as_mut() {
                                p.query.push_str(q);
                            }
                            self.palette_refilter();
                        }
    }

    /// Run one line of an `IDE2_SCRIPT` file; returns how many milliseconds
    /// to wait before the next. Steps:
    ///
    /// ```text
    /// key cmd+shift+p        press a key chord (see `KeyInput::parse`)
    /// text hello world       type text, one key press per character
    /// click X Y [mods]       left click; `rclick`, `mclick`, `dclick` likewise
    /// clickzone NAME         click the overlay zone whose name contains NAME
    /// move X Y               move the pointer (hover)
    /// drag X0 Y0 X1 Y1       press, move, release
    /// scroll X Y DY [DX]     trackpad scroll in pixels at a point
    /// wheel X Y LINES        mouse-wheel notches at a point
    /// cmd NAME               a startup command (`OpenSettings`, `open:path`…)
    /// wait MS
    /// shot PATH              write the next frame to PATH as PNG
    /// dump                   print UI state to stderr (`STATE …` lines)
    /// buf [FROM TO]          print lines of the active buffer (1-based)
    /// term                   print the terminal's visible text
    /// zones                  print the clickable overlay zones
    /// quit
    /// ```
    fn run_script_step(&mut self, step: &str) -> u64 {
        let (verb, rest) = step.split_once(char::is_whitespace).unwrap_or((step, ""));
        let rest = rest.trim();
        let nums: Vec<f32> = rest.split_whitespace().filter_map(|t| t.parse::<f32>().ok()).collect();
        let mods_in = |text: &str| -> ModifiersState {
            let mut m = ModifiersState::empty();
            for w in text.split_whitespace() {
                m |= match w {
                    "cmd" => ModifiersState::SUPER,
                    "ctrl" => ModifiersState::CONTROL,
                    "shift" => ModifiersState::SHIFT,
                    "alt" => ModifiersState::ALT,
                    _ => ModifiersState::empty(),
                };
            }
            m
        };
        eprintln!("SCRIPT {step}");
        if perf_probe::event_trace_on() {
            eprintln!("AT {} ms wakes={}", START.get().map_or(0, |t| t.elapsed().as_millis()), perf_probe::wakes());
        }
        if verb != "wait" {
            self.note_activity();
        }
        match verb {
            "wait" => return rest.parse().unwrap_or(200),
            "key" => match KeyInput::parse(rest) {
                Some((ev, mods)) => {
                    let saved = std::mem::replace(&mut self.modifiers, mods);
                    self.on_key(&ev);
                    self.modifiers = saved;
                }
                None => eprintln!("SCRIPT ! bad key spec: {rest}"),
            },
            "text" => {
                for ch in rest.chars() {
                    let spec = if ch == ' ' { "space".to_string() } else { ch.to_string() };
                    if let Some((ev, _)) = KeyInput::parse(&spec) {
                        self.on_key(&ev);
                    }
                }
            }
            // Input-method simulation: `preedit ´`, `commit é`.
            "preedit" => self.on_ime(winit::event::Ime::Preedit(rest.to_string(), None)),
            "commit" => self.on_ime(winit::event::Ime::Commit(rest.to_string())),
            "click" | "rclick" | "mclick" | "dclick" if nums.len() >= 2 => {
                let button = match verb {
                    "rclick" => MouseButton::Right,
                    "mclick" => MouseButton::Middle,
                    _ => MouseButton::Left,
                };
                let saved = std::mem::replace(&mut self.modifiers, mods_in(rest));
                self.on_cursor_moved(nums[0], nums[1]);
                for _ in 0..if verb == "dclick" { 2 } else { 1 } {
                    self.on_mouse_input(ElementState::Pressed, button);
                    self.on_mouse_input(ElementState::Released, button);
                }
                self.modifiers = saved;
            }
            "clickzone" => {
                // Click the middle of the topmost overlay zone whose name
                // contains the given text (e.g. `clickzone ChatPermission(5, 1)`).
                let hit = self.renderer.as_ref().and_then(|r| r.debug_zones().into_iter().rev().find(|z| z.4.contains(rest)));
                match hit {
                    Some((x, y, w, h, name)) => {
                        eprintln!("SCRIPT   -> {name} at {:.0},{:.0}", x + w * 0.5, y + h * 0.5);
                        self.on_cursor_moved(x + w * 0.5, y + h * 0.5);
                        self.on_mouse_input(ElementState::Pressed, MouseButton::Left);
                        self.on_mouse_input(ElementState::Released, MouseButton::Left);
                    }
                    None => eprintln!("SCRIPT ! no zone matching {rest:?}"),
                }
            }
            "clicknth" => {
                // `clicknth N TEXT`: the N-th zone (in drawing order) whose
                // name contains TEXT (`clicknth 0 ChatPermission(` = Allow).
                let (n, text) = rest.split_once(' ').unwrap_or(("0", rest));
                let n: usize = n.parse().unwrap_or(0);
                let hit = self.renderer.as_ref().and_then(|r| r.debug_zones().into_iter().filter(|z| z.4.contains(text)).nth(n));
                match hit {
                    Some((x, y, w, h, name)) => {
                        eprintln!("SCRIPT   -> {name} at {:.0},{:.0}", x + w * 0.5, y + h * 0.5);
                        self.on_cursor_moved(x + w * 0.5, y + h * 0.5);
                        self.on_mouse_input(ElementState::Pressed, MouseButton::Left);
                        self.on_mouse_input(ElementState::Released, MouseButton::Left);
                    }
                    None => eprintln!("SCRIPT ! no zone #{n} matching {text:?}"),
                }
            }
            "move" if nums.len() >= 2 => self.on_cursor_moved(nums[0], nums[1]),
            // `press X Y [mods]` / `release [mods]`: a drag in steps, with
            // `move` and `wait` between (hover delays, ⌥ at the drop).
            "press" if nums.len() >= 2 => {
                let saved = std::mem::replace(&mut self.modifiers, mods_in(rest));
                self.on_cursor_moved(nums[0], nums[1]);
                self.on_mouse_input(ElementState::Pressed, MouseButton::Left);
                self.modifiers = saved;
            }
            "release" => {
                let saved = std::mem::replace(&mut self.modifiers, mods_in(rest));
                self.on_mouse_input(ElementState::Released, MouseButton::Left);
                self.modifiers = saved;
            }
            "drag" if nums.len() >= 4 => {
                self.on_cursor_moved(nums[0], nums[1]);
                self.on_mouse_input(ElementState::Pressed, MouseButton::Left);
                for i in 1..=6 {
                    let t = i as f32 / 6.0;
                    self.on_cursor_moved(nums[0] + (nums[2] - nums[0]) * t, nums[1] + (nums[3] - nums[1]) * t);
                }
                self.on_mouse_input(ElementState::Released, MouseButton::Left);
            }
            "scroll" if nums.len() >= 3 => {
                self.on_cursor_moved(nums[0], nums[1]);
                let dx = nums.get(3).copied().unwrap_or(0.0);
                self.on_mouse_wheel(MouseScrollDelta::PixelDelta(winit::dpi::PhysicalPosition::new(dx as f64, nums[2] as f64)));
            }
            "wheel" if nums.len() >= 3 => {
                self.on_cursor_moved(nums[0], nums[1]);
                self.on_mouse_wheel(MouseScrollDelta::LineDelta(0.0, nums[2]));
            }
            // Trackpad pinch at a point: `pinch X Y DELTA` (0.25 = 25 % larger).
            "pinch" if nums.len() >= 3 => {
                self.on_cursor_moved(nums[0], nums[1]);
                if !self.canvas_pinch(nums[2] as f64) {
                    self.image_pinch(nums[2] as f64);
                }
            }
            "cmd" => self.run_test_cmd(rest),
            "shot" => {
                if let Some(r) = self.renderer.as_mut() {
                    r.request_screenshot(PathBuf::from(rest));
                }
                self.request_redraw();
                return 350;
            }
            "dump" => self.dump_state(),
            // The web view's page: its text and highlighted-code spans.
            "webtext" => {
                let js = "JSON.stringify({text: document.body.innerText.slice(0, 600), spans: document.querySelectorAll('pre span[class^=h]').length, tables: document.querySelectorAll('table').length, checks: document.querySelectorAll('input[type=checkbox]').length, bg: getComputedStyle(document.body).backgroundColor})";
                self.web.eval_with(js, |v| eprintln!("WEBTEXT {v}"));
            }
            "webshot" => {
                let path = rest.to_string();
                self.web.snapshot(move |r| match r {
                    Ok(png) => {
                        let _ = std::fs::write(&path, png);
                        eprintln!("WEBSHOT {path}");
                    }
                    Err(e) => eprintln!("WEBSHOT error {e}"),
                });
            }
            "buf" => {
                let buf = &self.active_file().editor.buffer;
                let total = buf.line_count();
                let from = nums.first().map(|n| *n as usize).unwrap_or(1).max(1);
                let to = nums.get(1).map(|n| *n as usize).unwrap_or(total).min(total);
                for l in from..=to {
                    eprintln!("BUF {l:>5} | {}", buf.line(l - 1).unwrap_or_default().trim_end_matches(['\n', '\r']));
                }
            }
            "term" => match self.term() {
                Some(t) => {
                    let snap = t.snapshot();
                    for row in 0..snap.rows {
                        let line: String = (0..snap.cols).map(|c| snap.cell(row, c).ch).collect();
                        if !line.trim().is_empty() {
                            eprintln!("TERM {row:>3} | {}", line.trim_end());
                        }
                    }
                    eprintln!(
                        "TERM cursor={:?} size={}x{} scrolled_back={} history={} selection={:?}",
                        snap.cursor.map(|(r, c, _)| (r, c)),
                        snap.cols,
                        snap.rows,
                        snap.display_offset,
                        snap.history,
                        t.selection_text(),
                    );
                }
                None => eprintln!("TERM (no terminal)"),
            },
            "zones" => {
                if let Some(r) = self.renderer.as_ref() {
                    for (x, y, w, h, hit) in r.debug_zones() {
                        eprintln!("ZONE {x:>6.0} {y:>6.0} {w:>6.0} {h:>6.0}  {hit}");
                    }
                }
            }
            "quit" => self.exit_due = Some(Instant::now() + Duration::from_millis(300)),
            _ => eprintln!("SCRIPT ! unknown or malformed step: {step}"),
        }
        self.request_redraw();
        90
    }

    /// Print a one-screen summary of UI state for scripted tests.
    fn dump_state(&self) {
        let rel = |p: &Path| p.strip_prefix(&self.workspace_root).unwrap_or(p).display().to_string();
        if let Ok(log) = external_log().lock() {
            for what in log.iter() {
                eprintln!("STATE external: {what}");
            }
        }
        if self.canvas.visible || self.canvas.model.is_some() {
            eprintln!("STATE canvas: {}", self.canvas_state_line());
        }
        let shown = if self.onb.welcome || self.onb.sheet.is_some() || self.no_folder() { usize::MAX } else { 1 };
        self.onb_state_lines().iter().take(shown).for_each(|l| eprintln!("{l}"));
        if let Some(line) = self.image_state_line() {
            eprintln!("STATE image: {line}");
        }
        for line in self.live_values_state_lines() {
            eprintln!("{line}");
        }
        for line in self.tests_state_lines() {
            eprintln!("{line}");
        }
        for line in self.profile_state_lines().into_iter().chain(self.inspect_state_lines()) {
            eprintln!("{line}");
        }
        if let Some(s) = &self.snippet_stops {
            let buf = &self.active_file().editor.buffer;
            eprintln!("STATE snippet: {} stops left at {:?}", s.stops.len(), s.stops.iter().map(|(a, b)| (buf.resolve(*a), buf.resolve(*b))).collect::<Vec<_>>());
        }
        if self.host_wanted() {
            for line in self.host_state_lines().into_iter().chain(self.surface_state_lines()) {
                eprintln!("{line}");
            }
        }
        for line in self.timeline_state_lines().into_iter().chain(self.res_state_lines()) {
            eprintln!("{line}");
        }
        for line in self.lsp_ui_state_lines() {
            eprintln!("{line}");
        }
        for line in self.outline_state_lines() {
            eprintln!("{line}");
        }
        if self.sidebar_view == SidebarView::Extensions || self.ext.detail.is_some() {
            for line in self.ext_state_lines() {
                eprintln!("STATE ext: {line}");
            }
        }
        for line in self.keymap_state_lines() {
            eprintln!("{line}");
        }
        for line in self.tabs_state_lines() {
            eprintln!("{line}");
        }
        for line in self.diff_tab_state_lines() {
            eprintln!("{line}");
        }
        eprintln!("{}", self.blame_state_line());
        for line in self.polish_state_lines() {
            eprintln!("{line}");
        }
        for line in self.panes_state_lines() {
            eprintln!("{line}");
        }
        eprintln!(
            "STATE groups: count={} focused={} active={:?} tabs={:?}",
            self.group_count,
            self.focused_group(),
            (0..self.group_count).map(|g| self.group_active_idx(g)).collect::<Vec<_>>(),
            self.files.iter().map(|f| format!("{}@{}{}", rel(&f.path), f.group, if f.editor.buffer.is_modified() { "*" } else { "" })).collect::<Vec<_>>()
        );
        eprintln!(
            "STATE explorer: focused={} selected={:?} edit={:?} rows={:?}",
            self.explorer_focused,
            self.tree.selected.as_deref().map(rel),
            self.tree_edit.as_ref().map(|e| (&e.kind, &e.text, &e.error)),
            self.tree.rows.iter().map(|r| if r.placeholder { "<new>".to_string() } else { rel(&r.path) }).collect::<Vec<_>>()
        );
        for line in self.explorer_state_lines() {
            eprintln!("{line}");
        }
        let f = self.active_file();
        let buf = &f.editor.buffer;
        let sel = *buf.selections.primary();
        let (line, col) = buf.offset_to_line_col(sel.head);
        let tabs: Vec<String> = self
            .files
            .iter()
            .enumerate()
            .map(|(i, f)| {
                let name = f.path.file_name().and_then(|n| n.to_str()).unwrap_or("?");
                format!("{}{}{}", if i == self.active_idx { "*" } else { "" }, name, if f.editor.buffer.is_modified() { "(modified)" } else { "" })
            })
            .collect();
        eprintln!("STATE tabs: {}", tabs.join(" | "));
        eprintln!("{}", self.text_state_line());
        eprintln!("STATE caret: visible={} focused={}", self.cursor_visible, self.window_focused);
        {
            let f = self.active_file();
            let mut running: Vec<&str> = self.lsps.keys().copied().collect();
            running.sort();
            eprintln!("STATE lsp: running={running:?} for_file={:?} status={:?}", self.lsp_keys_for(&f.path), self.lsp_status_line());
            for d in f.diagnostics.iter().take(30) {
                eprintln!("STATE diag: [{}] {}:{}-{}:{} sev={} {}", d.server, d.start_line + 1, d.start_col, d.end_line + 1, d.end_col, d.severity, d.message.replace('\n', " "));
            }
            let colors: Vec<String> = f.inlays.iter().filter_map(|h| h.color.map(|c| format!("{}:{}#{:02x}{:02x}{:02x}", h.line + 1, h.col, c[0], c[1], c[2]))).collect();
            eprintln!("STATE colors: {}", colors.join(" "));
            if let Some(c) = &self.completion {
                let items: Vec<String> = c.items.iter().take(12).map(|i| format!("{}<{}>", i.label, i.server)).collect();
                eprintln!("STATE completion: {} items: {}", c.items.len(), items.join(", "));
            }
            if let Some(h) = &self.hover {
                eprintln!("STATE hover: servers={:?} {}", h.servers, h.contents.chars().take(300).collect::<String>().replace('\n', " ⏎ "));
            }
            if let Some(m) = &self.code_actions {
                let titles: Vec<String> = m.actions.iter().map(|a| format!("{}<{}>", a.title, a.server)).collect();
                eprintln!("STATE actions: {}", titles.join(" | "));
            }
            eprintln!("STATE web: preview={:?} dev_urls={:?}", self.preview.as_ref().map(|p| p.port), self.dev_urls);
        }
        eprintln!(
            "STATE editor: path={} lines={} cursor={}:{} selection={}..{} cursors={} top_line={} diagnostics={} vim={}",
            f.path.display(),
            buf.line_count(),
            line + 1,
            col + 1,
            sel.start(),
            sel.end(),
            buf.selections.all().len(),
            f.editor.viewport.top_line + 1,
            f.diagnostics.len(),
            self.vim.is_some(),
        );
        if let Some(l) = self.vim_state_line() {
            eprintln!("{l}");
        }
        eprintln!(
            "STATE panels: sidebar={}({:?}) terminal={}(focused={}, tab={:?}, started={}) chat={}(focused={}) browser={} settings={} menu_open={:?}",
            self.sidebar_visible,
            self.sidebar_view,
            self.terminal_visible,
            self.terminal_focused,
            self.bottom_tab,
            self.term().is_some(),
            self.chat.visible,
            self.chat.focused,
            self.browser.visible,
            self.settings_panel.visible,
            self.menu_bar.open,
        );
        eprintln!(
            "STATE workspace: files={} terminals={:?} active_term={} toasts={:?} encoding={} preedit={:?}",
            self.workspace_files.len(),
            self.terminals.iter().map(|t| t.label()).collect::<Vec<_>>(),
            self.active_term,
            self.toasts.iter().map(|t| t.text.as_str()).collect::<Vec<_>>(),
            f.encoding.label(),
            self.ime_preedit,
        );
        match &self.debug {
            Some(d) => eprintln!(
                "STATE debug: adapter={} state={:?} stopped_at={:?} frames={} vars={:?}",
                self.dap.as_ref().map(|b| b.adapter_name()).unwrap_or("-"),
                d.state,
                d.stopped_at.as_ref().map(|(u, l)| format!("{}:{l}", u.rsplit('/').next().unwrap_or(""))),
                d.stack_frames.len(),
                d.variables.iter().take(6).map(|v| format!("{}={}", v.name, v.value)).collect::<Vec<_>>(),
            ),
            None => eprintln!("STATE debug: none"),
        }
        eprintln!("STATE claudedebug: {}", self.claude_debug_state_line());
        for l in self.dbg_state_lines() {
            eprintln!("{l}");
        }
        let n = self.debug_console.lines.len();
        eprintln!(
            "STATE console: lines={} tail={:?} | flutter devices={:?} target={:?} | md_preview={:?}",
            n,
            self.debug_console.lines[n.saturating_sub(12)..].iter().map(|l| format!("{:?}:{}", l.kind, l.text)).collect::<Vec<_>>(),
            self.flutter_devices.as_ref().map(|d| d.iter().map(|d| d.id.clone()).collect::<Vec<_>>()),
            self.debug_target.as_ref().map(|t| t.label()),
            self.md_preview.as_ref().map(|(p, v)| format!("{}@{v}", p.display())),
        );
        match &self.palette {
            Some(p) => eprintln!("STATE palette: mode={:?} query={:?} matches={} selected={}", p.mode, p.query, p.matches.len(), p.selected),
            None => eprintln!("STATE palette: closed"),
        }
        eprintln!(
            "STATE find: visible={} query={:?} matches={} current={} replace_mode={} | search: query={:?} results={} focused={}",
            self.find.visible,
            self.find.query,
            self.find.matches.len(),
            self.find.current,
            self.find.replace_mode,
            self.search.query,
            self.search.total(),
            self.search_focused,
        );
        self.search_dump();
        self.ssr_dump();
        for line in self.settings_state_lines() {
            eprintln!("{line}");
        }
        for line in self.term_state_lines() {
            eprintln!("{line}");
        }
        eprintln!("{}", self.cli_state_line());
        eprintln!("{}", self.lightbulb_state());
        eprintln!("{}", self.words_state());
        eprintln!("{}", self.problems_filter_state());
        if let Some(r) = self.renderer.as_ref().filter(|_| self.settings_panel.visible) {
            eprintln!("STATE settings-list: scroll={} shown={} last={}", self.settings_panel.scroll, r.settings_list.0, r.settings_list.1);
        }
        eprintln!(
            "STATE popups: completion={} hover={} ctx_menu={} rename={} code_actions={} symbols={} signature={}",
            self.completion.as_ref().map(|c| c.items.len().to_string()).unwrap_or_else(|| "none".into()),
            self.hover.is_some(),
            self.ctx_menu.as_ref().map(|m| m.items.len().to_string()).unwrap_or_else(|| "none".into()),
            self.rename_box.is_some(),
            self.code_actions.is_some(),
            self.symbols.is_some(),
            self.signature.is_some(),
        );
        eprintln!(
            "STATE git: branch={:?} changed={} | lsp: running={:?} starting={:?} unavailable={:?} inlay_hints={} (requested={:?})",
            self.git_status.branch,
            self.git_status.files.len(),
            self.lsps.keys().collect::<Vec<_>>(),
            self.lsp_starting,
            self.lsp_unavailable,
            f.inlays.len(),
            self.inlay_requested.as_ref().map(|(_, v, a, b)| (*v, *a, *b)),
        );
        for line in self.git_state_lines() {
            eprintln!("{line}");
        }
        eprintln!(
            "STATE chat: provider={} messages={} streaming={} input={:?} model={} effort={} mode={} asks={} tools={} images={} commands={} models={} account={:?} session={:?}",
            self.chat.provider.label(),
            self.chat.messages.len(),
            self.chat.streaming,
            self.chat.input,
            self.chat.model_label(),
            self.chat.claude_effort,
            self.chat.claude_mode,
            self.chat.asks.len(),
            self.chat.tools.len(),
            self.chat.images.iter().map(|i| format!("{} {}x{}", i.name, i.width, i.height)).collect::<Vec<_>>().join(", "),
            self.chat.claude_commands.len(),
            self.chat.claude_models.len(),
            self.chat.claude_account,
            self.claude.session_id(),
        );
        for line in self.chat_extras_state_lines() {
            eprintln!("{line}");
        }
        for line in self.threads_state_lines() {
            eprintln!("{line}");
        }
        for line in self.agent_review_state_lines().into_iter().chain(self.assist_state_lines()) {
            eprintln!("{line}");
        }
        if let Some(m) = &self.chat.menu {
            eprintln!("STATE chat menu: {:?} sel={} items={}", m.kind, m.sel, m.items.len());
            for (i, it) in m.items.iter().enumerate().take(12) {
                eprintln!("STATE chat menu[{i}]{} {} {} — {}", if it.checked { " ✓" } else { "" }, it.label, it.hint, it.detail.chars().take(70).collect::<String>());
            }
        }
        for (i, m) in self.chat.messages.iter().enumerate().rev().take(6).collect::<Vec<_>>().into_iter().rev() {
            let text: String = m.content.chars().take(200).collect();
            eprintln!("STATE chat[{i}] {:?}: {}", m.role, text.replace('\n', " ⏎ "));
        }
        eprintln!(
            "STATE browser: visible={} url_input={:?} current_url={:?} title={:?} loading={} status={:?} error={} console={} network={} webview_open={}",
            self.browser.visible,
            self.browser.url_input,
            self.browser.current_url,
            self.browser.title,
            self.browser.loading,
            self.browser.status,
            self.browser.status_error,
            self.browser.console.len(),
            self.browser.network.len(),
            self.web.is_open(),
        );
        {
            let b = &self.browser;
            let rows = self.renderer.as_ref().map(|r| r.browser_strip_rows()).unwrap_or((0, 0));
            eprintln!(
                "STATE strip: tab={:?} collapsed={} h={} rows={:?} console_scroll={} network_scroll={} detail_scroll={} level={:?} net={:?} filter={:?} repl={:?} repl_focused={} filter_focused={} selected={:?} expanded={} net_selected={:?} device={:?} page={:?} devtools={}",
                b.tab, b.strip_collapsed, b.strip_h, rows, b.console_scroll, b.network_scroll, b.detail_scroll, b.level_filter, b.net_filter, b.filter, b.repl, b.repl_focused, b.filter_focused, b.selected, b.expanded.len(), b.net_selected, b.device,
                self.renderer.as_ref().and_then(|r| r.browser_page_rect()), self.web.devtools_open()
            );
            eprintln!("STATE webview: showing={} ctx_menu={}", self.web.is_showing(), self.ctx_menu.is_some());
            let cv: Vec<&ConsoleEntry> = b.visible_console().collect();
            for m in &cv[cv.len().saturating_sub(6)..] {
                eprintln!("STATE console: [{}] x{} {:?} src={:?}", m.level, m.count, m.text.chars().take(120).collect::<String>(), m.source);
            }
            let nv: Vec<&NetEntry> = b.visible_network().collect();
            for e in &nv[nv.len().saturating_sub(4)..] {
                eprintln!("STATE net: {:?} {:?} {} {:?} init={} size={:?} ms={:?} hdrs={} body={}", e.status, e.method, e.name(), e.kind, e.initiator, e.size, e.duration_ms.map(|d| d.round()), e.response_headers.len(), e.body.as_ref().map(|b| b.len()).unwrap_or(0));
            }
        }
        for t in &self.toasts {
            eprintln!("STATE toast {:?}: {}", t.kind, t.text);
        }
    }
}

impl App {
    fn send_hover_request_at_mouse(&mut self) {
        let Some((mx, my)) = self.mouse_pos else { return };
        // The editor is hidden behind the Code Canvas or the Welcome page.
        if self.canvas.visible || self.onb.welcome || self.onb.sheet.is_some() {
            return;
        }
        // Only a pointer resting on the code asks: one resting on a panel
        // (the Sleep button just clicked) must not wake a sleeping server.
        let over_code = self.renderer.as_ref().is_some_and(|r| {
            let (x0, x1) = r.ed();
            mx >= x0 && mx < x1 && my >= r.ed_top() && my < r.editor_bottom(r.window_dims().1)
        });
        if !over_code || self.pointer_in_hover(mx, my) {
            return;
        }
        // Its server sleeps: wake it; the hover is asked again once it is up.
        if self.res_wake_for_active(resources::Retry::Hover) {
            return;
        }
        // Problems under the pointer show at once (`lsp_ui.rs`).
        if self.hover_diagnostics_at_mouse() {
            return;
        }
        if self.active_server_with("textDocument/hover").is_none() {
            return;
        }
        let active_idx = self.active_idx;
        // Resolve the position first (needs `&mut renderer`), then look the
        // servers up again for the request.
        let pos = self
            .renderer
            .as_mut()
            .and_then(|r| r.pixel_to_buffer_pos(&self.files[active_idx].editor, &self.files[active_idx].inlays, mx, my));
        if let Some((line, col)) = pos {
            let text = self.active_file().editor.buffer.line(line as usize).unwrap_or_default();
            self.request_hover_at(line, lsp::char_to_utf16_col(&text, col as usize));
        }
    }

    /// Ask every server for the active file that has hovers; the answers
    /// are shown together.
    fn request_hover_at(&mut self, line: u32, col: u32) {
        self.hover_seq += 1;
        let seq = self.hover_seq;
        let uri = self.active_file().uri.clone();
        for lsp in self.active_servers().into_iter().filter(|b| b.supports("textDocument/hover")) {
            lsp.request_hover(self.proxy.clone(), uri.clone(), line, col, seq);
        }
    }
}

/// Walk a VarNode tree by index path and return a mutable ref to the leaf,
/// or None if the path is broken. Used by the DAP children-fetch handler to
/// attach lazy-loaded children.
fn find_var_node_mut<'a>(
    nodes: &'a mut [dap::VarNode],
    path: &[usize],
) -> Option<&'a mut dap::VarNode> {
    if path.is_empty() {
        return None;
    }
    let head = *path.first()?;
    let node = nodes.get_mut(head)?;
    if path.len() == 1 {
        return Some(node);
    }
    let kids = node.children.as_mut()?;
    find_var_node_mut(kids.as_mut_slice(), &path[1..])
}

/// Case-insensitive ASCII substring match returning char offsets. For
/// well-formed UTF-8 source this works for ASCII queries; non-ASCII matches
/// fall back to lowercase comparison per char.
/// All `(start, end)` char ranges in `text` matching `query` under the
/// find-bar options. Returns `(matches, regex_error)`.
fn find_all_opts(text: &str, query: &str, case_sensitive: bool, whole_word: bool, use_regex: bool) -> (Vec<(usize, usize)>, bool) {
    if query.is_empty() {
        return (Vec::new(), false);
    }
    let mut pat = if use_regex { query.to_string() } else { regex::escape(query) };
    if whole_word {
        pat = format!(r"\b(?:{pat})\b");
    }
    if !case_sensitive {
        pat = format!("(?i){pat}");
    }
    let re = match regex::Regex::new(&pat) {
        Ok(r) => r,
        Err(_) => return (Vec::new(), true),
    };
    // Byte → char offsets, counted along as the matches come in order
    // (a table of the whole text was 8 bytes per byte: 48 MB for a 6 MB
    // file, on every keystroke in the find bar).
    let ascii = text.is_ascii();
    let (mut at_b, mut at_c) = (0usize, 0usize);
    let mut to_char = |b: usize| -> usize {
        if ascii {
            return b;
        }
        at_c += text[at_b..b].chars().count();
        at_b = b;
        at_c
    };
    let out = re
        .find_iter(text)
        .filter(|m| m.end() > m.start())
        .map(|m| {
            let s = to_char(m.start());
            (s, to_char(m.end()))
        })
        .collect();
    (out, false)
}

/// Process start, for the startup-time log line.
pub static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();

/// Give this process the PATH the user's shell has.
///
/// Launched from Finder, the Dock or Spotlight, an app inherits launchd's
/// bare `/usr/bin:/bin:/usr/sbin:/sbin` — no Homebrew, no `~/.cargo/bin`.
/// With that PATH the Claude CLI, rust-analyzer, cargo and every other tool
/// the IDE starts "isn't installed". A launch from a terminal already has the
/// real PATH (and `TERM` set), so this only does work for GUI launches: it
/// asks a login shell once, with a timeout, then adds the usual install
/// locations as a fallback.
///
/// Must run before any thread exists (it changes the environment).
/// `$PATH` as the user's login shell sets it (a GUI launch gets launchd's
/// minimal one). `None` if the shell fails or takes over 2.5 s.
fn login_shell_path() -> Option<String> {
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".to_string());
    let mut child = std::process::Command::new(&shell)
        .args(["-ilc", "printf '__IDE2_PATH__%s__IDE2_END__' \"$PATH\""])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    // A shell profile that hangs must not hang the IDE.
    let deadline = Instant::now() + Duration::from_millis(2500);
    let finished = loop {
        match child.try_wait() {
            Ok(Some(_)) => break true,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
            _ => break false,
        }
    };
    if !finished {
        let _ = child.kill();
        return None;
    }
    let mut out = String::new();
    use std::io::Read;
    child.stdout.take()?.read_to_string(&mut out).ok()?;
    let (a, b) = (out.find("__IDE2_PATH__")?, out.find("__IDE2_END__")?);
    Some(out[a + "__IDE2_PATH__".len()..b].to_string())
}

fn import_shell_path() {
    let current = std::env::var("PATH").unwrap_or_default();
    let mut dirs: Vec<String> = current.split(':').filter(|d| !d.is_empty()).map(String::from).collect();
    let mut add = |dir: String, dirs: &mut Vec<String>| {
        if !dir.is_empty() && !dirs.contains(&dir) {
            dirs.push(dir);
        }
    };
    let mut refresh_cache = None;
    if std::env::var_os("TERM").is_none() && std::env::var_os("IDE2_NO_SHELL_ENV").is_none() {
        // Running a login shell costs 70+ ms (much more with nvm & co.), so
        // the last launch's answer is used and refreshed in the background
        // for the next one. Only the very first launch waits for the shell.
        let cache = settings::config_dir().join("shell-path.txt");
        let cached = std::fs::read_to_string(&cache).ok().filter(|p| !p.trim().is_empty());
        let shell_path = match cached {
            Some(p) => {
                refresh_cache = Some((cache, p.clone()));
                Some(p)
            }
            None => {
                let p = login_shell_path();
                if let Some(p) = &p {
                    let _ = std::fs::create_dir_all(settings::config_dir());
                    let _ = std::fs::write(&cache, p);
                }
                p
            }
        };
        if let Some(p) = shell_path {
            // The shell's order wins; ours follows.
            let mut merged: Vec<String> = p.trim().split(':').filter(|d| !d.is_empty()).map(String::from).collect();
            for d in dirs.drain(..) {
                add(d, &mut merged);
            }
            dirs = merged;
        }
    }
    // Usual homes of developer tools, in case the shell didn't tell us.
    // (Tests of the setup check want to say what is installed.)
    let look = std::env::var_os("IDE2_EXACT_PATH").is_none();
    let home = dirs::home_dir().filter(|_| look).map(|h| h.to_string_lossy().into_owned()).unwrap_or_default();
    // The first two of each kind also while they don't exist: what the setup
    // check installs there is then found without a restart.
    for d in ["/opt/homebrew/bin", "/usr/local/bin"].iter().filter(|_| look) {
        add(d.to_string(), &mut dirs);
    }
    if !home.is_empty() {
        for d in [".cargo/bin", ".local/bin", ".claude/local", ".bun/bin", ".volta/bin"] {
            let full = format!("{home}/{d}");
            if d == ".cargo/bin" || d == ".local/bin" || Path::new(&full).is_dir() {
                add(full, &mut dirs);
            }
        }
    }
    // The setup check's own Node.js, after any the user has.
    add(settings::config_dir().join("node/bin").to_string_lossy().into_owned(), &mut dirs);
    let joined = dirs.join(":");
    if joined != current {
        // SAFETY: called first thing in `main`, before any thread is spawned.
        unsafe { std::env::set_var("PATH", joined) };
    }
    if let Some((cache, old)) = refresh_cache {
        let _ = std::thread::Builder::new().name("ide2-shell-path".into()).spawn(move || {
            if let Some(p) = login_shell_path() {
                if p != old {
                    let _ = std::fs::write(&cache, p);
                }
            }
        });
    }
}

/// The sub-project `path` belongs to: the nearest folder above it (inside
/// `workspace`, excluding `workspace` itself) holding a project file. For
/// Rust, a Cargo workspace above a member crate wins.
fn subproject_root(workspace: &Path, path: &Path) -> Option<PathBuf> {
    const MARKERS: &[&str] = &["Cargo.toml", "package.json", "tsconfig.json", "pyproject.toml", "setup.py", "go.mod", "pubspec.yaml", "deno.json", "composer.json"];
    let mut dir = path.parent()?;
    let mut found: Option<PathBuf> = None;
    while dir.starts_with(workspace) && dir != workspace {
        if MARKERS.iter().any(|m| dir.join(m).is_file()) {
            if found.is_none() {
                found = Some(dir.to_path_buf());
            }
            // A Cargo / go / npm workspace that contains the crate.
            let cargo_ws = std::fs::read_to_string(dir.join("Cargo.toml")).is_ok_and(|t| t.contains("[workspace]"));
            if cargo_ws || dir.join("go.work").is_file() || dir.join("pnpm-workspace.yaml").is_file() {
                found = Some(dir.to_path_buf());
            }
        }
        dir = dir.parent()?;
    }
    found
}

/// Test runs open where the user never sees them: `IDE2_BACKGROUND=1`, and
/// any scripted run (`IDE2_SCRIPT`, `IDE2_EXIT_AFTER_SHOT`) unless
/// `IDE2_FOREGROUND=1` asks for a real window. The window is transparent,
/// off screen and never activated, the app has no Dock icon, and nothing
/// that would bring another app forward (Finder, the system browser) runs.
fn background_launch() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var_os("IDE2_FOREGROUND").is_none()
            && (std::env::var_os("IDE2_BACKGROUND").is_some()
                || std::env::var_os("IDE2_SCRIPT").is_some()
                || std::env::var_os("IDE2_EXIT_AFTER_SHOT").is_some())
    })
}

/// What a background test run would have handed to another app (Finder, the
/// system browser…), for `dump` (`STATE external …`).
fn external_log() -> &'static std::sync::Mutex<Vec<String>> {
    static LOG: std::sync::OnceLock<std::sync::Mutex<Vec<String>>> = std::sync::OnceLock::new();
    LOG.get_or_init(Default::default)
}

/// In a background test run: record `what` instead of doing it, and say so.
fn external_suppressed(what: String) -> bool {
    if !background_launch() {
        return false;
    }
    tracing::info!("background run: not opening outside the app: {what}");
    if let Ok(mut log) = external_log().lock() {
        log.push(what);
    }
    true
}

/// Make a background test window invisible: fully transparent, deaf to the
/// mouse, and parked far off screen. It still renders normally.
#[cfg(target_os = "macos")]
fn hide_background_window(window: &Window) {
    use objc2::msg_send;
    use objc2::runtime::AnyObject;
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let Ok(handle) = window.window_handle() else { return };
    let RawWindowHandle::AppKit(h) = handle.as_raw() else { return };
    let view: *mut AnyObject = h.ns_view.as_ptr().cast();
    unsafe {
        let win: *mut AnyObject = msg_send![view, window];
        if win.is_null() {
            return;
        }
        let _: () = msg_send![win, setAlphaValue: 0.0f64];
        let _: () = msg_send![win, setIgnoresMouseEvents: true];
        let _: () = msg_send![win, setHasShadow: false];
        let _: () = msg_send![win, orderBack: std::ptr::null::<AnyObject>()];
    }
    window.set_outer_position(winit::dpi::LogicalPosition::new(-30000.0, -30000.0));
}

/// The user's keyboard shortcuts file.
fn keybindings_path() -> PathBuf {
    settings::config_dir().join("keybindings.json")
}

/// `IDE2_LOG=debug`: how long after launch a startup step finished.
fn startup_mark(step: &str) {
    if let Some(t0) = START.get() {
        tracing::debug!("startup: {step} at {:.1} ms", t0.elapsed().as_secs_f64() * 1e3);
    }
}

fn main() -> Result<()> {
    // `ide2 --extension-host`: this process is the extension host (it runs
    // extension code for an editor window that started it), not a window.
    if std::env::args().nth(1).as_deref() == Some("--extension-host") {
        let args: Vec<String> = std::env::args().skip(2).collect();
        std::process::exit(ide_exthost::run_with_args(&args));
    }
    START.get_or_init(Instant::now);
    import_shell_path();
    let shell_ms = START.get().map(|t| t.elapsed().as_secs_f64() * 1e3).unwrap_or(0.0);
    text::prefetch_font_system();
    // `IDE2_LOG=debug` (or trace / warn) for more or less logging.
    let level = match std::env::var("IDE2_LOG").unwrap_or_default().to_ascii_lowercase().as_str() {
        "trace" => tracing::Level::TRACE,
        "debug" => tracing::Level::DEBUG,
        "warn" => tracing::Level::WARN,
        "error" => tracing::Level::ERROR,
        _ => tracing::Level::INFO,
    };
    tracing_subscriber::fmt().with_max_level(level).init();
    tracing::debug!("startup: shell PATH import took {shell_ms:.1} ms");
    startup_mark("logging");

    let cwd = std::env::current_dir().unwrap_or_default();
    let cli = cli::parse(&std::env::args().skip(1).collect::<Vec<_>>(), &cwd);
    if cli.help || cli.version {
        print!("{}", if cli.help { cli::USAGE.to_string() } else { format!("ide2 {}\n", env!("CARGO_PKG_VERSION")) });
        return Ok(());
    }
    for m in &cli.missing {
        eprintln!("ide2: {m}: no such file, folder or option");
    }
    // A running window takes paths inside its folder; `--wait` then waits
    // for them to be closed there.
    if cli::hand_off(&cli) || (cli.wait && !cli.new_window && !cli.targets.is_empty() && cli::start_window_and_wait(&cli)) {
        return Ok(());
    }
    let (ws_root, requested_file) = resolve_startup(&cli);
    startup_mark("resolve");
    let requested_file_explicit = requested_file.is_some();
    tracing::info!("workspace: {}", ws_root.display());
    // The full file list (file finder, project search) is built on a
    // background thread once the app is up; the first file is chosen without
    // it. Priority: CLI-arg file → README / entry point → empty buffer.
    let workspace_files = Vec::new();
    let path = requested_file
        .or_else(|| default_file_for(&ws_root))
        .unwrap_or_else(|| ws_root.join("untitled"));
    let content = std::fs::read_to_string(&path).unwrap_or_default();
    tracing::info!("loaded {} ({} bytes)", path.display(), content.len());
    startup_mark("startup file");

    // `IDE2_BACKGROUND=1` (test runs): open behind the other apps, without
    // taking the keyboard from what the user is doing.
    let mut builder = EventLoop::<UserEvent>::with_user_event();
    #[cfg(target_os = "macos")]
    if background_launch() {
        use winit::platform::macos::EventLoopBuilderExtMacOS;
        builder.with_activate_ignoring_other_apps(false);
        // No Dock icon, no menu bar, never the active app.
        builder.with_activation_policy(winit::platform::macos::ActivationPolicy::Accessory);
    }
    let event_loop = builder.build().context("create event loop")?;
    event_loop.set_control_flow(ControlFlow::Wait);

    let proxy = event_loop.create_proxy();
    startup_mark("event loop");
    let mut app = App::new(
        ws_root.clone(),
        path.clone(),
        content.clone(),
        workspace_files,
        proxy.clone(),
    );

    startup_mark("App::new");
    app.timeline_start();
    app.reload_keybindings(false);
    app.ensure_lsp_for(&path);
    app.open_in_servers(app.active_idx);
    let _ = content;
    if requested_file_explicit {
        app.note_recent(&path);
    }
    // The folder's tabs come back also when files are named on the command
    // line (as in VS Code and Zed); `cli_open` below puts those in front.
    app.restore_session();
    // Unsaved buffers of last time, also when a file was named (`hot_exit.rs`).
    app.hot_exit_restore();
    app.spawn_workspace_scan();
    // More files, and the line / column, from the command line.
    app.cli_open(&cli.targets);
    app.cli_start();
    // Expand the explorer to the startup file, like any later file switch.
    app.on_active_file_changed();
    app.welcome_at_start();
    startup_mark("before event loop");

    let run = event_loop.run_app(&mut app).context("run app");
    if let Some(sock) = app.cli.socket.as_ref() {
        cli::stop_listening(sock);
    }
    run?;
    Ok(())
}

#[cfg(test)]
mod parity_tests {
    use super::*;

    #[test]
    fn palette_line_suffix_parses_path_line_col() {
        assert_eq!(CommandPalette::line_suffix("main.rs:12"), ("main.rs", Some((12, None))));
        assert_eq!(CommandPalette::line_suffix("main.rs:12:4"), ("main.rs", Some((12, Some(4)))));
        assert_eq!(CommandPalette::line_suffix("main.rs"), ("main.rs", None));
        assert_eq!(CommandPalette::line_suffix("a:b"), ("a:b", None));
        assert_eq!(CommandPalette::line_suffix(":7"), ("", Some((7, None))));
    }

    #[test]
    fn nav_history_back_and_forward() {
        let mut h = NavHistory::default();
        let e = |line| NavEntry { path: PathBuf::from("/x"), line, col: 0 };
        h.push(e(1));
        h.push(e(5));
        // Currently at line 9; go back twice, forward once.
        assert_eq!(h.back(e(9)).map(|n| n.line), Some(5));
        assert_eq!(h.back(e(5)).map(|n| n.line), Some(1));
        assert_eq!(h.back(e(1)).map(|n| n.line), None);
        assert_eq!(h.forward().map(|n| n.line), Some(5));
        assert_eq!(h.forward().map(|n| n.line), Some(9));
        assert_eq!(h.forward().map(|n| n.line), None);
    }

    #[test]
    fn find_options_case_word_regex() {
        let text = "Foo foo foobar fo0";
        assert_eq!(find_all_opts(text, "foo", false, false, false).0.len(), 3);
        assert_eq!(find_all_opts(text, "foo", true, false, false).0.len(), 2);
        assert_eq!(find_all_opts(text, "foo", false, true, false).0.len(), 2);
        assert_eq!(find_all_opts(text, "fo[o0]", false, false, true).0.len(), 4);
        assert!(find_all_opts(text, "fo(", false, false, true).1, "bad regex flagged");
        // Char offsets, not bytes, with multi-byte text before the match.
        let (m, _) = find_all_opts("héllo foo", "foo", false, false, false);
        assert_eq!(m, vec![(6, 9)]);
    }

    #[test]
    fn keymap_shortcuts_render_for_menus() {
        assert_eq!(commands::Command::Save.shortcut().as_deref(), Some(if cfg!(target_os = "macos") { "⌘S" } else { "^S" }));
        assert_eq!(commands::Command::SelectNextOccurrence.shortcut().as_deref(), Some(if cfg!(target_os = "macos") { "⌘D" } else { "^D" }));
        // Every command has a label and a category.
        for c in commands::Command::all() {
            assert!(!c.label().is_empty());
            assert!(!c.category().is_empty());
        }
    }
}
