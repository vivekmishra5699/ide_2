//! Top-level renderer: owns the wgpu surface + per-pipeline submodules.
//! Phase 5: multi-buffer, file tree in sidebar, tab strip in title bar.

use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result};
use ide_editor::Editor;
use winit::window::Window;

use crate::ai::{ChatPanel, ChatRole, ToolStatus};
use crate::menu::{MenuBar, MENUS};
use crate::settings::Settings;
use crate::syntax::{Lang, Span as HlSpan, SyntaxHighlighter};
use crate::icons;
use crate::theme::{elevation, font_size, radius, space, Theme};
use crate::tree::WorkspaceTree;
use pulldown_cmark::{CodeBlockKind, Event as MdEvent, Options as MdOptions, Parser as MdParser, Tag, TagEnd};
use crate::dap::{DebugSession, DebugState};
use crate::git::{FileStatus, RepoStatus};
use crate::field::FieldState;
use crate::lsp::InlayHint;
use crate::image::{ImagePipeline, ScreenUniforms as ImageUniforms};
use crate::quad::{self, ScreenUniforms as QuadUniforms, SolidQuadPipeline};
use crate::terminal::{self, attr as term_attr, Color as TermColor, CursorKind as TermCursor, Snapshot as TerminalSnapshot};
use crate::text::{FontKind, ScreenUniforms as TextUniforms, TextRenderer};
use crate::{
    BottomTab, BrowserPanel, BrowserTab, CodeActionMenu, CommandPalette, CompletionPopup, FindBar, GitPanel, HoverPopup,
    OpenFile, RenameBox, SearchPanel, SidebarView, SignaturePopup, SymbolPanel, Toast, ToastKind,
};

/// Editor-anchored popups driven by the language server / Copilot.
/// Extra per-frame view state that isn't a panel of its own.
pub struct ViewExtras<'a> {
    pub vim: Option<VimView<'a>>,
    pub relative_numbers: bool,
    pub selection_highlight: bool,
    pub sticky_scroll: bool,
    /// Cursor shape outside vim mode (Settings → Cursor style).
    pub cursor_shape: ide_editor::vim::CursorShape,
    pub inline_blame: bool,
    /// Transient status-bar message (vim `:reg`, errors).
    pub message: Option<&'a str>,
    pub terminal_focused: bool,
    pub sidebar_visible: bool,
    /// The active file's language server for the status bar: its name or
    /// what it is doing, and its state (0 running, 1 busy, 2 unavailable).
    pub lsp: Option<(&'a str, u8)>,
    /// Inline problems, symbol highlights (`lsp_ui.rs`).
    pub lsp_ui: crate::lsp_ui::LspView<'a>,
    /// Text being composed by an input method (dead keys, CJK), drawn at
    /// the caret until it is committed.
    pub preedit: Option<&'a str>,
    /// Flutter project: the device apps run on (`None` = not Flutter);
    /// the inner `None` while devices are being looked up.
    pub flutter_device: Option<Option<&'a str>>,
    /// A Flutter app is being debugged (hot reload is live).
    pub flutter_running: bool,
    /// A dev server or the live preview is up: its address (click opens it
    /// in the browser panel).
    pub web_server: Option<&'a str>,
    /// Status bar items of extensions.
    pub ext_status: &'a [crate::exthost::StatusItem],
    /// What extensions add to the window (containers, views, buttons).
    pub ext_surface: &'a crate::ext_surface::Surface,
    /// The Timeline (status bar chip, hover card, restore confirmation).
    pub timeline: &'a crate::timeline::Timeline,
    /// The Code Canvas, while it is up (it covers the editor area).
    pub canvas: Option<&'a crate::canvas::CanvasState>,
    /// The Welcome page and its sheets (`onboarding.rs`).
    pub onb: &'a crate::onboarding::Onboarding,
    /// No folder is open in this window.
    pub no_folder: bool,
    /// Notes drawn after the end of lines (`line_notes.rs`).
    pub line_notes: &'a crate::line_notes::LineNotes,
    /// The browser strip's Live Values chip: `(on, notes shown)`.
    pub live_values: (bool, usize),
    /// The Resource Meter's status bar chip (`612 MB`), once measured.
    pub resources: Option<&'a str>,
    /// Copilot inline completions, once signed in: `(on, on for the active
    /// file)` (`settings_app.rs`).
    pub inline_completions: Option<(bool, bool)>,
    /// The profiler's heat on the active file (`profiler.rs`).
    pub heat: Option<&'a crate::profiler::HeatView>,
    /// The Run / Run with Profiler buttons above a runnable file.
    pub run_bar: Option<crate::profiler::RunBar>,
    /// The debugger's own UI: breakpoints, watches, hover (`debug_ui.rs`).
    pub dbg: Option<&'a crate::debug_ui::DebugUi>,
    /// The Outline view, the breadcrumb drop-down (`outline_ui.rs`).
    pub outline: crate::outline_ui::OutlineView<'a>,
    /// Run marks, results, coverage, the Test Explorer (`test_ui.rs`).
    pub tests: Option<&'a crate::test_ui::Tests>,
    /// The code-action lightbulb in the focused pane: `(line, a fix)`
    /// (`lightbulb.rs`).
    pub lightbulb: Option<(u32, bool)>,
}

/// What the renderer needs from vim mode.
pub struct VimView<'a> {
    pub status: String,
    pub cursor_offset: usize,
    pub shape: ide_editor::vim::CursorShape,
    pub cmdline: Option<&'a ide_editor::vim::CmdLine>,
    pub search: &'a [(usize, usize)],
    pub in_visual: bool,
}

pub struct EditorPopups<'a> {
    pub ctx_menu: Option<&'a crate::CtxMenu>,
    pub ghost: Option<&'a crate::Ghost>,
    pub rename: Option<&'a RenameBox>,
    pub code_actions: Option<&'a CodeActionMenu>,
    pub signature: Option<&'a SignaturePopup>,
}

/// State for the bottom panel (terminal / problems).
pub struct BottomArgs<'a> {
    pub tab: BottomTab,
    /// `None` until a shell has been spawned.
    pub terminal: Option<&'a TerminalSnapshot>,
    /// The terminal has keyboard focus (solid cursor).
    pub focused: bool,
    /// Tab label of every open terminal, and the one shown.
    pub terminals: &'a [String],
    pub active_terminal: usize,
    /// The find bar over the terminal, while it shows (`term_view.rs`).
    pub term_find: Option<&'a crate::term_ui::TermFind>,
    /// The inline assistant's field over the terminal (`assist_view.rs`).
    pub term_assist: Option<&'a crate::hunks::BlockField>,
    pub console: &'a crate::dap::DebugConsole,
    /// A debug session is running (the console's prompt is live).
    pub debugging: bool,
    /// The Problems list (open files and the rest of the project), and the
    /// first row shown.
    pub problems: &'a [ProblemRow],
    /// The Problems tab's filter row (`problems_filter.rs`).
    pub problems_filter: Option<crate::problems_filter::FilterView>,
    pub problems_scroll: usize,
    /// `tsc --noEmit` is running.
    pub ts_checking: bool,
    /// The Output tab: extension channels.
    pub output: OutputView<'a>,
    /// The Timeline tab.
    pub timeline: &'a crate::timeline::Timeline,
    /// The Resource Meter tab.
    pub resources: &'a crate::resources::ResourceMeter,
    /// The Hot Spots tab (only while it shows).
    pub hot_spots: Option<crate::profiler::HotSpotsView<'a>>,
}

/// What the Output tab shows.
pub struct OutputView<'a> {
    pub channels: &'a [String],
    pub active: usize,
    /// The shown channel's text.
    pub text: &'a str,
    /// Lines scrolled up from the end.
    pub scroll: usize,
}

/// One row of the Problems panel.
#[derive(Debug, Clone)]
pub struct ProblemRow {
    pub path: std::path::PathBuf,
    /// `src/a.ts:12`
    pub where_: String,
    pub line: u32,
    pub col: u32,
    pub severity: u32,
    pub message: String,
    /// Source and code (`ts 2304`), for the panel's filter.
    pub source: String,
}

/// Everything the sidebar needs to draw its current view. Bundled so `render`
/// doesn't grow a parameter per view.
/// Editor panes (`pane_view.rs`; the split tree itself comes through
/// `set_pane_tree`): each group's tabs (file indices, in order), each
/// group's active file, which group has focus, and where a dragged tab or
/// file would land.
pub struct EditorGroups<'a> {
    pub tabs: &'a [Vec<usize>],
    pub active: &'a [usize],
    pub focused: usize,
    pub drop: Option<crate::panes::Rect>,
}

pub struct SidebarArgs<'a> {
    /// The Extensions view's state and the installed extensions.
    pub ext: &'a crate::ext_ui::ExtPanel,
    pub ext_registry: &'a crate::ext::Registry,
    pub view: SidebarView,
    pub search: &'a SearchPanel,
    pub search_focused: bool,
    pub git_panel: &'a GitPanel,
    /// Workspace folder name, shown in the title-bar command center.
    pub workspace_name: Option<&'a str>,
    /// The explorer has the keyboard (its selection is drawn focused).
    pub explorer_focused: bool,
    /// An in-place rename / new entry in the explorer.
    pub tree_edit: Option<&'a crate::TreeEdit>,
    /// Cut entries, drop target, drag label, diagnostics marks.
    pub explorer: &'a crate::explorer::ExplorerView,
}

#[path = "ext_view.rs"]
mod ext_view;
#[path = "ssr_view.rs"]
mod ssr_view;
#[path = "keymap_view.rs"]
mod keymap_view;
pub use keymap_view::keymap_editor_rows_fit;
#[path = "term_view.rs"]
mod term_view;
#[path = "tabs_view.rs"]
mod tabs_view;
#[path = "text_view.rs"]
mod text_view;
#[path = "hunk_view.rs"]
mod hunk_view;
#[path = "diff_tab_view.rs"]
mod diff_tab_view;
#[path = "assist_view.rs"]
mod assist_view;
#[path = "git_view.rs"]
mod git_view;
#[path = "search_view.rs"]
mod search_view;
#[path = "timeline_view.rs"]
mod timeline_view;
#[path = "canvas_view.rs"]
mod canvas_view;
#[path = "onboarding_view.rs"]
mod onboarding_view;
#[path = "resources_view.rs"]
mod resources_view;
#[path = "ext_surface_view.rs"]
mod ext_surface_view;
#[path = "claude_debug_view.rs"]
mod claude_debug_view;
#[path = "chat_extras_view.rs"]
mod chat_extras_view;
#[path = "threads_view.rs"]
mod threads_view;
#[path = "debug_view.rs"]
mod debug_view;
#[path = "line_notes_view.rs"]
mod line_notes_view;
#[path = "profiler_view.rs"]
mod profiler_view;
#[path = "test_view.rs"]
mod test_view;
#[path = "inspect_view.rs"]
mod inspect_view;
#[path = "explorer_view.rs"]
mod explorer_view;
#[path = "lsp_view.rs"]
mod lsp_view;
#[path = "outline_view.rs"]
mod outline_view;
#[path = "pane_view.rs"]
mod pane_view;
use pane_view::{PaneArgs, PaneOut, RenderTail};
#[path = "pane_cache.rs"]
mod pane_cache;
#[path = "lightbulb_view.rs"]
mod lightbulb_view;
#[path = "problems_filter_view.rs"]
mod problems_filter_view;
#[path = "zen_view.rs"]
mod zen_view;
#[path = "jump_view.rs"]
mod jump_view;

const MENU_BAR_H: f32 = 28.0;
const TAB_STRIP_H: f32 = 36.0;
const TITLE_BAR_H: f32 = MENU_BAR_H + TAB_STRIP_H;
/// Breadcrumb strip between the tab bar and the editor text.
pub const BREADCRUMB_H: f32 = 24.0;
/// Top of the editor's text area (below tabs and breadcrumbs). The sidebar and
/// side panels still start at `TITLE_BAR_H`.
pub const EDITOR_TOP: f32 = TITLE_BAR_H + BREADCRUMB_H;
/// Icon strip on the far left that switches sidebar views.
pub const ACTIVITY_W: f32 = 44.0;
/// Top of the sidebar panel. It starts directly under the menu bar so the
/// space beside the tab strip isn't wasted.
const SIDEBAR_TOP: f32 = MENU_BAR_H;
const DEFAULT_SIDEBAR_W: f32 = ACTIVITY_W + 240.0;
const SIDEBAR_W_MIN: f32 = ACTIVITY_W + 160.0;
const SIDEBAR_W_MAX: f32 = 600.0;
pub const STATUS_BAR_H: f32 = 24.0;
/// Pixel width of the invisible hit-zone where the cursor turns into a
/// resize handle on a panel boundary. The visible splitter line is 1px.
pub const SPLITTER_HIT_W: f32 = 6.0;
const GUTTER_W: f32 = 70.0;
/// The run marks' slot (tests, `main`), left of the breakpoints: its x
/// within the gutter and width. Breakpoint, problem and stopped-line marks
/// sit right of it.
pub const RUN_SLOT_X: f32 = 5.0;
pub const RUN_SLOT_W: f32 = 14.0;
/// The gutter's width, for hit-testing outside the renderer.
pub const GUTTER_W_PUB: f32 = GUTTER_W;
const CONTENT_LEFT_PAD: f32 = 8.0;
/// Minimap strip on the editor's right edge, left of the scrollbar.
const MINIMAP_W: f32 = 110.0;
/// Vertical pixels per document line in the minimap.
const MINIMAP_ROW_H: f32 = 2.0;
/// Horizontal pixels per character. 1px is the conventional choice: it makes
/// the strip a faithful scaled-down picture of the text.
const MINIMAP_CHAR_W: f32 = 1.0;
/// Below this the editor is too narrow to give up space to a minimap.
const MINIMAP_MIN_EDITOR_W: f32 = 420.0;

/// Editor scrollbar.
pub const SCROLLBAR_W: f32 = 14.0;
const SCROLLBAR_MIN_THUMB: f32 = 30.0;
const DEFAULT_FONT_SIZE: f32 = 14.0;
/// Editor line height in pixels. Runtime-configurable (Settings → Line
/// height), so it lives in an atomic rather than a `const`; read it with
/// `line_height()`.
static LINE_H_BITS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0x41a0_0000); // 20.0
#[inline]
pub fn line_height() -> f32 {
    f32::from_bits(LINE_H_BITS.load(std::sync::atomic::Ordering::Relaxed))
}
pub fn set_line_height(h: f32) {
    LINE_H_BITS.store(h.to_bits(), std::sync::atomic::Ordering::Relaxed);
}
const FALLBACK_CHAR_W: f32 = 8.4;

// Tab strip layout.
pub const TAB_H: f32 = TAB_STRIP_H;
const TAB_MIN_W: f32 = 84.0;
const TAB_MAX_W: f32 = 240.0;
const TAB_X_BTN_W: f32 = 18.0;
const TAB_PAD: f32 = 14.0;
pub const TAB_TOP_Y: f32 = MENU_BAR_H;

// Menu bar.
const MENU_ITEM_H: f32 = 24.0;
/// Menu-bar label geometry. `render` and `hit_test_menu` MUST agree on these,
/// or labels and their click zones separate; sharing the constants is what
/// keeps them honest.
const MENU_LABEL_FONT: f32 = 12.0;
const MENU_LABEL_PAD_X: f32 = 8.0;
const MENU_GAP: f32 = 4.0;
/// The menu row doubles as the window's title bar (unified title bar on
/// macOS), so labels start right of the traffic-light buttons there.
#[cfg(target_os = "macos")]
const MENU_START_X: f32 = 80.0;
#[cfg(not(target_os = "macos"))]
const MENU_START_X: f32 = 8.0;
const MENU_LABEL_PAD: f32 = 12.0;
const MENU_DROPDOWN_W: f32 = 280.0;

// File tree layout.
const TREE_ROW_H: f32 = 22.0;
const TREE_HEADER_H: f32 = 28.0;
/// Air between the debug view's title and its first section label. Drawing
/// and hit-testing both start from it.
const DEBUG_TOP_GAP: f32 = 12.0;

// Terminal panel layout.
const DEFAULT_TERMINAL_PANEL_H: f32 = 240.0;
pub const TERMINAL_H_MIN: f32 = 80.0;
pub const TERMINAL_H_MAX: f32 = 600.0;
const TERMINAL_HEADER_H: f32 = 22.0;
const TERMINAL_FONT_SIZE: f32 = 13.0;
const TERMINAL_LINE_H: f32 = 17.0;
/// Inset of the character grid inside the panel body.
const TERMINAL_PAD_X: f32 = 8.0;
const TERMINAL_PAD_Y: f32 = 4.0;
/// Strip on the right kept clear for the scrollback indicator.
const TERMINAL_SCROLL_W: f32 = 10.0;


const CURSOR_W: f32 = 2.0;
pub const TAB_WIDTH: u32 = 4;

const DIAG_ERROR: [f32; 4] = srgb(0xe5, 0x3a, 0x3a, 0xff);
const DIAG_WARN: [f32; 4] = srgb(0xe5, 0xb0, 0x3a, 0xff);
const DIAG_INFO: [f32; 4] = srgb(0x3a, 0x9a, 0xe5, 0xff);
const DIAG_HINT: [f32; 4] = srgb(0x88, 0x88, 0x88, 0xff);
const DIAG_UNDERLINE_H: f32 = 2.0;
const DIAG_GUTTER_DOT_W: f32 = 4.0;

const POPUP_PAD: f32 = 8.0;
/// Width of the completion documentation panel beside the list.
const COMPLETION_DOC_W: f32 = 380.0;

/// Popup markdown laid out into rows (see `Renderer::layout_popup_text`).
struct PopupText {
    rows: Vec<(LineStyle, String)>,
    inner_w: f32,
    inner_h: f32,
}

/// What the completion docs panel shows for `item`: its signature (`detail`)
/// as code, then its documentation. `None` when there is nothing beyond
/// what the list row already shows.
fn completion_doc_markdown(item: &crate::lsp::CompletionItem) -> Option<String> {
    let detail = item.detail.as_deref().map(str::trim).filter(|d| !d.is_empty());
    let doc = item.documentation.as_deref().map(str::trim).filter(|d| !d.is_empty());
    if doc.is_none() && detail.is_none_or(|d| d.chars().count() <= 40 && !d.contains('\n')) {
        return None;
    }
    let mut out = String::new();
    if let Some(d) = detail {
        out.push_str("```\n");
        out.push_str(d);
        out.push_str("\n```\n");
    }
    if let Some(doc) = doc {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(doc);
    }
    Some(out)
}

/// A completion row's detail as shown in the list: one line, at most ~32
/// characters (the docs panel beside the list shows all of it).
fn completion_detail_short(detail: &str) -> String {
    const MAX: usize = 32;
    let line = detail.lines().next().unwrap_or("").trim();
    if line.chars().count() <= MAX {
        line.to_string()
    } else {
        let mut s: String = line.chars().take(MAX - 1).collect();
        s.push('…');
        s
    }
}

/// Extra air where code meets prose in a popup.
fn popup_gap_before(rows: &[(LineStyle, String)], i: usize) -> f32 {
    if i == 0 {
        return 0.0;
    }
    let (a, b) = (rows[i - 1].0, rows[i].0);
    if (a == LineStyle::Code) != (b == LineStyle::Code) { 5.0 } else { 0.0 }
}
const POPUP_MAX_W: f32 = 520.0;
const COMPLETION_ROW_H: f32 = 22.0;
const COMPLETION_MAX_ROWS: usize = 10;
const POPUP_TEXT_SIZE: f32 = 12.0;
const POPUP_LINE_H: f32 = 16.0;


/// Breakpoint marker.
const BREAKPOINT_DOT_SIZE: f32 = 10.0;
/// Stopped-line indicator (debug paused here).
const DEBUG_STOPPED_LINE_BG: [f32; 4] = srgb(0x44, 0x3c, 0x12, 0x88);

/// Chat panel layout.
const DEFAULT_CHAT_PANEL_W: f32 = 400.0;
const DEFAULT_BROWSER_PANEL_W: f32 = 540.0;
const BROWSER_W_MIN: f32 = 260.0;
const BROWSER_W_MAX: f32 = 1400.0;
/// What the side panels must always leave for the editor.
const MIN_EDITOR_W: f32 = 260.0;
pub const CHAT_W_MIN: f32 = 240.0;
pub const CHAT_W_MAX: f32 = 800.0;
const CHAT_HEADER_H: f32 = 32.0;
const CHAT_INPUT_H: f32 = 60.0;
const CHAT_TEXT_SIZE: f32 = 13.0;
const CHAT_LINE_H: f32 = 20.0;

/// Linear blend of two colours, `t` = 0 → `a`, 1 → `b`.
fn mix(a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4] {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t, a[3] + (b[3] - a[3]) * t]
}

const fn srgb(r: u8, g: u8, b: u8, a: u8) -> [f32; 4] {
    [
        r as f32 / 255.0,
        g as f32 / 255.0,
        b as f32 / 255.0,
        a as f32 / 255.0,
    ]
}

/// A small color "badge" standing in for a file-type icon, keyed off the file
/// extension. (The glyph atlas only rasterizes monochrome masks, so we can't
/// use color emoji — a colored square reads as a file-type marker instead.)
/// Icon glyph for a file, keyed off its extension. Source files get the
/// code-brackets variant; everything else the plain sheet.
/// Human-readable language name for the status bar, from the file extension.
fn language_label(path: &Path) -> &'static str {
    if ide_lsp_client::registry::language_override(path).is_some() {
        return language_label(&ide_lsp_client::registry::path_for_language(path));
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "rs" => "Rust",
        "js" | "mjs" | "cjs" => "JavaScript",
        "jsx" => "JavaScript React",
        "ts" => "TypeScript",
        "tsx" => "TypeScript React",
        "py" => "Python",
        "go" => "Go",
        "c" | "h" => "C",
        "cpp" | "cc" | "hpp" | "cxx" | "hh" | "hxx" | "ipp" | "tpp" | "inl" | "ino" => "C++",
        "cu" | "cuh" => "CUDA C++",
        "m" => "Objective-C",
        "mm" => "Objective-C++",
        "dart" => "Dart",
        "mod" | "work" if path.file_name().is_some_and(|n| n == "go.mod" || n == "go.work") => "Go Module",
        "java" => "Java",
        "kt" | "kts" => "Kotlin",
        "rb" => "Ruby",
        "php" => "PHP",
        "swift" => "Swift",
        "cs" => "C#",
        "sh" | "bash" | "zsh" => "Shell",
        "json" if path.file_name().and_then(|n| n.to_str()).is_some_and(|n| ide_lsp_client::registry::is_jsonc_name(&n.to_ascii_lowercase(), path)) => "JSON with Comments",
        "json" => "JSON",
        "jsonc" | "json5" => "JSON with Comments",
        "toml" => "TOML",
        "yaml" | "yml" => "YAML",
        "css" => "CSS",
        "scss" | "sass" => "SCSS",
        "less" => "Less",
        "html" | "htm" | "xhtml" => "HTML",
        "vue" => "Vue",
        "svelte" => "Svelte",
        "astro" => "Astro",
        "mts" | "cts" => "TypeScript",
        "svg" => "SVG",
        "graphql" | "gql" => "GraphQL",
        "md" | "markdown" => "Markdown",
        "mdx" => "MDX",
        "sql" => "SQL",
        "lua" => "Lua",
        "zig" => "Zig",
        "xml" => "XML",
        _ => match path.file_name().and_then(|n| n.to_str()).unwrap_or("") {
            ".babelrc" | ".eslintrc" | ".prettierrc" | ".swcrc" | ".stylelintrc" => "JSON with Comments",
            n if n == ".env" || n.starts_with(".env.") => "Dotenv",
            "Dockerfile" => "Dockerfile",
            "Makefile" => "Makefile",
            _ => "Plain Text",
        },
    }
}

/// True if `x` (physical px) falls inside the sidebar region.
/// `IDE2_SCALE=2` forces a device scale (to check Retina layout on a 1x
/// display, and in tests).
pub fn scale_override() -> Option<f32> {
    std::env::var("IDE2_SCALE").ok()?.parse::<f32>().ok().filter(|s| *s >= 0.5 && *s <= 4.0)
}

pub fn is_in_sidebar(x: f32, sidebar_w: f32) -> bool {
    x < sidebar_w
}

/// Tab size of the editor being drawn (each buffer has its own; set where
/// a buffer's drawing starts, see `set_tab_cells`).
static TAB_CELLS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(TAB_WIDTH);

fn tab_cells() -> u32 {
    TAB_CELLS.load(std::sync::atomic::Ordering::Relaxed)
}

/// Draw the following text with this buffer's tab size; returns the
/// previous one (to put back after a second editor group).
fn set_tab_cells(n: u32) -> u32 {
    TAB_CELLS.swap(n.max(1), std::sync::atomic::Ordering::Relaxed)
}

/// The cell where char column `char_col` of `line` starts: tabs run to the
/// next stop, CJK and emoji take two cells, marks inside a cluster none
/// (`ide_editor::cells`).
fn visual_col(line: &str, char_col: usize) -> usize {
    ide_editor::cells::cell_of_col(line, char_col, tab_cells()) as usize
}

/// The inlay hints on `line` (`hints` is sorted by line, then column).
fn line_inlays(hints: &[InlayHint], line: u32) -> &[InlayHint] {
    let a = hints.partition_point(|h| h.line < line);
    let b = a + hints[a..].partition_point(|h| h.line == line);
    &hints[a..b]
}

/// Cells one line's hints insert before column `col`. A character at `col`
/// is pushed right by a hint anchored there (`inclusive`); a caret at `col`
/// stays to the left of it.
fn inlay_cells(line_hints: &[InlayHint], col: usize, inclusive: bool) -> usize {
    line_hints
        .iter()
        .take_while(|h| (h.col as usize) < col || (inclusive && h.col as usize == col))
        .map(|h| h.text.chars().count())
        .sum()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LineStyle {
    Plain,
    Code,
    /// A row of a table, laid out on the monospace grid.
    Table,
    Heading,
    Quote,
    Header, // role header row like "▎ assistant"
}

struct RenderedLine {
    role: ChatRole,
    style: LineStyle,
    text: String,
}

/// Inline style markers. Markdown is flattened to one string per row, so
/// emphasis and inline code travel inside it as private-use characters that
/// switch a style on or off; `draw_rich_line` reads them back. They take no
/// width (`px_width`).
const MK_BOLD_ON: char = '\u{E000}';
const MK_BOLD_OFF: char = '\u{E001}';
const MK_ITALIC_ON: char = '\u{E002}';
const MK_ITALIC_OFF: char = '\u{E003}';
const MK_CODE_ON: char = '\u{E004}';
const MK_CODE_OFF: char = '\u{E005}';

fn is_marker(c: char) -> bool {
    ('\u{E000}'..='\u{E005}').contains(&c)
}

/// The text of the `n`-th fenced or indented code block in `src` (for the
/// chat's copy button).
pub fn markdown_code_block(src: &str, n: usize) -> Option<String> {
    let mut blocks: Vec<String> = Vec::new();
    let mut current: Option<String> = None;
    for event in MdParser::new(src) {
        match event {
            MdEvent::Start(Tag::CodeBlock(_)) => current = Some(String::new()),
            MdEvent::Text(t) => {
                if let Some(c) = current.as_mut() {
                    c.push_str(&t);
                }
            }
            MdEvent::End(TagEnd::CodeBlock) => {
                if let Some(c) = current.take() {
                    blocks.push(c);
                }
            }
            _ => {}
        }
    }
    blocks.into_iter().nth(n).map(|b| b.trim_end_matches('\n').to_string())
}

/// Walk CommonMark events from `pulldown_cmark`, accumulate plain-text
/// content per styled chunk, and emit soft-wrapped `RenderedLine`s.
/// Phase 8.1 supports: paragraph text, headings, code blocks (fenced or
/// indented), block quotes, lists (with bullets/numbers). Inline emphasis
/// is flattened since we don't have a bold font yet; inline `code` becomes
/// the surrounding "code" color but stays inline.
fn render_markdown(
    src: &str,
    role: ChatRole,
    max_w: f32,
    adv: &[f32; 128],
    code_chars: usize,
    out: &mut Vec<RenderedLine>,
) {
    let parser = MdParser::new_ext(src, MdOptions::ENABLE_TABLES | MdOptions::ENABLE_STRIKETHROUGH);
    let mut current = String::new();
    let mut style = LineStyle::Plain;
    // A table is collected whole, then laid out in aligned columns.
    let mut table: Option<Vec<Vec<String>>> = None;
    let mut table_row: Vec<String> = Vec::new();
    let mut cell: Option<String> = None;
    let mut in_code_block = false;
    let mut list_depth: usize = 0;
    let mut list_kind: Vec<Option<u64>> = Vec::new(); // None=bullet, Some(n)=ordered start

    let mut flush = |buf: &mut String, st: LineStyle, out: &mut Vec<RenderedLine>| {
        if buf.is_empty() {
            return;
        }
        // Prose wraps to the panel's pixel width; code keeps a character
        // grid.
        let chunks = if st == LineStyle::Code { soft_wrap(buf, code_chars) } else { wrap_px(buf, max_w, adv) };
        // A style left open at a wrap point carries on to the next row:
        // each row re-opens what was active, so it can be drawn by itself.
        let (mut bold, mut italic, mut code) = (false, false, false);
        for chunk in chunks {
            let mut text = String::with_capacity(chunk.len() + 9);
            if bold {
                text.push(MK_BOLD_ON);
            }
            if italic {
                text.push(MK_ITALIC_ON);
            }
            if code {
                text.push(MK_CODE_ON);
            }
            for c in chunk.chars() {
                match c {
                    MK_BOLD_ON => bold = true,
                    MK_BOLD_OFF => bold = false,
                    MK_ITALIC_ON => italic = true,
                    MK_ITALIC_OFF => italic = false,
                    MK_CODE_ON => code = true,
                    MK_CODE_OFF => code = false,
                    _ => {}
                }
            }
            text.push_str(&chunk);
            out.push(RenderedLine {
                role,
                style: st,
                text,
            });
        }
        buf.clear();
    };

    for event in parser {
        match event {
            MdEvent::Start(Tag::Table(_)) => {
                flush(&mut current, style, out);
                table = Some(Vec::new());
            }
            MdEvent::Start(Tag::TableHead) | MdEvent::Start(Tag::TableRow) => table_row.clear(),
            MdEvent::Start(Tag::TableCell) => cell = Some(String::new()),
            MdEvent::End(TagEnd::TableCell) => table_row.push(cell.take().unwrap_or_default().trim().to_string()),
            MdEvent::End(TagEnd::TableHead) | MdEvent::End(TagEnd::TableRow) => {
                if let Some(t) = table.as_mut() {
                    t.push(std::mem::take(&mut table_row));
                }
            }
            MdEvent::End(TagEnd::Table) => {
                for text in table_lines(&table.take().unwrap_or_default(), code_chars.saturating_sub(2)) {
                    out.push(RenderedLine { role, style: LineStyle::Table, text });
                }
            }
            // Inside a cell only the words matter.
            MdEvent::Text(t) | MdEvent::Code(t) if cell.is_some() => {
                if let Some(c) = cell.as_mut() {
                    c.push_str(&t);
                }
            }
            MdEvent::Start(Tag::Strong | Tag::Emphasis) | MdEvent::End(TagEnd::Strong | TagEnd::Emphasis) if cell.is_some() => {}
            MdEvent::Start(Tag::Paragraph) => {
                flush(&mut current, style, out);
                style = LineStyle::Plain;
            }
            MdEvent::End(TagEnd::Paragraph) => {
                flush(&mut current, style, out);
            }
            MdEvent::Start(Tag::Heading { .. }) => {
                flush(&mut current, style, out);
                style = LineStyle::Heading;
            }
            MdEvent::End(TagEnd::Heading(_)) => {
                flush(&mut current, style, out);
                style = LineStyle::Plain;
            }
            MdEvent::Start(Tag::CodeBlock(kind)) => {
                flush(&mut current, style, out);
                in_code_block = true;
                style = LineStyle::Code;
                if let CodeBlockKind::Fenced(lang) = kind {
                    if !lang.is_empty() {
                        // Render language label as a faint header above the block.
                        out.push(RenderedLine {
                            role,
                            style: LineStyle::Quote,
                            text: format!("```{}", lang),
                        });
                    }
                }
            }
            MdEvent::End(TagEnd::CodeBlock) => {
                flush(&mut current, style, out);
                in_code_block = false;
                style = LineStyle::Plain;
            }
            MdEvent::Start(Tag::BlockQuote(_)) => {
                flush(&mut current, style, out);
                style = LineStyle::Quote;
            }
            MdEvent::End(TagEnd::BlockQuote(_)) => {
                flush(&mut current, style, out);
                style = LineStyle::Plain;
            }
            MdEvent::Start(Tag::List(start)) => {
                flush(&mut current, style, out);
                list_kind.push(start);
                list_depth += 1;
            }
            MdEvent::End(TagEnd::List(_)) => {
                list_kind.pop();
                list_depth = list_depth.saturating_sub(1);
            }
            MdEvent::Start(Tag::Item) => {
                flush(&mut current, style, out);
                let indent = "  ".repeat(list_depth.saturating_sub(1));
                let bullet = match list_kind.last().copied().unwrap_or(None) {
                    None => "• ".to_string(),
                    Some(n) => format!("{}. ", n),
                };
                current = format!("{}{}", indent, bullet);
            }
            MdEvent::End(TagEnd::Item) => {
                flush(&mut current, style, out);
            }
            MdEvent::Code(code) => {
                current.push(MK_CODE_ON);
                current.push_str(&code);
                current.push(MK_CODE_OFF);
            }
            MdEvent::Start(Tag::Strong) => current.push(MK_BOLD_ON),
            MdEvent::End(TagEnd::Strong) => current.push(MK_BOLD_OFF),
            MdEvent::Start(Tag::Emphasis) => current.push(MK_ITALIC_ON),
            MdEvent::End(TagEnd::Emphasis) => current.push(MK_ITALIC_OFF),
            MdEvent::Text(t) => {
                if in_code_block {
                    // Preserve newlines in code blocks: flush per-line.
                    for (i, line) in t.split('\n').enumerate() {
                        if i > 0 {
                            flush(&mut current, style, out);
                        }
                        current.push_str(line);
                    }
                } else {
                    current.push_str(&t);
                }
            }
            MdEvent::SoftBreak => current.push(' '),
            MdEvent::HardBreak => flush(&mut current, style, out),
            MdEvent::Rule => {
                flush(&mut current, style, out);
                out.push(RenderedLine {
                    role,
                    style: LineStyle::Quote,
                    text: "─".repeat(((max_w / adv[b'-' as usize].max(1.0)) as usize).clamp(8, 40)),
                });
            }
            _ => {}
        }
    }
    flush(&mut current, style, out);
}

/// Lay a table out as monospace rows: columns padded to their widest cell,
/// numbers right-aligned, a rule under the header. When the table is wider
/// than `max_chars` the widest columns give way first and their cells are
/// cut with an ellipsis.
fn table_lines(rows: &[Vec<String>], max_chars: usize) -> Vec<String> {
    let cols = rows.iter().map(|r| r.len()).max().unwrap_or(0);
    if cols == 0 {
        return Vec::new();
    }
    const GAP: usize = 2;
    let mut widths = vec![0usize; cols];
    for r in rows {
        for (i, c) in r.iter().enumerate() {
            widths[i] = widths[i].max(c.chars().count());
        }
    }
    let budget = max_chars.saturating_sub(GAP * (cols - 1)).max(cols * 3);
    while widths.iter().sum::<usize>() > budget {
        let widest = (0..cols).max_by_key(|&i| widths[i]).unwrap_or(0);
        if widths[widest] <= 3 {
            break;
        }
        widths[widest] -= 1;
    }
    let numeric = |c: &str| {
        let t = c.trim_start_matches(['~', '$', '-', '+']);
        t.starts_with(|ch: char| ch.is_ascii_digit())
    };
    let mut out = Vec::with_capacity(rows.len() + 1);
    for (ri, r) in rows.iter().enumerate() {
        let mut line = String::new();
        for (i, w) in widths.iter().enumerate() {
            let c = r.get(i).map(String::as_str).unwrap_or("");
            let shown = truncate(c, *w);
            let pad = w.saturating_sub(shown.chars().count());
            if i > 0 {
                line.push_str(&" ".repeat(GAP));
            }
            if ri > 0 && i > 0 && numeric(c) {
                line.push_str(&" ".repeat(pad));
                line.push_str(&shown);
            } else {
                line.push_str(&shown);
                line.push_str(&" ".repeat(pad));
            }
        }
        out.push(line.trim_end().to_string());
        if ri == 0 {
            out.push("─".repeat(widths.iter().sum::<usize>() + GAP * (cols - 1)));
        }
    }
    out
}

/// Width of `s` in the proportional UI font from a per-character advance
/// table (see `Renderer::ui_advances`). Ignores kerning, which is well under
/// a pixel per word — callers leave a little slack.
fn px_width(s: &str, adv: &[f32; 128]) -> f32 {
    let mut code = false;
    let mut w = 0.0;
    for c in s.chars() {
        w += char_px(c, adv, &mut code);
    }
    w
}

/// Width of one character of marked-up prose; `code` tracks whether we are
/// inside inline code (drawn in the monospace face, whose advance sits in
/// slot 1 of the table).
fn char_px(c: char, adv: &[f32; 128], code: &mut bool) -> f32 {
    match c {
        MK_CODE_ON => {
            *code = true;
            0.0
        }
        MK_CODE_OFF => {
            *code = false;
            0.0
        }
        _ if is_marker(c) => 0.0,
        _ if *code => adv[1],
        _ if (c as u32) < 128 => adv[c as usize],
        _ => adv[b'M' as usize],
    }
}

/// Word-wrap `text` to `max_w` pixels. Leading indentation (list bullets)
/// stays on the first row; a word wider than the row is split by character.
fn wrap_px(text: &str, max_w: f32, adv: &[f32; 128]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let space = adv[b' ' as usize];
    let lead: String = text.chars().take_while(|c| *c == ' ').collect();
    let mut line = lead.clone();
    let mut line_w = px_width(&line, adv);
    let mut has_word = false;
    // Whether we are inside inline code, carried from word to word.
    let mut code = false;
    for word in text[lead.len()..].split(' ') {
        let code_at_start = code;
        let ww: f32 = word.chars().map(|c| char_px(c, adv, &mut code)).sum();
        if has_word && line_w + space + ww > max_w {
            out.push(std::mem::take(&mut line));
            line_w = 0.0;
            has_word = false;
        }
        if ww > max_w {
            // Unbreakable run (a path, a URL): hard-split it.
            if has_word {
                line.push(' ');
                line_w += space;
            }
            let mut in_code = code_at_start;
            for c in word.chars() {
                let cw = char_px(c, adv, &mut in_code);
                if line_w + cw > max_w && !line.is_empty() {
                    out.push(std::mem::take(&mut line));
                    line_w = 0.0;
                }
                line.push(c);
                line_w += cw;
            }
            has_word = true;
            continue;
        }
        if has_word {
            line.push(' ');
            line_w += space;
        }
        line.push_str(word);
        line_w += ww;
        has_word = true;
    }
    out.push(line);
    out
}

/// `wrap_px`, capped at `max_lines` (the last row ends in `…` when cut).
/// `1.2 kB`-style size.
fn human_bytes(n: u64) -> String {
    if n < 1000 {
        format!("{n} B")
    } else if n < 1_000_000 {
        format!("{:.1} kB", n as f64 / 1000.0)
    } else {
        format!("{:.1} MB", n as f64 / 1_000_000.0)
    }
}

/// The Type column: `fetch`, `xhr`, `document`, `script`, `css`, `png`…
fn short_type(e: &crate::NetEntry) -> String {
    match e.initiator.as_str() {
        "fetch" | "xhr" | "document" | "script" => e.initiator.clone(),
        "link" | "css" => "css".into(),
        "img" => {
            let u = e.url.as_deref().unwrap_or("").split(['?', '#']).next().unwrap_or("");
            u.rsplit('.').next().filter(|x| x.len() <= 5 && !x.contains('/')).unwrap_or("img").to_string()
        }
        "" => e.mime_type.as_deref().unwrap_or("").split(';').next().unwrap_or("").rsplit('/').next().unwrap_or("").to_string(),
        other => other.to_string(),
    }
}

/// `c` with its alpha replaced.
fn with_alpha(c: [f32; 4], a: f32) -> [f32; 4] {
    [c[0], c[1], c[2], a]
}

fn wrap_px_max(text: &str, max_w: f32, adv: &[f32; 128], max_lines: usize) -> Vec<String> {
    let mut out = wrap_px(text, max_w, adv);
    if out.len() > max_lines {
        out.truncate(max_lines);
        if let Some(last) = out.last_mut() {
            last.push('…');
        }
    }
    out
}

fn soft_wrap(text: &str, max_chars: usize) -> Vec<String> {
    let mut out = Vec::new();
    if text.is_empty() {
        out.push(String::new());
        return out;
    }
    let mut remaining: String = text.to_string();
    while remaining.chars().count() > max_chars {
        // Try to break at a space within the last 20 chars before the cap.
        let chars: Vec<char> = remaining.chars().collect();
        let cap = max_chars.min(chars.len());
        let mut split_at = cap;
        for i in (cap.saturating_sub(20)..cap).rev() {
            if chars[i] == ' ' {
                split_at = i;
                break;
            }
        }
        let head: String = chars.iter().take(split_at).collect();
        let tail: String = chars.iter().skip(split_at).collect();
        out.push(head.trim_end().to_string());
        remaining = tail.trim_start().to_string();
    }
    out.push(remaining);
    out
}

fn role_label(role: ChatRole) -> &'static str {
    match role {
        ChatRole::System => "▎ system",
        ChatRole::User => "▎ you",
        ChatRole::Assistant => "▎ assistant",
        ChatRole::Tool => "⚙",
    }
}

fn role_color(role: ChatRole, th: &Theme) -> [f32; 4] {
    match role {
        ChatRole::System => th.chat_system,
        ChatRole::User => th.chat_user,
        ChatRole::Assistant => th.chat_assistant,
        ChatRole::Tool => th.fg_faint,
    }
}

/// One row of the chat transcript (see `draw_chat_panel`).
enum ChatRow {
    Gap,
    Text { group: usize, text: String, kind: RowKind, bg: RowBg, indent: f32 },
    Tool { group: usize, status: ToolStatus, name: String, summary: String, expanded: bool },
    Ask { group: usize, state: crate::ai::AskState, can_always: bool },
    /// A `label … value` line of an info card, with a meter when `frac` is
    /// set.
    Info { group: usize, label: String, value: String, frac: Option<f32>, tint: u8 },
    /// Band `i` of `n` of a picture drawn `disp_w` × `disp_h` pixels: a
    /// picture spans several rows so that scrolling clips it row by row.
    Image { group: usize, key: u64, i: usize, disp_w: f32, disp_h: f32 },
    /// A question form or failed-turn card row (`chat_extras_view`).
    Extra { group: usize, row: chat_extras_view::XRow, alert: bool },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RowKind {
    Prose,
    Heading,
    Muted,
    Faint,
    Accent,
    Warn,
    Error,
    Code,
    DiffAdd,
    DiffDel,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RowBg {
    None,
    User,
    Code,
    Card,
    Ask,
    /// A question Claude asks (accent-tinted card).
    Question,
}

impl ChatRow {
    /// `(message, background)`: consecutive rows with the same key share
    /// one card.
    fn bg_key(&self) -> (usize, RowBg) {
        match self {
            ChatRow::Gap => (usize::MAX, RowBg::None),
            ChatRow::Text { group, bg, .. } => (*group, *bg),
            ChatRow::Tool { group, expanded, .. } => (*group, if *expanded { RowBg::Card } else { RowBg::None }),
            ChatRow::Ask { group, .. } => (*group, RowBg::Ask),
            ChatRow::Info { group, .. } => (*group, RowBg::Card),
            ChatRow::Image { group, .. } => (*group, RowBg::Card),
            ChatRow::Extra { group, alert, .. } => (*group, if *alert { RowBg::Ask } else { RowBg::Question }),
        }
    }
}

/// Soft-wrap `s` by char count into at most `max_lines` rows of at most
/// `max_chars`. The last row is overflow-truncated with `…` if it would
/// exceed the limit.
fn wrap_lines(s: &str, max_chars: usize, max_lines: usize) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut remaining: String = s.to_string();
    while !remaining.is_empty() && out.len() < max_lines {
        if remaining.chars().count() <= max_chars {
            out.push(remaining.clone());
            break;
        }
        if out.len() + 1 == max_lines {
            let mut last: String = remaining.chars().take(max_chars.saturating_sub(1)).collect();
            last.push('…');
            out.push(last);
            break;
        }
        let take: String = remaining.chars().take(max_chars).collect();
        out.push(take);
        remaining = remaining.chars().skip(max_chars).collect();
    }
    if out.is_empty() {
        out.push(String::new());
    }
    out
}

/// Whether the next non-blank line after `line` is indented deeper (the
/// line heads a foldable block). Cheap: looks at most a few lines ahead.
fn next_line_indented(buf: &ide_buffer::Buffer, line: usize) -> bool {
    let indent = |t: &str| t.chars().take_while(|c| *c == ' ' || *c == '\t').map(|c| if c == '\t' { 4 } else { 1 }).sum::<usize>();
    let Some(head) = buf.line(line) else { return false };
    if head.trim().is_empty() {
        return false;
    }
    let base = indent(&head);
    for l in line + 1..(line + 8).min(buf.line_count()) {
        let Some(t) = buf.line(l) else { break };
        if t.trim().is_empty() {
            continue;
        }
        return indent(&t) > base;
    }
    false
}

/// Folder hint for tab `i` when another open file has the same name
/// (`Cargo.toml · app`), like VS Code's tab descriptions.
fn tab_hint(files: &[OpenFile], i: usize) -> Option<String> {
    if files[i].image.as_ref().is_some_and(|v| v.preview) {
        return Some("Preview".into());
    }
    // A diff tab says what it compares.
    if let Some(d) = &files[i].diff {
        if files[i].uri.starts_with(crate::timeline::PREVIEW_URI) {
            return Some("Timeline preview".into());
        }
        if files[i].uri.starts_with(crate::timeline::DIFF_URI) {
            return Some("Timeline".into());
        }
        if files[i].uri.starts_with(crate::diff_tab::CLIP_URI) {
            return Some("Clipboard ↔ Selection".into());
        }
        // Project Diff, a branch, two files: the name says it all.
        if files[i].uri.starts_with(crate::diff_tab::MULTI_URI) {
            return files[i].uri.contains(":stash:").then(|| "Stash".into());
        }
        if d.review.is_some() {
            return Some("Proposed by Claude".into());
        }
        if d.commit.is_some() {
            return Some("Commit".into());
        }
        return Some(if d.staged { "Index".into() } else { "Working Tree".into() });
    }
    let name = files[i].path.file_name()?;
    // Another file of the same name (not another view of this one).
    let dup = files.iter().enumerate().any(|(j, f)| j != i && f.is_doc() && f.path != files[i].path && f.path.file_name() == Some(name));
    if !dup {
        return None;
    }
    files[i].path.parent()?.file_name()?.to_str().map(str::to_string)
}

/// True if `x` falls inside the chat panel (if visible).
pub fn is_in_chat_panel(x: f32, screen_w: f32, chat_w: f32) -> bool {
    x >= screen_w - chat_w
}

fn truncate(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn diag_color(severity: u32, th: &Theme) -> [f32; 4] {
    match severity {
        1 => DIAG_ERROR,
        2 => DIAG_WARN,
        3 => DIAG_INFO,
        _ => DIAG_HINT,
    }
}

/// What a left-click pointer landed on. Used to route input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HitTarget {
    /// Menu bar label by menu index.
    MenuLabel(usize),
    /// Item inside an open dropdown (menu_idx, item_idx).
    MenuItem(usize, usize),
    /// Hover/click on the sidebar-right boundary — drag to resize.
    SplitterSidebar,
    /// Hover/click on the terminal-top boundary.
    SplitterTerminal,
    /// Hover/click on the chat-left boundary.
    SplitterChat,
    Tab(usize),
    TabClose(usize),
    FileTree(usize),
    /// Stack frame row in the debug sidebar.
    DebugFrame(usize),
    /// Variable row in the debug sidebar (by flat-list index — caller maps
    /// that back to a tree path via `flatten_var_tree`).
    DebugVariable(usize),
    /// Gutter cell at the given 0-based buffer line.
    Gutter(u32),
    /// Mouse-down landed on the editor scrollbar track/thumb.
    Scrollbar,
    /// Mouse-down landed on the minimap strip.
    Minimap,
    /// Explorer header action buttons.
    NewFileButton,
    NewFolderButton,
    CollapseAllButton,
    Editor,
    None,
}

/// A click target belonging to a floating overlay rather than the main chrome.
/// Overlays are drawn last and must therefore be hit-tested first.

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum OverlayHit {
    /// Accept (true) / reject Claude's proposed change in a review tab.
    ReviewDecision(bool),
    /// Resolve the merge conflict starting at line `.0`: 0 current,
    /// 1 incoming, 2 both.
    ConflictAction(u32, u8),
    /// A line note (`line_notes.rs`): the `.1`-th note on line `.0` of the
    /// active file.
    LineNote(u32, u16),
    /// The profiler's buttons and Hot Spots rows (`profiler.rs`).
    Profile(crate::profiler::ProfHit),
    /// Run marks, the Test Explorer, the tests' status chip (`test_ui.rs`).
    Tests(crate::test_ui::TestHit),
    /// Chat: expand / collapse the tool card of transcript entry `i`.
    ChatToolToggle(usize),
    /// Chat: answer the approval prompt of entry `i` (0 deny, 1 allow,
    /// 2 always allow).
    ChatPermission(usize, u8),
    /// Copy a whole reply (`messages[i]`), or the `n`-th code block in it.
    ChatCopyMessage(usize),
    ChatCopyCode(usize, usize),
    /// Chat: open (or close) one of the popups above the prompt.
    ChatMenuOpen(crate::ai::MenuKind),
    /// Run and Debug, nothing running: "Ask Claude to debug" button.
    AskClaudeToDebug,
    /// Claude drives the debugger: 0 the status-bar chip, 1 continue,
    /// 2 step over, 3 stop, 4 take over (`claude_debug_view`).
    ClaudeDebug(u8),
    /// The debugger's toolbar, Run and Debug rows, breakpoint editor and
    /// hover popup (`debug_view.rs`).
    Dbg(crate::debug_ui::DbgHit),
    /// Chat: row `i` of the open popup.
    ChatMenuPick(usize),
    /// Chat: the popup's own background (a click there keeps it open).
    ChatMenuBody,
    /// Chat: remove attached image `i`.
    ChatRemoveImage(usize),
    /// Chat: queue, question forms, edited files, retry (`chat_extras`).
    ChatX(crate::chat_extras::ChatHit),
    /// Chat: the conversations strip, History, find (`threads`).
    Threads(crate::threads::ThreadsHit),
    /// Status bar: the language-server segment (restarts the servers).
    RestartLsp,
    /// Status bar: the Resource Meter chip (opens the meter).
    StatusResources,
    /// Inside the Resource Meter.
    Resource(crate::resources::ResHit),
    /// A status bar item of an extension (index into the host's list).
    HostStatus(usize),
    /// An extension's container in the activity bar.
    ActivityExt(usize),
    /// A view name at the top of an extension's container.
    ExtViewTab(usize),
    /// A row of an extension's tree, and its expand arrow.
    ExtTreeRow(usize),
    ExtTreeTwistie(usize),
    /// An extension's button in the title bar, and in a view's header.
    ExtTitleBtn(usize),
    ExtViewBtn(usize),
    /// A channel chip in the Output tab.
    OutputChannel(usize),
    /// Status-bar encoding segment: reopen with another encoding.
    StatusEncoding,
    /// Status-bar Copilot switch: inline completions on / off.
    StatusInlineCompletions,
    /// The LF / CRLF button (Change End of Line Sequence).
    StatusEndOfLine,
    /// The Spaces / Tab Size button (indentation menu).
    StatusIndentation,
    /// The Flutter device chip in the status bar.
    StatusFlutterDevice,
    StatusWebServer,
    /// Hot reload button in the status bar (Flutter session running).
    StatusHotReload,
    /// "Open Preview" in the tab strip of a Markdown file.
    MarkdownPreview,
    /// "Open Preview" in the tab strip of an SVG file.
    SvgPreview,
    /// Extensions view: the search box, a category chip (index into
    /// `Category::ALL`), a list row (item index), a row's button, "Load
    /// more", and the detail sheet's close / buttons / links.
    ExtFocusSearch,
    ExtCategory(u8),
    ExtOpen(usize),
    ExtRowAct(usize, crate::ext_ui::ExtAct),
    ExtLoadMore,
    ExtDetailClose,
    ExtDetailAct(crate::ext_ui::ExtAct),
    ExtLink(u8),
    /// A zoom control of the image tab at this file index.
    ImageAct(usize, crate::image_tabs::ImageAct),
    /// The Code Canvas: the map, or one of its controls.
    Canvas(crate::canvas::CanvasHit),
    /// Status bar zoom segment of the active picture.
    StatusImageZoom,
    /// Title-bar search pill: open the file finder.
    CommandCenter,
    /// Title-bar layout toggles.
    ToggleSidebarBtn,
    ToggleBottomBtn,
    ToggleRightBtn,
    /// Sticky-scroll header: jump to this (0-based) line.
    StickyLine(u32),
    /// The code-action lightbulb on this (0-based) line.
    Lightbulb(u32),
    /// Status-bar branch name: open the branch picker.
    BranchPicker,
    ClosePalette,
    CloseSearch,
    CloseSymbols,
    /// Activity bar: switch the sidebar to this view.
    Activity(SidebarView),
    /// Activity bar: toggle the assistant panel.
    ActivityChat,
    /// Activity bar: toggle the embedded browser.
    ActivityBrowser,
    BrowserFocusUrl,
    BrowserGo,
    BrowserBack,
    BrowserForward,
    BrowserReload,
    BrowserDevtools,
    /// Stop loading the page.
    BrowserStop,
    /// Open the page in the system browser.
    BrowserExternal,
    /// Cycle the emulated page width (panel / phone / tablet).
    BrowserDevice,
    BrowserTab(BrowserTab),
    /// Clear the visible console/network strip.
    BrowserClear,
    /// Fold / unfold the Console / Network strip.
    BrowserStripToggle,
    /// The strip's Live Values chip (toggles the feature).
    LiveValuesChip,
    /// Inspect to Source: the toolbar's crosshair, the Element tab's
    /// breadcrumb / source / rules, the chat's element chips.
    Inspect(crate::inspect::Hit),
    /// The strip's top edge (drag to resize).
    BrowserStripResize,
    /// Console level filter chip (index into `LogFilter::ALL`).
    BrowserLevel(u8),
    /// Network type filter chip (index into `NetFilter::ALL`).
    BrowserNetFilter(u8),
    BrowserFilterFocus,
    BrowserReplFocus,
    /// A console entry (select; again to expand).
    BrowserConsoleRow(u64),
    /// A request (show its details).
    BrowserNetRow(u64),
    /// Back from a request's details to the list.
    BrowserDetailBack,
    CloseBrowser,
    /// Activity bar: open settings.
    ActivitySettings,
    /// Text search controls and results (`search_view.rs`).
    Search(crate::search_ui::SearchZone),
    /// The quick text finder (`search_view.rs`).
    Quick(crate::search_ui::QuickZone),
    /// Structural search controls and results (`ssr_view.rs`).
    Ssr(crate::ssr_ui::SsrHit),
    /// The Keyboard Shortcuts editor (`keymap_editor.rs`).
    Keymap(crate::keymap_editor::KmHit),
    /// The Welcome page and its sheets (`onboarding.rs`).
    Onb(crate::onboarding::OnbHit),
    /// The ⌃Tab switcher / Open Recent list (`tabs_view.rs`).
    TabPopup(crate::tabs::PopupHit),
    /// Problem hover, status-bar problem and language (`lsp_view.rs`).
    Lsp(crate::lsp_ui::LspHit),
    /// The Outline view, breadcrumb segments and their drop-down
    /// (`outline_view.rs`).
    Outline(crate::outline_ui::OutlineHit),
    /// Source Control: focus the commit box / commit / stage / unstage.
    GitFocusCommit,
    GitCommit,
    GitStageAll,
    GitUnstageAll,
    /// Stage / unstage the entry at this index in `RepoStatus::entries`.
    GitStage(usize),
    GitUnstage(usize),
    /// Open the file for the entry at this index.
    GitOpen(usize),
    /// Source Control row actions: open the file itself, discard changes.
    GitOpenFileAt(usize),
    GitDiscardAt(usize),
    GitDiscardAllBtn,
    /// Pull / push / fetch / sync buttons.
    GitRemote(crate::git::RemoteOp),
    /// Commit menu, AI message, expanded hunks (`git_ui.rs`).
    GitMore(crate::git_ui::GitHit),
    /// A diff tab's buttons (`diff_tab_view.rs`).
    DiffTab(crate::diff_tab::DiffHit),
    /// Keep / Reject on one of Claude's changes in the editor (`agent_review.rs`).
    Review(crate::agent_review::ReviewHit),
    /// The inline assistant's field and buttons (`inline_assist.rs`).
    Assist(crate::inline_assist::AssistHit),
    /// Switch the chat between Claude and Copilot.
    ToggleAiProvider,
    /// Start a fresh conversation.
    ChatNew,
    ChatFocusInput,
    ChatStop,
    ChatSend,
    ChatToggleContext,
    /// Pick a Claude Code model alias by index into `ai::CLAUDE_MODELS`.
    /// Scroll the transcript by this many lines (unused by clicks; wheel).
    ChatScroll(i32),
    /// Open/close the model picker dropdown.
    ToggleModelPicker,
    /// Pick the model at this index in `ChatPanel::copilot_models`.
    SelectModel(usize),
    CopilotSignIn,
    CopilotSignOut,
    /// Copy the device code / open the verification URL.
    CopilotOpenVerification,
    CloseSettings,
    CloseChat,
    CloseTerminal,
    /// Terminal tabs in the bottom panel header: switch, close, new, kill.
    TerminalTab(usize),
    TerminalTabClose(usize),
    NewTerminal,
    KillTerminal,
    CloseFind,
    /// Find bar option toggles.
    FindToggleCase,
    FindToggleWord,
    FindToggleRegex,
    /// Find in selection.
    FindToggleSelection,
    FindToggleReplace,
    FindNext,
    FindPrev,
    /// Palette row clicked (index into `matches`).
    PaletteRow(usize),
    /// Switch the bottom panel's tab.
    BottomTab(BottomTab),
    /// The "…" at the end of a crowded strip: the tabs left out (bit `i`
    /// = the strip's tab `i`).
    BottomTabMore(u8),
    /// Something on the Timeline strip (or its status bar chip).
    Timeline(crate::timeline::TlHit),
    /// Jump to the diagnostic (file index, diagnostic index).
    ProblemOpen(usize, usize),
    /// The Problems filter's toggles (0 errors, 1 warnings, 2 infos, 3
    /// current file) and its text box (`problems_filter.rs`).
    ProblemsFilter(u8),
    ProblemsFilterField,
    /// Apply the code action at this index.
    CodeAction(usize),
    /// Context-menu item at this index.
    CtxItem(usize),
    /// A toast's button (its id: `App::toast_button`).
    ToastButton(u64),
    /// Settings panel controls.
    /// Settings page: `(schema index, dir)`; dir 0 toggles, ±1 steps.
    SettingAct(usize, i8),
    /// Settings page category.
    SettingCat(usize),
    /// Settings page footer: open settings.json in the editor.
    SettingsOpenJson,
    /// Settings page footer: open the project's `.ide2/settings.json`.
    SettingsOpenProjectJson,
    /// Boolean settings added in the Zed-parity pass.
    /// Click landed on a modal's dimmed backdrop — dismiss the modal.
    ModalBackdrop,
    /// Click landed on an overlay's body. Swallow it so it cannot reach the
    /// editor underneath, but take no action.
    Consume,
    /// The find bar's body: it takes the keyboard back from the chat
    /// prompt, the terminal or the explorer.
    FindBarBody,
    /// The terminal's character grid: focuses it and starts a selection.
    TerminalBody,
    /// The find bar over the terminal (`term_view.rs`).
    TermFind(crate::term_ui::TermFindHit),
}

/// One registered click zone, in the order it was drawn.
struct OverlayZone {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    hit: OverlayHit,
}

/// Pixel size of an Explorer-header action button (square hit-zone).
const HEADER_BTN: f32 = 22.0;

/// Geometry of the editor scrollbar for the current frame; shared by the
/// renderer (drawing) and hit-testing/drag mapping so they never diverge.
/// Geometry of the minimap strip for the current frame.
pub struct MinimapLayout {
    pub x: f32,
    pub top: f32,
    pub w: f32,
    pub h: f32,
}

struct ScrollbarLayout {
    x: f32,
    top: f32,
    width: f32,
    track_h: f32,
    thumb_h: f32,
    /// `top_line` value when the thumb is at the bottom of its travel.
    max_top: f32,
}

pub struct Renderer {
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    quads: SolidQuadPipeline,
    text: TextRenderer,
    /// Bitmap pipeline for the embedded browser view.
    image: ImagePipeline,
    frame: u64,
    /// `IDE2_GPU_TRACE` is set (read once: it is asked every frame).
    gpu_tracing: bool,
    /// Settings-driven font size used for editor + gutter + tab labels.
    /// Initialized from `Settings::font_size`; clamped to [8, 32].
    pub font_size: f32,
    /// User-resizable panel dimensions.
    pub sidebar_w: f32,
    pub terminal_panel_h: f32,
    /// The bottom-panel tab under the pointer when it shows only its icon:
    /// (centre x, strip top, name), drawn as a tooltip above everything.
    bottom_tab_tip: Option<(f32, f32, &'static str)>,
    /// The Timeline strip's layout from the last frame (axis, markers).
    tl: timeline_view::TlCache,
    /// Height the bottom panel (terminal/problems) takes from the editor:
    /// the panel's height while it is open, else 0. The editor's rows,
    /// scrollbar and minimap all end above it.
    pub bottom_inset: f32,
    /// Width of the whole right-hand column: the chat panel, the browser
    /// panel, or both side by side (browser left, chat right).
    pub chat_panel_w: f32,
    /// The widths the user gave each panel; what is drawn is fitted to the
    /// window in `layout_right`.
    right_chat_w: f32,
    right_browser_w: f32,
    right_chat_on: bool,
    right_browser_on: bool,
    /// Widths in effect this frame.
    cur_chat_w: f32,
    cur_browser_w: f32,
    /// Tree-sitter highlighter (lazily builds a config per language).
    syntax: SyntaxHighlighter,
    /// The other panes' documents, one highlighter each (keyed by the
    /// document they hold); swapped with `syntax` while a pane is drawn or
    /// when focus moves, so no pane re-parses (`pane_view.rs`).
    syntax_pool: Vec<(SyntaxHighlighter, Option<HighlightCache>)>,
    /// Memoized highlight result for the active buffer, invalidated on edit.
    hl_cache: Option<HighlightCache>,
    /// Other windows of documents: two panes showing one file at different
    /// places each keep theirs (`hl_pick_window`), instead of colouring
    /// both windows again on every frame.
    hl_alt: Vec<HighlightCache>,
    /// The gutter of the pane being drawn, and each pane's as drawn last
    /// (it widens with the file's line count: `gutter_w`).
    gutter_cur: f32,
    pane_gutters: Vec<f32>,
    /// The lines on screen, for the next `ensure_highlight`: after an edit
    /// only they are highlighted again (see `HighlightCache::stale`).
    hl_edit_window: Option<std::ops::Range<usize>>,
    /// Tab x ranges laid out this frame (content-sized, scrolled so the
    /// active tab is visible). Hit-testing reuses them.
    /// This frame's tab positions, both groups: (file index, x0, x1).
    tab_layout: Vec<(usize, f32, f32)>,
    /// Horizontal scroll of each group's tab strip when tabs overflow.
    tab_scroll: Vec<f32>,
    /// `(active index, tab count)` at the last layout, per group: the strip
    /// only jumps to the active tab when that changes, so wheel-scrolling
    /// sticks.
    tab_last: Vec<(usize, usize)>,
    /// Editor panes (`panes.rs`): the split tree, how many groups, which
    /// one has focus, the maximised one.
    group_count: usize,
    focused_group: usize,
    /// The macOS menu bar is in use: no menu labels in the window.
    pub native_menus: bool,
    pane_tree: crate::panes::Node,
    pane_zoom: Option<usize>,
    /// While drawing one pane: its rect. `None`: the focused one.
    ed_override: Option<crate::panes::Rect>,
    /// Render layers `(first, last)` that belong to one pane and are
    /// scissored to its rect this frame (`pane_view.rs`).
    pane_clips: Vec<(usize, usize, crate::panes::Rect)>,
    /// This frame's tab strips: (file index, top of its strip).
    tab_ys: Vec<(usize, f32)>,
    /// Where the browser panel's page goes this frame (the native web view
    /// is positioned over it), if the panel is open.
    browser_page: Option<(f32, f32, f32, f32)>,
    /// The browser panel's page-and-strip span `(top, bottom)`, the strip,
    /// its scrollable rows, and `(visible rows, total rows)` there.
    browser_span: Option<(f32, f32)>,
    browser_strip: Option<(f32, f32, f32, f32)>,
    /// Right end of the strip's tabs (chips at the right stay clear of it).
    browser_tabs_end: f32,
    /// A hover tip of the chrome to draw above everything else this frame:
    /// `(x, top of what it explains, Markdown)`.
    late_tip: Option<(f32, f32, String)>,
    browser_rows_rect: Option<(f32, f32, f32, f32)>,
    browser_rows: (usize, usize),
    /// Menus drawn this frame (they must not sit under the native page).
    floating: Vec<(f32, f32, f32, f32)>,
    /// Pixel size of the icon in each used cell of the extension icon atlas.
    ext_icon_sizes: std::collections::HashMap<u16, (u32, u32)>,
    /// Where the Extensions list and the detail sheet's README were drawn
    /// this frame (wheel scrolling goes by them).
    ext_list_rect: Option<(f32, f32, f32, f32)>,
    /// Where extensions' webviews go this frame (webview id, area), and
    /// the area of the extension tree on screen (wheel scrolling).
    pub ext_webview_rects: Vec<(u32, (f32, f32, f32, f32))>,
    pub ext_tree_rect: Option<(f32, f32, f32, f32)>,
    ext_readme_rect: Option<(f32, f32, f32, f32)>,
    ext_readme: ext_view::ReadmeCache,
    ext_readme_max: usize,
    /// File icon theme from an extension, when one is chosen.
    file_icons: Option<ext_view::FileIcons>,
    /// TextMate grammars from extensions (languages without a built-in
    /// tree-sitter grammar), and the bookkeeping for tokenizing in slices.
    grammars: Option<crate::ext::textmate::Highlighter>,
    grammar_generation: u64,
    grammar_pending: bool,
    grammar_waker: Option<std::sync::Arc<dyn Fn() + Send + Sync>>,
    /// Image tabs drawn this frame, `(file index, editor group)`: their
    /// zoom controls go into the breadcrumb strip a layer later.
    image_bars: Vec<(usize, usize)>,
    /// Folded-region `⋯` markers drawn this frame: `(x, y, w, h, header, last)`.
    fold_pills: Vec<(f32, f32, f32, f32, u32, u32)>,
    /// Expanded hunks on screen in the focused editor: `(first screen row
    /// from the viewport top, rows)` (`hunk_view.rs`).
    inline_rows: Vec<(u32, u32)>,
    /// The debugger's value popup for an unfocused pane: under its word,
    /// placed while that pane is drawn (`debug_view.rs`).
    dbg_hover_anchor: Option<(f32, f32)>,
    /// What `lsp_view.rs` drew this frame (hover box, inline problems).
    lsp: lsp_view::LspDrawn,
    /// Time the last frame spent blocked acquiring a swapchain image (vsync
    /// back-pressure) — excluded from `IDE2_PERF` CPU timings.
    pub last_acquire_us: u32,
    /// Active color theme (from `Settings::theme`).
    pub theme: Theme,
    /// Whether to draw the minimap (from `Settings::minimap`).
    pub minimap_enabled: bool,
    /// Indent width shown in the status bar (from `Settings::tab_width`).
    pub tab_width: u32,
    /// Sidebar panel width remembered while the sidebar is hidden (Cmd+B).
    hidden_sidebar_w: Option<f32>,
    /// Path to dump the next frame to (`IDE2_SCREENSHOT`).
    pending_screenshot: Option<std::path::PathBuf>,
    /// Click zones registered by overlays during the last `render`, in draw
    /// order. Recording them as they are drawn is what keeps hit-testing and
    /// rendering from drifting apart as overlay layouts change.
    overlay_zones: Vec<OverlayZone>,
    /// Per-size ASCII advance tables for the UI font (`ui_advances`).
    ui_adv: Vec<(u32, Box<[f32; 128]>)>,
    /// Draw inlay hints (from `Settings::inlay_hints`).
    pub inlay_hints: bool,
    /// Zen mode / centred layout (`zen_view.rs`).
    pub zen: crate::zen::ZenView,
    /// Jump labels on screen (`jump_view.rs`), and the file each pane
    /// shows / the focused pane while they are.
    pub jump: Option<crate::jump::JumpView>,
    jump_panes: (Vec<usize>, usize),
    /// Workspace errors / warnings for the status bar (the Problems tab's
    /// totals); `None`: the active file's.
    pub problem_totals: Option<(u32, u32)>,
    /// Terminal grid drawn last frame: `(x, y, cell_w, cell_h, rows, cols)`.
    terminal_grid: Option<(f32, f32, f32, f32, u16, u16)>,
    /// Pixels the editor is scrolled past `viewport.top_line`, in
    /// `[0, line height)`: trackpad scrolling moves by pixels, not lines.
    pub scroll_sub_px: f32,
    /// Where the focused caret was drawn this frame `(x, y, h)`: the input
    /// method's candidate window and the preedit text go there.
    pub ime_caret: Option<(f32, f32, f32)>,
    /// The editor's primary caret; used when no field has focus.
    ime_editor_caret: Option<(f32, f32, f32)>,
    /// Device pixels per logical pixel (2 on Retina). Layout, hit-testing
    /// and every coordinate the app sees are logical; only the surface and
    /// glyph rasterization are in device pixels.
    pub scale: f32,
    /// The Code Canvas's layers this frame `(frame, first, last, rect)`:
    /// they are scissored to its rect.
    canvas_clip: Option<(u64, usize, usize, crate::canvas_layout::Rect)>,
    /// The Code Canvas is up (its activity-bar button shows it).
    pub canvas_active: bool,
    /// The ⌃Tab switcher or Open Recent, while up (`tabs_view.rs`).
    pub tab_popup: Option<crate::tabs::Popup>,
    /// The Keyboard Shortcuts editor while open (`keymap_view.rs`).
    pub keymap_editor: Option<crate::keymap_editor::KeymapEditorView>,
    /// Where the Welcome page or the open sheet drew what (`onboarding.rs`).
    pub onb_out: crate::onboarding::OnbOut,
    /// No folder is open in this window (from `ViewExtras`).
    no_folder: bool,
    /// The Claude panel's find matches and status-bar summary (`threads_view.rs`).
    pub threads_draw: crate::threads::DrawOut,
    /// Per file index: its tab title's colour (worst problem, else git
    /// state), for this frame (`tabs_view.rs`).
    tab_tints: Vec<Option<[f32; 4]>>,
    /// Diff tabs: what to draw, where it went (`diff_tab_view.rs`).
    pub diff_ui: crate::diff_tab::DiffUi,
    /// Unfocused panes' last drawings, queued again while unchanged
    /// (`pane_cache.rs`).
    pane_cache: pane_cache::PaneCache,
    /// The settings page this frame: `(rows shown, last first row)` for
    /// its keys and wheel, and its footer's top (toasts keep above it).
    pub settings_list: (usize, usize),
    settings_footer: Option<f32>,
}

/// Per-line syntax spans for one buffer, keyed by (uri, version) so we only
/// re-parse when the text actually changes.
/// Highlight spans for a window of document lines `[start, start+len)`.
struct HighlightCache {
    uri: String,
    version: u64,
    /// `SyntaxHighlighter::generation` the spans came from: a background
    /// parse landing changes the colours without a new document version.
    generation: u64,
    start: usize,
    lines: Vec<Vec<HlSpan>>,
    /// The document's line count at `version`.
    total: usize,
    /// The frame it was made in: within that frame it is reused even if a
    /// background parse lands meanwhile (the next frame takes that up).
    frame: u64,
    /// Only the lines on screen were highlighted again after an edit: the
    /// others kept older colours and are redone by the next frame.
    stale: bool,
    /// `SyntaxHighlighter::text_gen` it was made at: the same text under
    /// another view's version has the same colours.
    text_gen: u64,
    /// Frame it was last picked for a view (`hl_pick_window`).
    used: u64,
}

impl HighlightCache {
    fn covers(&self, r: &std::ops::Range<usize>) -> bool {
        // Rows past the end of the document need no colours (a file shorter
        // than the window was highlighted again every frame).
        r.start >= self.start && r.end.min(self.total) <= self.start + self.lines.len()
    }
    fn line(&self, i: usize) -> &[HlSpan] {
        i.checked_sub(self.start)
            .and_then(|k| self.lines.get(k))
            .map(|v| v.as_slice())
            .unwrap_or(&[])
    }
}

/// `HighlightCache::generation` values from here up mark spans made by an
/// extension grammar (tree-sitter generations count up from zero).
const GRAMMAR_GENERATION_BASE: u64 = 1 << 62;

/// Extra lines highlighted above/below the requested window so small scrolls
/// reuse the cache.
const HL_PAD_LINES: usize = 80;

/// Lines longer than this (bytes) are drawn clipped to what is on screen
/// (`draw_long_line_range`).
const LONG_LINE_BYTES: usize = 512;

impl Renderer {
    /// Apply a (possibly updated) `Settings` to the renderer. Currently
    /// affects `font_size` only — future settings (line-height, tab width,
    /// theme) would slot in here too.
    /// Show `theme` now without touching the settings (the theme picker's
    /// preview; `apply_settings` puts the saved one back).
    pub fn set_theme(&mut self, theme: Theme) {
        self.theme = theme;
        self.pane_cache.clear();
    }

    pub fn apply_settings(&mut self, s: &Settings) {
        self.pane_cache.clear();
        self.minimap_enabled = s.minimap;
        self.tab_width = s.tab_width.max(1);
        self.font_size = s.font_size.clamp(8.0, 32.0);
        // Never tighter than the glyphs need.
        set_line_height(s.line_height.clamp((self.font_size * 1.15).ceil(), 64.0).round());
        self.theme = Theme::from_name(&s.theme);
        self.text.set_families(&s.editor_font_family, &s.ui_font_family);
        self.text.set_smoothing(s.font_smoothing);
        self.inlay_hints = s.inlay_hints;
        text_view::apply(s);
        self.ui_adv.clear();
    }

    /// Show/hide the sidebar panel (the activity bar stays).
    pub fn set_sidebar_visible(&mut self, visible: bool) {
        if visible {
            if let Some(w) = self.hidden_sidebar_w.take() {
                self.sidebar_w = w;
            }
        } else {
            if self.hidden_sidebar_w.is_none() {
                self.hidden_sidebar_w = Some(self.sidebar_w);
            }
            self.sidebar_w = self.hidden_sidebar_width();
        }
    }

    /// Compute the editor scrollbar geometry, or `None` when the buffer fits
    /// on screen (no scrollbar shown). The track spans the full editor height;
    /// when the terminal panel is open it simply overdraws the lower part.
    /// (left, right) of the whole editor area: right of the sidebar, left
    /// of the chat / browser column.
    pub fn editor_span(&self) -> (f32, f32) {
        let right = if self.right_chat_on || self.right_browser_on { self.chat_panel_w } else { 0.0 };
        self.zen_center(self.sidebar_w, (self.lw() - right).max(self.sidebar_w + 1.0))
    }

    /// The whole editor area the panes share: right of the sidebar, left
    /// of the right-hand column, from the top of the tab strips down to the
    /// status bar or the bottom panel.
    pub fn editor_area(&self) -> crate::panes::Rect {
        let (x0, x1) = self.editor_span();
        (x0, TAB_TOP_Y, x1, (self.lh() - STATUS_BAR_H - self.bottom_inset).max(TAB_TOP_Y + 1.0))
    }

    /// Editor group `i`'s pane (its tab strip at the top), as the tree
    /// lays it out; a maximised pane gets the whole area, the others none.
    pub fn pane_rect(&self, i: usize) -> crate::panes::Rect {
        let area = self.editor_area();
        match self.pane_zoom {
            Some(z) if z == i => area,
            Some(_) => (area.0, area.1, area.0, area.1),
            None => self.pane_tree.rect_of(i, area).unwrap_or(area),
        }
    }

    /// Whether group `i` is on screen (not hidden behind a maximised one).
    pub fn pane_visible(&self, i: usize) -> bool {
        i < self.group_count && self.pane_zoom.is_none_or(|z| z == i)
    }

    /// (left, right) of editor group `i`.
    pub fn group_rect(&self, i: usize) -> (f32, f32) {
        let r = self.pane_rect(i);
        (r.0, r.2)
    }

    /// The pane being drawn, or (outside drawing) the focused one.
    pub fn ed_rect(&self) -> crate::panes::Rect {
        self.ed_override.unwrap_or_else(|| {
            // Right of the blame column, as drawn (`diff_tab_view.rs`).
            let r = self.pane_rect(self.focused_group);
            (r.0 + self.diff_ui.blame_shift, r.1, r.2, r.3)
        })
    }

    /// The gutter's width in the pane being drawn, or (outside drawing)
    /// the focused one's: `GUTTER_W` for up to 999 lines, a digit wider for
    /// each digit more, so the numbers keep clear of the marks left of them.
    pub fn gutter_w(&self) -> f32 {
        if self.ed_override.is_some() {
            self.gutter_cur
        } else {
            self.gutter_of(self.focused_group)
        }
    }

    /// Pane `g`'s gutter width as drawn last.
    pub fn gutter_of(&self, g: usize) -> f32 {
        self.pane_gutters.get(g).copied().unwrap_or(GUTTER_W)
    }

    /// The gutter for a file of `lines` lines, digits `char_w` wide.
    fn gutter_for(lines: usize, char_w: f32) -> f32 {
        let digits = lines.max(1).ilog10() as usize + 1;
        (GUTTER_W + digits.saturating_sub(3) as f32 * char_w).round()
    }

    /// The group being drawn, or (outside drawing) the focused one: every
    /// editor geometry helper goes through this.
    pub fn ed(&self) -> (f32, f32) {
        let r = self.ed_rect();
        (r.0, r.2)
    }

    /// Top of that pane's tab strip.
    pub fn ed_tab_y(&self) -> f32 {
        self.ed_rect().1
    }

    /// Top of that pane's text area (below its tabs and breadcrumbs): what
    /// `EDITOR_TOP` is for a pane at the top of the window.
    pub fn ed_top(&self) -> f32 {
        self.ed_rect().1 + TAB_H + BREADCRUMB_H
    }

    /// The split tree and the maximised pane (`panes.rs`).
    pub fn set_pane_tree(&mut self, tree: &crate::panes::Node, zoom: Option<usize>) {
        if *tree != self.pane_tree {
            self.pane_tree = tree.clone();
        }
        self.group_count = self.pane_tree.count();
        self.pane_zoom = zoom.filter(|&z| z < self.group_count);
        self.focused_group = self.focused_group.min(self.group_count - 1);
    }

    /// Which group has the keyboard (its pane is what `ed()` means).
    pub fn set_focused_group(&mut self, g: usize) {
        self.focused_group = g.min(self.group_count.max(1) - 1);
    }

    /// The pane under window point `(x, y)`.
    pub fn pane_at(&self, x: f32, y: f32) -> Option<usize> {
        (0..self.group_count).filter(|&i| self.pane_visible(i)).find(|&i| {
            let r = self.pane_rect(i);
            x >= r.0 && x < r.2 && y >= r.1 && y < r.3
        })
    }

    /// Every divider between panes, for drawing and `dump` (none while one
    /// is maximised).
    pub fn pane_dividers(&self) -> Vec<crate::panes::Divider> {
        if self.pane_zoom.is_some() || self.group_count < 2 {
            return Vec::new();
        }
        self.pane_tree.dividers(self.editor_area())
    }

    /// The divider under `(x, y)` (to drag).
    pub fn pane_divider_at(&self, x: f32, y: f32) -> Option<crate::panes::Divider> {
        self.pane_dividers().into_iter().find(|d| match d.axis {
            crate::panes::Axis::Row => (x - d.pos).abs() < SPLITTER_HIT_W && y >= d.span.0 && y < d.span.1,
            crate::panes::Axis::Col => (y - d.pos).abs() < SPLITTER_HIT_W * 0.75 && x >= d.span.0 && x < d.span.1,
        })
    }

    /// Geometry of the minimap, or `None` when it is disabled or there isn't
    /// room for it. It sits just left of the scrollbar and spans the same
    /// vertical track, which is why it can share the scrollbar's y-to-line
    /// mapping.
    pub fn minimap_layout(&self, chat_visible: bool) -> Option<MinimapLayout> {
        if !self.minimap_enabled {
            return None;
        }
        let _ = chat_visible;
        let h = self.lh();
        let (ex0, ex1) = self.ed();
        let editor_w = ex1 - ex0 - self.gutter_w();
        if editor_w < MINIMAP_MIN_EDITOR_W {
            return None;
        }
        let top = self.ed_top();
        let panel_h = (self.editor_bottom(h) - top).max(0.0);
        if panel_h <= line_height() {
            return None;
        }
        Some(MinimapLayout {
            x: ex1 - SCROLLBAR_W - MINIMAP_W,
            top,
            w: MINIMAP_W,
            h: panel_h,
        })
    }

    /// True if `(x, y)` lands on the minimap strip.
    pub fn hit_minimap(&self, x: f32, y: f32, chat_visible: bool) -> bool {
        match self.minimap_layout(chat_visible) {
            Some(l) => x >= l.x && x < l.x + l.w && y >= l.top && y < l.top + l.h,
            None => false,
        }
    }

    fn scrollbar_layout(&self, line_count: u32, chat_visible: bool) -> Option<ScrollbarLayout> {
        let _ = chat_visible;
        let h = self.lh();
        let top = self.ed_top();
        let track_h = (self.editor_bottom(h) - top).max(0.0);
        if track_h <= line_height() {
            return None;
        }
        let rows = (track_h / line_height()).floor().max(1.0);
        let total = line_count.max(1) as f32;
        if total <= rows {
            return None;
        }
        let x = self.ed().1 - SCROLLBAR_W;
        // The document can scroll until its last line is at the top (VS
        // Code's scroll-beyond-last-line), so the virtual height is
        // `total + rows - 1`.
        let virt = total + rows - 1.0;
        let thumb_h = (track_h * (rows / virt)).clamp(SCROLLBAR_MIN_THUMB, track_h);
        let max_top = (total - 1.0).max(1.0);
        Some(ScrollbarLayout {
            x,
            top,
            width: SCROLLBAR_W,
            track_h,
            thumb_h,
            max_top,
        })
    }

    /// Rects of the three Explorer-header action buttons, left→right:
    /// New File, New Folder, Collapse All.
    fn header_button_rects(&self) -> [(f32, f32, f32, f32); 3] {
        let y = SIDEBAR_TOP + (TREE_HEADER_H - HEADER_BTN) * 0.5;
        let start = self.sidebar_w - 6.0 - 3.0 * HEADER_BTN;
        [
            (start, y, HEADER_BTN, HEADER_BTN),
            (start + HEADER_BTN, y, HEADER_BTN, HEADER_BTN),
            (start + 2.0 * HEADER_BTN, y, HEADER_BTN, HEADER_BTN),
        ]
    }

    /// True if `(x, y)` is within the scrollbar track for the current layout.
    pub fn hit_scrollbar(&self, x: f32, y: f32, line_count: u32, chat_visible: bool) -> bool {
        match self.scrollbar_layout(line_count, chat_visible) {
            Some(l) => {
                x >= l.x && x < l.x + l.width && y >= l.top && y < l.top + l.track_h
            }
            None => false,
        }
    }

    /// Map a mouse `y` to a target `top_line` (centers the thumb on the
    /// cursor). Returns `None` if there is no scrollbar.
    pub fn scrollbar_y_to_top_line(
        &self,
        y: f32,
        line_count: u32,
        chat_visible: bool,
    ) -> Option<u32> {
        let l = self.scrollbar_layout(line_count, chat_visible)?;
        let travel = (l.track_h - l.thumb_h).max(1.0);
        let thumb_y = (y - l.thumb_h * 0.5 - l.top).clamp(0.0, travel);
        let frac = thumb_y / travel;
        Some((frac * l.max_top).round() as u32)
    }

    /// Make `hl_cache` cover document lines `need` of the active buffer at
    /// its current version. The parse tree is updated incrementally and only
    /// the window (plus padding) is queried, so this is cheap per keystroke
    /// regardless of file size.
    fn ensure_highlight(&mut self, active: &OpenFile, need: std::ops::Range<usize>) {
        // Each pane's document has its own highlighter (`pane_view.rs`).
        self.focus_highlighter(&active.uri);
        let edit_window = self.hl_edit_window.take();
        let Some(lang) = Lang::from_path(&active.path) else {
            self.syntax.clear();
            // Not a built-in language: a grammar from an extension may
            // know it.
            self.ensure_grammar_highlight(active, need);
            return;
        };
        let version = active.editor.buffer.version();
        self.syntax.poll_background();
        self.hl_pick_window(&active.uri, &need);
        if let Some(c) = &self.hl_cache {
            let current = c.frame == self.frame || (c.generation == self.syntax.generation() && !c.stale);
            if c.uri == active.uri && c.version == version && c.covers(&need) && current {
                return;
            }
        }
        let t0 = std::time::Instant::now();
        if !self.syntax.sync_rope(&active.uri, lang, version, || active.editor.buffer.rope().clone()) {
            self.hl_cache = None;
            return;
        }
        // A second view of the file (another pane): the same text under its
        // own buffer version, so the colours made for the other view hold.
        let (generation, text_gen) = (self.syntax.generation(), self.syntax.text_gen());
        if let Some(c) = self.hl_cache.as_mut().filter(|c| c.uri == active.uri && c.version != version && c.text_gen == text_gen && !c.stale && c.generation == generation && c.covers(&need)) {
            c.version = version;
            c.frame = self.frame;
            return;
        }
        let t1 = t0.elapsed();
        let total = active.editor.buffer.line_count();
        // Typing: highlight again only what is on screen; the minimap's
        // and the scroll padding's lines keep their colours for now. (Not
        // when the text is the one the cache was made for: another view's
        // version of it, with colours left stale by an earlier edit —
        // patching the window again would keep them stale for good.)
        let edited = self.hl_cache.as_ref().is_none_or(|c| c.text_gen != text_gen);
        if let Some(window) = edit_window.filter(|_| edited) {
            if self.highlight_edit(active, version, total, window, &need) {
                if t0.elapsed() > std::time::Duration::from_millis(16) {
                    tracing::warn!("slow highlight (edit): sync {:.1} ms, highlight {:.1} ms", t1.as_secs_f64() * 1e3, (t0.elapsed() - t1).as_secs_f64() * 1e3);
                }
                return;
            }
        }
        // A stretched tree (see `tree_unreliable`): the colours shown stay
        // (lines they don't cover show plain) until the parse lands, whose
        // waker asks for the frame that redoes them. Querying it instead
        // took 50-75 ms (undo of a 10,000-line paste).
        if self.syntax.tree_unreliable() {
            if let Some(c) = self.hl_cache.as_mut().filter(|c| c.uri == active.uri) {
                c.frame = self.frame;
                c.stale = true;
                return;
            }
        }
        let start = need.start.saturating_sub(HL_PAD_LINES);
        let end = (need.end + HL_PAD_LINES).min(total.max(need.end));
        let lines = self.syntax.highlight_range(start..end);
        if t0.elapsed() > std::time::Duration::from_millis(16) {
            tracing::warn!("slow highlight: sync {:.1} ms, highlight {:.1} ms (lines {start}..{end})", t1.as_secs_f64() * 1e3, (t0.elapsed() - t1).as_secs_f64() * 1e3);
        }
        self.hl_cache = Some(HighlightCache {
            uri: active.uri.clone(),
            version,
            generation: self.syntax.generation(),
            start,
            lines,
            total,
            frame: self.frame,
            stale: false,
            text_gen: self.syntax.text_gen(),
            used: self.frame,
        });
    }

    /// Make `hl_cache` the window of document `uri` that covers `need`
    /// when one is kept (another pane shows the file at another place);
    /// a window that does not cover it is kept for its own view.
    fn hl_pick_window(&mut self, uri: &str, need: &std::ops::Range<usize>) {
        const KEEP: usize = 6;
        let frame = self.frame;
        if let Some(c) = self.hl_cache.as_mut().filter(|c| c.uri == uri && c.covers(need)) {
            c.used = frame;
            return;
        }
        let found = self.hl_alt.iter().position(|a| a.uri == uri && a.covers(need));
        if let Some(cur) = self.hl_cache.take() {
            self.hl_alt.push(cur);
        }
        if let Some(i) = found {
            let mut c = self.hl_alt.swap_remove(i);
            c.used = frame;
            self.hl_cache = Some(c);
        }
        while self.hl_alt.len() > KEEP {
            let oldest = self.hl_alt.iter().enumerate().min_by_key(|(_, c)| c.used).map(|(i, _)| i).expect("non-empty");
            self.hl_alt.swap_remove(oldest);
        }
    }

    /// After an edit to the document the cache was made for: highlight the
    /// lines in `window` (on screen) again and keep the cache's other lines,
    /// those below the window moved by the lines added or removed. Their
    /// colours may be off until the next frame without an edit redoes them
    /// all (only the minimap and off-screen padding show them meanwhile).
    /// False when the cache can't be reused that way.
    fn highlight_edit(&mut self, active: &OpenFile, version: u64, total: usize, window: std::ops::Range<usize>, need: &std::ops::Range<usize>) -> bool {
        const EDIT_PAD: usize = 4;
        let generation = self.syntax.generation();
        // (A background parse may have landed since: the window's colours
        // come from the new tree, the kept ones are stale either way.)
        let Some(old) = self.hl_cache.take_if(|c| c.uri == active.uri && c.version != version && !c.lines.is_empty()) else {
            return false;
        };
        let delta = total as isize - old.total as isize;
        let fw = window.start.saturating_sub(EDIT_PAD).min(total)..(window.end + EDIT_PAD).min(total);
        // The old lines, in new line numbers (those below the window moved
        // by `delta`), with the window: they must cover what is asked for,
        // else everything is highlighted again as usual.
        let old_end = ((old.start + old.lines.len()) as isize + delta).max(0) as usize;
        let (start, end) = (old.start.min(fw.start), old_end.max(fw.end).min(total));
        if fw.is_empty() || need.start < start || need.end.min(total) > end {
            self.hl_cache = Some(old);
            return false;
        }
        // Right after an edit of most of the file the tree is only a
        // stretched old one (`tree_unreliable`): the window keeps its old
        // colours too until the new parse lands a few frames later.
        let fresh = if self.syntax.tree_unreliable() { Vec::new() } else { self.syntax.highlight_range(fw.clone()) };
        let keep_window = fresh.is_empty() && self.syntax.tree_unreliable();
        let mut kept: Vec<Option<Vec<HlSpan>>> = old.lines.into_iter().map(Some).collect();
        let mut take_old = |i: isize| -> Vec<HlSpan> { i.checked_sub(old.start as isize).and_then(|k| usize::try_from(k).ok()).and_then(|k| kept.get_mut(k)).and_then(Option::take).unwrap_or_default() };
        let mut fresh = fresh.into_iter();
        let mut lines = Vec::with_capacity(end - start);
        for i in start..end {
            lines.push(if fw.contains(&i) && !keep_window {
                fresh.next().unwrap_or_default()
            } else if i < fw.start {
                take_old(i as isize)
            } else {
                take_old(i as isize - delta)
            });
        }
        self.hl_cache = Some(HighlightCache { uri: active.uri.clone(), version, generation, start, lines, total, frame: self.frame, stale: true, text_gen: self.syntax.text_gen(), used: self.frame });
        true
    }

    /// Highlight `active` with a TextMate grammar from an extension, if one
    /// covers its file type. Tokenizing is done in slices of a few
    /// milliseconds per frame, top to bottom, so opening a long file never
    /// stalls: lines not reached yet are shown plain until they are.
    fn ensure_grammar_highlight(&mut self, active: &OpenFile, need: std::ops::Range<usize>) {
        const BUDGET: std::time::Duration = std::time::Duration::from_millis(6);
        let scope = self.grammars.as_ref().filter(|_| active.is_doc()).and_then(|g| g.scope_for(&active.path)).map(str::to_string);
        let (Some(scope), Some(tm)) = (scope, self.grammars.as_mut()) else {
            self.hl_cache = None;
            return;
        };
        let version = active.editor.buffer.version();
        if let Some(c) = &self.hl_cache {
            if c.uri == active.uri && c.version == version && c.generation == self.grammar_generation && c.covers(&need) && !self.grammar_pending {
                return;
            }
        }
        let buf = &active.editor.buffer;
        let total = buf.line_count();
        let start = need.start.saturating_sub(HL_PAD_LINES);
        let end = (need.end + HL_PAD_LINES).min(total.max(need.end));
        let (lines, complete) = tm.highlight(&active.uri, &scope, version, total, |i| buf.line(i), start..end, BUDGET);
        self.grammar_pending = !complete;
        if !complete {
            // Ask for another frame to carry on.
            if let Some(wake) = &self.grammar_waker {
                wake();
            }
        }
        let total = active.editor.buffer.line_count();
        self.hl_cache = Some(HighlightCache { uri: active.uri.clone(), version, generation: self.grammar_generation, start, lines, total, frame: self.frame, stale: false, text_gen: 0, used: self.frame });
    }

    /// Use these extension languages and grammars for files the built-in
    /// highlighter doesn't know.
    pub fn set_grammars(&mut self, languages: Vec<crate::ext::textmate::LanguageMatch>, sources: Vec<crate::ext::textmate::GrammarSource>) {
        self.grammars = (!languages.is_empty()).then(|| crate::ext::textmate::Highlighter::new(languages, sources));
        // Colours made with the old set are stale.
        self.grammar_generation = self.grammar_generation.wrapping_add(1);
        self.grammar_pending = false;
        if self.hl_cache.as_ref().is_some_and(|c| c.generation >= GRAMMAR_GENERATION_BASE) {
            self.hl_cache = None;
        }
        for (_, c) in &mut self.syntax_pool {
            if c.as_ref().is_some_and(|c| c.generation >= GRAMMAR_GENERATION_BASE) {
                *c = None;
            }
        }
    }

    /// Name of the extension language `path` is in ("Kotlin").
    pub fn grammar_language_name(&self, path: &Path) -> Option<&str> {
        self.grammars.as_ref()?.language_for(path).map(|l| l.name.as_str())
    }

    /// Document lines `[first, last)` the minimap strip shows.
    fn minimap_line_range(l: &MinimapLayout, active: &OpenFile, total: u32) -> (u32, u32) {
        let total = total.max(1);
        let rows_that_fit = (l.h / MINIMAP_ROW_H).floor().max(1.0) as u32;
        let editor_rows = active.editor.viewport.height_rows.max(1);
        let top_line = active.editor.viewport.top_line;
        // When the document fits, the strip starts at the top; otherwise it
        // slides in proportion to the editor's own scroll position, so the
        // two always agree.
        let first = if total <= rows_that_fit {
            0
        } else {
            let max_top = total.saturating_sub(editor_rows).max(1) as f32;
            let frac = (top_line as f32 / max_top).clamp(0.0, 1.0);
            ((total - rows_that_fit) as f32 * frac).round() as u32
        };
        (first, (first + rows_that_fit).min(total))
    }

    /// One editor group's tab strip (`tabs`: its files, in order).
    fn draw_group_tabs(&mut self, files: &[OpenFile], tabs: &[usize], active_idx: usize, group: usize, focused: bool, mouse: Option<(f32, f32)>) {
        let th = self.theme;
        // A hairline runs under the whole strip; the active tab paints over it
        // so it reads as continuous with the editor surface beneath.
        let (sx0, sx1) = self.ed();
        // This pane's strip top (the top panes' strips sit in the title bar).
        let strip_y = self.ed_tab_y();
        self.quads.push_rect(sx0, strip_y, sx1 - sx0, TAB_H, th.bg_title);
        self.quads
            .push_rect(sx0, strip_y + TAB_H - 1.0, sx1 - sx0, 1.0, th.border);
        self.layout_tabs(files, tabs, active_idx, group);
        let prev_clip = self.text.clip_x;
        self.text.clip_x = Some((sx0, sx1));
        for (pos, &i) in tabs.iter().enumerate() {
            let file = &files[i];
            let (x0, x1) = self.tab_x_range(i, files.len());
            if x1 <= sx0 || x0 >= sx1 {
                continue; // scrolled out of view
            }
            let tw = x1 - x0;
            let is_active = i == active_idx;
            let in_tab = mouse.is_some_and(|(mx, my)| {
                my >= strip_y && my < strip_y + TAB_H && mx >= x0 && mx < x1
            });
            // Mirrors the close-button band in `hit_test`.
            let close_x0 = x1 - TAB_X_BTN_W - 4.0;
            let over_close = mouse.is_some_and(|(mx, my)| {
                my >= strip_y && my < strip_y + TAB_H && mx >= close_x0 && mx < x1
            });

            if is_active {
                self.quads.push_rrect(
                    x0,
                    strip_y,
                    tw,
                    TAB_H,
                    quad::top(radius::MD),
                    th.tab_active_bg,
                );
                // Accent cap identifying the focused buffer (dimmed in the
                // group without focus).
                self.quads.push_rrect(
                    x0,
                    strip_y,
                    tw,
                    2.0,
                    quad::top(2.0),
                    if focused { th.tab_active_indicator } else { th.border_strong },
                );
            } else {
                if in_tab {
                    self.quads.push_rrect(
                        x0,
                        strip_y,
                        tw,
                        TAB_H - 1.0,
                        quad::top(radius::MD),
                        th.bg_hover,
                    );
                }
                // Hairline between adjacent inactive tabs, inset so it reads as
                // a separator rather than a border.
                if tabs.get(pos + 1).is_some_and(|&n| n != active_idx) && !in_tab {
                    self.quads.push_rect(
                        x1 - 1.0,
                        strip_y + space::MD,
                        1.0,
                        TAB_H - space::XL,
                        th.border,
                    );
                }
            }

            let name = file
                .path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("untitled");

            // File-type icon, label, then a slot for close / modified state.
            const TAB_ICON: f32 = 14.0;
            let icon_x = x0 + TAB_PAD;
            let cy = strip_y + TAB_H * 0.5;
            // Its own colour on the active tab; dimmed on the others.
            let dim = if is_active { None } else { Some(th.fg_faint) };
            self.draw_file_icon(name, icon_x + TAB_ICON * 0.5, cy, dim);

            let label_x = icon_x + TAB_ICON + space::SM;
            let avail = (close_x0 - space::XS) - label_x;
            let label = self.fit_ui(name, font_size::MD, avail);
            // A preview tab's title is italic (`tabs.rs`).
            let label_kind = if crate::tabs::is_preview(file) { FontKind::UiItalic } else { FontKind::Ui };
            self.text.draw_text_kind(
                &self.queue,
                &label,
                label_x,
                strip_y + 10.0,
                font_size::MD,
                self.tab_title_color(i, is_active),
                label_kind,
            );
            if let Some(hint) = tab_hint(files, i) {
                let lw = self.text.measure_width(&label, font_size::MD, FontKind::Ui);
                let hx = label_x + lw + space::SM;
                let room = (close_x0 - space::XS) - hx;
                if room > 16.0 {
                    let hint = self.fit_ui(&hint, font_size::SM, room);
                    self.text.draw_text_kind(&self.queue, &hint, hx, strip_y + 11.0, font_size::SM, th.fg_faint, FontKind::Ui);
                }
            }

            // One slot, two meanings: a dot while the buffer is dirty, an X
            // once the pointer is over it (or the tab is otherwise engaged).
            let slot_cx = (close_x0 + x1) * 0.5;
            let modified = file.editor.buffer.is_modified();
            if modified && !over_close {
                self.quads.push_circle(slot_cx, cy, 3.5, th.tab_modified);
            } else if file.pinned {
                // Pinned: a pin in the slot; clicking it unpins.
                if over_close {
                    self.quads.push_rrect(slot_cx - 9.0, cy - 9.0, 18.0, 18.0, quad::all(radius::SM), th.bg_active);
                }
                self.draw_icon(tabs_view::PINNED, slot_cx, cy, 13.0, if over_close || is_active { th.fg_muted } else { th.fg_faint });
            } else if in_tab || is_active || modified {
                if over_close {
                    self.quads.push_rrect(
                        slot_cx - 9.0,
                        cy - 9.0,
                        18.0,
                        18.0,
                        quad::all(radius::SM),
                        th.bg_active,
                    );
                }
                self.draw_icon(icons::X, slot_cx,
                    cy,
                    11.0,
                    if over_close { th.fg_text } else { th.fg_faint },
                );
            }
        }

        self.text.clip_x = prev_clip;
        // Claude's proposed change: Accept / Reject at the strip's right end.
        if focused && files.get(active_idx).is_some_and(|f| f.diff.as_ref().is_some_and(|d| d.review.is_some())) {
            let by = strip_y + 6.0;
            let bh = TAB_H - 13.0;
            let mut bx = sx1 - space::SM;
            for (label, allow) in [("Reject", false), ("Accept", true)] {
                let tw = self.text.measure_width(label, font_size::SM, FontKind::UiMedium);
                let bw = tw + space::LG * 2.0;
                bx -= bw;
                let hot = mouse.is_some_and(|(mx, my)| mx >= bx && mx < bx + bw && my >= by && my < by + bh);
                let (bg, fg) = if allow {
                    (if hot { mix(th.accent, th.fg_text, 0.15) } else { th.accent }, th.bg_editor)
                } else {
                    (if hot { th.bg_active } else { th.bg_hover }, th.fg_text)
                };
                self.quads.push_rect(bx - space::SM, strip_y, bw + space::SM * 2.0, TAB_H - 1.0, th.bg_title);
                self.quads.push_rrect(bx, by, bw, bh, quad::all(radius::SM), bg);
                self.text.draw_text_kind(&self.queue, label, bx + space::LG, by + (bh - 14.0) * 0.5, font_size::SM, fg, FontKind::UiMedium);
                self.push_zone(bx, by, bw, bh, OverlayHit::ReviewDecision(allow));
                bx -= space::SM;
            }
        }
        // Markdown: "Open Preview" at the strip's right end (like VS Code's
        // editor action).
        let preview_hit = files.get(active_idx).filter(|f| f.is_doc()).and_then(|f| {
            if crate::markdown::is_markdown(&f.path) {
                Some(OverlayHit::MarkdownPreview)
            } else if crate::imgdecode::is_svg_path(&f.path) && !f.untitled {
                Some(OverlayHit::SvgPreview)
            } else {
                None
            }
        });
        if let (true, Some(preview_hit)) = (focused, preview_hit) {
            let strip_r = sx1;
            let bw = 28.0;
            let bx = strip_r - bw - space::XS;
            let by = strip_y + 1.0;
            let bh = TAB_H - 3.0;
            let hot = mouse.is_some_and(|(mx, my)| mx >= bx && mx < bx + bw && my >= by && my < by + bh);
            // Covers tabs scrolled under it.
            self.quads.push_rect(bx - space::SM, strip_y, bw + space::SM + space::XS, TAB_H - 1.0, th.bg_title);
            if hot {
                self.quads.push_rrect(bx, by + 4.0, bw, bh - 8.0, quad::all(radius::SM), th.bg_hover);
            }
            self.draw_icon(icons::OPEN_PREVIEW, bx + bw * 0.5, by + bh * 0.5, 14.0, if hot { th.fg_text } else { th.fg_muted });
            self.push_zone(bx, by, bw, bh, preview_hit);
        }

    }

    /// Draw one editor line, coloring each tree-sitter span and rendering
    /// un-styled gaps (and the whole line, if `spans` is empty) in `FG_TEXT`.
    /// `hints` are the line's inlay hints: they take up cells of their own,
    /// so the text after each one starts further right.
    fn draw_code_line(&mut self, line: &str, x: f32, y: f32, char_w: f32, spans: &[HlSpan], hints: &[InlayHint]) {
        self.draw_code_line_range(line, x, y, char_w, spans, hints, (0, u32::MAX, true), 0);
    }

    /// `draw_code_line` for one screen row of a (soft-wrapped) line: only
    /// columns `[start, end)` are drawn, with the character at `start`
    /// placed `indent` cells right of `x`.
    #[allow(clippy::too_many_arguments)]
    fn draw_code_line_range(&mut self, line: &str, x: f32, y: f32, char_w: f32, spans: &[HlSpan], hints: &[InlayHint], range: (u32, u32, bool), indent: u32) {
        let size = self.font_size;
        let row_y = y;
        let y = self.code_text_y(y);
        let fg = self.theme.fg_text;
        let palette = self.theme.syntax;
        let whole = range.0 == 0 && range.2;
        // A long line (minified code, a data dump) draws only the cells the
        // text clip shows: shaping and walking 200 KB of it every frame cost
        // 20-130 ms. Without tabs or hints, cell = char index.
        let ascii = line.is_ascii();
        let plain = ascii && !line.contains('\t');
        if line.len() > LONG_LINE_BYTES && hints.is_empty() && plain {
            // (It places the text in the row itself: pass the row's top.)
            self.draw_long_line_range(line, x, row_y, char_w, spans, range, indent);
            return;
        }
        if whole && spans.is_empty() && hints.is_empty() && plain {
            self.text.draw_text(&self.queue, line, x, y, size, fg);
            return;
        }
        let chars: Vec<char> = line.chars().collect();
        let n = chars.len() as u32;
        let (r0, r1) = (range.0.min(n), if range.2 { n } else { range.1.min(n) });
        // The cell each character lands in: tabs jump to the next stop, wide
        // characters take two cells, marks inside a cluster none, and hints
        // push whatever follows them. Beyond ASCII, `lay[i + 1] - lay[i]` is
        // char i's width (an ASCII line needs no table: every char is one
        // cell but tabs).
        let tab = tab_cells();
        let mut lay: Vec<u32> = Vec::new();
        if !ascii {
            ide_editor::cells::layout(line, tab, &mut lay);
        }
        let mut cell_of: Vec<u32> = Vec::with_capacity(chars.len());
        {
            let (mut raw, mut extra, mut hi) = (0u32, 0u32, 0usize);
            for (i, &c) in chars.iter().enumerate() {
                while hi < hints.len() && hints[hi].col as usize <= i {
                    extra += hints[hi].text.chars().count() as u32;
                    hi += 1;
                }
                if ascii {
                    cell_of.push(raw + extra);
                    raw = if c == '\t' { (raw / tab + 1) * tab } else { raw + 1 };
                } else {
                    cell_of.push(lay[i] + extra);
                }
            }
        }
        // Cells the clip lets through: runs outside it are not drawn (a long
        // line with tabs, hints or non-ASCII text).
        let (vis0, vis1) = match self.text.clip_x {
            Some((c0, c1)) if char_w > 0.0 => (((c0 - x) / char_w).floor() - 2.0, ((c1 - x) / char_w).ceil() + 2.0),
            _ => (f32::MIN, f32::MAX),
        };
        // A wrapped row: shift so the row's first character lands `indent`
        // cells right of `x`.
        let x = if whole {
            x
        } else {
            let shift = cell_of.get(r0 as usize).copied().unwrap_or(0);
            x + indent as f32 * char_w - shift as f32 * char_w
        };
        let mut col = 0u32;
        let shift = if whole { 0.0 } else { cell_of.get(r0 as usize).copied().unwrap_or(0) as f32 - indent as f32 };
        let emit = |this: &mut Self, from: u32, to: u32, color: [f32; 4]| {
            // One draw per run of adjacent ASCII cells; a tab or a hint ends
            // a run. Anything else is drawn one cluster at a time, centred
            // in its cells, so the grid (and every caret) stays exact
            // whatever advance the fallback font gives it.
            let (mut a, to) = (from.max(r0) as usize, to.min(r1) as usize);
            while a < to {
                let w = if ascii { 1 } else { lay[a + 1] - lay[a] };
                let cell = cell_of[a] as f32 - shift;
                if chars[a] == '\t' || w == 0 || cell > vis1 {
                    a += 1;
                    continue;
                }
                // The cluster starting here (marks after it add no width).
                let mut b = a + 1;
                while !ascii && b < chars.len() && lay[b + 1] == lay[b] {
                    b += 1;
                }
                if !chars[a].is_ascii() || b > a + 1 {
                    if cell + w as f32 >= vis0 {
                        let g: String = chars[a..b].iter().collect();
                        let gw = this.text.measure_width(&g, size, FontKind::Mono);
                        let gx = x + cell_of[a] as f32 * char_w + (w as f32 * char_w - gw) * 0.5;
                        this.text.draw_text(&this.queue, &g, gx, y, size, color);
                    }
                    a = b;
                    continue;
                }
                // A run ends before a character that starts a cluster (an
                // `e` followed by a combining accent is drawn with it).
                let starts_cluster = |i: usize| !ascii && i + 1 < chars.len() && lay[i + 2] == lay[i + 1];
                while b < to && chars[b] != '\t' && chars[b].is_ascii() && cell_of[b] == cell_of[b - 1] + 1 && !starts_cluster(b) {
                    b += 1;
                }
                // Only the part of the run inside the clip.
                let lo = (vis0 - cell).max(0.0) as usize;
                let hi = ((vis1 - cell).max(0.0) as usize).min(b - a);
                if lo < hi {
                    let text: String = chars[a + lo..a + hi].iter().collect();
                    this.text.draw_text(&this.queue, &text, x + cell_of[a + lo] as f32 * char_w, y, size, color);
                }
                a = b;
            }
        };
        for sp in spans {
            let s = sp.start.min(n);
            let e = sp.end.min(n);
            if s >= e {
                continue;
            }
            let color = palette.get(sp.kind as usize).copied().unwrap_or(fg);
            emit(self, col, s, fg);
            emit(self, s, e, color);
            col = e;
        }
        emit(self, col, n, fg);

        // The hints themselves: dim text on a faint pill, so they read as
        // annotations rather than code.
        if !hints.is_empty() {
            let th = self.theme;
            let color = mix(th.fg_faint, th.fg_muted, 0.4);
            let clip = self.text.clip_x;
            let mut extra = 0usize;
            for h in hints {
                let cells = h.text.chars().count();
                let at = (h.col as usize).min(chars.len());
                // On a wrapped line a hint belongs to the row whose text it
                // follows (one at a wrap point ends the earlier row).
                let mine = (r0 == 0 || at > r0 as usize) && at <= r1 as usize;
                if !mine {
                    extra += cells;
                    continue;
                }
                let hx = x + (visual_col(line, at) + extra) as f32 * char_w;
                // A colour swatch: a small rounded square of the colour,
                // ringed so dark and transparent colours still show.
                if let Some(c) = h.color {
                    let lh = line_height();
                    let sz = (lh - 8.0).min(char_w * 1.5).max(7.0).round();
                    let sx = (hx + 1.0).round();
                    let sy = (row_y + (lh - sz) / 2.0).round();
                    let visible = clip.is_none_or(|(c0, c1)| sx >= c0 && sx + sz <= c1);
                    if visible {
                        let rgba = [c[0] as f32 / 255.0, c[1] as f32 / 255.0, c[2] as f32 / 255.0, (c[3] as f32 / 255.0).max(0.08)];
                        self.quads.push_rrect(sx - 1.0, sy - 1.0, sz + 2.0, sz + 2.0, quad::all(3.0), mix(th.fg_faint, th.fg_muted, 0.3));
                        self.quads.push_rrect(sx, sy, sz, sz, quad::all(2.0), rgba);
                    }
                    extra += cells;
                    continue;
                }
                let lead = h.text.chars().take_while(|c| *c == ' ').count();
                let trail = h.text.chars().rev().take_while(|c| *c == ' ').count();
                let inner = cells.saturating_sub(lead + trail);
                if inner > 0 {
                    let (mut px0, mut px1) = (hx + lead as f32 * char_w - 2.0, hx + (lead + inner) as f32 * char_w + 2.0);
                    if let Some((c0, c1)) = clip {
                        px0 = px0.max(c0);
                        px1 = px1.min(c1);
                    }
                    if px1 > px0 {
                        self.quads.push_rrect(px0, row_y + 2.0, px1 - px0, line_height() - 4.0, quad::all(3.0), th.bg_hover);
                    }
                    self.text.draw_text(&self.queue, &h.text, hx, y, size, color);
                }
                extra += cells;
            }
        }
    }

    /// Bytes of GPU memory the device has allocated for this process
    /// (Metal's `currentAllocatedSize`); `None` on other backends.
    pub fn gpu_allocated_bytes(device: &wgpu::Device) -> Option<u64> {
        #[cfg(target_os = "macos")]
        {
            let hal = unsafe { device.as_hal::<wgpu::hal::api::Metal>() }?;
            let bytes = hal.raw_device().lock().current_allocated_size() as u64;
            Some(bytes)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = device;
            None
        }
    }

    /// `IDE2_GPU_TRACE=1`: one line per start-up stage and per frame drawn
    /// with the GPU memory allocated, and a `FOOTPRINT` line whenever the
    /// process's footprint moves by 3 MB. Shows which frames are drawn while
    /// the app should be idle, and what a frame costs (see `gpu_buf.rs`).
    /// Diagnostic (`cmd gpu:report`): what the renderer holds.
    pub fn mem_report(&self) -> String {
        let (qn, qc, qb) = self.quads.mem_report();
        let (tn, tc, tb, lines) = self.text.mem_report();
        format!(
            "gpu_allocated={:.1}MB quads={qn}/{qc} buf={}KB glyphs={tn}/{tc} buf={}KB shaped_lines={lines} zones={}/{}",
            Self::gpu_allocated_bytes(&self.device).unwrap_or(0) as f64 / 1048576.0,
            qb / 1024,
            tb / 1024,
            self.overlay_zones.len(),
            self.overlay_zones.capacity(),
        )
    }

    fn gpu_trace(device: &wgpu::Device, what: &str) {
        if std::env::var_os("IDE2_GPU_TRACE").is_some() {
            eprintln!("GPU {what}: {:.2} MB", Self::gpu_allocated_bytes(device).unwrap_or(0) as f64 / 1048576.0);
        }
    }

    /// `draw_code_line_range` for a long line without tabs or inlay hints:
    /// only the characters inside the text clip are looked at and drawn,
    /// each run at `x + col * char_w` as the general path places them.
    /// (`y` is the row's top; `range` and `indent` as there.)
    #[allow(clippy::too_many_arguments)]
    fn draw_long_line_range(&mut self, line: &str, x: f32, row_y: f32, char_w: f32, spans: &[HlSpan], range: (u32, u32, bool), indent: u32) {
        let size = self.font_size;
        let y = self.code_text_y(row_y);
        let fg = self.theme.fg_text;
        let palette = self.theme.syntax;
        let ascii = line.is_ascii();
        let n = if ascii { line.len() } else { line.chars().count() } as u32;
        let (r0, r1) = (range.0.min(n), if range.2 { n } else { range.1.min(n) });
        let x = if range.0 == 0 && range.2 { x } else { x + indent as f32 * char_w - r0 as f32 * char_w };
        // The columns the clip lets through (a little slack either side).
        let (v0, v1) = match self.text.clip_x {
            Some((c0, c1)) if char_w > 0.0 => (((c0 - x) / char_w).floor().max(0.0) as u32, ((c1 - x) / char_w).ceil().max(0.0) as u32 + 1),
            _ => (0, u32::MAX),
        };
        let (a, b) = (r0.max(v0), r1.min(v1));
        if a >= b {
            return;
        }
        // Char index → byte offset (ASCII: the same; otherwise walked from
        // the first visible char, so only the visible part is scanned).
        let ba = if ascii { a as usize } else { line.char_indices().nth(a as usize).map(|(i, _)| i).unwrap_or(line.len()) };
        let byte_of = |c: u32| -> usize {
            if ascii {
                c as usize
            } else {
                ba + line[ba..].char_indices().nth((c - a) as usize).map(|(i, _)| i).unwrap_or(line.len() - ba)
            }
        };
        let mut emit = |this: &mut Self, from: u32, to: u32, color: [f32; 4]| {
            let (from, to) = (from.max(a), to.min(b));
            if from < to {
                let text = &line[byte_of(from)..byte_of(to)];
                this.text.draw_text(&this.queue, text, x + from as f32 * char_w, y, size, color);
            }
        };
        let mut col = a;
        for sp in spans {
            let (s, e) = (sp.start.min(n), sp.end.min(n));
            if e <= a || s >= e {
                continue;
            }
            if s >= b {
                break;
            }
            let color = palette.get(sp.kind as usize).copied().unwrap_or(fg);
            if s > col {
                emit(self, col, s, fg);
            }
            emit(self, s.max(col), e, color);
            col = col.max(e);
        }
        if col < b {
            emit(self, col, b, fg);
        }
    }

    pub async fn new(window: Arc<Window>) -> Result<Self> {
        let size = window.inner_size();
        let scale = scale_override().unwrap_or(window.scale_factor() as f32);

        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor::default());
        let surface = instance
            .create_surface(window.clone())
            .context("create wgpu surface")?;

        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::LowPower,
                compatible_surface: Some(&surface),
                force_fallback_adapter: false,
            })
            .await
            .context("no compatible wgpu adapter")?;

        tracing::info!("wgpu adapter: {:?}", adapter.get_info().name);

        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor {
                label: Some("ide2 device"),
                // Lets the per-frame instance buffers be mapped directly
                // instead of going through wgpu's staging copies
                // (`gpu_buf.rs`). Optional: without it they fall back.
                required_features: adapter.features() & wgpu::Features::MAPPABLE_PRIMARY_BUFFERS,
                // Downlevel limits cap textures (and so the window's surface)
                // at 2048 px: a Retina window is bigger than that. Take the
                // GPU's real maximum (16384 on Apple GPUs).
                required_limits: wgpu::Limits::downlevel_defaults().using_resolution(adapter.limits()),
                memory_hints: wgpu::MemoryHints::Performance,
                trace: wgpu::Trace::Off,
            })
            .await
            .context("request wgpu device")?;
        // wgpu's default reaction to a validation error is to panic, which in
        // a release build aborts the app. Log it and keep running instead.
        device.on_uncaptured_error(Box::new(|e: wgpu::Error| {
            tracing::error!("GPU error: {e}");
        }));
        let max_dim = device.limits().max_texture_dimension_2d.max(1);

        let caps = surface.get_capabilities(&adapter);
        // A plain (non-sRGB) target: shaders write sRGB-encoded colours
        // as-is and blending happens in gamma space, which is what the theme
        // colours and the platform's glyph coverage are designed for.
        let format = caps
            .formats
            .iter()
            .copied()
            .find(|f| matches!(f, wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Rgba8Unorm))
            .unwrap_or_else(|| caps.formats[0].remove_srgb_suffix());

        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width: size.width.clamp(1, max_dim),
            height: size.height.clamp(1, max_dim),
            present_mode: wgpu::PresentMode::AutoVsync,
            alpha_mode: caps.alpha_modes[0],
            view_formats: vec![],
            // One frame of latency: keystrokes reach the screen a frame
            // sooner, and the swapchain holds two drawables instead of three.
            desired_maximum_frame_latency: 1,
        };
        Self::gpu_trace(&device, "device");
        if std::env::var_os("IDE2_GPU_TRACE").is_some() {
            std::thread::spawn(|| {
                let t0 = std::time::Instant::now();
                let pid = crate::resources::procinfo::own_pid();
                let mut last = 0i64;
                loop {
                    let fp = crate::resources::procinfo::usage(pid).map_or(0, |u| u.footprint as i64);
                    if (fp - last).abs() > 3 * 1048576 {
                        eprintln!("FOOTPRINT {:.1} MB ({:+.1}) at {} ms", fp as f64 / 1048576.0, (fp - last) as f64 / 1048576.0, t0.elapsed().as_millis());
                        last = fp;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
            });
        }
        surface.configure(&device, &config);
        Self::gpu_trace(&device, "surface");

        let quads = SolidQuadPipeline::new(&device, format);
        Self::gpu_trace(&device, "quads");
        let image = ImagePipeline::new(&device, format);
        Self::gpu_trace(&device, "image");
        let mut text = TextRenderer::new(&device, &queue, format);
        Self::gpu_trace(&device, "text");
        text.set_scale(scale);

        Ok(Self {
            surface,
            device,
            queue,
            config,
            quads,
            image,
            text,
            frame: 0,
            gpu_tracing: std::env::var_os("IDE2_GPU_TRACE").is_some(),
            font_size: DEFAULT_FONT_SIZE,
            sidebar_w: DEFAULT_SIDEBAR_W,
            terminal_panel_h: DEFAULT_TERMINAL_PANEL_H,
            bottom_tab_tip: None,
            tl: Default::default(),
            bottom_inset: 0.0,
            chat_panel_w: DEFAULT_CHAT_PANEL_W,
            right_chat_w: DEFAULT_CHAT_PANEL_W,
            right_browser_w: DEFAULT_BROWSER_PANEL_W,
            right_chat_on: false,
            right_browser_on: false,
            cur_chat_w: DEFAULT_CHAT_PANEL_W,
            cur_browser_w: 0.0,
            syntax: SyntaxHighlighter::new(),
            hl_cache: None,
            hl_alt: Vec::new(),
            gutter_cur: GUTTER_W,
            pane_gutters: Vec::new(),
            hl_edit_window: None,
            syntax_pool: Vec::new(),
            last_acquire_us: 0,
            fold_pills: Vec::new(),
            inline_rows: Vec::new(),
            dbg_hover_anchor: None,
            lsp: Default::default(),
            browser_page: None,
            browser_span: None,
            browser_strip: None,
            browser_tabs_end: 0.0,
            late_tip: None,
            browser_rows_rect: None,
            browser_rows: (0, 0),
            floating: Vec::new(),
            ext_icon_sizes: Default::default(),
            ext_webview_rects: Vec::new(),
            ext_tree_rect: None,
            ext_list_rect: None,
            ext_readme_rect: None,
            ext_readme: None,
            ext_readme_max: 0,
            file_icons: None,
            grammars: None,
            grammar_generation: GRAMMAR_GENERATION_BASE,
            grammar_pending: false,
            grammar_waker: None,
            image_bars: Vec::new(),
            tab_layout: Vec::new(),
            tab_scroll: Vec::new(),
            tab_last: Vec::new(),
            group_count: 1,
            focused_group: 0,
            native_menus: false,
            pane_tree: crate::panes::Node::Leaf(0),
            pane_zoom: None,
            ed_override: None,
            pane_clips: Vec::new(),
            pane_cache: Default::default(),
            settings_list: (1, 0),
            settings_footer: None,
            tab_ys: Vec::new(),
            theme: Theme::dark(),
            minimap_enabled: true,
            tab_width: 4,
            hidden_sidebar_w: None,
            pending_screenshot: None,
            overlay_zones: Vec::new(),
            ui_adv: Vec::new(),
            inlay_hints: true,
            zen: Default::default(),
            jump: None,
            jump_panes: (Vec::new(), 0),
            problem_totals: None,
            terminal_grid: None,
            scroll_sub_px: 0.0,
            ime_caret: None,
            ime_editor_caret: None,
            scale,
            canvas_clip: None,
            canvas_active: false,
            tab_popup: None,
            keymap_editor: None,
            onb_out: Default::default(),
            no_folder: false,
            threads_draw: Default::default(),
            tab_tints: Vec::new(),
            diff_ui: Default::default(),
        })
    }

    /// Adjust panel widths within their clamps. Called from drag handlers.
    pub fn set_sidebar_w(&mut self, w: f32) {
        self.sidebar_w = w.clamp(SIDEBAR_W_MIN, SIDEBAR_W_MAX);
        self.fit_panels();
    }
    pub fn set_terminal_h(&mut self, h: f32) {
        self.terminal_panel_h = h.clamp(TERMINAL_H_MIN, TERMINAL_H_MAX);
        self.fit_panels();
    }
    /// Resize the right-hand column to `w` (its splitter was dragged). With
    /// both panels open the browser, on the splitter's side, takes the
    /// change.
    pub fn set_chat_w(&mut self, w: f32) {
        if self.right_chat_on && self.right_browser_on {
            self.right_browser_w = (w - self.cur_chat_w).clamp(BROWSER_W_MIN, BROWSER_W_MAX);
        } else if self.right_browser_on {
            self.right_browser_w = w.clamp(BROWSER_W_MIN, BROWSER_W_MAX);
        } else {
            self.right_chat_w = w.clamp(CHAT_W_MIN, CHAT_W_MAX);
        }
        self.fit_panels();
    }

    /// Say which of the right-hand panels are open; the column is laid out
    /// to hold them.
    pub fn set_right_layout(&mut self, chat: bool, browser: bool) {
        if (chat, browser) != (self.right_chat_on, self.right_browser_on) {
            self.right_chat_on = chat;
            self.right_browser_on = browser;
            self.fit_panels();
        }
    }

    /// Width of the chat panel itself (the column may also hold the browser).
    pub fn chat_own_w(&self) -> f32 {
        self.cur_chat_w
    }

    /// Fit the right-hand column into the window: the browser gives way
    /// before the chat does.
    fn layout_right(&mut self) {
        let w = self.lw();
        let room = (w - self.sidebar_w - MIN_EDITOR_W).max(CHAT_W_MIN);
        match (self.right_chat_on, self.right_browser_on) {
            (true, true) => {
                self.cur_chat_w = self.right_chat_w.min(room - BROWSER_W_MIN).max(CHAT_W_MIN);
                self.cur_browser_w = self.right_browser_w.min(room - self.cur_chat_w).max(BROWSER_W_MIN);
            }
            (false, true) => {
                self.cur_chat_w = 0.0;
                self.cur_browser_w = self.right_browser_w.min(room);
            }
            _ => {
                self.cur_chat_w = self.right_chat_w.min(room);
                self.cur_browser_w = 0.0;
            }
        }
        self.chat_panel_w = self.cur_chat_w + self.cur_browser_w;
    }

    /// Keep the panels from squeezing the editor out of a small window: the
    /// side panel, then the sidebar, then the bottom panel give way so the
    /// editor always keeps a usable column and a few rows.
    fn fit_panels(&mut self) {
        const MIN_EDITOR_H: f32 = 120.0;
        let (w, h) = (self.lw(), self.lh());
        self.layout_right();
        if self.sidebar_w > SIDEBAR_W_MIN {
            let max_side = (w - self.chat_panel_w - MIN_EDITOR_W).max(SIDEBAR_W_MIN);
            self.sidebar_w = self.sidebar_w.min(max_side);
        }
        let max_term = (h - EDITOR_TOP - STATUS_BAR_H - MIN_EDITOR_H).max(TERMINAL_H_MIN);
        self.terminal_panel_h = self.terminal_panel_h.min(max_term);
    }

    pub fn resize(&mut self, width: u32, height: u32, editor: &mut Editor) {
        if width == 0 || height == 0 {
            return;
        }
        // Never ask for a surface larger than the GPU can hold.
        let max_dim = self.device.limits().max_texture_dimension_2d.max(1);
        self.config.width = width.min(max_dim);
        self.config.height = height.min(max_dim);
        self.surface.configure(&self.device, &self.config);
        self.fit_panels();
        // The minimap and scrollbar occupy the editor's right edge, so the
        // text viewport has to be that much narrower.
        let reserve = SCROLLBAR_W
            + if self.minimap_enabled {
                MINIMAP_W
            } else {
                0.0
            };
        let lh = self.lh();
        let ed = self.ed();
        Self::sync_viewport_dims(editor, ed, lh, reserve);
    }

    /// Window size in logical pixels.
    pub fn lw(&self) -> f32 {
        self.config.width as f32 / self.scale
    }
    pub fn lh(&self) -> f32 {
        self.config.height as f32 / self.scale
    }

    /// The window moved to a display with another density (or the user
    /// changed it). A `Resized` with the new device size follows.
    pub fn set_scale(&mut self, scale: f32) {
        if scale_override().is_some() {
            return;
        }
        self.scale = scale.clamp(0.5, 4.0);
        self.text.set_scale(self.scale);
        self.ui_adv.clear();
    }

    fn sync_viewport_dims(
        editor: &mut Editor,
        (x0, x1): (f32, f32),
        h: f32,
        reserve_right: f32,
    ) {
        let editor_h = (h - EDITOR_TOP - 4.0 - STATUS_BAR_H).max(0.0);
        let editor_w =
            (x1 - x0 - GUTTER_W - CONTENT_LEFT_PAD - reserve_right).max(0.0);
        let rows = (editor_h / line_height()).floor().max(0.0) as u32;
        let cols = (editor_w / FALLBACK_CHAR_W).floor().max(0.0) as u32;
        editor.viewport.resize(cols, rows);
    }

    /// Window y where the editor's text area ends (above the status bar and
    /// any open bottom panel).
    /// (The pane being drawn, or the focused one: `pane_rect`.)
    pub fn editor_bottom(&self, h: f32) -> f32 {
        let _ = h;
        self.ed_rect().3
    }

    /// Window y where the whole editor area ends (all panes).
    pub fn editor_area_bottom(&self) -> f32 {
        self.editor_area().3
    }

    /// Rows of text that fit fully in the editor right now.
    pub fn editor_rows(&self) -> u32 {
        let h = self.lh();
        let first_line_y = self.ed_top() + 4.0;
        ((self.editor_bottom(h) - first_line_y) / line_height()).floor().max(1.0) as u32
    }

    /// Columns of text that fit (for horizontal reveal).
    pub fn editor_cols(&mut self) -> u32 {
        let (x0, x1) = self.ed();
        let reserve = SCROLLBAR_W + if self.minimap_enabled { MINIMAP_W } else { 0.0 };
        let cw = self.text.monospace_char_width(self.font_size).max(1.0);
        ((x1 - x0 - self.gutter_w() - CONTENT_LEFT_PAD - reserve) / cw).floor().max(1.0) as u32
    }

    /// Columns of text that fit before the minimap/scrollbar: the soft-wrap
    /// width (one cell of slack so a caret at the end stays visible).
    pub fn wrap_cols(&mut self, right_open: bool) -> u32 {
        let cw = self.text.monospace_char_width(self.font_size).max(1.0);
        let (ex0, ex1) = self.ed();
        let right = self.minimap_layout(right_open).map(|l| l.x).unwrap_or(ex1 - SCROLLBAR_W);
        let left = ex0 + self.gutter_w() + CONTENT_LEFT_PAD;
        (((right - left) / cw).floor() as i32 - 1).max(20) as u32
    }

    /// Open/close the bottom panel's claim on editor height.
    pub fn set_bottom_panel_open(&mut self, open: bool) {
        self.bottom_inset = if open { self.terminal_panel_h } else { 0.0 };
    }

    /// On-screen x range of tab `i` (from this frame's layout).
    fn tab_x_range(&self, i: usize, tab_count: usize) -> (f32, f32) {
        let _ = tab_count;
        if let Some(&(_, a, b)) = self.tab_layout.iter().find(|t| t.0 == i) {
            return (a, b);
        }
        let x0 = self.ed().0 + i as f32 * TAB_MIN_W;
        (x0, x0 + TAB_MIN_W)
    }

    /// Lay the tabs out: each as wide as its name needs (VS Code style,
    /// left-aligned); an overflowing strip scrolls so the active tab is
    /// fully visible (and with the mouse wheel).
    /// `group`/`tabs`: the group being laid out and its tabs (file indices,
    /// in order); its strip spans the group's width.
    fn layout_tabs(&mut self, files: &[OpenFile], tabs: &[usize], active_idx: usize, group: usize) {
        let (strip_x0, strip_x1) = self.ed();
        let strip_y = self.ed_tab_y();
        let avail = (strip_x1 - strip_x0).max(1.0);
        let g = group;
        if self.tab_scroll.len() <= g {
            self.tab_scroll.resize(g + 1, 0.0);
            self.tab_last.resize(g + 1, (usize::MAX, 0));
        }
        let mut widths: Vec<f32> = tabs
            .iter()
            .map(|&i| {
                let f = &files[i];
                let name = f.path.file_name().and_then(|n| n.to_str()).unwrap_or("untitled");
                let mut label = self.text.measure_width(name, font_size::MD, FontKind::Ui);
                if let Some(h) = tab_hint(files, i) {
                    label += space::SM + self.text.measure_width(&h, font_size::SM, FontKind::Ui);
                }
                (TAB_PAD + 14.0 + space::SM + label + space::MD + TAB_X_BTN_W + TAB_PAD * 0.5).clamp(TAB_MIN_W, TAB_MAX_W).round()
            })
            .collect();
        // Tabs keep their natural width (names stay readable); when they
        // overflow, the strip scrolls instead of squeezing every label.
        let widths = std::mem::take(&mut widths);
        let mut x = 0.0;
        let mut ranges: Vec<(f32, f32)> = Vec::with_capacity(widths.len());
        for w in &widths {
            ranges.push((x, x + w));
            x += w;
        }
        let content = x;
        // Keep the active tab in view (when it or the tab set changed).
        let changed = self.tab_last[g] != (active_idx, tabs.len());
        self.tab_last[g] = (active_idx, tabs.len());
        let active_pos = tabs.iter().position(|&i| i == active_idx);
        if let Some(&(a0, a1)) = active_pos.and_then(|p| ranges.get(p)).filter(|_| changed) {
            if a0 < self.tab_scroll[g] {
                self.tab_scroll[g] = a0;
            } else if a1 > self.tab_scroll[g] + avail {
                self.tab_scroll[g] = a1 - avail;
            }
        }
        self.tab_scroll[g] = self.tab_scroll[g].clamp(0.0, (content - avail).max(0.0));
        // Scroll by whole tabs: the strip's left edge always starts at a tab,
        // so no tab is drawn half over the sidebar.
        if self.tab_scroll[g] > 0.0 {
            let sc = self.tab_scroll[g];
            self.tab_scroll[g] = ranges.iter().map(|r| r.0).find(|&st| st >= sc - 0.5).unwrap_or(sc);
        }
        let sc = self.tab_scroll[g];
        self.tab_layout.retain(|t| !tabs.contains(&t.0));
        self.tab_layout.extend(tabs.iter().zip(ranges).map(|(&i, (a, b))| (i, strip_x0 + a - sc, strip_x0 + b - sc)));
        self.tab_ys.retain(|t| !tabs.contains(&t.0));
        self.tab_ys.extend(tabs.iter().map(|&i| (i, strip_y)));
    }

    /// Page area of the browser panel (for the native web view).
    pub fn browser_page_rect(&self) -> Option<(f32, f32, f32, f32)> {
        self.browser_page
    }

    /// Whether a menu drawn this frame covers part of an extension's webview.
    pub fn menus_over_webviews(&self) -> bool {
        self.ext_webview_rects.iter().any(|&(_, (px, py, pw, ph))| self.floating.iter().any(|&(x, y, w, h)| x < px + pw && x + w > px && y < py + ph && y + h > py))
    }

    /// Whether a menu drawn this frame covers part of the browser's page.
    pub fn menus_over_page(&self) -> bool {
        let Some((px, py, pw, ph)) = self.browser_page else { return false };
        self.floating.iter().any(|&(x, y, w, h)| x < px + pw && x + w > px && y < py + ph && y + h > py)
    }

    /// `(top, bottom)` of the browser panel below its toolbar.
    pub fn browser_panel_span(&self) -> Option<(f32, f32)> {
        self.browser_span
    }

    /// Whether `(x, y)` is on the Console / Network strip.
    pub fn in_browser_strip(&self, x: f32, y: f32) -> bool {
        self.browser_strip.is_some_and(|(sx, sy, sw, sh)| x >= sx && x < sx + sw && y >= sy && y < sy + sh)
    }

    /// Whether `(x, y)` is on the strip's scrollable rows.
    pub fn in_browser_strip_rows(&self, x: f32, y: f32) -> bool {
        self.browser_rows_rect.is_some_and(|(sx, sy, sw, sh)| x >= sx && x < sx + sw && y >= sy && y < sy + sh)
    }

    /// `(visible, total)` rows in the strip's current list.
    pub fn browser_strip_rows(&self) -> (usize, usize) {
        self.browser_rows
    }

    /// Folded-region marker under the pointer: the fold's header line.
    pub fn hit_fold_pill(&self, x: f32, y: f32) -> Option<u32> {
        self.fold_pills
            .iter()
            .find(|&&(px, py, pw, ph, _, _)| x >= px && x < px + pw && y >= py && y < py + ph)
            .map(|p| p.4)
    }

    /// Whether gutter x is on the fold-chevron column.
    pub fn is_fold_column(&self, x: f32) -> bool {
        let c = self.ed().0 + self.gutter_w() - 9.0;
        (x - c).abs() <= 8.0
    }

    /// Scroll an overflowing tab strip (mouse wheel over the tabs).
    pub fn scroll_tabs(&mut self, dx: f32) {
        let g = self.focused_group;
        if let Some(s) = self.tab_scroll.get_mut(g) {
            *s = (*s + dx).max(0.0);
        }
    }

    /// Whether window `(x, y)` is on a tab strip.
    pub fn in_tab_strip(&self, x: f32, y: f32) -> bool {
        self.in_any_tab_strip(x, y)
    }

    /// Tab slot under window `(x, y)`, for drag-reordering.
    pub fn tab_index_at(&self, x: f32, y: f32, tab_count: usize) -> Option<usize> {
        if tab_count == 0 || x < self.sidebar_w {
            return None;
        }
        self.tab_hit(x, y).map(|t| t.0).or_else(|| {
            // Past the last tab of the strip under the pointer: its last tab.
            let g = self.pane_at(x, y)?;
            let r = self.pane_rect(g);
            if y >= r.1 + TAB_H {
                return None;
            }
            self.tab_layout.iter().filter(|t| t.1 >= r.0 - 1.0 && t.2 <= r.2 + 1.0 && (self.tab_strip_y(t.0) - r.1).abs() < 0.5).max_by(|p, q| p.1.total_cmp(&q.1)).map(|t| t.0)
        })
    }

    /// Current surface width/height in physical pixels.
    pub fn window_dims(&self) -> (f32, f32) {
        (self.lw(), self.lh())
    }

    pub fn pixel_to_buffer_pos(
        &mut self,
        editor: &Editor,
        inlays: &[InlayHint],
        px: f32,
        py: f32,
    ) -> Option<(u32, u32)> {
        let char_w = self.text.monospace_char_width(self.font_size);
        let text_left = self.ed().0 + self.gutter_w() + CONTENT_LEFT_PAD;
        // Where column 0 sits once horizontal scroll is applied.
        let content_x = text_left - editor.viewport.left_column as f32 * char_w;
        let first_line_y = self.ed_top() + 4.0 - self.scroll_sub_px.round();
        if px < text_left - CONTENT_LEFT_PAD || py < self.ed_top() {
            return None;
        }
        let row = ((py - first_line_y) / line_height()).floor().max(0.0) as usize;
        // Rows of an expanded hunk are not text: they map to the line below.
        let row = self.text_row_of(row).unwrap_or_else(|r| r);
        // A click below the last line targets the last line — the whole editor
        // surface is clickable, exactly like VS Code/Zed. Rows map through
        // the fold- and wrap-aware display rows.
        let rows = editor.display_rows(row + 1);
        let r = rows.get(row).or(rows.last()).copied()?;
        let line = r.line;
        // Fractional cells from column 0's left edge.
        let fx = ((px - content_x) / char_w).max(0.0);

        // Map x back to a character column through the same cell layout
        // the text is drawn with (tabs, wide characters, clusters), to the
        // nearer edge of the character under the click and never inside a
        // cluster; a click in the empty space right of the text lands at
        // its end.
        let text = editor.buffer.line(line as usize).unwrap_or_default();
        let trimmed = text.trim_end_matches(['\n', '\r']);
        let mut lay = Vec::new();
        ide_editor::cells::layout(trimmed, editor.tab_size(), &mut lay);
        let n = lay.len() - 1;
        // Inlay hints occupy cells but no characters: a click on one lands
        // on the column it is anchored to.
        // The app drops inlay hints when they are off; colour swatches stay.
        let hints = line_inlays(inlays, line);
        let hint_cells = |pred: &dyn Fn(usize) -> bool| -> f32 { hints.iter().filter(|h| pred(h.col as usize)).map(|h| h.text.chars().count() as f32).sum() };
        let max_col = if r.last { (r.end as usize).min(n) } else { (r.end as usize).saturating_sub(1).max(r.start as usize).min(n) };
        let start = (r.start as usize).min(n);
        // A wrapped row starts `indent` cells in, at the cell its first
        // character is drawn in.
        // (As `draw_code_line_range` places it: an unwrapped line is not
        // shifted.)
        let base = if r.start == 0 && r.last { 0.0 } else { lay[start] as f32 + hint_cells(&|c| c <= start) - r.indent as f32 };
        let mut i = start;
        while i < max_col {
            let mut j = i + 1;
            while j < n && lay[j + 1] == lay[j] {
                j += 1;
            }
            let hint_l = lay[i] as f32 + hint_cells(&|c| c < i) - base;
            let char_l = lay[i] as f32 + hint_cells(&|c| c <= i) - base;
            let char_r = lay[j] as f32 + hint_cells(&|c| c < j) - base;
            if fx < char_l && fx >= hint_l {
                return Some((line, i as u32));
            }
            if fx < (char_l + char_r) * 0.5 {
                return Some((line, i as u32));
            }
            i = j;
        }
        Some((line, max_col.max(start) as u32))
    }

    /// Hit-test a left-click in physical pixels. `debug_stopped_frames` /
    /// `debug_stopped_vars_flat_len` tell us how many rows each debug
    /// section is currently rendering so we can map y to the right index.
    /// `terminal_visible` / `chat_visible` enable the splitter hit-zones
    /// on those panels' boundaries.
    pub fn hit_test(
        &self,
        x: f32,
        y: f32,
        tab_count: usize,
        tree_len: usize,
        tree_scroll: f32,
        viewport_top_line: u32,
        line_count: u32,
        debug_stopped_frames: usize,
        debug_stopped_vars_flat_len: usize,
        terminal_visible: bool,
        chat_visible: bool,
    ) -> HitTarget {
        // ---- Splitter hit-zones — first priority ----
        let h = self.lh();
        let w = self.lw();
        // Sidebar right edge — only outside the title bar so menu clicks
        // through it cleanly.
        if y >= SIDEBAR_TOP
            && y < h - STATUS_BAR_H
            && (x - self.sidebar_w).abs() < SPLITTER_HIT_W
        {
            return HitTarget::SplitterSidebar;
        }
        // Terminal top edge.
        if terminal_visible {
            let top = h - STATUS_BAR_H - self.terminal_panel_h;
            if x >= self.sidebar_w && x < w && (y - top).abs() < SPLITTER_HIT_W {
                return HitTarget::SplitterTerminal;
            }
        }
        // Chat left edge.
        if chat_visible {
            let left = w - self.chat_panel_w;
            if y >= TITLE_BAR_H
                && y < h - STATUS_BAR_H
                && (x - left).abs() < SPLITTER_HIT_W
            {
                return HitTarget::SplitterChat;
            }
        }
        // Tabs: every pane's strip (the top ones in the title bar, right of
        // the sidebar). The close-X zone is the right side of a tab.
        if x >= self.sidebar_w && (y < TITLE_BAR_H || self.in_any_tab_strip(x, y)) {
            let _ = tab_count;
            return match self.tab_hit(x, y) {
                Some((i, true)) => HitTarget::TabClose(i),
                Some((i, false)) => HitTarget::Tab(i),
                None => HitTarget::None,
            };
        }

        // Activity bar clicks are overlay zones (handled before this).
        if x < ACTIVITY_W {
            return HitTarget::None;
        }
        // Sidebar: either file tree or debug frames depending on state.
        if x < self.sidebar_w && y >= SIDEBAR_TOP && y < self.lh() - STATUS_BAR_H {
            let tree_top = SIDEBAR_TOP + TREE_HEADER_H;
            // Explorer header action buttons (only in file-tree mode).
            if debug_stopped_frames == 0 && y < tree_top {
                let btns = self.header_button_rects();
                let targets = [
                    HitTarget::NewFileButton,
                    HitTarget::NewFolderButton,
                    HitTarget::CollapseAllButton,
                ];
                for ((bx, by, bw, bh), t) in btns.iter().zip(targets) {
                    if x >= *bx && x < bx + bw && y >= *by && y < by + bh {
                        return t;
                    }
                }
            }
            if y >= tree_top {
                if debug_stopped_frames > 0 {
                    // Stack rows + variable rows live in the debug sidebar.
                    let stack_rows_shown = debug_stopped_frames.min(10);
                    let tree_top = tree_top + DEBUG_TOP_GAP;
                    let stack_start = tree_top + 14.0;
                    let stack_end = stack_start + stack_rows_shown as f32 * TREE_ROW_H;
                    if y >= stack_start && y < stack_end {
                        let idx = ((y - stack_start) / TREE_ROW_H).floor() as usize;
                        if idx < stack_rows_shown {
                            return HitTarget::DebugFrame(idx);
                        }
                    }
                    // Variables section header sits ~18px below the stack;
                    // rows start 14px below the section header.
                    let stack_h = stack_rows_shown as f32 * TREE_ROW_H + 18.0;
                    let vars_top = tree_top + 14.0 + stack_h;
                    let vars_start = vars_top + 14.0;
                    if y >= vars_start && debug_stopped_vars_flat_len > 0 {
                        let idx = ((y - vars_start) / TREE_ROW_H).floor() as usize;
                        if idx < debug_stopped_vars_flat_len {
                            return HitTarget::DebugVariable(idx);
                        }
                    }
                } else {
                    // Clamp to 0 so a click slightly above the first row
                    // doesn't underflow into a huge usize index.
                    let row_y = (y - tree_top + tree_scroll).max(0.0);
                    let idx = (row_y / TREE_ROW_H).floor() as usize;
                    if idx < tree_len {
                        return HitTarget::FileTree(idx);
                    }
                }
            }
            return HitTarget::None;
        }

        // Scrollbar — takes priority over an editor-body click.
        if self.hit_scrollbar(x, y, line_count, chat_visible) {
            return HitTarget::Scrollbar;
        }
        // Minimap sits just left of the scrollbar; same priority.
        if self.hit_minimap(x, y, chat_visible) {
            return HitTarget::Minimap;
        }

        // Editor area (incl. gutter).
        if x >= self.ed().0 && x < self.ed().1 && y >= self.ed_top() && y < self.editor_bottom(self.lh()) {
            // Gutter strip is the left edge of the editor: peel it off and
            // map y to a buffer line.
            if x < self.ed().0 + self.gutter_w() {
                let first_line_y = self.ed_top() + 4.0;
                if y >= first_line_y {
                    let row = ((y - first_line_y) / line_height()).floor() as i64;
                    if row >= 0 {
                        let line = viewport_top_line.saturating_add(row as u32);
                        if line < line_count {
                            return HitTarget::Gutter(line);
                        }
                    }
                }
                return HitTarget::None;
            }
            return HitTarget::Editor;
        }

        HitTarget::None
    }

    /// Test hook (`perfh:hlcheck`): the colours on screen for document line
    /// `line`, from the highlight cache, when it holds that line.
    pub fn shown_spans(&self, line: usize) -> Option<Vec<(u32, u32, u16)>> {
        let c = self.hl_cache.as_ref()?;
        if line < c.start || line >= c.start + c.lines.len() {
            return None;
        }
        Some(c.line(line).iter().map(|s| (s.start, s.end, s.kind)).collect())
    }

    /// See `SyntaxHighlighter::set_waker`.
    pub fn set_syntax_waker(&mut self, waker: std::sync::Arc<dyn Fn() + Send + Sync>) {
        self.grammar_waker = Some(waker.clone());
        for (s, _) in &mut self.syntax_pool {
            s.set_waker(waker.clone());
        }
        self.syntax.set_waker(waker);
    }

    /// A syntax re-parse is still running in the background (`dump`).
    pub fn syntax_parsing(&self) -> bool {
        self.syntax.parsing_in_background()
    }

    pub fn render(
        &mut self,
        files: &[OpenFile],
        active_idx: usize,
        workspace_files: &[std::path::PathBuf],
        tree: &WorkspaceTree,
        sidebar_scroll: f32,
        cursor_visible: bool,
        hover: Option<&HoverPopup>,
        completion: Option<&CompletionPopup>,
        palette: Option<&CommandPalette>,
        symbols: Option<&SymbolPanel>,
        bottom: Option<BottomArgs<'_>>,
        debug: Option<&DebugSession>,
        chat: Option<&ChatPanel>,
        browser: Option<&BrowserPanel>,
        settings: Option<(&Settings, &crate::settings::SettingsPanel)>,
        find: Option<&FindBar>,
        menu_bar: &MenuBar,
        mouse: Option<(f32, f32)>,
        git: &RepoStatus,
        popups: EditorPopups<'_>,
        sidebar: SidebarArgs<'_>,
        toasts: &[Toast],
        extras: &ViewExtras<'_>,
        groups: &EditorGroups<'_>,
    ) {
        let w = self.lw();
        let h = self.lh();
        self.set_focused_group(groups.focused);
        self.ed_override = None;
        self.no_folder = extras.no_folder;
        self.tab_ys.clear();
        self.zen_measure();
        self.jump_note_panes(groups);

        self.frame = self.frame.wrapping_add(1);
        self.overlay_zones.clear();
        self.ime_caret = None;
        self.ime_editor_caret = None;
        self.fold_pills.clear();
        self.inline_rows.clear();
        self.lsp_begin_frame();
        self.terminal_grid = None;
        self.browser_page = None;
        self.browser_span = None;
        self.browser_strip = None;
        self.browser_rows_rect = None;
        self.floating.clear();
        self.ext_list_rect = None;
        self.ext_webview_rects.clear();
        self.ext_tree_rect = None;
        self.ext_readme_rect = None;
        self.image_bars.clear();
        self.settings_footer = None;
        self.diff_ui.bars.clear();
        self.diff_ui.over.clear();
        self.diff_ui.blame_hot.clear();
        self.diff_ui.blame_shift = 0.0;
        // Click maps of diff tabs no longer shown go.
        let shown: Vec<u64> = self.diff_ui.frames.iter().map(|f| f.tab).collect();
        self.diff_ui.hits.retain(|h| shown.contains(&h.tab));
        self.set_bottom_panel_open(bottom.is_some());
        self.quads.begin_frame();
        self.image.begin_frame();
        self.text.begin_frame(self.frame);

        // An explorer input's error message, drawn with the overlays.
        let mut tree_error: Option<(f32, f32, String)> = None;
        let th = self.theme;

        let active = &files[active_idx];
        // Tabs are drawn at this buffer's tab size.
        set_tab_cells(active.editor.tab_size());

        // ---- Chrome backgrounds ----
        self.quads.push_rect(0.0, 0.0, w, h, th.bg_editor);
        self.quads.push_rect(0.0, 0.0, w, TITLE_BAR_H, th.bg_title);
        self.quads.push_rect(
            0.0,
            SIDEBAR_TOP,
            self.sidebar_w,
            h - SIDEBAR_TOP - STATUS_BAR_H,
            th.bg_sidebar,
        );
        // Status bar is pushed later (in the overlay layer) so buffer text
        // can't leak through it. See the "Status bar" block below.

        // (Each pane paints its own gutter: `draw_panes`.)
        // Sidebar splitter (1px line at its right edge).
        self.quads
            .push_rect(self.sidebar_w - 1.0, SIDEBAR_TOP, 1.0, h - SIDEBAR_TOP - STATUS_BAR_H, th.border);

        // ---- Menu bar ----
        // IMPORTANT: render + hit_test must use the SAME char-width metric or
        // labels and click zones drift apart. Both use the 12pt monospace
        // width (matching the menu label font size).
        self.quads.push_rect(0.0, 0.0, w, MENU_BAR_H, th.bg_menu_bar);
        let mut menu_x = MENU_START_X;
        let pill_h = MENU_BAR_H - space::MD;
        let pill_y = (MENU_BAR_H - pill_h) * 0.5;
        let shown_menus: &[crate::menu::Menu] = if self.native_menus { &[] } else { MENUS };
        for (i, menu) in shown_menus.iter().enumerate() {
            let label_w = self.menu_label_w(menu.label);
            let is_open = menu_bar.open == Some(i);
            let is_hovered = mouse
                .is_some_and(|(mx, my)| my < MENU_BAR_H && mx >= menu_x && mx < menu_x + label_w);
            if is_open || is_hovered {
                self.quads.push_rrect(
                    menu_x,
                    pill_y,
                    label_w,
                    pill_h,
                    quad::all(radius::SM),
                    if is_open { th.bg_active } else { th.bg_hover },
                );
            }
            self.text.draw_text_kind(
                &self.queue,
                menu.label,
                menu_x + MENU_LABEL_PAD_X,
                7.0,
                MENU_LABEL_FONT,
                if is_open { th.fg_text } else { th.fg_muted },
                FontKind::Ui,
            );
            menu_x += label_w + MENU_GAP;
        }

        // ---- Title bar extras: command center + layout toggles ----
        // A centered search pill (project name, opens the file finder) like
        // VS Code's command center, and panel toggles on the right.
        {
            let menus_end = self.menu_label_x(MENUS.len());
            let toggles_w = 3.0 * 26.0 + space::MD;
            // Centered in the window when there's room, else in the free
            // space between the menus and the toggles.
            let lo = menus_end + 40.0;
            let hi = w - toggles_w - 40.0;
            let pw = (w * 0.26).clamp(200.0, 340.0).min(hi - lo);
            let px = ((w - pw) * 0.5).clamp(lo, (hi - pw).max(lo)).round();
            let ph = 20.0;
            let py = ((MENU_BAR_H - ph) * 0.5).round();
            if pw >= 150.0 {
                let hot = mouse.is_some_and(|(mx, my)| mx >= px && mx < px + pw && my >= py && my < py + ph);
                self.quads.push_rrect_border(
                    px,
                    py,
                    pw,
                    ph,
                    quad::all(radius::MD),
                    if hot { th.bg_active } else { th.bg_hover },
                    th.border,
                    1.0,
                );
                let name = sidebar
                    .workspace_name
                    .unwrap_or("Search files");
                let label_w = self.text.measure_width(name, font_size::SM, FontKind::Ui);
                let cx = px + pw * 0.5;
                self.draw_icon(icons::SEARCH, cx - label_w * 0.5 - 10.0, py + ph * 0.5, 12.0, th.fg_muted);
                self.text.draw_text_kind(&self.queue, name, cx - label_w * 0.5 + 2.0, py + 2.0, font_size::SM, th.fg_muted, FontKind::Ui);
                self.push_zone(px, py - 2.0, pw, ph + 4.0, OverlayHit::CommandCenter);
            }
            // Layout toggles, right-aligned: sidebar, bottom panel, AI panel.
            // Filled while its panel is showing, outlined while hidden.
            let right_on = chat.is_some() || browser.is_some();
            let toggles: [(icons::Icon, OverlayHit, bool); 3] = [
                (if extras.sidebar_visible { icons::PANEL_LEFT } else { icons::PANEL_LEFT_OFF }, OverlayHit::ToggleSidebarBtn, extras.sidebar_visible),
                (if bottom.is_some() { icons::PANEL_BOTTOM } else { icons::PANEL_BOTTOM_OFF }, OverlayHit::ToggleBottomBtn, bottom.is_some()),
                (if right_on { icons::PANEL_RIGHT } else { icons::PANEL_RIGHT_OFF }, OverlayHit::ToggleRightBtn, right_on),
            ];
            let mut tx = w - space::MD - 3.0 * 26.0;
            self.draw_ext_title_buttons(extras.ext_surface, tx, mouse);
            for (icon, hit, on) in toggles {
                let hot = mouse.is_some_and(|(mx, my)| mx >= tx && mx < tx + 24.0 && my >= 3.0 && my < MENU_BAR_H - 3.0);
                if hot {
                    self.quads.push_rrect(tx, 3.0, 24.0, MENU_BAR_H - 6.0, quad::all(radius::SM), th.bg_hover);
                }
                self.draw_icon(icon, tx + 12.0, MENU_BAR_H * 0.5, 15.0, if on { th.fg_muted } else { th.fg_faint });
                self.push_zone(tx, 3.0, 24.0, MENU_BAR_H - 6.0, hit);
                tx += 26.0;
            }
        }

        // ---- Tab strips: every pane's (`pane_view.rs`) ----
        self.compute_tab_tints(files, git);
        self.draw_pane_tab_strips(files, active_idx, groups, mouse);
        // ---- Activity bar ----
        let right_open = chat.is_some() || browser.is_some();
        if self.sidebar_w >= ACTIVITY_W {
            self.draw_activity_bar(h, sidebar.view, git, chat.is_some(), browser.is_some(), extras.ext_surface, mouse);
        }
        // Sidebar panel origin: right of the activity bar.
        let sx = ACTIVITY_W;

        // ---- Sidebar contents ----
        if extras.sidebar_visible {
        match sidebar.view {
            SidebarView::Debug => {
                self.section_label(sx + space::LG, SIDEBAR_TOP + 9.0, "RUN AND DEBUG");
                // Start / state, Variables, Watch, Call Stack, Breakpoints
                // (`debug_view.rs`); Claude's bar at the foot while it drives.
                match debug.filter(|d| d.claude.is_some()) {
                    Some(d) => {
                        self.draw_claude_debug_header();
                        self.draw_run_debug(debug, extras.dbg, h - claude_debug_view::CLAUDE_BAR_H, mouse);
                        self.draw_claude_debug_bar(d, h, mouse);
                    }
                    None => self.draw_run_debug(debug, extras.dbg, h, mouse),
                }
            }
            SidebarView::Tests => {
                self.draw_test_explorer(sx, h, extras.tests, mouse);
            }
            SidebarView::Search => {
                self.draw_search_view(sx, h, sidebar.search, sidebar.search_focused, mouse);
            }
            SidebarView::Extensions => {
                self.draw_extensions_view(sx, h, sidebar.ext, mouse);
            }
            SidebarView::Extension => {
                self.draw_ext_container(sx, h, extras.ext_surface, mouse);
            }
            SidebarView::Outline => {
                self.draw_outline_view(sx, h, &extras.outline, mouse);
            }
            SidebarView::SourceControl => {
                self.draw_git_view(sx, h, git, sidebar.git_panel, mouse);
            }
            SidebarView::Explorer if extras.no_folder => {
                self.section_label(sx + space::LG, SIDEBAR_TOP + 9.0, "EXPLORER");
                self.draw_no_folder(sx, SIDEBAR_TOP + TREE_HEADER_H, mouse);
            }
            SidebarView::Explorer => {
            // ---- Explorer header: folder name + action buttons ----
            let folder = tree
                .root
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("EXPLORER")
                .to_uppercase();
            // Action buttons: New File, New Folder, Collapse All.
            let btns = self.header_button_rects();
            // Type-to-filter takes the folder name's place while active.
            let filter_right = btns.first().map(|b| b.0 - space::SM).unwrap_or(self.sidebar_w - space::MD);
            if !self.draw_explorer_filter(sidebar.explorer, sx + space::SM, SIDEBAR_TOP + 3.0, filter_right) {
                self.section_label(sx + space::LG, SIDEBAR_TOP + 9.0, &folder);
            }
            let hovered_btn = mouse.and_then(|(mx, my)| {
                btns.iter()
                    .position(|&(bx, by, bw, bh)| mx >= bx && mx < bx + bw && my >= by && my < by + bh)
            });
            for (i, &(bx, by, bw, bh)) in btns.iter().enumerate() {
                let hot = hovered_btn == Some(i);
                if hot {
                    self.quads
                        .push_rrect(bx, by, bw, bh, quad::all(radius::SM), th.bg_hover);
                }
                let cx = bx + bw * 0.5;
                let cy = by + bh * 0.5;
                let tint = if hot { th.fg_text } else { th.fg_muted };
                let icon = match i {
                    0 => icons::NEW_FILE,
                    1 => icons::NEW_FOLDER,
                    _ => icons::COLLAPSE_ALL,
                };
                self.draw_icon(icon, cx, cy, 16.0, tint);
            }

            // ---- Hierarchical file tree ----
            let tree_top = SIDEBAR_TOP + TREE_HEADER_H;
            let tree_bottom = h - STATUS_BAR_H;
            let first_row = (sidebar_scroll / TREE_ROW_H).floor() as usize;
            let visible_rows = ((tree_bottom - tree_top) / TREE_ROW_H).ceil() as usize + 1;
            let last_row = (first_row + visible_rows).min(tree.rows.len());

            let hover_row = mouse.and_then(|(mx, my)| {
                if mx >= sx && mx < self.sidebar_w && my >= tree_top && my < tree_bottom {
                    let idx = ((my - tree_top + sidebar_scroll) / TREE_ROW_H).floor() as usize;
                    (idx < tree.rows.len()).then_some(idx)
                } else {
                    None
                }
            });

            const INDENT: f32 = 14.0;
            let base_x: f32 = sx + 8.0;
            // Rows sit in a pill inset from both panel edges, so selection
            // reads as an object rather than a full-bleed band.
            let row_inset: f32 = sx + 4.0;
            let row_w = (self.sidebar_w - row_inset - 4.0).max(0.0);

            let mut edit_box: Option<(f32, f32)> = None;
            for row_idx in first_row..last_row {
                let row = &tree.rows[row_idx];
                let row_y = tree_top + (row_idx as f32 * TREE_ROW_H) - sidebar_scroll;
                if row_y < tree_top || row_y + TREE_ROW_H > tree_bottom {
                    continue;
                }
                let cy = row_y + TREE_ROW_H * 0.5;
                // Cut (⌘X) and not yet pasted: drawn receded.
                let cut = !row.placeholder && sidebar.explorer.is_cut(&row.path);
                let is_active_file = !row.is_dir && row.path == active.path;
                let editing = sidebar.tree_edit.filter(|e| match &e.kind {
                    crate::TreeEditKind::New { .. } => row.placeholder,
                    crate::TreeEditKind::Rename { path } => *path == row.path,
                });
                let selected = !row.placeholder && tree.selected.as_ref() == Some(&row.path);
                // Other entries of a multi-selection (⌘ / ⇧ click).
                let marked = !row.placeholder && !selected && tree.multi() && tree.is_selected(&row.path);

                let hovered = hover_row == Some(row_idx);
                // Row background: the keyboard selection (outlined while the
                // explorer has focus), the open file's pill, else a hover wash.
                if editing.is_some() {
                } else if marked {
                    self.quads.push_rrect(row_inset, row_y, row_w, TREE_ROW_H, quad::all(radius::SM), if sidebar.explorer_focused { th.bg_selected } else { mix(th.bg_selected, th.bg_sidebar, 0.45) });
                } else if selected && sidebar.explorer_focused {
                    self.quads.push_rrect_border(
                        row_inset,
                        row_y,
                        row_w,
                        TREE_ROW_H,
                        quad::all(radius::SM),
                        th.bg_selected,
                        th.border_focus,
                        1.0,
                    );
                } else if is_active_file {
                    self.quads.push_rrect(
                        row_inset,
                        row_y,
                        row_w,
                        TREE_ROW_H,
                        quad::all(radius::SM),
                        th.bg_selected,
                    );
                } else if hovered {
                    self.quads.push_rrect(
                        row_inset,
                        row_y,
                        row_w,
                        TREE_ROW_H,
                        quad::all(radius::SM),
                        th.bg_hover,
                    );
                }

                // Indent guides for each ancestor level.
                for d in 1..=row.depth {
                    let gx = base_x + d as f32 * INDENT - 6.0;
                    self.quads
                        .push_rect(gx, row_y, 1.0, TREE_ROW_H, th.indent_guide);
                }

                let indent_px = base_x + row.depth as f32 * INDENT;
                // Disclosure chevron for directories. Files leave the column
                // empty so every icon in the tree still lines up.
                if row.is_dir {
                    let expanded = tree.is_open(&row.path);
                    let chevron = if expanded {
                        icons::CHEVRON_DOWN
                    } else {
                        icons::CHEVRON_RIGHT
                    };
                    self.draw_icon(chevron, indent_px + 5.0,
                        cy,
                        10.0,
                        if hovered { th.fg_muted } else { th.fg_faint },
                    );
                }

                const TREE_ICON: f32 = 16.0;
                let icon_x = indent_px + 14.0;
                if row.is_dir {
                    let icon = if tree.is_open(&row.path) {
                        icons::FOLDER_OPEN
                    } else {
                        icons::FOLDER
                    };
                    let folder_tint = if row.ignored || cut { th.fg_faint } else { mix(th.fg_muted, th.accent, 0.45) };
                    if !self.draw_themed_folder_icon(&row.name, tree.is_open(&row.path), icon_x + TREE_ICON * 0.5, cy, if row.ignored || cut { 0.55 } else { 1.0 }) {
                        self.draw_icon(icon, icon_x + TREE_ICON * 0.5, cy, TREE_ICON, folder_tint);
                    }
                } else {
                    // A new file's icon follows the name being typed.
                    let name = match editing {
                        Some(e) if row.placeholder => e.text.as_str(),
                        _ => row.name.as_str(),
                    };
                    self.draw_file_icon(name, icon_x + TREE_ICON * 0.5, cy, (row.ignored || cut).then_some(th.fg_faint));
                }
                let label_x = icon_x + TREE_ICON + space::SM;
                if let Some(e) = editing {
                    let bx = label_x - 4.0;
                    let bw = (self.sidebar_w - bx - space::SM).max(40.0);
                    let border = if e.error.is_some() { th.error } else { th.border_focus };
                    self.quads.push_rrect_border(bx, row_y + 1.0, bw, TREE_ROW_H - 2.0, quad::all(radius::SM), th.bg_input, border, 1.0);
                    self.draw_field_line(label_x, row_y + 4.0, bw - 8.0, 15.0, &e.text, e.field, font_size::MD, FontKind::Ui, th.fg_text, true);
                    edit_box = Some((bx, row_y + TREE_ROW_H));
                    continue;
                }
                // Git state tints the label and adds a trailing status letter,
                // the way VS Code's explorer does. Directories inherit the
                // "something inside changed" state.
                let git_state = if row.is_dir {
                    let has = |k: FileStatus| {
                        git.files
                            .iter()
                            .any(|(p, &s)| s == k && p.starts_with(&row.path))
                    };
                    if has(FileStatus::Conflicted) {
                        Some(FileStatus::Conflicted)
                    } else if has(FileStatus::Modified) || has(FileStatus::Deleted) {
                        Some(FileStatus::Modified)
                    } else if has(FileStatus::Added) || has(FileStatus::Untracked) {
                        Some(FileStatus::Untracked)
                    } else {
                        None
                    }
                } else {
                    git.files.get(&row.path).copied()
                };
                let (badge, tint) = match git_state {
                    Some(FileStatus::Modified) => ("M", Some(th.git_modified)),
                    Some(FileStatus::Added) => ("A", Some(th.git_added)),
                    Some(FileStatus::Untracked) => ("U", Some(th.git_added)),
                    Some(FileStatus::Deleted) => ("D", Some(th.git_deleted)),
                    Some(FileStatus::Conflicted) => ("!", Some(th.git_conflict)),
                    None => ("", None),
                };
                let badge_w = if badge.is_empty() { 0.0 } else { 14.0 };
                // Problems: a count (files) or a dot (folders) left of the
                // git letter, and the label in the worst severity's colour.
                let (marks_w, diag_tint) = self.draw_explorer_marks(sidebar.explorer, row, row_y, self.sidebar_w - space::MD - badge_w - 2.0);
                let tint = diag_tint.or(tint);
                let avail = self.sidebar_w - label_x - space::MD - badge_w - marks_w;
                let display = self.fit_ui(&row.name, font_size::MD, avail);
                let color = match (tint, is_active_file || hovered) {
                    (Some(t), _) => t,
                    // Ignored (build output, dependencies): present but
                    // receded, as in VS Code.
                    (None, _) if row.ignored => th.fg_faint,
                    (None, true) => th.fg_text,
                    (None, false) => mix(th.fg_muted, th.fg_text, 0.45),
                };
                let color = if cut { mix(color, th.bg_sidebar, 0.55) } else { color };
                if !badge.is_empty() && !row.is_dir {
                    self.text.draw_text_kind(
                        &self.queue,
                        badge,
                        self.sidebar_w - space::MD - 10.0,
                        row_y + 5.0,
                        font_size::XS,
                        tint.unwrap_or(th.fg_muted),
                        FontKind::Ui,
                    );
                }
                self.text.draw_text_kind(
                    &self.queue,
                    &display,
                    label_x,
                    row_y + 4.0,
                    font_size::MD,
                    color,
                    if is_active_file { FontKind::UiMedium } else { FontKind::Ui },
                );
            }
            // The folder a drag would drop into.
            self.draw_explorer_drop(sidebar.explorer, tree, tree_top, tree_bottom, sidebar_scroll, row_inset, row_w);
            // Why the typed name can't be used: drawn with the floating
            // layers (it covers the rows below the input).
            tree_error = match (edit_box, sidebar.tree_edit.and_then(|e| e.error.as_deref())) {
                (Some((bx, by)), Some(msg)) => Some((bx, by, msg.to_string())),
                _ => None,
            };
            }
        }

        } // sidebar visible

        // ---- Editor panes (`pane_view.rs`): each drawn in full by
        // `draw_pane_body`, the focused one last; then the status bar, the
        // panels and every popup (`render_tail`) ----
        let pane = self.draw_panes(&PaneArgs { files, active_idx, tree, cursor_visible, debug, find, popups: &popups, extras, groups, mouse, right_open });
        self.render_tail(RenderTail { files, active_idx, workspace_files, tree, hover, completion, palette, symbols, bottom, debug, chat, browser, settings, find, menu_bar, mouse, git, popups, sidebar, toasts, extras, tree_error }, pane);
    }

    /// One editor pane: text, gutter, every decoration on them, its
    /// scrollbar, breadcrumbs, sticky scroll and minimap, for `files[active_idx]`
    /// in the pane `self.ed_rect()` (group `pane_group`). `focused`: the
    /// pane with the keyboard (blinking caret, ghost text, vim state);
    /// returns what the status bar and the popups need from it.
    fn draw_pane_body(&mut self, a: &PaneArgs<'_>, active_idx: usize, pane_group: usize, focused: bool) -> PaneOut {
        let PaneArgs { files, tree, cursor_visible, debug, find, popups, extras, mouse, right_open, .. } = *a;
        let (w, h) = (self.lw(), self.lh());
        let char_w = self.text.monospace_char_width(self.font_size);
        // An unfocused pane's carets are steady and dimmed.
        let mut th = self.theme;
        let cursor_visible = cursor_visible || !focused;
        if !focused {
            th.cursor = mix(th.cursor, th.bg_editor, 0.45);
        }
        let vim_state = if focused { extras.vim.as_ref() } else { None };
        let ghost = if focused { popups.ghost } else { None };
        let active = &files[active_idx];
        set_tab_cells(active.editor.tab_size());
        // Inlay hints widen a line; every column → x mapping goes through
        // `vcol` so carets, selections and underlines stay on their text.
        let inlays: &[InlayHint] = &active.inlays;
        // `vcol`: where a caret at `col` (or the end of a range) sits — left
        // of a hint anchored there. `vcol_at`: where the character at `col`
        // (or the start of a range) is drawn — right of it.
        let vcol = move |line: usize, text: &str, col: usize| -> usize {
            visual_col(text, col) + inlay_cells(line_inlays(inlays, line as u32), col, false)
        };
        let vcol_at = move |line: usize, text: &str, col: usize| -> usize {
            visual_col(text, col) + inlay_cells(line_inlays(inlays, line as u32), col, true)
        };
        let buf = &active.editor.buffer;
        let diagnostics = &active.diagnostics;
        // This pane's left / right edges and its text area's top (right of
        // the blame column when it shows: `diff_tab_view.rs`).
        if focused {
            self.blame_column_override(active);
        }
        let gutter_x = self.ed().0;
        let ed_right = self.ed().1;
        let editor_y0 = self.ed_top();
        let editor_h = self.editor_bottom(h) - editor_y0;
        // This pane's gutter (wider for 1,000 lines and more).
        let gutter_w = Self::gutter_for(buf.line_count(), char_w);
        self.gutter_cur = gutter_w;
        if self.pane_gutters.len() <= pane_group {
            self.pane_gutters.resize(pane_group + 1, GUTTER_W);
        }
        self.pane_gutters[pane_group] = gutter_w;
        self.quads.push_rect(gutter_x, editor_y0, gutter_w, editor_h, th.bg_gutter);

        // ---- Buffer content ----
        let total_lines = buf.line_count() as u32;
        // Two rows more than fit: the partial row at the bottom edge, plus
        // the one that scrolls into view while the top row slides out.
        const EXTRA_ROWS: u32 = 2;
        let visible = {
            let v = active.editor.viewport.visible_line_range(total_lines);
            v.start..(v.end + EXTRA_ROWS).min(total_lines)
        };
        let left_col = active.editor.viewport.left_column as f32;
        // Horizontal scroll shifts everything left; text/quads are clipped
        // to the content area so they never overdraw the gutter.
        let content_x = gutter_x + gutter_w + CONTENT_LEFT_PAD - left_col * char_w;
        let clip_x0 = gutter_x + gutter_w;
        // Text stops at the minimap (or the scrollbar), never running into
        // the gap beside the right-hand panel.
        let clip_x1 = self
            .minimap_layout(right_open)
            .map(|l| l.x)
            .unwrap_or(ed_right - SCROLLBAR_W);
        let text_clip = Some((clip_x0, clip_x1));
        // Wrap guides (`rulers`), under the text.
        if active.is_doc() {
            self.draw_rulers(content_x, char_w, (clip_x0, clip_x1), editor_y0, h - STATUS_BAR_H);
        }
        // Sub-line scroll offset, on whole pixels so glyph rows stay crisp.
        let scroll_sub = self.scroll_sub_px.clamp(0.0, (line_height() - 1.0).max(0.0)).round();
        let first_line_y = editor_y0 + 4.0 - scroll_sub;

        // Syntax highlighting: refresh the cache for the active buffer (only
        // re-parses on edit), then snapshot the visible window's spans into a
        // local so the draw loop can borrow `self.text` freely.
        // Buffer lines on screen, top to bottom. Folded regions collapse to
        // their header row, so this is not simply `visible`.
        // Screen rows, top to bottom: a line, or one segment of a wrapped
        // line (soft wrap).
        // Expanded hunks add virtual rows between lines; the viewport's
        // height already leaves room for them (`hunk_view.rs`).
        let block_rows = crate::hunks::block_rows(&active.inline_blocks);
        let rows_n = (active.editor.viewport.height_rows + EXTRA_ROWS + block_rows) as usize;
        let mut drows: Vec<ide_editor::wrap::DisplayRow> = active.editor.display_rows(rows_n);
        drows.truncate(rows_n);
        // A picture tab has no text rows; its content is drawn over the
        // (empty) editor below.
        let diff_drawn = self.diff_ui.frame(active.editor.buffer.id.0).is_some();
        if active.image.is_some() || active.webview.is_some() || diff_drawn {
            drows.clear();
        }
        let inline = hunk_view::inline_layout(&drows, &active.inline_blocks, total_lines, rows_n);
        drows.truncate(inline.keep);
        let disp: Vec<u32> = {
            let mut v: Vec<u32> = drows.iter().map(|r| r.line).collect();
            v.dedup();
            v
        };
        let disp_last = disp.last().copied().unwrap_or(visible.start);
        // First row of `line` on screen.
        let row_of = |line: u32| -> Option<usize> { drows.iter().position(|r| r.line == line) };
        // The window covers the minimap strip too, so one query per edit
        // serves both.
        let mut need = visible.start as usize..(disp_last as usize + 1).max(visible.end as usize);
        let on_screen = need.clone();
        if let Some(l) = self.minimap_layout(right_open) {
            let (a, b) = Self::minimap_line_range(&l, active, total_lines);
            need = need.start.min(a as usize)..need.end.max(b as usize);
        }
        self.hl_edit_window = Some(on_screen);
        self.ensure_highlight(active, need);
        let vis_spans: Vec<Vec<HlSpan>> = match &self.hl_cache {
            Some(c) => drows.iter().map(|r| c.line(r.line as usize).to_vec()).collect(),
            None => Vec::new(),
        };

        let sel = *buf.selections.primary();
        let primary_head = vim_state.map(|v| v.cursor_offset).unwrap_or(sel.head);
        let (cursor_line, cursor_col) = buf.offset_to_line_col(primary_head);
        let cursor_line = cursor_line as u32;
        let all_sels: Vec<ide_buffer::selection::Selection> = buf.selections.all().to_vec();

        // Draws a rect clipped to the content area (horizontal scroll).
        let clip_rect = |quads: &mut SolidQuadPipeline, x: f32, y: f32, w_: f32, h_: f32, c: [f32; 4]| {
            let x0 = x.max(clip_x0);
            let x1 = (x + w_).min(clip_x1);
            if x1 > x0 {
                quads.push_rect(x0, y, x1 - x0, h_, c);
            }
        };
        let row_top = |k: usize| first_line_y + (k as u32 + inline.gap_at(k)) as f32 * line_height();
        // The screen row showing column `col` of `line` (a column on a wrap
        // point is the start of the next row), if it is on screen.
        let row_at = |line: usize, col: usize| -> Option<usize> {
            let (line, col) = (line as u32, col as u32);
            let i = drows.iter().position(|r| r.line == line)?;
            let mut k = i;
            while k + 1 < drows.len() && drows[k + 1].line == line && drows[k + 1].start <= col {
                k += 1;
            }
            let r = drows[k];
            if col < r.start || (!r.last && col >= r.end) {
                return None;
            }
            Some(k)
        };
        // x of column `col` on row `k`: a caret before it, or (`at`) the
        // character drawn there (right of a hint anchored at it).
        let x_in_row = |k: usize, line: usize, t: &str, col: usize, at: bool| -> f32 {
            let r = drows[k];
            let base = if r.start == 0 { 0 } else { vcol_at(line, t, r.start as usize) };
            let v = if at { vcol_at(line, t, col) } else { vcol(line, t, col) };
            content_x + (r.indent as usize + v.saturating_sub(base)) as f32 * char_w
        };
        let trimmed_line = |buf: &ide_buffer::Buffer, line: usize| -> String {
            buf.line(line).map(|t| t.trim_end_matches(['\n', '\r']).to_string()).unwrap_or_default()
        };
        // `(y, x)` of a caret at `(line, col)`.
        let caret_pos = |buf: &ide_buffer::Buffer, line: usize, col: usize| -> Option<(f32, f32)> {
            let k = row_at(line, col)?;
            let t = trimmed_line(buf, line);
            Some((row_top(k), x_in_row(k, line, &t, col, false)))
        };
        // `(y, x)` of the character at `(line, col)`.
        let char_pos = |buf: &ide_buffer::Buffer, line: usize, col: usize| -> Option<(f32, f32)> {
            let k = row_at(line, col)?;
            let t = trimmed_line(buf, line);
            Some((row_top(k), x_in_row(k, line, &t, col, true)))
        };
        // Columns `[c0, c1)` of `line` as `(y, x0, x1, last row of line)`
        // per screen row (one rect unless the range crosses a wrap point).
        let range_rects = |buf: &ide_buffer::Buffer, line: usize, c0: usize, c1: usize| -> Vec<(f32, f32, f32, bool)> {
            let t = trimmed_line(buf, line);
            if c0 >= c1 {
                return match row_at(line, c0) {
                    Some(k) => {
                        let x = x_in_row(k, line, &t, c0, false);
                        vec![(row_top(k), x, x, drows[k].last)]
                    }
                    None => Vec::new(),
                };
            }
            let mut out = Vec::new();
            for (k, r) in drows.iter().enumerate() {
                if r.line != line as u32 {
                    continue;
                }
                let a = c0.max(r.start as usize);
                let b = c1.min(r.end as usize);
                if a >= b && !(r.last && a == b && c1 > r.end as usize) {
                    continue;
                }
                out.push((row_top(k), x_in_row(k, line, &t, a, true), x_in_row(k, line, &t, b, false), r.last));
            }
            out
        };

        // Merge conflicts: the current side tinted green, the incoming side
        // blue, the marker lines stronger (as VS Code shows them).
        if !active.conflicts.is_empty() {
            let tint = |c: [f32; 4], a: f32| [c[0], c[1], c[2], a];
            for (k, r) in drows.iter().enumerate() {
                let Some(c) = active.conflicts.iter().find(|c| r.line >= c.start && r.line <= c.end) else { continue };
                let col = if r.line == c.start {
                    tint(th.git_added, 0.32)
                } else if r.line < c.base.unwrap_or(c.mid) {
                    tint(th.git_added, 0.14)
                } else if Some(r.line) == c.base || r.line < c.mid {
                    tint(th.fg_muted, 0.10)
                } else if r.line == c.mid {
                    tint(th.fg_muted, 0.18)
                } else if r.line < c.end {
                    tint(th.info, 0.14)
                } else {
                    tint(th.info, 0.32)
                };
                self.quads.push_rect(gutter_x, row_top(k), ed_right - gutter_x, line_height(), col);
            }
        }
        // Expanded git hunks: removed lines between the rows, added ones
        // tinted (`hunk_view.rs`).
        if !active.inline_blocks.is_empty() {
            let rr = |l: usize, a: usize, b: usize| range_rects(buf, l, a, b);
            // Bands end where the text does: at the minimap, not under it.
            self.draw_inline_blocks(&active.inline_blocks, &inline, &drows, &row_top, first_line_y, (gutter_x, clip_x1, content_x, char_w), (clip_x0, clip_x1), &rr, mouse);
        }
        // Current-line wash. Suppressed while a selection is live, since two
        // overlapping highlights on one row just muddy each other.
        if sel.is_empty() {
            for (k, r) in drows.iter().enumerate() {
                if r.line == cursor_line {
                    self.quads.push_rect(gutter_x, row_top(k), ed_right - gutter_x, line_height(), th.line_highlight);
                }
            }
        }
        // Profiler heat: a strip at the gutter's edge, a wash behind hot lines
        // (not on a diff tab of the file: its rows are not the file's).
        if let Some(heat) = extras.heat.filter(|hv| hv.path == active.path && active.is_doc()) {
            let rows: Vec<(u32, f32, bool)> = drows.iter().enumerate().map(|(k, r)| (r.line, row_top(k), r.seg == 0)).collect();
            self.draw_heat_rows(heat, &rows, gutter_x, ed_right);
        }
        // Run marks and coverage (`test_view.rs`); none on a diff tab.
        if let Some((t, v)) = extras.tests.filter(|_| active.is_doc()).and_then(|t| t.view.for_path(&active.path).map(|v| (t, v))).filter(|(_, v)| !v.marks.is_empty() || !v.cov.is_empty()) {
            let rows: Vec<(u32, f32, bool)> = drows.iter().enumerate().map(|(k, r)| (r.line, row_top(k), r.seg == 0)).collect();
            self.draw_test_gutter(v, t.view.show_marks, active_idx, &rows, gutter_x, ed_right, mouse);
        }

        // Selection-occurrence highlight: other places the selected word
        // appears (Zed "selection_highlight").
        if extras.selection_highlight && !sel.is_empty() && all_sels.len() == 1 {
            let text = buf.rope().slice(sel.start()..sel.end()).to_string();
            if text.len() <= 100 && !text.trim().is_empty() && !text.contains('\n') && !text.chars().any(|c| c.is_whitespace()) {
                let whole = text.chars().all(|c| c.is_alphanumeric() || c == '_');
                // Only the rows on screen are looked at (scanning the whole
                // document every frame cost tens of ms in a large file).
                let rope = buf.rope();
                let (first, last) = (drows.first().map(|r| r.line as usize).unwrap_or(0), drows.last().map(|r| r.line as usize + 1).unwrap_or(0));
                let lo = rope.line_to_char(first.min(rope.len_lines()));
                let hi = if last < rope.len_lines() { rope.line_to_char(last) } else { rope.len_chars() };
                let occ = active.editor.occurrences_in(&text, whole, lo..hi);
                let faint = [th.selection[0], th.selection[1], th.selection[2], th.selection[3] * 0.45];
                for (a, b) in occ {
                    if a == sel.start() && b == sel.end() {
                        continue;
                    }
                    let (l, c0) = buf.offset_to_line_col(a);
                    let (_, c1) = buf.offset_to_line_col(b);
                    for (y, x0, x1, _) in range_rects(buf, l, c0, c1) {
                        clip_rect(&mut self.quads, x0, y, (x1 - x0).max(1.0), line_height(), faint);
                    }
                }
            }
        }
        // The symbol under the caret, elsewhere (`lsp_view.rs`; the
        // server's answer is for the focused pane's buffer).
        if focused && sel.is_empty() {
            let (first, last) = (drows.first().map(|r| r.line as usize).unwrap_or(0), drows.last().map(|r| r.line as usize + 1).unwrap_or(0));
            self.draw_doc_highlights(&extras.lsp_ui, active, (first, last), &range_rects, (clip_x0, clip_x1));
        }

        // Vim `/` search matches (drawn like find-bar matches).
        if let Some(v) = vim_state {
            for &(a, b) in v.search {
                let (sl, sc) = buf.offset_to_line_col(a);
                let (el, ec) = buf.offset_to_line_col(b);
                for line in sl..=el {
                    let cs = if line == sl { sc } else { 0 };
                    let ce = if line == el { ec } else { buf.line(line).map(|t| t.trim_end_matches(['\n', '\r']).chars().count()).unwrap_or(0) };
                    for (y, x0, x1, _) in range_rects(buf, line, cs, ce) {
                        clip_rect(&mut self.quads, x0, y, (x1 - x0).max(2.0), line_height(), th.match_bg);
                    }
                }
            }
        }

        // Decorations of extensions: range backgrounds and outlines (text
        // after the line is drawn with the buffer text, further down).
        for d in &active.ext_decos {
            if d.style.background.is_none() && d.style.border.is_none() {
                continue;
            }
            let last_line = buf.line_count().saturating_sub(1) as u32;
            for line in d.start.0..=d.end.0.min(last_line) {
                let len = buf.line(line as usize).map(|t| t.trim_end_matches(['\n', '\r']).chars().count()).unwrap_or(0);
                let cs = if line == d.start.0 && !d.style.whole_line { d.start.1 as usize } else { 0 };
                let ce = if line == d.end.0 && !d.style.whole_line { (d.end.1 as usize).min(len) } else { len };
                for (y, x0, x1, last) in range_rects(buf, line as usize, cs, ce.max(cs)) {
                    // A whole-line decoration runs to the editor's edge.
                    let width = if d.style.whole_line && last { 8192.0 } else { (x1 - x0).max(2.0) };
                    if let Some(bg) = d.style.background {
                        clip_rect(&mut self.quads, x0, y, width, line_height(), bg);
                    }
                    if let Some(border) = d.style.border {
                        clip_rect(&mut self.quads, x0, y, width, 1.0, border);
                        clip_rect(&mut self.quads, x0, y + line_height() - 1.0, width, 1.0, border);
                        clip_rect(&mut self.quads, x0, y, 1.0, line_height(), border);
                        clip_rect(&mut self.quads, x0 + width - 1.0, y, 1.0, line_height(), border);
                    }
                }
            }
        }

        for s in &all_sels {
            if s.is_empty() {
                continue;
            }
            let (start_line, start_col) = buf.offset_to_line_col(s.start());
            let (end_line, end_col) = buf.offset_to_line_col(s.end());
            for line in start_line..=end_line {
                if row_of(line as u32).is_none() {
                    if (line as u32) > disp_last {
                        break;
                    }
                    continue;
                }
                let line_len = buf.line(line).map(|t| t.trim_end_matches(['\n', '\r']).chars().count()).unwrap_or(0);
                let col_start = if line == start_line { start_col } else { 0 };
                let col_end = if line == end_line { end_col } else { line_len };
                for (y, x0, x1, last) in range_rects(buf, line, col_start, col_end) {
                    // The newline itself shows as a little extra on the
                    // line's last row.
                    let extra = if line != end_line && last { 8.0 } else { 0.0 };
                    clip_rect(&mut self.quads, x0, y, (x1 - x0).max(1.0) + extra, line_height(), th.selection);
                }
            }
        }

        // Matching-bracket highlight: thin frames around both brackets.
        if all_sels.len() == 1 {
            if let Some((a, b)) = active.editor.bracket_pair_at_cursor() {
                for off in [a, b] {
                    let (l, c) = buf.offset_to_line_col(off);
                    if let Some((y, x)) = char_pos(buf, l, c) {
                        if x >= clip_x0 && x + char_w <= clip_x1 {
                            self.quads.push_rrect_border(
                                x,
                                y + 1.0,
                                char_w,
                                line_height() - 2.0,
                                quad::all(2.0),
                                [0.0, 0.0, 0.0, 0.0],
                                th.fg_muted,
                                1.0,
                            );
                        }
                    }
                }
            }
        }

        // The input method follows the primary caret, blink or not.
        {
            let (cl, cc) = buf.offset_to_line_col(primary_head);
            if let Some((y, cx)) = caret_pos(buf, cl, cc) {
                if cx >= clip_x0 - 1.0 && cx <= clip_x1 {
                    self.ime_editor_caret = Some((cx, y, line_height()));
                }
            }
        }
        if cursor_visible {
            let shape = vim_state.map(|v| v.shape).unwrap_or(extras.cursor_shape);
            let in_visual = vim_state.is_some_and(|v| v.in_visual);
            for (i, s) in all_sels.iter().enumerate() {
                let is_primary = i + 1 == all_sels.len();
                // In vim visual mode the editor's head is one past the
                // logical cursor; draw where vim says.
                let head = if is_primary { primary_head } else if in_visual { s.head.saturating_sub(1) } else { s.head };
                let (cur_line, cur_col) = buf.offset_to_line_col(head);
                // A bar sits before a hint anchored at the caret; a block or
                // underline covers the character itself, after it.
                let pos = if matches!(shape, ide_editor::vim::CursorShape::Bar) {
                    caret_pos(buf, cur_line, cur_col)
                } else {
                    char_pos(buf, cur_line, cur_col)
                };
                let Some((y, cur_x)) = pos else { continue };
                if cur_x < clip_x0 - 1.0 || cur_x > clip_x1 {
                    continue;
                }
                match shape {
                    ide_editor::vim::CursorShape::Bar => {
                        self.quads.push_rect(cur_x, y, CURSOR_W, line_height(), th.cursor);
                    }
                    ide_editor::vim::CursorShape::Block => {
                        let c = [th.cursor[0], th.cursor[1], th.cursor[2], 0.75];
                        self.quads.push_rect(cur_x, y, char_w, line_height(), c);
                    }
                    ide_editor::vim::CursorShape::Underline => {
                        self.quads.push_rect(cur_x, y + line_height() - 3.0, char_w, 3.0, th.cursor);
                    }
                }
            }
        }

        // Compute which buffer line (0-based) the debugger is stopped on,
        // for the active file. DAP reports 1-based; subtract 1.
        let stopped_line: Option<u32> = debug.and_then(|d| {
            let (uri, line_1) = d.stopped_at.as_ref()?;
            if uri == &active.uri {
                Some(line_1.saturating_sub(1))
            } else {
                None
            }
        });

        let gutter_hover = mouse.is_some_and(|(mx, my)| mx >= gutter_x && mx < gutter_x + gutter_w && my >= editor_y0);
        // Carries the last non-blank line's indent depth so guides survive
        // blank lines inside a block.
        let mut carry_indent = 0usize;
        for (row, dr) in drows.iter().enumerate() {
            let line_idx = dr.line;
            // Continuation rows of a wrapped line carry no gutter marks.
            let first_row = dr.seg == 0;
            let y = row_top(row);
            // Diff tab: added / removed lines get a tinted band and a
            // stronger strip at the gutter edge.
            let diff_kind = active.diff.as_ref().and_then(|d| d.doc.kinds.get(line_idx as usize)).copied().unwrap_or(0);
            if diff_kind != 0 {
                let c = if diff_kind == 1 { th.git_added } else { th.git_deleted };
                self.quads.push_rect(gutter_x, y, ed_right - gutter_x, line_height(), [c[0], c[1], c[2], 0.13]);
                self.quads.push_rect(gutter_x + gutter_w - 3.0, y, 3.0, line_height(), [c[0], c[1], c[2], 0.85]);
            }
            // Highlight stopped line (whole content background).
            if Some(line_idx as u32) == stopped_line {
                self.quads.push_rect(
                    gutter_x,
                    y,
                    ed_right - gutter_x,
                    line_height(),
                    th.debug_stopped_line_bg,
                );
                if first_row {
                    self.draw_icon(icons::CHEVRON_RIGHT, gutter_x + 11.0 + RUN_SLOT_W,
                        y + line_height() * 0.5,
                        13.0,
                        th.debug_stopped,
                    );
                }
            }
            // Breakpoint mark (conditional, logpoint, disabled, not
            // placed: `debug_view.rs`), drawn first so the line number sits on top.
            if first_row && active.breakpoints.contains(&(line_idx as u32)) {
                let g = extras.dbg.map(|d| d.glyph(&active.path, line_idx as u32)).unwrap_or(crate::debug_ui::BpGlyph::Plain);
                self.draw_bp_glyph(gutter_x + 8.0 + RUN_SLOT_W + BREAKPOINT_DOT_SIZE * 0.5, y + line_height() * 0.5, g);
            }
            // Git gutter mark: a 3px bar on the gutter's right edge. Added and
            // modified lines get a bar; a deletion gets a small wedge on the
            // line below the removed range.
            if active.diff.is_none() {
                let ln = line_idx as u32;
                let gd = &active.git_diff;
                let mark_x = gutter_x + gutter_w - 3.0;
                // Staged changes are drawn hollow (`draw_hunk_gutter`).
                if gd.staged_at(ln) {
                } else if gd.added.binary_search(&ln).is_ok() {
                    self.quads.push_rect(mark_x, y, 3.0, line_height(), th.git_added);
                } else if gd.modified.binary_search(&ln).is_ok() {
                    self.quads.push_rect(mark_x, y, 3.0, line_height(), th.git_modified);
                }
                if first_row && gd.deleted.binary_search(&ln).is_ok() && !gd.staged_at(ln) {
                    // Wedge pointing at the seam above this line.
                    self.quads.push_line(
                        mark_x - 3.0,
                        y - 1.0,
                        mark_x + 3.0,
                        y - 1.0,
                        3.0,
                        th.git_deleted,
                    );
                }
            }
            let on_cursor_line = line_idx as u32 == cursor_line;
            let line_num = if let Some(d) = active.diff.as_ref() {
                // The file's own line number (the old one for a removed
                // line), not the diff's.
                let i = line_idx as usize;
                let n = if diff_kind == 2 { d.doc.old_no.get(i) } else { d.doc.new_no.get(i) }.copied().unwrap_or(0);
                if n == 0 { String::new() } else { n.to_string() }
            } else if extras.relative_numbers && !on_cursor_line {
                (line_idx as i64 - cursor_line as i64).unsigned_abs().to_string()
            } else {
                (line_idx + 1).to_string()
            };
            let approx_w = line_num.len() as f32 * (self.font_size * 0.5);
            // Fold chevrons sit between the numbers and the text: always for
            // a folded header, on gutter hover for foldable lines.
            let fold_cx = gutter_x + gutter_w - 9.0;
            let folded_here = active.editor.folds.header_at(line_idx).is_some();
            if first_row {
                if folded_here {
                    self.draw_icon(icons::CHEVRON_RIGHT, fold_cx, y + line_height() * 0.5, 10.0, th.fg_muted);
                } else if gutter_hover && active.editor.syntax_fold_header(line_idx).unwrap_or_else(|| next_line_indented(buf, line_idx as usize)) {
                    self.draw_icon(icons::CHEVRON_DOWN, fold_cx, y + line_height() * 0.5, 10.0, th.fg_faint);
                }
                if self.zen_numbers() { self.text.draw_text(
                    &self.queue,
                    &line_num,
                    gutter_x + gutter_w - approx_w - 18.0,
                    self.code_text_y(y),
                    self.font_size,
                    if on_cursor_line {
                        th.fg_gutter_active
                    } else {
                        th.fg_gutter
                    },
                ); }
            }
            if let Some(line) = buf.line(line_idx as usize) {
                let trimmed = line.trim_end_matches(['\n', '\r']);
                // Indent guides. A blank line inherits the previous line's
                // depth so the guides run unbroken through gaps in a block.
                let indent_cols = if !first_row {
                    // A continuation row: guides run down its indent.
                    dr.indent as usize
                } else if trimmed.trim_start().is_empty() {
                    carry_indent
                } else {
                    let lead = trimmed
                        .chars()
                        .take_while(|c| *c == ' ' || *c == '\t')
                        .count();
                    carry_indent = visual_col(trimmed, lead);
                    carry_indent
                };
                let step = tab_cells() as usize;
                let mut level = step;
                while level < indent_cols {
                    clip_rect(&mut self.quads, content_x + level as f32 * char_w, y, 1.0, line_height(), th.indent_guide);
                    level += step;
                }
                if !trimmed.is_empty() {
                    let spans = vis_spans.get(row).map(|v| v.as_slice()).unwrap_or(&[]);
                    self.text.clip_x = text_clip;
                    self.draw_code_line_range(trimmed, content_x, y, char_w, spans, line_inlays(inlays, line_idx as u32), (dr.start, dr.end, dr.last), dr.indent);
                    self.text.clip_x = None;
                    // Whitespace marks (`render_whitespace`).
                    let sel_cols = text_view::line_selections(buf, line_idx as usize, trimmed);
                    self.draw_whitespace_marks(trimmed, dr, line_inlays(inlays, line_idx as u32), content_x, y, char_w, (clip_x0, clip_x1), &sel_cols);
                }
                // Folded header: a `⋯` pill after the text; click unfolds.
                if let (true, Some((h, e))) = (dr.last, active.editor.folds.header_at(line_idx)) {
                    let px = x_in_row(row, line_idx as usize, trimmed, trimmed.chars().count(), false) + char_w * 0.6;
                    let pw = char_w * 2.6;
                    if px >= clip_x0 && px + pw <= clip_x1 {
                        let hot = mouse.is_some_and(|(mx, my)| mx >= px && mx < px + pw && my >= y && my < y + line_height());
                        self.quads.push_rrect(px, y + 3.0, pw, line_height() - 6.0, quad::all(radius::SM), if hot { th.bg_active } else { th.bg_hover });
                        self.text.draw_text(&self.queue, "⋯", px + char_w * 0.8, y, self.font_size, th.fg_muted);
                        self.fold_pills.push((px, y, pw, line_height(), h, e));
                    }
                }
            }
        }

        // The blame column (`diff_tab_view.rs`).
        if focused && self.diff_ui.blame_shift > 0.0 && !diff_drawn {
            self.draw_blame_column(active, &drows, &row_top, mouse);
        }
        // Staged changes (hollow) and click targets on the change markers.
        if active.diff.is_none() && active.is_doc() {
            self.draw_hunk_gutter(&active.git_diff, &drows, drows.len(), &row_top, gutter_x, mouse);
        }
        // The code-action lightbulb on the caret's line, in the run marks'
        // slot when the line has none (`lightbulb_view.rs`).
        if focused && extras.lightbulb.is_some() {
            let rows: Vec<(u32, f32, bool)> = drows.iter().enumerate().map(|(k, r)| (r.line, row_top(k), r.seg == 0)).collect();
            let marks = extras.tests.filter(|t| t.view.show_marks).and_then(|t| t.view.for_path(&active.path));
            self.draw_lightbulb(extras.lightbulb, marks, &rows, gutter_x, mouse);
        }

        // ---- Merge conflict actions, on each `<<<<<<<` line ----
        for c in active.conflicts.iter() {
            let Some(k) = drows.iter().position(|r| r.line == c.start && r.seg == 0) else { continue };
            let y = row_top(k);
            let marker = buf.line(c.start as usize).unwrap_or_default();
            let mut x = content_x + (visual_col(marker.trim_end_matches(['\n', '\r']), usize::MAX) as f32 + 3.0) * char_w;
            for (label, which) in [("Accept Current", 0u8), ("Accept Incoming", 1), ("Accept Both", 2)] {
                let tw = self.text.measure_width(label, font_size::SM, FontKind::Ui);
                let (bx, bw) = (x - 4.0, tw + 8.0);
                if bx + bw > clip_x1 {
                    break;
                }
                let hot = mouse.is_some_and(|(mx, my)| mx >= bx && mx < bx + bw && my >= y && my < y + line_height());
                if hot {
                    self.quads.push_rrect(bx, y + 2.0, bw, line_height() - 4.0, quad::all(radius::SM), th.bg_hover);
                }
                self.text.draw_text_kind(&self.queue, label, x, y + (line_height() - 14.0) * 0.5, font_size::SM, if hot { th.fg_text } else { th.fg_muted }, FontKind::Ui);
                self.push_zone(bx, y, bw, line_height(), OverlayHit::ConflictAction(c.start, which));
                x += tw + 18.0;
            }
        }

        // ---- Ghost text (Copilot inline suggestion) ----
        // First line inline after the cursor in faint text; further lines are
        // summarised so they don't overdraw real code.
        self.text.clip_x = text_clip;
        if let Some(g) = ghost {
            let (gl, gc) = buf.offset_to_line_col(g.offset);
            if let Some((y, x)) = caret_pos(buf, gl, gc) {
                let mut lines = g.text.lines();
                let first = lines.next().unwrap_or("");
                let more = lines.count();
                let shown = if more > 0 {
                    format!("{first}  ⋯ +{more} line{}", if more == 1 { "" } else { "s" })
                } else {
                    first.to_string()
                };
                self.text
                    .draw_text(&self.queue, &shown, x, y, self.font_size, th.fg_faint);
            }
        }

        // Inline git blame for the cursor line, after the code.
        // Text extensions put after a line (Error Lens' messages, markers):
        // drawn past the end of the line the decoration ends on.
        let mut taken: Vec<(u32, f32)> = Vec::new(); // line → next free x
        {
            for d in active.ext_decos.iter().filter(|d| !d.style.after_text.is_empty()) {
                let line = d.end.0;
                if line as usize >= buf.line_count() {
                    continue;
                }
                let len = buf.line(line as usize).map(|t| t.trim_end_matches(['\n', '\r']).chars().count()).unwrap_or(0);
                let Some((y, x_end)) = caret_pos(buf, line as usize, len) else { continue };
                let slot = taken.iter().position(|(l, _)| *l == line);
                let x = match slot {
                    Some(i) => taken[i].1,
                    None => x_end + char_w,
                };
                let avail = (clip_x1 - x - 8.0).max(0.0);
                if avail < 24.0 {
                    continue;
                }
                let shown = self.fit_ui(&d.style.after_text, font_size::SM, avail);
                let tw = self.text.measure_width(&shown, font_size::SM, FontKind::Ui);
                if let Some(bg) = d.style.after_background {
                    clip_rect(&mut self.quads, x - 2.0, y, tw + 4.0, line_height(), bg);
                }
                self.text.draw_text_kind(&self.queue, &shown, x, y + 3.0, font_size::SM, d.style.after_color.unwrap_or(th.fg_faint), FontKind::Ui);
                match slot {
                    Some(i) => taken[i].1 = x + tw + char_w,
                    None => taken.push((line, x + tw + char_w)),
                }
            }
        }
        // Problems at the end of their line (`lsp_view.rs`); notes follow.
        {
            let eol = |line: u32| -> Option<(f32, f32)> {
                let len = buf.line(line as usize).map(|t| t.trim_end_matches(['\n', '\r']).chars().count())?;
                caret_pos(buf, line as usize, len)
            };
            self.draw_inline_diagnostics(&extras.lsp_ui, active, &disp, &eol, &mut taken, (clip_x0, clip_x1), char_w);
        }
        // Notes of features (Live Values, profiler) after the line's end,
        // past any extension text there; blame follows them.
        let (note_popup, note_floats) = {
            let eol = |line: u32| -> Option<(f32, f32)> {
                let len = buf.line(line as usize).map(|t| t.trim_end_matches(['\n', '\r']).chars().count())?;
                caret_pos(buf, line as usize, len)
            };
            self.draw_line_notes(extras.line_notes, &active.path, &eol, &mut taken, (clip_x0, clip_x1), char_w, cursor_line, mouse)
        };
        if extras.inline_blame {
            if let Some(blame) = active.blame.as_ref() {
                if let Some(bl) = blame.get(cursor_line as usize) {
                    let len = buf.line(cursor_line as usize).map(|t| t.trim_end_matches(['\n', '\r']).chars().count()).unwrap_or(0);
                    if let Some((y, x_end)) = caret_pos(buf, cursor_line as usize, len) {
                        let end_x = taken.iter().find(|(l, _)| *l == cursor_line).map(|(_, x)| *x + char_w).unwrap_or(x_end + char_w * 3.0);
                        let now = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|d| d.as_secs() as i64)
                            .unwrap_or(0);
                        let label = bl.label(now);
                        let avail = (clip_x1 - end_x - 40.0).max(0.0);
                        if avail > 40.0 {
                            let shown = self.fit_ui(&label, font_size::SM, avail);
                            self.text.draw_text_kind(&self.queue, &shown, end_x, y + 3.0, font_size::SM, th.fg_faint, FontKind::Ui);
                            // Hovering it shows the commit (`blame_ui.rs`).
                            if focused {
                                let lw = self.text.measure_width(&shown, font_size::SM, FontKind::Ui);
                                self.diff_ui.blame_hot.push((end_x, y, lw, line_height(), cursor_line));
                            }
                        }
                    }
                }
            }
        }
        // Buffer text is done: everything from here on is UI.
        self.text.clip_x = None;

        // ---- Scrollbar (right edge of editor area) ----
        let (scroll_total, scroll_top) = if diff_drawn {
            (0, 0)
        } else if active.editor.soft_wrap() {
            (active.editor.total_rows(), active.editor.top_row())
        } else {
            (total_lines, active.editor.viewport.top_line)
        };
        if let Some(l) = self.scrollbar_layout(scroll_total, right_open) {
            if th.scrollbar_track[3] > 0.0 {
                self.quads
                    .push_rect(l.x, l.top, l.width, l.track_h, th.scrollbar_track);
            }
            let over_track = mouse.is_some_and(|(mx, my)| {
                mx >= l.x && mx < l.x + l.width && my >= l.top && my < l.top + l.track_h
            });
            let travel = (l.track_h - l.thumb_h).max(0.0);
            let frac = (scroll_top as f32 / l.max_top).clamp(0.0, 1.0);
            let thumb_y = l.top + frac * travel;
            const THUMB_INSET: f32 = 4.0;
            let thumb_w = (l.width - THUMB_INSET * 2.0).max(2.0);
            self.quads.push_rrect(
                l.x + THUMB_INSET,
                thumb_y,
                thumb_w,
                l.thumb_h,
                quad::all(thumb_w * 0.5),
                if over_track {
                    th.scrollbar_thumb_hover
                } else {
                    th.scrollbar_thumb
                },
            );
        }
        if let Some(heat) = extras.heat.filter(|hv| hv.path == active.path) {
            self.draw_heat_scrollbar(heat, scroll_total, total_lines, right_open);
        }

        // ---- Diagnostics ----
        let viewport_start = active.editor.viewport.top_line;
        let viewport_end = viewport_start + active.editor.viewport.height_rows;
        let mut err_count = 0u32;
        let mut warn_count = 0u32;
        // One gutter dot per line, in the colour of its worst problem (an
        // error and a warning on one line used to show the warning's).
        let mut worst_on_line: std::collections::HashMap<u32, u32> = std::collections::HashMap::new();
        for d in diagnostics.iter().filter(|d| !(d.unnecessary && d.severity == 4)) {
            let w = worst_on_line.entry(d.start_line).or_insert(d.severity);
            *w = (*w).min(d.severity);
        }
        for d in diagnostics {
            match d.severity {
                1 => err_count += 1,
                2 => warn_count += 1,
                _ => {}
            }
            // Unused code is faded instead (`lsp_view.rs`).
            if d.unnecessary && d.severity == 4 {
                continue;
            }
            let color = diag_color(d.severity, &th);
            let dy_start = d.start_line.max(viewport_start);
            let dy_end = d.end_line.min(viewport_end.saturating_sub(1).max(disp_last));
            if dy_start > dy_end {
                continue;
            }
            for line in dy_start..=dy_end {
                let Some(row) = row_of(line) else { continue };
                let y = row_top(row);
                let line_len = buf.line(line as usize).map(|t| t.trim_end_matches(['\n', '\r']).chars().count()).unwrap_or(0);
                let col_start = if line == d.start_line { d.start_col } else { 0 } as usize;
                let col_end = if line == d.end_line { d.end_col as usize } else { line_len };
                // A zero-width diagnostic still gets a cell's worth.
                for (ry, x0, x1, _) in range_rects(buf, line as usize, col_start, col_end.max(col_start)) {
                    let underline_y = ry + line_height() - DIAG_UNDERLINE_H - 1.0;
                    clip_rect(&mut self.quads, x0, underline_y, (x1 - x0).max(char_w), DIAG_UNDERLINE_H, color);
                }
                if line == d.start_line && drows[row].seg == 0 && worst_on_line.get(&line).is_none_or(|w| *w == d.severity) {
                    let bp_icon = icons::codicon("debug-breakpoint").map(|c| icons::Icon(&[], c)).unwrap_or(icons::Icon(&[], '\0'));
                    if active.breakpoints.contains(&line) {
                        // A breakpoint covers the dot's place: the problem
                        // shows as a badge on its upper right, ringed in the
                        // gutter's colour (glyphs over a glyph breakpoint,
                        // shapes over a shape one).
                        let (bx, by) = (gutter_x + 8.0 + RUN_SLOT_W + BREAKPOINT_DOT_SIZE - 1.0, y + line_height() * 0.5 - 4.0);
                        if bp_icon.1 != '\0' {
                            self.draw_icon(bp_icon, bx, by, 10.0, th.bg_gutter);
                            self.draw_icon(bp_icon, bx, by, 7.0, color);
                        } else {
                            self.quads.push_circle(bx, by, 3.5, th.bg_gutter);
                            self.quads.push_circle(bx, by, 2.5, color);
                        }
                    } else {
                        self.quads.push_circle(
                            gutter_x + 6.0 + RUN_SLOT_W + DIAG_GUTTER_DOT_W * 0.5,
                            y + line_height() * 0.5,
                            DIAG_GUTTER_DOT_W * 0.5,
                            color,
                        );
                    }
                }
            }
        }

        // ---- Diff tab: side by side / unified (`diff_tab_view.rs`) ----
        if diff_drawn {
            self.draw_diff_tab(active, active_idx, pane_group, focused, cursor_visible, mouse);
        }
        // ---- Picture (image tab) ----
        if active.image.is_some() {
            self.draw_image_view(active, pane_group);
            self.image_bars.push((active_idx, pane_group));
        }
        // ---- A PDF tab: its web view covers this (`pdf.rs`) ----
        if active.pdf.is_some() {
            let r = self.image_view_rect(pane_group);
            self.quads.push_rect(r.x, r.y, r.w, r.h, self.theme.bg_editor);
        }
        // ---- An extension's webview panel ----
        if let Some((id, _)) = active.webview.as_ref() {
            self.draw_webview_tab(*id, pane_group);
        }

        // ---- Mark the layer boundary ----
        // Everything pushed before this point renders in the "below text"
        // layer; everything after lives in the overlay layer that draws on
        // top of buffer text. This is what makes opaque dropdowns actually
        // obscure the editor instead of letting buffer text bleed through.
        self.begin_layer();
        // Unused code faded, deprecated struck through, over the text.
        self.draw_diag_tags(active, (viewport_start, disp_last), cursor_line, sel.is_empty(), &range_rects, (clip_x0, clip_x1));

        // ---- Breadcrumbs ----
        // Path of the active file relative to the workspace, one crumb per
        // segment, in the strip between the tabs and the text. Drawn above
        // the buffer's layer: with pixel scrolling the first row can slide
        // partly under this strip.
        {
            // This pane's strip, under its tabs (the well's shadows are
            // drawn once over all panes: `draw_pane_chrome`).
            let strip_y = self.ed_tab_y() + TAB_H;
            let strip_x = gutter_x;
            let strip_w = ed_right - gutter_x;
            self.quads
                .push_rect(strip_x, strip_y, strip_w, BREADCRUMB_H, th.bg_editor);
            self.edge_shadow(strip_x, strip_y, strip_w, 2, 7.0);
            self.quads.push_rect(
                strip_x,
                strip_y + BREADCRUMB_H - 1.0,
                strip_w,
                1.0,
                th.border,
            );
            let rel = active
                .path
                .strip_prefix(&tree.root)
                .unwrap_or(active.path.as_path());
            let mut segs: Vec<String> = rel
                .components()
                .filter_map(|c| c.as_os_str().to_str().map(str::to_string))
                .collect();
            // A webview panel is not a file: its title alone.
            if let Some((_, title)) = active.webview.as_ref() {
                segs = vec![title.clone()];
            }
            let mut cx = gutter_x + gutter_w + CONTENT_LEFT_PAD - 4.0;
            let cy = strip_y + BREADCRUMB_H * 0.5;
            // Left of the Run / Profile buttons when they show (text is
            // drawn above their opaque backing, so it must stop short).
            let run_left = extras.run_bar.filter(|_| focused && active.image.is_none() && active.webview.is_none() && active.diff.is_none()).and_then(|rb| self.run_buttons_left(rb, ed_right));
            let right_limit = run_left.map_or(ed_right - space::XL, |x| (x - space::LG).min(ed_right - space::XL));
            // Too long for the room: the leading folders give way first
            // (`… › deep › file.py`), so the file's name stays in view.
            if segs.len() > 1 {
                let w: Vec<f32> = segs.iter().map(|s| self.text.measure_width(s, font_size::SM, FontKind::Ui) + 16.0).collect();
                let room = right_limit - cx - (16.0 + space::XS);
                let ell = self.text.measure_width("…", font_size::SM, FontKind::Ui) + 16.0;
                let mut skip = 0;
                while skip + 1 < segs.len() && (if skip > 0 { ell } else { 0.0 }) + w[skip..].iter().sum::<f32>() - 16.0 > room {
                    skip += 1;
                }
                if skip > 0 {
                    segs.drain(..skip);
                    segs.insert(0, "…".to_string());
                }
            }
            let n = segs.len();
            // Which component of the path each segment shows (the `…`
            // stands for the deepest folder it hides): clicks open a
            // drop-down of its siblings (`outline_ui.rs`).
            let hidden = if segs.first().is_some_and(|s| s == "…") && active.webview.is_none() { rel.components().count() + 1 - n } else { 0 };
            let crumbs_live = active.webview.is_none() && active.diff.is_none() && active.image.is_none();
            for (i, seg) in segs.iter().enumerate() {
                let last = i + 1 == n;
                let color = if last { th.fg_text } else { th.fg_muted };
                if run_left.is_some() && cx + if last { 16.0 + space::XS } else { 0.0 } + 20.0 > right_limit {
                    break;
                }
                let seg_x0 = cx;
                if last {
                    self.draw_file_icon(seg, cx + 7.0, cy + 1.0, None);
                    cx += 16.0 + space::XS;
                }
                let avail = (right_limit - cx).max(20.0);
                let shown = self.fit_ui(seg, font_size::SM, avail);
                self.text.draw_text_kind(
                    &self.queue,
                    &shown,
                    cx,
                    strip_y + 5.0,
                    font_size::SM,
                    color,
                    FontKind::Ui,
                );
                cx += self.text.measure_width(&shown, font_size::SM, FontKind::Ui);
                if crumbs_live {
                    let comp = if hidden > 0 { if i == 0 { hidden - 1 } else { i - 1 + hidden } } else { i };
                    self.push_zone(seg_x0 - 4.0, strip_y, cx - seg_x0 + 8.0, BREADCRUMB_H, OverlayHit::Outline(crate::outline_ui::OutlineHit::CrumbPath(comp as u16)));
                }
                if !last {
                    self.draw_icon(icons::CHEVRON_RIGHT, cx + 8.0, cy + 1.0, 10.0, th.fg_faint);
                    cx += 16.0;
                }
                if cx > right_limit {
                    break;
                }
            }
            // A diff tab says what it compares, with the change counts.
            if let Some(d) = active.diff.as_ref() {
                // A diff drawn by `diff_tab_view.rs` counts its own model.
                let (added, removed) = self.diff_ui.frame(active.editor.buffer.id.0).map(diff_tab_view::frame_counts).unwrap_or((d.doc.added(), d.doc.removed()));
                let label = format!(
                    "{}   +{} −{}",
                    if let Some(c) = d.commit.as_deref() { c } else if d.review.is_some() { "Current ↔ Proposed by Claude" } else if d.staged { "HEAD ↔ Index (staged)" } else { "Index ↔ Working Tree" },
                    added,
                    removed
                );
                cx += space::LG;
                self.draw_icon(icons::DIFF, cx + 8.0, cy + 1.0, 16.0, th.fg_muted);
                cx += 16.0 + space::SM;
                self.text.draw_text_kind(&self.queue, &label, cx, strip_y + 5.0, font_size::SM, th.fg_muted, FontKind::Ui);
            }
            // Symbol path for the cursor: `› impl App › fn render`.
            let scopes = match Lang::from_path(&active.path).filter(|_| active.is_doc()) {
                Some(lang) => {
                    let ver = buf.version();
                    // The text above brought the tree up to this version
                    // already: syncing again would re-parse when a
                    // background parse landed in between.
                    if self.syntax.doc_key() == Some(active.uri.as_str()) || self.syntax.sync_rope(&active.uri, lang, ver, || buf.rope().clone()) {
                        let head = buf.selections.primary().head;
                        self.syntax.scopes_at(buf.offset_to_line_col(head).0 as usize)
                    } else {
                        Vec::new()
                    }
                }
                None => Vec::new(),
            };
            let n = scopes.len();
            for (i, sc) in scopes.iter().enumerate() {
                if cx + 40.0 > right_limit {
                    break;
                }
                self.draw_icon(icons::CHEVRON_RIGHT, cx + 8.0, cy + 1.0, 10.0, th.fg_faint);
                cx += 16.0;
                let avail = (right_limit - cx).max(20.0);
                let shown = self.fit_ui(&sc.label, font_size::SM, avail);
                let color = if i + 1 == n { th.fg_text } else { th.fg_muted };
                self.text.draw_text_kind(&self.queue, &shown, cx, strip_y + 5.0, font_size::SM, color, FontKind::Ui);
                let sw = self.text.measure_width(&shown, font_size::SM, FontKind::Ui);
                self.push_zone(cx - 4.0, strip_y, sw + 8.0, BREADCRUMB_H, OverlayHit::Outline(crate::outline_ui::OutlineHit::CrumbSym(i as u16, sc.start_line as u32)));
                cx += sw;
            }
        }

        // ---- Run / Run with Profiler, at the breadcrumbs' right end ----
        let run_tip = extras.run_bar.filter(|_| focused && active.image.is_none() && active.webview.is_none() && active.diff.is_none()).and_then(|rb| self.draw_run_buttons(rb, ed_right, mouse));

        // ---- Image tabs: zoom controls in the breadcrumb strip ----
        for (fi, g) in std::mem::take(&mut self.image_bars) {
            if let Some(f) = files.get(fi) {
                self.draw_image_toolbar(fi, f, g, mouse);
            }
        }
        // ---- Diff tabs: mode switch, sticky file header ----
        self.draw_diff_bars(files, mouse);
        if focused {
            self.draw_blame_card(mouse);
        }

        // ---- Sticky scroll ----
        // Headers of the definitions the viewport is inside (functions,
        // impls, classes…) stay pinned at the top, VS Code/Zed style. Drawn
        // in the overlay layer so they cover the code scrolling beneath, but
        // before every popup.
        if extras.sticky_scroll && (active.image.is_none() && active.webview.is_none() && !diff_drawn) && Lang::from_path(&active.path).is_some() {
            const MAX_STICKY: usize = 5;
            let top = active.editor.viewport.top_line as usize;
            // The pinned rows cover the first lines of the viewport, so the
            // set is recomputed for the line that ends up first beneath them.
            let mut stuck: Vec<crate::syntax::Scope> = Vec::new();
            for _ in 0..3 {
                let probe = top + stuck.len();
                let next: Vec<_> = self
                    .syntax
                    .scopes_at(probe)
                    .into_iter()
                    .enumerate()
                    .take_while(|(i, sc)| sc.start_line < top + i && sc.end_line > top + i)
                    .map(|(_, sc)| sc)
                    .take(MAX_STICKY)
                    .collect();
                let done = next.len() == stuck.len();
                stuck = next;
                if done {
                    break;
                }
            }
            // An expanded change or the inline assistant's field in the
            // first rows is never covered: only pinned rows above it stay.
            if let Some(&(v, _)) = self.inline_rows.iter().min_by_key(|r| r.0) {
                stuck.truncate(v as usize);
            }
            if !stuck.is_empty() {
                let right = self
                    .minimap_layout(right_open)
                    .map(|l| l.x)
                    .unwrap_or(clip_x1 - SCROLLBAR_W);
                let band_h = 4.0 + stuck.len() as f32 * line_height();
                self.quads.push_rect(gutter_x, editor_y0, right - gutter_x, band_h, th.bg_editor);
                for (i, sc) in stuck.iter().enumerate() {
                    let y = editor_y0 + 4.0 + i as f32 * line_height();
                    let hovered = mouse.is_some_and(|(mx, my)| mx >= gutter_x && mx < right && my >= y && my < y + line_height());
                    if hovered {
                        self.quads.push_rect(gutter_x, y, right - gutter_x, line_height(), th.bg_hover);
                    }
                    let num = (sc.start_line + 1).to_string();
                    let approx_w = num.len() as f32 * (self.font_size * 0.5);
                    self.text.draw_text(&self.queue, &num, gutter_x + gutter_w - approx_w - 8.0, y, self.font_size, th.fg_gutter);
                    let line = self.syntax.line_text(sc.start_line).unwrap_or_default();
                    let spans = self
                        .syntax
                        .highlight_range(sc.start_line..sc.start_line + 1)
                        .into_iter()
                        .next()
                        .unwrap_or_default();
                    self.text.clip_x = Some((clip_x0, right));
                    self.draw_code_line(&line, content_x, y, char_w, &spans, &[]);
                    self.text.clip_x = None;
                    self.push_zone(gutter_x, y, right - gutter_x, line_height(), OverlayHit::StickyLine(sc.start_line as u32));
                }
                // Hairline + soft shadow so the band reads as floating.
                self.quads.push_rect(gutter_x, editor_y0 + band_h, right - gutter_x, 1.0, th.border);
                for k in 0..4 {
                    let a = 0.10 - k as f32 * 0.025;
                    self.quads.push_rect(gutter_x, editor_y0 + band_h + 1.0 + k as f32, right - gutter_x, 1.0, [0.0, 0.0, 0.0, a]);
                }
            }
        }

        // ---- Find matches: in every pane showing the file searched ----
        if let Some(fb) = find.filter(|_| active.is_doc() && files.get(a.active_idx).is_some_and(|f| f.path == active.path)) {
            // Draw match highlights for the active file over visible range.
            let cw = char_w;
            let viewport_start = active.editor.viewport.top_line;
            let viewport_end = viewport_start + active.editor.viewport.height_rows;
            // Matches are in document order: only those touching the rows
            // on screen are looked at (all of them were, twice each, every
            // frame: 60+ ms with 100,000 matches).
            let rope = buf.rope();
            let lo = rope.line_to_char((viewport_start as usize).min(rope.len_lines()));
            let hi = if (viewport_end as usize) + 1 < rope.len_lines() { rope.line_to_char(viewport_end as usize + 1) } else { usize::MAX };
            // Find in selection: the range searched, tinted.
            if let (true, Some((sa, sb))) = (fb.in_selection, fb.scope) {
                let (sl, sc) = buf.offset_to_line_col(sa.min(buf.len_chars()));
                let (el, ec) = buf.offset_to_line_col(sb.min(buf.len_chars()));
                let tint = { let c = self.theme.selection; [c[0], c[1], c[2], c[3] * 0.45] };
                for line in sl.max(viewport_start as usize)..=el.min(viewport_end as usize) {
                    if row_of(line as u32).is_none() {
                        continue;
                    }
                    let line_len = buf.line(line).map(|t| t.trim_end_matches(['\n', '\r']).chars().count()).unwrap_or(0);
                    let cs = if line == sl { sc } else { 0 };
                    let ce = if line == el { ec } else { line_len + 1 };
                    for (y, x0, x1, _) in range_rects(buf, line, cs, ce) {
                        clip_rect(&mut self.quads, x0, y, (x1 - x0).max(2.0), line_height(), tint);
                    }
                }
            }
            let first = fb.matches.partition_point(|m| m.1 < lo);
            for (i, &(start_off, end_off)) in fb.matches.iter().enumerate().skip(first).take_while(|(_, m)| m.0 < hi) {
                let (sl, sc) = buf.offset_to_line_col(start_off);
                let (el, ec) = buf.offset_to_line_col(end_off);
                if (sl as u32) > viewport_end || (el as u32) < viewport_start {
                    continue;
                }
                for line in sl..=el {
                    if row_of(line as u32).is_none() {
                        continue;
                    }
                    let line_len = buf.line(line).map(|t| t.trim_end_matches(['\n', '\r']).chars().count()).unwrap_or(0);
                    let cs = if line == sl { sc } else { 0 };
                    let ce = if line == el { ec } else { line_len };
                    let color = if i == fb.current {
                        srgb(0xee, 0xcc, 0x33, 0xa0)
                    } else {
                        srgb(0xaa, 0x88, 0x22, 0x70)
                    };
                    for (y, x0, x1, _) in range_rects(buf, line, cs, ce) {
                        let _ = cw;
                        clip_rect(&mut self.quads, x0, y, (x1 - x0).max(2.0), line_height(), color);
                    }
                }
            }
        }

        // ---- Minimap ----
        // Drawn in the overlay layer so long lines pass underneath it rather
        // than bleeding through.
        if (active.image.is_none() && active.webview.is_none() && !diff_drawn) {
            self.draw_minimap(active, right_open, total_lines);
            if let Some(heat) = extras.heat.filter(|hv| hv.path == active.path) {
                self.draw_heat_minimap(heat, active, right_open, total_lines);
            }
        }
        let _ = (w, debug, tree);
        PaneOut { err_count, warn_count, cursor_line, cursor_col, sel, all_sels, total_lines, note_popup, note_floats, run_tip, disp, first_line_y, inline, drows, content_x, ed_right }
    }

    /// Everything after the panes: the status bar, the panels, the
    /// floating layers and the popups (they place themselves at the focused
    /// pane's caret, from `pane`).
    fn render_tail(&mut self, t: RenderTail<'_>, pane: PaneOut) {
        let RenderTail { files, active_idx, workspace_files, tree: _, hover, completion, palette, symbols, bottom, debug, chat, browser, settings, find, menu_bar, mouse, git, popups, sidebar, toasts, extras, mut tree_error } = t;
        let PaneOut { err_count, warn_count, cursor_line, cursor_col, sel, all_sels, total_lines, mut note_popup, note_floats, run_tip, disp, first_line_y, inline, drows, content_x, ed_right } = pane;
        let (w, h) = (self.lw(), self.lh());
        let th = self.theme;
        let char_w = self.text.monospace_char_width(self.font_size);
        let right_open = chat.is_some() || browser.is_some();
        let active = &files[active_idx];
        set_tab_cells(active.editor.tab_size());
        let inlays: &[InlayHint] = &active.inlays;
        let vcol = move |line: usize, text: &str, col: usize| -> usize {
            visual_col(text, col) + inlay_cells(line_inlays(inlays, line as u32), col, false)
        };
        let buf = &active.editor.buffer;
        let diagnostics = &active.diagnostics;

        // ---- Status bar (overlay layer so buffer text can't bleed) ----
        // Laid out as discrete segments rather than one pipe-joined string:
        // diagnostics and debug state cluster on the left, cursor position and
        // language on the right.
        let sb_y = h - STATUS_BAR_H;
        self.edge_shadow(0.0, sb_y, w, 3, 6.0);
        self.quads.push_rect(0.0, sb_y, w, STATUS_BAR_H, th.bg_status);
        self.quads.push_rect(0.0, sb_y, w, 1.0, th.border);
        self.quads.push_rect(0.0, sb_y + 1.0, w, 1.0, th.highlight());
        let sb_text_y = sb_y + 5.0;
        let sb_cy = sb_y + STATUS_BAR_H * 0.5;
        const SB_ICON: f32 = 13.0;
        const SB_GAP: f32 = 14.0;

        let mut lx = space::LG;
        // Vim command line (`:` / `/`) replaces the left cluster while open.
        let mut cmdline_open = false;
        if let Some(cl) = extras.vim.as_ref().and_then(|v| v.cmdline) {
            cmdline_open = true;
            let cw = self.text.monospace_char_width(font_size::MD);
            let text = format!("{}{}", cl.kind, cl.text);
            let box_w = (text.chars().count() as f32 * cw + space::XL * 2.0).max(280.0).min(w * 0.6);
            self.quads.push_rect(0.0, sb_y, box_w, STATUS_BAR_H, th.bg_input);
            self.quads.push_rect(0.0, sb_y, box_w, 1.0, th.border_focus);
            self.text.draw_text(&self.queue, &text, space::MD, sb_y + 4.0, font_size::MD, th.fg_text);
            let caret_x = space::MD + text.chars().count() as f32 * cw + 1.0;
            self.quads.push_rect(caret_x, sb_y + 4.0, CURSOR_W, STATUS_BAR_H - 8.0, th.cursor);
            self.ime_caret = Some((caret_x, sb_y + 4.0, STATUS_BAR_H - 8.0));
            lx = box_w + SB_GAP;
        }
        // Vim mode pill first when vim is on.
        if let (Some(v), false) = (extras.vim.as_ref(), cmdline_open) {
            let label = v.status.clone();
            let text_w = self.text.measure_width(&label, font_size::SM, FontKind::Ui);
            let pill_w = text_w + space::MD * 2.0;
            let pill_bg = if v.status.contains("INSERT") {
                th.git_added
            } else if v.status.contains("VISUAL") {
                th.warning
            } else if v.status.contains("REPLACE") {
                th.error
            } else {
                th.accent
            };
            let bg = [pill_bg[0], pill_bg[1], pill_bg[2], 0.28];
            self.quads.push_rrect(lx, sb_y + 3.0, pill_w, STATUS_BAR_H - 7.0, quad::all(radius::SM), bg);
            self.status_left(lx + space::MD, sb_text_y, &label, th.fg_text);
            lx += pill_w + SB_GAP;
        }
        // Branch first: it's the segment people glance at most. Clicking it
        // opens the branch picker.
        if let Some(branch) = &git.branch {
            let seg_x = lx - space::XS;
            let seg_w = self.text.measure_width(branch, font_size::SM, FontKind::Ui).min(180.0) + SB_ICON + space::XS * 3.0;
            if mouse.is_some_and(|(mx, my)| my >= sb_y && mx >= seg_x && mx < seg_x + seg_w) {
                self.quads.push_rect(seg_x, sb_y + 1.0, seg_w, STATUS_BAR_H - 1.0, th.bg_hover);
            }
            self.push_zone(seg_x, sb_y, seg_w, STATUS_BAR_H, OverlayHit::BranchPicker);
            self.draw_icon(icons::GIT_BRANCH, lx + SB_ICON * 0.5,
                sb_cy,
                SB_ICON,
                th.fg_muted,
            );
            lx += SB_ICON + space::XS;
            let shown = self.fit_ui(branch, font_size::SM, 180.0);
            lx = self.status_left(lx, sb_text_y, &shown, th.fg_status_text);
            // Sync: ↓behind ↑ahead (or Publish); click pulls then pushes.
            {
                lx += space::MD;
                let sync = match git.busy {
                    Some(b) => b.to_string(),
                    None if !git.has_upstream => "Publish".to_string(),
                    None if git.ahead == 0 && git.behind == 0 => String::new(),
                    None => format!("{}↓ {}↑", git.behind, git.ahead),
                };
                let tw = if sync.is_empty() { 0.0 } else { self.text.measure_width(&sync, font_size::SM, FontKind::Ui) + space::XS };
                let seg_x = lx - space::XS;
                let seg_w = SB_ICON + tw + space::XS * 3.0;
                if git.busy.is_none() && mouse.is_some_and(|(mx, my)| my >= sb_y && mx >= seg_x && mx < seg_x + seg_w) {
                    self.quads.push_rect(seg_x, sb_y + 1.0, seg_w, STATUS_BAR_H - 1.0, th.bg_hover);
                }
                if git.busy.is_none() {
                    self.push_zone(seg_x, sb_y, seg_w, STATUS_BAR_H, OverlayHit::GitRemote(crate::git::RemoteOp::Sync));
                }
                self.draw_icon(icons::SYNC, lx + SB_ICON * 0.5, sb_cy, SB_ICON, th.fg_muted);
                lx += SB_ICON + space::XS;
                if !sync.is_empty() {
                    lx = self.status_left(lx, sb_text_y, &sync, th.fg_status_text);
                }
            }
            let changed = git.files.len();
            if changed > 0 {
                let label = format!("  {} changed", changed);
                lx = self.status_left(lx, sb_text_y, &label, th.fg_faint);
            }
            lx += SB_GAP;
        }
        // The whole workspace's, as in the Problems tab.
        let (err_count, warn_count) = self.problem_totals.unwrap_or((err_count, warn_count));
        if err_count > 0 || warn_count > 0 {
            self.draw_icon(icons::ALERT_CIRCLE, lx + SB_ICON * 0.5,
                sb_cy,
                SB_ICON,
                if err_count > 0 { th.error } else { th.fg_faint },
            );
            lx += SB_ICON + space::XS;
            lx = self.status_left(lx, sb_text_y, &err_count.to_string(), th.fg_status_text);
            lx += space::LG;
            self.draw_icon(icons::ALERT_TRIANGLE, lx + SB_ICON * 0.5,
                sb_cy,
                SB_ICON,
                if warn_count > 0 { th.warning } else { th.fg_faint },
            );
            lx += SB_ICON + space::XS;
            lx = self.status_left(lx, sb_text_y, &warn_count.to_string(), th.fg_status_text);
        } else if !diagnostics.is_empty() {
            self.draw_icon(icons::INFO, lx + SB_ICON * 0.5, sb_cy, SB_ICON, th.info);
            lx += SB_ICON + space::XS;
            lx = self.status_left(
                lx,
                sb_text_y,
                &diagnostics.len().to_string(),
                th.fg_status_text,
            );
        } else {
            self.draw_icon(icons::CHECK_CIRCLE, lx + SB_ICON * 0.5,
                sb_cy,
                SB_ICON,
                th.fg_faint,
            );
            lx += SB_ICON;
        }
        lx += SB_GAP;

        // Claude is driving the session: say so, and what it did last.
        if let Some(note) = debug.and_then(|d| d.claude.as_deref()) {
            lx = self.draw_claude_debug_status(lx, sb_y, sb_text_y, note, mouse) + space::XS;
        }
        if let Some(state) = debug.map(|d| d.state) {
            let (label, tint) = match state {
                DebugState::Launching => ("Launching", th.fg_muted),
                DebugState::Running => ("Running", th.info),
                DebugState::Stopped => ("Paused", th.debug_stopped),
                DebugState::Terminated => ("Terminated", th.fg_faint),
            };
            let icon = match state {
                DebugState::Stopped => icons::PAUSE,
                DebugState::Terminated => icons::STOP,
                _ => icons::PLAY,
            };
            let text_w = self.text.measure_width(label, font_size::SM, FontKind::Ui);
            let pill_w = SB_ICON + space::XS + text_w + space::MD * 2.0;
            self.quads.push_rrect(
                lx,
                sb_y + 3.0,
                pill_w,
                STATUS_BAR_H - 7.0,
                quad::all(radius::SM),
                th.accent_soft,
            );
            self.draw_icon(icon, lx + space::MD + SB_ICON * 0.5,
                sb_cy,
                SB_ICON - 2.0,
                tint,
            );
            self.status_left(
                lx + space::MD + SB_ICON + space::XS,
                sb_text_y,
                label,
                tint,
            );
            lx += pill_w + SB_GAP;
        }

        lx = self.draw_timeline_chip(lx, sb_y, sb_text_y, sb_cy, extras.timeline, mouse);
        lx = self.draw_tests_chip(extras.tests, lx, sb_y, sb_text_y, sb_cy, mouse);
        // Claude conversations working or waiting (`threads_view`).
        lx = self.draw_threads_chip(lx, sb_y, sb_text_y, sb_cy, mouse);
        let bp_count: usize = files.iter().map(|f| f.breakpoints.len()).sum();
        if bp_count > 0 {
            self.quads
                .push_circle(lx + 5.0, sb_cy, 4.5, th.breakpoint);
            lx += 10.0 + space::XS;
            lx = self.status_left(lx, sb_text_y, &bp_count.to_string(), th.fg_status_text);
        }
        // Status bar items of extensions: left-aligned ones here, the
        // others in the right cluster.
        for (i, item) in extras.ext_status.iter().enumerate().filter(|(_, s)| !s.right) {
            let width = self.host_status_width(item);
            if lx + SB_GAP + width > w * 0.5 {
                break;
            }
            lx += SB_GAP;
            self.draw_host_status(i, item, lx, sb_y, sb_text_y, sb_cy, mouse);
            lx += width;
        }

        // Right cluster, laid out from the right edge inward.
        let mut rx = w - space::LG;
        // The Resource Meter chip sits at the edge (it is always there).
        if let Some(chip) = extras.resources {
            rx = self.draw_resource_chip(chip, rx, sb_y, sb_text_y, sb_cy, mouse);
            rx -= SB_GAP;
        }
        // A picture: its format, zoom (click for the list), size on disk
        // and dimensions take the place of the text segments.
        let picture = active.image.as_ref().filter(|v| v.is_ready());
        // A view of many files' changes (Project Diff, a commit, a
        // branch): how many files and lines it changes, not the line count
        // and language of its placeholder buffer.
        let multi_diff = self.diff_ui.frame(active.editor.buffer.id.0).filter(|f| f.multi).map(|f| (f.files.len(), f.files.iter().map(|e| e.model.added).sum::<usize>(), f.files.iter().map(|e| e.model.removed).sum::<usize>(), f.loading.is_some()));
        if let Some((n, added, removed, loading)) = multi_diff {
            if loading && n == 0 {
                rx = self.status_right(rx, sb_text_y, "Loading changes…", th.fg_faint);
            } else {
                rx = self.status_right(rx, sb_text_y, &format!("\u{2212}{removed}"), th.git_deleted);
                rx -= space::MD;
                rx = self.status_right(rx, sb_text_y, &format!("+{added}"), th.git_added);
                rx -= SB_GAP + space::MD;
                rx = self.status_right(rx, sb_text_y, &if n == 1 { "1 file changed".to_string() } else { format!("{n} files changed") }, th.fg_status_text);
            }
            rx -= SB_GAP + space::MD;
        } else if let Some(v) = picture {
            let rect = self.image_view_rect(self.focused_group);
            rx = self.status_right(rx, sb_text_y, &v.format, th.fg_status_text);
            rx -= SB_GAP + space::MD;
            let right = rx;
            rx = self.status_right(rx, sb_text_y, &v.zoom_label(rect), th.fg_status_text);
            if mouse.is_some_and(|(mx, my)| my >= sb_y && mx >= rx - space::SM && mx < right + space::SM) {
                self.quads.push_rect(rx - space::SM, sb_y + 1.0, right - rx + space::SM * 2.0, STATUS_BAR_H - 1.0, th.bg_hover);
            }
            self.push_zone(rx - space::SM, sb_y, right - rx + space::SM * 2.0, STATUS_BAR_H, OverlayHit::StatusImageZoom);
            rx -= SB_GAP + space::MD;
            rx = self.status_right(rx, sb_text_y, &crate::imageview::human_size(v.file_bytes), th.fg_faint);
            rx -= SB_GAP + space::MD;
            let mut dims = format!("{} × {}", v.w, v.h);
            if v.is_animated() {
                dims.push_str(&format!("  ·  frame {} / {}", v.frame + 1, v.frames.len()));
            }
            rx = self.status_right(rx, sb_text_y, &dims, th.fg_status_text);
            rx -= SB_GAP + space::MD;
        } else if active.image.is_none() && active.webview.is_none() && !extras.onb.welcome {
            // An extension's language goes by the name it declares.
            let lang_label = match self.grammar_language_name(&active.path).filter(|_| Lang::from_path(&active.path).is_none()) {
                Some(n) => n.to_string(),
                None => language_label(&active.path).to_string(),
            };
            let lang_right = rx;
            rx = self.status_right(rx, sb_text_y, &lang_label, th.fg_status_text);
            self.lsp_language_button(rx, lang_right, sb_y, mouse);
            rx -= SB_GAP + space::MD;
        }
        // Flutter: the run device (click to change) and, while an app is
        // being debugged, hot reload.
        if let Some(dev) = extras.flutter_device {
            let label = dev.unwrap_or("Finding devices…");
            let right = rx;
            rx = self.status_right(rx, sb_text_y, label, th.fg_status_text);
            rx -= 16.0 + space::XS;
            self.draw_icon(icons::DEVICE_MOBILE, rx + 8.0, sb_cy, 14.0, th.fg_status_text);
            self.push_zone(rx - space::XS, sb_y, right - rx + space::SM, STATUS_BAR_H, OverlayHit::StatusFlutterDevice);
            rx -= SB_GAP + space::MD;
            if extras.flutter_running {
                let right = rx;
                rx = self.status_right(rx, sb_text_y, "Hot Reload", th.warning);
                rx -= 16.0 + space::XS;
                self.draw_icon(icons::FLAME, rx + 8.0, sb_cy, 14.0, th.warning);
                self.push_zone(rx - space::XS, sb_y, right - rx + space::SM, STATUS_BAR_H, OverlayHit::StatusHotReload);
                rx -= SB_GAP + space::MD;
            }
        }
        // A running dev server / live preview: click to open it.
        if let Some(addr) = extras.web_server {
            let right = rx;
            rx = self.status_right(rx, sb_text_y, addr, th.fg_status_text);
            rx -= 16.0 + space::XS;
            self.draw_icon(icons::BROWSER, rx + 8.0, sb_cy, 14.0, th.git_added);
            self.push_zone(rx - space::XS, sb_y, right - rx + space::SM, STATUS_BAR_H, OverlayHit::StatusWebServer);
            rx -= SB_GAP + space::MD;
        }
        // Copilot inline completions: a sparkle and "Copilot", dimmed and
        // struck through when off; "not here" for a file that is never sent.
        if let Some((on, here)) = extras.inline_completions {
            let label = match (on, here) {
                (true, true) => "Copilot",
                (true, false) => "Copilot: not this file",
                (false, _) => "Copilot off",
            };
            let tint = if on && here { th.fg_status_text } else { th.fg_faint };
            let right = rx;
            if mouse.is_some_and(|(mx, my)| my >= sb_y && mx >= right - 150.0 && mx < right + space::SM) {
                let tw = self.text.measure_width(label, font_size::SM, FontKind::Ui) + 16.0 + space::XS;
                self.quads.push_rect(right - tw - space::SM, sb_y + 1.0, tw + space::SM * 2.0, STATUS_BAR_H - 1.0, th.bg_hover);
            }
            rx = self.status_right(rx, sb_text_y, label, tint);
            rx -= 16.0 + space::XS;
            self.draw_icon(icons::SPARKLE, rx + 8.0, sb_cy, 14.0, if on && here { th.accent } else { th.fg_faint });
            if !on {
                self.quads.push_rect(rx + 1.0, sb_cy, 14.0, 1.0, th.fg_faint);
            }
            self.push_zone(rx - space::XS, sb_y, right - rx + space::SM, STATUS_BAR_H, OverlayHit::StatusInlineCompletions);
            rx -= SB_GAP + space::MD;
        }
        // Language server: a dot (green running, amber busy, grey missing)
        // and its name, or what it is doing right now. Click to restart.
        // (In a narrow window it gets what the left cluster leaves.)
        if let Some((text, state)) = extras.lsp.filter(|_| rx - lx > SB_GAP + 60.0) {
            let shown = self.fit_ui(text, font_size::SM, 420.0f32.min(rx - lx - SB_GAP - space::SM - 6.0));
            let right = rx;
            rx = self.status_right(rx, sb_text_y, &shown, if state == 2 { th.fg_faint } else { th.fg_status_text });
            rx -= space::SM + 3.0;
            let dot = match state {
                0 => th.git_added,
                1 => th.warning,
                // Asleep (Resource Meter): calm, not an error.
                3 => th.info,
                _ => th.fg_faint,
            };
            self.quads.push_circle(rx, sb_y + STATUS_BAR_H * 0.5, 3.0, dot);
            rx -= 3.0;
            self.push_zone(rx - space::XS, sb_y, right - rx + space::SM, STATUS_BAR_H, OverlayHit::RestartLsp);
            rx -= SB_GAP + space::MD;
        }
        for (i, item) in extras.ext_status.iter().enumerate().filter(|(_, s)| s.right) {
            let width = self.host_status_width(item);
            if rx - width < w * 0.45 {
                break;
            }
            rx -= width;
            self.draw_host_status(i, item, rx, sb_y, sb_text_y, sb_cy, mouse);
            rx -= SB_GAP + space::MD;
        }
        if active.image.is_none() && active.webview.is_none() && multi_diff.is_none() && !extras.onb.welcome {
        // A narrow window: segments that would run into the left cluster
        // are left out rather than drawn over it — the line count first,
        // then indentation, then encoding; the caret position goes last.
        let spaces = active.editor.indent.label();
        let eol = active.editor.buffer.line_ending().label();
        let label = active.encoding.label();
        let pos = if all_sels.len() > 1 {
            format!("{} selections", all_sels.len())
        } else if !sel.is_empty() {
            let n = sel.end() - sel.start();
            format!("Ln {}, Col {} ({} selected)", cursor_line + 1, cursor_col + 1, n)
        } else {
            format!("Ln {}, Col {}", cursor_line + 1, cursor_col + 1)
        };
        let lines = if total_lines <= 1 { "1 line".to_string() } else { format!("{total_lines} lines") };
        let gap = SB_GAP + space::MD;
        let mut room = rx - (lx + SB_GAP);
        let mut show = [false; 5]; // spaces, encoding, position, lines, line ending
        for i in [2usize, 1, 4, 0, 3] {
            let text = [spaces.as_str(), label.as_str(), pos.as_str(), lines.as_str(), eol][i];
            let need = self.text.measure_width(text, font_size::SM, FontKind::Ui) + gap;
            if need <= room {
                room -= need;
                show[i] = true;
            }
        }
        if show[0] {
            // Clickable: the indentation menu (VS Code's "Select Action").
            let right = rx;
            rx = self.status_right(rx, sb_text_y, &spaces, th.fg_faint);
            self.push_zone(rx - space::XS, sb_y, right - rx + space::SM, STATUS_BAR_H, OverlayHit::StatusIndentation);
            rx -= gap;
        }
        if show[4] {
            // LF / CRLF: click to convert. CRLF stands out a little.
            let right = rx;
            let crlf = eol != "LF";
            rx = self.status_right(rx, sb_text_y, eol, if crlf { th.fg_status_text } else { th.fg_faint });
            self.push_zone(rx - space::XS, sb_y, right - rx + space::SM, STATUS_BAR_H, OverlayHit::StatusEndOfLine);
            rx -= gap;
        }
        // Encoding: always clickable (reopen with another one); spelled out
        // like VS Code.
        if show[1] {
            let right = rx;
            rx = self.status_right(rx, sb_text_y, &label, if active.encoding.is_default() { th.fg_faint } else { th.fg_status_text });
            self.push_zone(rx - space::XS, sb_y, right - rx + space::SM, STATUS_BAR_H, OverlayHit::StatusEncoding);
            rx -= gap;
        }
        if show[2] {
            rx = self.status_right(rx, sb_text_y, &pos, th.fg_status_text);
            rx -= gap;
        }
        if show[3] {
            rx = self.status_right(rx, sb_text_y, &lines, th.fg_faint);
        }
        }
        // Transient message (vim errors, `:reg`…) fills the middle.
        if let Some(msg) = extras.message {
            let avail = (rx - lx - space::XL).max(0.0);
            if avail > 60.0 {
                let shown = self.fit_ui(msg, font_size::SM, avail);
                self.status_left(lx + space::MD, sb_text_y, &shown, th.warning);
            }
        } else if active.image.is_none() && active.webview.is_none() && !extras.onb.welcome {
            // The problem at the caret (`lsp_view.rs`).
            self.draw_status_diagnostic(active, (cursor_line, cursor_col as u32), lx, rx, sb_y, sb_text_y, mouse);
        }

        // ---- Code Canvas: covers the editor area (tabs, text, minimap) ----
        if let Some(cv) = extras.canvas {
            self.draw_code_canvas(cv, mouse);
        }
        // ---- The Welcome page: the same place ----
        if extras.onb.welcome {
            self.draw_welcome(extras.onb, mouse);
        }

        // ---- Terminal panel (above status bar, full width of editor) ----
        if let Some(b) = bottom {
            let panel_y = h - STATUS_BAR_H - self.terminal_panel_h;
            let panel_x = self.sidebar_w;
            // Under the editor only: the side panel keeps its full height.
            let panel_w = w - self.sidebar_w - if right_open { self.chat_panel_w } else { 0.0 };
            self.draw_bottom_panel(panel_x, panel_y, panel_w, &b, files, mouse);
        }

        // ---- Browser panel (right side, shares the column with chat) ----
        let mut chip_popup = None;
        if let Some(b) = browser {
            let x = w - self.chat_panel_w;
            let y = TITLE_BAR_H;
            let panel_h = h - TITLE_BAR_H - STATUS_BAR_H;
            // Alone it has the column; with the chat open it is the left part.
            let bw = if chat.is_some() { self.cur_browser_w.min(self.chat_panel_w) } else { self.chat_panel_w };
            self.draw_browser_panel(x, y, bw, panel_h, b, mouse);
            chip_popup = self.draw_live_values_chip(extras.live_values, mouse);
        }

        // ---- Chat panel (right side, opaque overlay) ----
        if let Some(c) = chat {
            let cw = if browser.is_some() { self.cur_chat_w.min(self.chat_panel_w) } else { self.chat_panel_w };
            let x = w - cw;
            let y = TITLE_BAR_H;
            let panel_h = h - TITLE_BAR_H - STATUS_BAR_H;
            let ctx_name = if active.untitled {
                "Untitled".to_string()
            } else {
                active.path.file_name().and_then(|n| n.to_str()).unwrap_or("file").to_string()
            };
            self.draw_chat_panel(x, y, cw, panel_h, c, mouse, &ctx_name);
        }

        // Zen mode / centred layout: margins and the hidden chrome's bands.
        self.draw_zen_layer(w, h);
        // Jump labels over every pane's text.
        self.draw_jump_labels(files);
        // Floating layers from here on: each sits wholly above everything
        // before it, text included (panels' text can't bleed through).
        self.begin_layer();
        self.draw_timeline_float(extras.timeline, w, h, mouse);
        if let Some((cx, sy, name)) = self.bottom_tab_tip.take() {
            let tw = self.text.measure_width(name, font_size::XS, FontKind::UiMedium) + space::MD * 2.0;
            let (bx, by) = ((cx - tw * 0.5).clamp(space::XS, (w - tw - space::XS).max(space::XS)).round(), (sy - 26.0).round());
            self.quads.push_shadow(bx, by + 2.0, tw, 22.0, quad::all(radius::SM), 8.0, -1.0, th.shadow);
            self.quads.push_rrect_border(bx, by, tw, 22.0, quad::all(radius::SM), th.bg_overlay, th.border, 1.0);
            self.text.draw_text_kind(&self.queue, name, bx + space::MD, by + 5.0, font_size::XS, th.fg_text, FontKind::UiMedium);
        }
        if let Some((bx, by, msg)) = tree_error.take() {
            let bw = (self.sidebar_w - bx - space::SM).max(40.0);
            let lines = self.wrap_ui(&msg, font_size::SM, bw - 12.0);
            let bh = lines.len() as f32 * 16.0 + 8.0;
            self.quads.push_rrect_border(bx, by, bw, bh, quad::all(radius::SM), mix(th.bg_sidebar, th.error, 0.25), th.error, 1.0);
            for (i, l) in lines.iter().enumerate() {
                self.text.draw_text_kind(&self.queue, l, bx + 6.0, by + 4.0 + i as f32 * 16.0, font_size::SM, th.fg_text, FontKind::Ui);
            }
        }
        // ---- Overlays ----
        let buffer_xy = |line: u32, col: u32, line_text: &str| -> (f32, f32) {
            let row = disp.partition_point(|&l| l <= line).saturating_sub(1);
            let y = first_line_y + (row as u32 + inline.gap_at(drows.iter().position(|r| r.line >= line).unwrap_or(drows.len()))) as f32 * line_height();
            let x = content_x + vcol(line as usize, line_text, col as usize) as f32 * char_w;
            (x, y)
        };

        // The browser's page is a native view on top of everything we draw,
        // so popups and toasts keep to the editor's side of it.
        let popup_right = if browser.is_some() { w - self.chat_panel_w } else { w };
        // Line notes floated over long lines sit above the code, below
        // every popup.
        if !note_floats.is_empty() {
            if let Some(p) = self.draw_floating_notes(&note_floats, mouse) {
                note_popup = Some(p);
            }
            self.begin_layer();
        }
        // The suggestion list and its docs panel take precedence over a
        // hover (they would overlap, and VS Code hides hovers likewise).
        if let Some(hp) = hover.filter(|_| completion.is_none_or(|c| c.items.is_empty())) {
            let line_text = buf.line(hp.line as usize).unwrap_or_default();
            let (ax, ay) = buffer_xy(hp.line, hp.col, &line_text);
            // Problems first; the hovered word's extent lets the pointer
            // move from it into the box (`lsp_view.rs`).
            let (w0, w1) = lsp_view::word_cols(&line_text, hp.col);
            let word = (buffer_xy(hp.line, w0, &line_text).0, buffer_xy(hp.line, w1, &line_text).0);
            self.draw_lsp_hover(hp, ax, ay, word, popup_right, h, mouse);
        }
        if let Some((nx, ny, md)) = note_popup.as_ref() {
            self.draw_popup_text(*nx, *ny, popup_right, h, md);
        }
        // The debugger: toolbar, breakpoint editor, value under the pointer.
        if active.is_doc() || debug.is_some() {
            self.begin_layer();
            self.draw_debug_overlays(debug, extras.dbg, active, &buffer_xy, popup_right, h, mouse);
        }
        if let Some((rx, ry, md)) = run_tip.as_ref() {
            self.draw_popup_text(*rx, *ry, popup_right, h, md);
        }
        // The chip's popup drops into the browser strip (GPU-drawn, unlike
        // the page above it).
        if let Some((cx, cy, md)) = chip_popup.as_ref() {
            self.draw_popup_text(*cx, *cy, w, h, md);
        }

        if let Some(cp) = completion {
            let line_text = buf.line(cp.anchor_line as usize).unwrap_or_default();
            let (ax, ay) = buffer_xy(cp.anchor_line, cp.anchor_col, &line_text);
            self.draw_completion(ax, ay + line_height() + 2.0, popup_right, h, cp);
        }

        // Signature help sits *above* the line so it never covers what's
        // being typed.
        if let Some(sp) = popups.signature {
            let line_text = buf.line(sp.line as usize).unwrap_or_default();
            let (ax, ay) = buffer_xy(sp.line, sp.col, &line_text);
            self.draw_signature(ax, ay, popup_right, sp);
        }

        if let Some(rb) = popups.rename {
            let line_text = buf.line(rb.line as usize).unwrap_or_default();
            let (ax, ay) = buffer_xy(rb.line, rb.col, &line_text);
            self.draw_rename_box(ax, ay, popup_right, rb);
        }

        if let Some(m) = popups.code_actions {
            let line_text = buf.line(m.anchor_line as usize).unwrap_or_default();
            let (ax, ay) = buffer_xy(m.anchor_line, m.anchor_col, &line_text);
            self.draw_code_actions(ax, ay + line_height() + 2.0, popup_right, h, m, mouse);
        }

        // ---- Find overlay (top-right of the focused pane; its matches are
        // drawn by each pane showing the file: `draw_pane_body`) ----
        if let Some(fb) = find {
            // Floating input strip at top of editor area.
            let editor_right = ed_right - SCROLLBAR_W;
            self.draw_find_bar(editor_right, fb, mouse);
        }

        // ---- Timeline: restore confirmation (modal) ----
        if extras.timeline.confirm.is_some() {
            self.begin_layer();
            self.draw_timeline_confirm(extras.timeline, w, h, mouse);
        }

        // ---- Menu dropdown (above everything except palette/settings) ----
        self.begin_layer();
        if let Some(menu_idx) = menu_bar.open {
            if let Some(menu) = MENUS.get(menu_idx) {
                let mx = self.menu_label_x(menu_idx);
                self.draw_menu_dropdown(mx, MENU_BAR_H, menu, menu_bar.selected, mouse);
            }
        }

        // ---- Settings overlay ----
        self.begin_layer();
        if let Some((s, panel)) = settings {
            self.draw_settings_panel(w, h, s, panel, mouse);
        }

        // ---- Keyboard Shortcuts editor (`keymap_view.rs`) ----
        if self.keymap_editor.is_some() {
            self.begin_layer();
            self.draw_keymap_editor(w, h, mouse);
        }

        // ---- Extension detail sheet ----
        if sidebar.ext.detail.is_some() {
            self.begin_layer();
            self.draw_ext_detail(w, h, sidebar.ext, sidebar.ext_registry, mouse);
        }

        // ---- Clone, import, setup check, About (`onboarding_view.rs`) ----
        if extras.onb.sheet.is_some() {
            self.begin_layer();
            self.draw_onb_sheet(extras.onb, w, h, mouse);
        }

        // ---- Command palette (top-most overlay) ----
        self.begin_layer();
        if let Some(p) = palette {
            self.draw_palette(w, h, p, workspace_files, mouse);
        }

        // ---- ⌃Tab switcher / Open Recent (`tabs_view.rs`) ----
        if self.tab_popup.is_some() {
            self.begin_layer();
            self.draw_tab_popup(w, h, mouse);
        }

        // ---- Quick text finder (`search_view.rs`) ----
        if let Some(q) = sidebar.search.quick.as_ref() {
            self.begin_layer();
            self.draw_quick_finder(w, h, q, mouse);
        }

        // ---- Go to Symbol overlay ----
        self.begin_layer();
        if let Some(sp) = symbols {
            self.draw_symbol_panel(w, h, sp, mouse);
        }

        // ---- Context menu ----
        self.begin_layer();
        if let Some(m) = popups.ctx_menu {
            self.draw_ctx_menu(w, h, m, mouse);
        }

        // ---- Breadcrumb drop-down (`outline_view.rs`) ----
        if let Some(m) = extras.outline.crumbs {
            self.begin_layer();
            self.draw_crumb_menu(w, h, m, mouse);
        }

        // ---- Input-method composition (above everything it may cover) ----
        self.begin_layer();
        if self.ime_caret.is_none() {
            self.ime_caret = self.ime_editor_caret;
        }
        if let (Some(pre), Some((cx, cy, ch))) = (extras.preedit.filter(|p| !p.is_empty()), self.ime_caret) {
            self.draw_preedit(pre, cx, cy, ch, w);
        }

        // ---- Hover tips of the chrome, above what they explain ----
        if let Some((tx, ty, md)) = self.late_tip.take() {
            self.begin_layer();
            let lh = line_height();
            self.draw_popup_text(tx, ty + lh + 2.0, w, ty + lh + 2.0, &md);
        }

        // ---- An explorer entry being dragged: its name at the pointer ----
        if sidebar.explorer.ghost.is_some() {
            self.begin_layer();
            self.draw_explorer_ghost(sidebar.explorer);
        }

        // ---- Toasts (top-most, bottom-right; beside the Claude panel, not
        // over its prompt) ----
        self.begin_layer();
        let toast_right = if self.right_chat_on { w - self.chat_panel_w } else { popup_right };
        self.draw_toasts(toast_right, h, toasts);

        // ---- Submit ----
        let screen = [w, h];
        self.image.flush(
            &self.queue,
            ImageUniforms {
                size: [w, h],
                _pad: [0.0, 0.0],
                // Transparency checkerboard: two quiet tones of the canvas.
                check_a: mix(th.bg_editor, th.fg_text, if th.is_light { 0.03 } else { 0.07 }),
                check_b: mix(th.bg_editor, th.fg_text, if th.is_light { 0.14 } else { 0.17 }),
            },
        );
        self.quads.flush(
            &self.queue,
            QuadUniforms {
                size: screen,
                _pad: [self.scale, 0.0],
            },
        );
        // Glyph quads are placed in device pixels.
        self.text.flush(
            &self.queue,
            TextUniforms {
                size: [self.config.width as f32, self.config.height as f32],
                _pad: [0.0; 2],
            },
        );

        let acquire_t = std::time::Instant::now();
        let frame = match self.surface.get_current_texture() {
            Ok(f) => f,
            Err(e) => {
                if matches!(e, wgpu::SurfaceError::Lost | wgpu::SurfaceError::Outdated) {
                    self.surface.configure(&self.device, &self.config);
                } else {
                    tracing::warn!("surface acquire failed: {:?}", e);
                }
                // Nothing was drawn, but the frame buffers were written and
                // unmapped; get their mappings back for the next frame.
                self.quads.after_submit();
                self.text.after_submit();
                return;
            }
        };
        self.last_acquire_us = acquire_t.elapsed().as_micros() as u32;
        let view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("ide2 frame"),
            });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("main"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            // Two layered passes inside the same render pass: pre-overlay
            // (chrome + buffer + diagnostics + status bar + their text) then
            // overlay (hover/completion/terminal/chat/menu-dropdown + their
            // text). The split means overlay-layer quads correctly obscure
            // earlier text.
            // Layer by layer: shapes, then text. Layer 0 is the editor,
            // layer 1 the chrome panels (status bar, terminal, chat,
            // browser), then one layer per floating element.
            for i in 0..self.quads.layer_count() {
                self.layer_scissor(&mut pass, i);
                self.quads.record_layer(&mut pass, i);
                // A layer's bitmaps sit above its shapes and below its
                // text (labels drawn over a picture).
                self.image.record_layer(&mut pass, i as u32);
                self.text.record_layer(&mut pass, i);
            }
        }
        self.queue.submit(Some(encoder.finish()));
        frame.present();
        if self.gpu_tracing {
            let ms = crate::START.get().map_or(0, |t| t.elapsed().as_millis());
            Self::gpu_trace(&self.device, &format!("frame {} at {ms} ms", self.frame));
        }
        if self.frame == 1 {
            if let Some(t0) = crate::START.get() {
                tracing::info!("first frame presented {} ms after launch", t0.elapsed().as_millis());
            }
        }
        self.text.end_frame();

        if let Some(path) = self.pending_screenshot.take() {
            self.write_screenshot(&path);
        }
        // After every submit that draws from them (the screenshot included).
        self.quads.after_submit();
        self.text.after_submit();
    }

    /// Ask for the next presented frame to also be written to `path` as a
    /// PNG (`IDE2_SCREENSHOT=/tmp/x.png`). Re-records the frame into an
    /// offscreen texture that can be read back.
    pub fn request_screenshot(&mut self, path: std::path::PathBuf) {
        self.pending_screenshot = Some(path);
    }

    fn write_screenshot(&mut self, path: &Path) {
        let (w, h) = (self.config.width, self.config.height);
        let format = wgpu::TextureFormat::Bgra8Unorm;
        let tex = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("screenshot"),
            size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: self.config.format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let _ = format;
        let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
        let bpp = 4u32;
        let unpadded = w * bpp;
        let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let padded = unpadded.div_ceil(align) * align;
        let buf = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("screenshot readback"),
            size: (padded * h) as u64,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("screenshot") });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("screenshot"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            for i in 0..self.quads.layer_count() {
                self.layer_scissor(&mut pass, i);
                self.quads.record_layer(&mut pass, i);
                self.image.record_layer(&mut pass, i as u32);
                self.text.record_layer(&mut pass, i);
            }
        }
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo { texture: &tex, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            wgpu::TexelCopyBufferInfo {
                buffer: &buf,
                layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(padded), rows_per_image: Some(h) },
            },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
        self.queue.submit(Some(encoder.finish()));
        let slice = buf.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        let _ = self.device.poll(wgpu::PollType::Wait);
        if rx.recv().ok().and_then(|r| r.ok()).is_none() {
            tracing::warn!("screenshot: map failed");
            return;
        }
        let data = slice.get_mapped_range();
        let bgra = matches!(self.config.format, wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb);
        let mut rgba = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h as usize {
            let row = &data[y * padded as usize..y * padded as usize + unpadded as usize];
            for px in row.chunks(4) {
                if bgra {
                    rgba.extend_from_slice(&[px[2], px[1], px[0], 255]);
                } else {
                    rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
                }
            }
        }
        drop(data);
        buf.unmap();
        if let Ok(file) = std::fs::File::create(path) {
            let mut enc = png::Encoder::new(std::io::BufWriter::new(file), w, h);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            if let Ok(mut writer) = enc.write_header() {
                let _ = writer.write_image_data(&rgba);
                tracing::info!("screenshot written to {}", path.display());
            }
        }
    }

    /// Rows × columns of terminal that fit the bottom panel at its current
    /// size. The app resizes the shell's PTY to this every frame.
    pub fn terminal_grid_size(&mut self, right_open: bool) -> (u16, u16) {
        let cw = self.text.monospace_char_width(TERMINAL_FONT_SIZE).max(1.0);
        let panel_w = self.lw() - self.sidebar_w - if right_open { self.chat_panel_w } else { 0.0 };
        let cols = ((panel_w - TERMINAL_PAD_X * 2.0 - TERMINAL_SCROLL_W) / cw).floor();
        let rows = ((self.terminal_panel_h - TERMINAL_HEADER_H - TERMINAL_PAD_Y * 2.0) / TERMINAL_LINE_H).floor();
        (rows.clamp(2.0, 500.0) as u16, cols.clamp(10.0, 1000.0) as u16)
    }

    /// Terminal cell under a pixel, clamped to the grid (so a drag that
    /// leaves the panel keeps selecting along its edge).
    pub fn terminal_cell_at(&self, x: f32, y: f32) -> Option<(u16, u16)> {
        let (gx, gy, cw, ch, rows, cols) = self.terminal_grid?;
        let col = ((x - gx) / cw).floor().clamp(0.0, cols.saturating_sub(1) as f32) as u16;
        let row = ((y - gy) / ch).floor().clamp(0.0, rows.saturating_sub(1) as f32) as u16;
        Some((row, col))
    }

    /// Click zones registered by the last frame, as `(x, y, w, h, target)` —
    /// for the scripted-input test hook's `zones` step.
    pub fn debug_zones(&self) -> Vec<(f32, f32, f32, f32, String)> {
        self.overlay_zones.iter().map(|z| (z.x, z.y, z.w, z.h, format!("{:?}", z.hit))).collect()
    }

    /// Register a click zone for the overlay currently being drawn.
    fn push_zone(&mut self, x: f32, y: f32, w: f32, h: f32, hit: OverlayHit) {
        self.overlay_zones.push(OverlayZone { x, y, w, h, hit });
    }

    /// Draw a close affordance at an overlay's top-right corner and register
    /// its click zone. Every dismissible overlay uses this so the control looks
    /// and behaves the same everywhere.
    fn overlay_close_button(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        hit: OverlayHit,
        mouse: Option<(f32, f32)>,
    ) {
        const BTN: f32 = 24.0;
        let bx = x + w - BTN - space::MD;
        let by = y + space::MD;
        let hot = mouse
            .is_some_and(|(mx, my)| mx >= bx && mx < bx + BTN && my >= by && my < by + BTN);
        let th = self.theme;
        if hot {
            self.quads
                .push_rrect(bx, by, BTN, BTN, quad::all(radius::SM), th.bg_active);
        }
        self.draw_icon(icons::X, bx + BTN * 0.5,
            by + BTN * 0.5,
            13.0,
            if hot { th.fg_text } else { th.fg_faint },
        );
        self.push_zone(bx, by, BTN, BTN, hit);
    }

    /// Topmost overlay zone containing the point, or `None` if the click falls
    /// through to the chrome. Scans in reverse draw order so the overlay on top
    /// wins.
    pub fn hit_test_overlay(&self, x: f32, y: f32) -> Option<OverlayHit> {
        self.overlay_zones
            .iter()
            .rev()
            .find(|z| x >= z.x && x < z.x + z.w && y >= z.y && y < z.y + z.h)
            .map(|z| z.hit)
    }

    /// Draw a small uppercase panel-section label — the house style for
    /// headings inside the sidebar and panels.
    fn section_label(&mut self, x: f32, y: f32, text: &str) {
        let c = self.theme.fg_muted;
        self.text.draw_text_kind(
            &self.queue,
            text,
            x,
            y,
            font_size::XS,
            c,
            FontKind::UiBold,
        );
    }

    /// Paint a floating surface: drop shadow, rounded fill, hairline border.
    /// Every popup, dropdown, and overlay panel goes through this so elevation
    /// reads consistently instead of each one inventing its own border trick.
    fn surface(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, elev: (f32, f32, f32)) {
        let th = self.theme;
        let (blur, spread, dy) = elev;
        self.quads
            .push_shadow(x, y + dy, w, h, quad::all(r), blur, spread, th.shadow);
        self.quads.push_rrect_border(
            x,
            y,
            w,
            h,
            quad::all(r),
            th.bg_overlay,
            th.border_strong,
            1.0,
        );
        // Light catches the top edge of anything that floats.
        if w > r * 2.0 + 4.0 {
            self.quads.push_rect(x + r, y + 1.0, w - r * 2.0, 1.0, th.highlight());
        }
    }

    /// Draw `icon` centred on (`cx`, `cy`). `size` is the box the call site
    /// was laid out for; the glyph itself is drawn at the size the icon font
    /// was designed on (a 16 px grid, where its strokes land on whole
    /// pixels), or a multiple of half that for large icons.
    fn draw_icon(&mut self, icon: icons::Icon, cx: f32, cy: f32, size: f32, color: [f32; 4]) {
        if icon.1 == '\0' || !cfg!(all(target_os = "macos", not(feature = "cosmic"))) {
            icon.draw_centered(&mut self.quads, cx, cy, size, color);
            return;
        }
        let px = if size < 18.0 {
            16.0
        } else if size < 26.0 {
            24.0
        } else {
            32.0
        };
        self.draw_glyph(FontKind::Icons, icon.1, cx, cy, px, color);
    }

    /// The file-type icon for `name`, centred on (`cx`, `cy`). `tint`
    /// overrides the type's own colour (inactive tabs are drawn dim).
    fn draw_file_icon(&mut self, name: &str, cx: f32, cy: f32, tint: Option<[f32; 4]>) {
        // A file icon theme from an extension comes first; a tint means
        // "draw it receded" (an inactive tab, an ignored file).
        if self.draw_themed_file_icon(name, cx, cy, if tint.is_some() { 0.55 } else { 1.0 }) {
            return;
        }
        if !cfg!(all(target_os = "macos", not(feature = "cosmic"))) {
            icons::FILE.draw_centered(&mut self.quads, cx, cy, 14.0, tint.unwrap_or(self.theme.fg_muted));
            return;
        }
        // Every picture format the viewer opens gets the picture icon (the
        // icon table only knows the common ones).
        let is_picture = crate::imgdecode::is_image_path(Path::new(name));
        let (ch, rgb) = crate::file_icons::lookup(if is_picture { "x.png" } else { name });
        let color = tint.unwrap_or([((rgb >> 16) & 0xff) as f32 / 255.0, ((rgb >> 8) & 0xff) as f32 / 255.0, (rgb & 0xff) as f32 / 255.0, 1.0]);
        // Seti's glyphs fill about half their em box.
        self.draw_glyph(FontKind::FileIcons, ch, cx, cy, 22.0, color);
    }

    /// One glyph of an icon font with its em box centred on (`cx`, `cy`),
    /// on whole pixels.
    fn draw_glyph(&mut self, kind: FontKind, ch: char, cx: f32, cy: f32, px: f32, color: [f32; 4]) {
        let mut buf = [0u8; 4];
        let s = ch.encode_utf8(&mut buf);
        let x0 = (cx - px * 0.5).round();
        let y0 = (cy - px * 0.5).round();
        // `draw_text_kind` centres the face in a 1.3 em line box; both icon
        // fonts are all ascent, so this puts the em box's top at `y0`.
        let y = y0 - ((px * 1.3).round() - px) * 0.5;
        self.text.draw_text_kind(&self.queue, s, x0, y, px, color, kind);
    }

    /// A control that stands proud of its panel: the fill, a lit top edge
    /// and a shaded bottom edge.
    fn raised(&mut self, x: f32, y: f32, w: f32, h: f32, radii: quad::Radii, fill: [f32; 4]) {
        let th = self.theme;
        self.quads.push_rrect(x, y, w, h, radii, fill);
        let r = radii[0].max(2.0);
        if w > r * 2.0 + 2.0 && h > 6.0 {
            self.quads.push_rect(x + r, y, w - r * 2.0, 1.0, th.highlight());
            self.quads.push_rect(x + r, y + h - 1.0, w - r * 2.0, 1.0, th.shade());
        }
    }

    /// The shadow a raised panel casts on the surface beside it: a band
    /// `depth` px deep along an edge `len` px long, darkest at the edge.
    /// `dir`: 0 falls to the right of (`x`, `y`), 1 to the left, 2 downward,
    /// 3 upward.
    fn edge_shadow(&mut self, x: f32, y: f32, len: f32, dir: u8, depth: f32) {
        if len <= 0.0 {
            return;
        }
        let strength = if self.theme.is_light { 0.08 } else { 0.30 };
        let n = depth.max(1.0) as usize;
        for i in 0..n {
            let t = 1.0 - i as f32 / n as f32;
            let color = [0.0, 0.0, 0.0, strength * t * t];
            let o = i as f32;
            match dir {
                0 => self.quads.push_rect(x + o, y, 1.0, len, color),
                1 => self.quads.push_rect(x - 1.0 - o, y, 1.0, len, color),
                2 => self.quads.push_rect(x, y + o, len, 1.0, color),
                _ => self.quads.push_rect(x, y - 1.0 - o, len, 1.0, color),
            }
        }
    }

    /// Draw left-aligned status text at `x`; returns the x just past it.
    /// Width of an extension's status bar item: its text, with a 16px
    /// slot per `$(icon)`.
    fn host_status_width(&mut self, item: &crate::exthost::StatusItem) -> f32 {
        let mut width = 0.0;
        for seg in crate::exthost::status_segments(&item.text) {
            width += match seg {
                Ok(text) => self.text.measure_width(&text, font_size::SM, FontKind::Ui),
                Err(name) => if icons::codicon(&name).is_some() { 16.0 } else { 0.0 },
            };
        }
        width
    }

    /// Draw an extension's status bar item at `x`; clickable when it has
    /// a command.
    fn draw_host_status(&mut self, idx: usize, item: &crate::exthost::StatusItem, x: f32, sb_y: f32, text_y: f32, cy: f32, mouse: Option<(f32, f32)>) {
        let th = self.theme;
        let width = self.host_status_width(item);
        let color = item.color.unwrap_or(match item.level {
            2 => th.error,
            1 => th.warning,
            _ => th.fg_status_text,
        });
        if item.command.is_some() {
            if mouse.is_some_and(|(mx, my)| my >= sb_y && mx >= x - space::SM && mx < x + width + space::SM) {
                self.quads.push_rect(x - space::SM, sb_y + 1.0, width + space::SM * 2.0, STATUS_BAR_H - 1.0, th.bg_hover);
            }
            self.push_zone(x - space::SM, sb_y, width + space::SM * 2.0, STATUS_BAR_H, OverlayHit::HostStatus(idx));
        }
        let mut pen = x;
        for seg in crate::exthost::status_segments(&item.text) {
            match seg {
                Ok(text) => {
                    self.text.draw_text_kind(&self.queue, &text, pen, text_y, font_size::SM, color, FontKind::Ui);
                    pen += self.text.measure_width(&text, font_size::SM, FontKind::Ui);
                }
                Err(name) => {
                    if let Some(ch) = icons::codicon(&name) {
                        self.draw_glyph(FontKind::Icons, ch, pen + 8.0, cy, 16.0, color);
                        pen += 16.0;
                    }
                }
            }
        }
    }

    fn status_left(&mut self, x: f32, y: f32, text: &str, color: [f32; 4]) -> f32 {
        self.text.draw_text_kind(
            &self.queue,
            text,
            x,
            y,
            font_size::SM,
            color,
            FontKind::Ui,
        );
        x + self.text.measure_width(text, font_size::SM, FontKind::Ui)
    }

    /// Draw status text whose right edge lands on `right`; returns its left
    /// edge so the next segment can be placed further in.
    fn status_right(&mut self, right: f32, y: f32, text: &str, color: [f32; 4]) -> f32 {
        let tw = self.text.measure_width(text, font_size::SM, FontKind::Ui);
        let x = right - tw;
        self.text.draw_text_kind(
            &self.queue,
            text,
            x,
            y,
            font_size::SM,
            color,
            FontKind::Ui,
        );
        x
    }

    /// Hover popup. The language server sends markdown: fenced code (the
    /// signature) and prose (the docs). Code keeps the monospace face, prose
    /// wraps in the UI face, rules become hairlines — no raw backticks.
    fn draw_popup_text(&mut self, x: f32, y: f32, screen_w: f32, screen_h: f32, text: &str) {
        let max_inner = (POPUP_MAX_W - POPUP_PAD * 2.0).min(screen_w - 24.0).max(120.0);
        let Some(boxed) = self.layout_popup_text(text, max_inner) else { return };
        let popup_w = boxed.inner_w + POPUP_PAD * 2.0;
        let popup_h = boxed.inner_h + POPUP_PAD * 2.0;
        let px = x.min(screen_w - popup_w - 4.0).max(4.0);
        // Below the line when there is room, otherwise above it.
        let py = if y + popup_h > screen_h - 28.0 { (y - popup_h - line_height() - 6.0).max(4.0) } else { y };
        self.paint_popup_text(px, py, &boxed);
    }

    /// Markdown `text` broken into popup rows at most `max_inner` wide.
    fn layout_popup_text(&mut self, text: &str, max_inner: f32) -> Option<PopupText> {
        const MAX_ROWS: usize = 22;
        let char_w = self.text.monospace_char_width(POPUP_TEXT_SIZE);
        let adv = self.ui_advances(POPUP_TEXT_SIZE);
        let code_chars = ((max_inner / char_w) as usize).max(8);
        let mut md = Vec::new();
        render_markdown(text, ChatRole::Assistant, max_inner, &adv, code_chars, &mut md);
        // (style, text); the ```lang label rows are dropped, a rule keeps
        // its row but is drawn as a line.
        let mut rows: Vec<(LineStyle, String)> = md
            .into_iter()
            .filter(|l| !(l.style == LineStyle::Quote && l.text.starts_with("```")))
            .map(|l| (l.style, l.text))
            .collect();
        while rows.last().is_some_and(|(_, t)| t.trim().is_empty()) {
            rows.pop();
        }
        if rows.is_empty() {
            return None;
        }
        if rows.len() > MAX_ROWS {
            rows.truncate(MAX_ROWS);
            rows.push((LineStyle::Quote, "…".to_string()));
        }
        let is_rule = |st: LineStyle, t: &str| st == LineStyle::Quote && t.starts_with('─');
        let mut inner_w = 0.0f32;
        let mut inner_h = 0.0f32;
        for (i, (st, t)) in rows.iter().enumerate() {
            let w = match st {
                LineStyle::Code => t.chars().count() as f32 * char_w,
                _ if is_rule(*st, t) => 0.0,
                LineStyle::Heading => px_width(t, &adv) * 1.08,
                _ => px_width(t, &adv),
            };
            inner_w = inner_w.max(w);
            inner_h += POPUP_LINE_H + popup_gap_before(&rows, i);
        }
        let inner_w = (inner_w + 2.0).clamp(60.0, max_inner);
        Some(PopupText { rows, inner_w, inner_h })
    }

    /// Draw a laid-out popup with its top-left corner at (`px`, `py`).
    fn paint_popup_text(&mut self, px: f32, py: f32, boxed: &PopupText) {
        let th = self.theme;
        let rows = &boxed.rows;
        let is_rule = |st: LineStyle, t: &str| st == LineStyle::Quote && t.starts_with('─');
        let popup_w = boxed.inner_w + POPUP_PAD * 2.0;
        let popup_h = boxed.inner_h + POPUP_PAD * 2.0;
        self.surface(px, py, popup_w, popup_h, radius::MD, elevation::MED);
        self.text.clip_x = Some((px + 1.0, px + popup_w - POPUP_PAD * 0.5));
        let mut ry = py + POPUP_PAD;
        for (i, (st, t)) in rows.iter().enumerate() {
            ry += popup_gap_before(rows, i);
            let tx = px + POPUP_PAD;
            match st {
                _ if is_rule(*st, t) => {
                    self.quads.push_rect(px + 1.0, (ry + POPUP_LINE_H * 0.5).round(), popup_w - 2.0, 1.0, th.border_strong);
                }
                LineStyle::Code => self.text.draw_text(&self.queue, t, tx, ry, POPUP_TEXT_SIZE, th.fg_text),
                LineStyle::Heading => self.draw_rich_line(t, tx, ry, POPUP_TEXT_SIZE, th.fg_text, FontKind::UiBold, POPUP_LINE_H),
                LineStyle::Quote => self.draw_rich_line(t, tx, ry, POPUP_TEXT_SIZE, th.fg_faint, FontKind::Ui, POPUP_LINE_H),
                _ => self.draw_rich_line(t, tx, ry, POPUP_TEXT_SIZE, th.fg_muted, FontKind::Ui, POPUP_LINE_H),
            }
            ry += POPUP_LINE_H;
        }
        self.text.clip_x = None;
    }

    fn draw_completion(
        &mut self,
        x: f32,
        y: f32,
        screen_w: f32,
        screen_h: f32,
        cp: &CompletionPopup,
    ) {
        if cp.items.is_empty() {
            return;
        }
        let total = cp.items.len().min(COMPLETION_MAX_ROWS);
        let start = if cp.selected >= total {
            cp.selected - total + 1
        } else {
            0
        };
        let end = (start + total).min(cp.items.len());

        let char_w = self.text.monospace_char_width(POPUP_TEXT_SIZE);
        let max_chars = cp.items[start..end]
            .iter()
            .map(|it| {
                let detail = it.detail.as_deref().map(|d| completion_detail_short(d)).unwrap_or_default();
                it.label.chars().count()
                    + if !detail.is_empty() { detail.chars().count() + 3 } else { 0 }
            })
            .max()
            .unwrap_or(20) as f32;
        let inner_w = (max_chars * char_w).min(POPUP_MAX_W - POPUP_PAD * 2.0);
        let popup_w = inner_w + POPUP_PAD * 2.0;
        let popup_h = total as f32 * COMPLETION_ROW_H + POPUP_PAD;

        let px = x.min(screen_w - popup_w).max(4.0);
        let py = y.min(screen_h - popup_h).max(4.0);

        self.surface(px, py, popup_w, popup_h, radius::MD, elevation::MED);
        let th = self.theme;

        for (i, idx) in (start..end).enumerate() {
            let item = &cp.items[idx];
            let row_y = py + POPUP_PAD * 0.5 + i as f32 * COMPLETION_ROW_H;
            let selected = idx == cp.selected;
            if selected {
                self.quads.push_rrect(
                    px + space::XS,
                    row_y,
                    popup_w - space::MD,
                    COMPLETION_ROW_H,
                    quad::all(radius::SM),
                    th.bg_selected,
                );
            }
            let label_x = px + POPUP_PAD;
            self.text.draw_text(
                &self.queue,
                &item.label,
                label_x,
                row_y + 3.0,
                POPUP_TEXT_SIZE,
                if selected { th.fg_text } else { th.fg_muted },
            );
            if let Some(detail) = item.detail.as_deref().map(completion_detail_short) {
                if !detail.is_empty() {
                    let label_w = item.label.chars().count() as f32 * char_w + 12.0;
                    self.text.draw_text(
                        &self.queue,
                        &detail,
                        label_x + label_w,
                        row_y + 3.0,
                        POPUP_TEXT_SIZE,
                        th.fg_faint,
                    );
                }
            }
        }

        // Documentation of the highlighted item, beside the list (right if
        // it fits, else left, else below), as VS Code's "Read More" panel.
        let Some(item) = cp.items.get(cp.selected) else { return };
        let Some(doc) = completion_doc_markdown(item) else { return };
        let room_right = screen_w - (px + popup_w) - 8.0;
        let room_left = px - 8.0;
        let max_inner = COMPLETION_DOC_W - POPUP_PAD * 2.0;
        let Some(boxed) = self.layout_popup_text(&doc, max_inner) else { return };
        let doc_w = boxed.inner_w + POPUP_PAD * 2.0;
        let doc_h = boxed.inner_h + POPUP_PAD * 2.0;
        let (dx, dy) = if room_right >= doc_w {
            (px + popup_w + 4.0, py)
        } else if room_left >= doc_w {
            (px - doc_w - 4.0, py)
        } else {
            (px, py + popup_h + 4.0)
        };
        let dy = dy.min(screen_h - doc_h - 4.0).max(4.0);
        self.paint_popup_text(dx, dy, &boxed);
    }
}

impl Renderer {
    /// Draw the minimap: a scaled-down picture of the document, one 2px row
    /// per line, coloured from the same syntax spans the editor uses.
    ///
    /// Runs of identically-coloured, non-blank characters are merged into a
    /// single rect. Whitespace is skipped, which is what makes indentation
    /// legible in the strip.
    fn draw_minimap(&mut self, active: &OpenFile, chat_visible: bool, line_count: u32) {
        let Some(l) = self.minimap_layout(chat_visible) else {
            return;
        };
        let th = self.theme;
        // Full-strength syntax colors at 1px read as confetti. Blend every
        // color most of the way into the background so the strip reads as a
        // quiet document silhouette, the way Zed and VS Code render theirs.
        let mute = |c: [f32; 4]| -> [f32; 4] {
            const KEEP: f32 = 0.45;
            [
                th.bg_editor[0] + (c[0] - th.bg_editor[0]) * KEEP,
                th.bg_editor[1] + (c[1] - th.bg_editor[1]) * KEEP,
                th.bg_editor[2] + (c[2] - th.bg_editor[2]) * KEEP,
                1.0,
            ]
        };
        let palette: Vec<[f32; 4]> = th.syntax.iter().map(|&c| mute(c)).collect();
        let default_col = mute(th.fg_muted);

        self.quads.push_rect(l.x, l.top, l.w, l.h, th.bg_editor);
        self.quads.push_rect(l.x, l.top, 1.0, l.h, th.border);

        let total = line_count.max(1);
        let editor_rows = active.editor.viewport.height_rows.max(1);
        let top_line = active.editor.viewport.top_line;
        let (first, last) = Self::minimap_line_range(&l, active, total);
        self.ensure_highlight(active, first as usize..last as usize);

        // Viewport indicator: the slice of the document currently on screen.
        // Drawn as a wash plus hairline top/bottom edges so it stays visible
        // over both dense and empty regions.
        let vy = l.top + top_line.saturating_sub(first) as f32 * MINIMAP_ROW_H;
        // Only as tall as the lines actually on screen: a 3-line file shows a
        // 3-line box, not the whole editor's worth.
        let shown_rows = editor_rows.min(total.saturating_sub(top_line)).max(1);
        let vh = (shown_rows as f32 * MINIMAP_ROW_H).min(l.top + l.h - vy);
        if vh > 0.0 {
            self.quads.push_rect(l.x + 1.0, vy, l.w - 1.0, vh, th.bg_hover);
            self.quads
                .push_rect(l.x + 1.0, vy, l.w - 1.0, 1.0, th.border_strong);
            self.quads
                .push_rect(l.x + 1.0, vy + vh - 1.0, l.w - 1.0, 1.0, th.border_strong);
        }

        let max_cols = (l.w / MINIMAP_CHAR_W).floor() as usize;
        let buf = &active.editor.buffer;
        // Cell layout for lines with tabs or wide characters (the editor's).
        let mut lay: Vec<u32> = Vec::new();

        // Lines walked in order (a lookup and a copy per line cost about
        // a third of a pane's frame in a large file).
        let rope = buf.rope();
        let mut lines = rope.lines_at((first as usize).min(rope.len_lines()));
        for line_idx in first..last {
            let y = l.top + (line_idx - first) as f32 * MINIMAP_ROW_H;
            let Some(raw) = lines.next() else {
                break;
            };
            let raw: std::borrow::Cow<str> = raw.into();
            let line = raw.trim_end_matches(['\n', '\r']);
            if line.trim().is_empty() {
                continue;
            }
            // Borrowing `hl_cache` and `quads` at once is fine: they are
            // disjoint fields of `self`.
            let spans: &[HlSpan] = match &self.hl_cache {
                Some(c) => c.line(line_idx as usize),
                None => &[],
            };

            let mut run_start = 0usize;
            let mut run_len = 0usize;
            let mut run_color = default_col;
            let mut span_i = 0usize;

            let flush = |q: &mut SolidQuadPipeline, start: usize, len: usize, color: [f32; 4]| {
                if len == 0 {
                    return;
                }
                q.push_rect(
                    l.x + 1.0 + start as f32 * MINIMAP_CHAR_W,
                    y,
                    len as f32 * MINIMAP_CHAR_W,
                    MINIMAP_ROW_H - 0.5,
                    color,
                );
            };

            let simple = line.is_ascii() && !line.contains('\t');
            if !simple {
                ide_editor::cells::layout(line, tab_cells(), &mut lay);
            }
            for (col, ch) in line.chars().enumerate() {
                let (cell, w) = if simple { (col, 1) } else { (lay[col] as usize, (lay[col + 1] - lay[col]) as usize) };
                if cell >= max_cols {
                    break;
                }
                // Spans are sorted, so advance rather than search.
                while span_i < spans.len() && (spans[span_i].end as usize) <= col {
                    span_i += 1;
                }
                let color = if span_i < spans.len()
                    && (spans[span_i].start as usize) <= col
                    && col < (spans[span_i].end as usize)
                {
                    palette
                        .get(spans[span_i].kind as usize)
                        .copied()
                        .unwrap_or(default_col)
                } else {
                    default_col
                };

                if ch == ' ' || ch == '\t' {
                    flush(&mut self.quads, run_start, run_len, run_color);
                    run_len = 0;
                } else if w == 0 {
                    // A mark inside a cluster: drawn with it.
                } else if run_len > 0 && color == run_color && run_start + run_len == cell {
                    run_len += w;
                } else {
                    flush(&mut self.quads, run_start, run_len, run_color);
                    run_start = cell;
                    run_len = w;
                    run_color = color;
                }
            }
            flush(&mut self.quads, run_start, run_len, run_color);
        }
    }

    /// Bottom panel: a tab strip (Terminal | Problems) with a close button,
    /// then whichever tab is active.
    fn draw_bottom_panel(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        b: &BottomArgs<'_>,
        files: &[OpenFile],
        mouse: Option<(f32, f32)>,
    ) {
        let th = self.theme;
        self.quads
            .push_rect(x, y, w, self.terminal_panel_h, th.bg_terminal);
        self.edge_shadow(x, y, w, 3, 8.0);
        self.quads.push_rect(x, y, w, TERMINAL_HEADER_H, th.bg_title);
        // Top edge doubles as the drag handle for the panel splitter.
        self.quads.push_rect(x, y, w, 1.0, th.border);
        self.quads
            .push_rect(x, y + TERMINAL_HEADER_H - 1.0, w, 1.0, th.border);
        // The panel body swallows clicks so they don't reach the editor.
        self.push_zone(x, y, w, self.terminal_panel_h, OverlayHit::Consume);

        // Tabs.
        let problem_count: usize = files.iter().map(|f| f.diagnostics.len()).sum();
        let tabs: [(&str, icons::Icon, BottomTab, usize); 7] = [
            ("TERMINAL", icons::TERMINAL, BottomTab::Terminal, 0),
            ("PROBLEMS", icons::ALERT_CIRCLE, BottomTab::Problems, problem_count),
            ("OUTPUT", icons::LIST, BottomTab::Output, 0),
            ("DEBUG CONSOLE", icons::DEBUG_CONSOLE, BottomTab::DebugConsole, 0),
            ("TIMELINE", icons::HISTORY, BottomTab::Timeline, 0),
            ("RESOURCES", resources_view::PULSE, BottomTab::Resources, 0),
            ("HOT SPOTS", icons::FLAME, BottomTab::HotSpots, 0),
        ];
        let mut tx = x + space::MD;
        // Too narrow for every label (the browser panel beside it): the
        // tabs not showing keep only their icons; narrower still, the
        // active one too, then tighter; at the very least the close button
        // (and the terminal's kill / new buttons) stay on the strip, and
        // tabs that can't fit are left out (their shortcuts still work).
        let tb0 = TERMINAL_HEADER_H - 6.0;
        let reserve = tb0 + space::SM + if b.tab == BottomTab::Terminal { tb0 + space::XS + space::SM + 1.0 + space::MD + tb0 } else { 0.0 };
        // Room for at least one terminal tab while labels shrink; when even
        // the icons don't fit, the panels come first (the terminal's tabs
        // are left out, its + and kill buttons stay).
        let avail_min = w - space::MD - reserve;
        let avail = avail_min - if b.tab == BottomTab::Terminal { 44.0 } else { 0.0 };
        let badge_w = |s: &mut Self, n: usize| if n > 0 { s.text.measure_width(&n.to_string(), font_size::XS, FontKind::Ui) + space::SM } else { 0.0 };
        let widths = |s: &mut Self, level: u8| -> f32 {
            let mut sum = 0.0;
            for (l, _, t, n) in tabs.iter() {
                let labelled = level == 0 || (level == 1 && *t == b.tab);
                let pad = if level >= 3 { space::XS } else { space::MD };
                let lw = if labelled { space::SM + s.text.measure_width(l, font_size::XS, FontKind::UiMedium) } else { 0.0 };
                sum += pad * 2.0 + 16.0 + lw + badge_w(s, *n) + space::XS;
            }
            sum
        };
        let level: u8 = (0..3u8).find(|&l| widths(self, l) <= avail).unwrap_or(3);
        let pad = if level >= 3 { space::XS } else { space::MD };
        // Not even the tightest icons fit: a "…" button at the end lists the
        // tabs left out.
        let more_w = space::XS * 2.0 + 16.0 + space::XS + self.text.measure_width("7", font_size::XS, FontKind::Ui) + space::XS;
        let avail = if level >= 3 { avail_min } else { avail };
        let overflow = level >= 3 && widths(self, 3) > avail;
        let strip_end = x + space::MD + avail - if overflow { more_w + space::XS } else { 0.0 };
        let mut hidden: u8 = 0;
        let active_w = pad * 2.0 + 16.0 + tabs.iter().find(|t| t.2 == b.tab).map(|t| badge_w(self, t.3)).unwrap_or(0.0);
        let mut active_pending = true;
        self.bottom_tab_tip = None;
        for (ti, (label, icon, tab, badge)) in tabs.into_iter().enumerate() {
            let active = b.tab == tab;
            let full_label = label;
            let label = if level == 0 || (level == 1 && active) { label } else { "" };
            let lw = if label.is_empty() { -space::SM } else { self.text.measure_width(label, font_size::XS, FontKind::UiMedium) };
            let badge_s = if badge > 0 { badge.to_string() } else { String::new() };
            let bw = badge_w(self, badge);
            let tw = pad + 16.0 + space::SM + lw + bw + pad;
            // No room left: skip it (room is kept for the active tab, which
            // is always shown).
            if level >= 3 && !active && tx + tw + if active_pending { active_w + space::XS } else { 0.0 } > strip_end {
                hidden |= 1 << ti;
                continue;
            }
            if active {
                active_pending = false;
            }
            let hot = mouse.is_some_and(|(mx, my)| {
                mx >= tx && mx < tx + tw && my >= y && my < y + TERMINAL_HEADER_H
            });
            if active {
                // Underline marks the active tab.
                self.quads
                    .push_rect(tx, y + TERMINAL_HEADER_H - 2.0, tw, 2.0, th.accent);
            } else if hot {
                self.quads.push_rrect(
                    tx,
                    y + 3.0,
                    tw,
                    TERMINAL_HEADER_H - 6.0,
                    quad::all(radius::SM),
                    th.bg_hover,
                );
            }
            let tint = if active { th.fg_text } else { th.fg_muted };
            self.draw_icon(icon, tx + pad + 8.0, y + TERMINAL_HEADER_H * 0.5, 12.0, tint);
            self.text.draw_text_kind(
                &self.queue,
                label,
                tx + pad + 16.0 + space::SM,
                y + 5.0,
                font_size::XS,
                tint,
                FontKind::UiMedium,
            );
            // An icon alone: its name shows above it while pointed at.
            if hot && label.is_empty() {
                self.bottom_tab_tip = Some((tx + tw * 0.5, y, full_label));
            }
            if badge > 0 {
                self.text.draw_text_kind(
                    &self.queue,
                    &badge_s,
                    tx + pad + 16.0 + space::SM + lw + space::SM,
                    y + 5.0,
                    font_size::XS,
                    th.warning,
                    FontKind::Ui,
                );
            }
            self.push_zone(tx, y, tw, TERMINAL_HEADER_H, OverlayHit::BottomTab(tab));
            tx += tw + space::XS;
        }
        if hidden != 0 {
            let n = hidden.count_ones().to_string();
            let mw = space::XS * 2.0 + 16.0 + space::XS + self.text.measure_width(&n, font_size::XS, FontKind::Ui) + space::XS;
            let hot = mouse.is_some_and(|(mx, my)| mx >= tx && mx < tx + mw && my >= y && my < y + TERMINAL_HEADER_H);
            if hot {
                self.quads.push_rrect(tx, y + 3.0, mw, TERMINAL_HEADER_H - 6.0, quad::all(radius::SM), th.bg_hover);
                self.bottom_tab_tip = Some((tx + mw * 0.5, y, "More panels"));
            }
            let tint = if hot { th.fg_text } else { th.fg_muted };
            self.draw_icon(icons::MORE_HORIZONTAL, tx + space::XS + 8.0, y + TERMINAL_HEADER_H * 0.5, 12.0, tint);
            self.text.draw_text_kind(&self.queue, &n, tx + space::XS + 16.0 + space::XS, y + 5.0, font_size::XS, tint, FontKind::Ui);
            self.push_zone(tx, y, mw, TERMINAL_HEADER_H, OverlayHit::BottomTabMore(hidden));
            tx += mw + space::XS;
        }
        let tb = TERMINAL_HEADER_H - 6.0;
        let tbx = x + w - tb - space::SM;
        let tby = y + 3.0;
        // Terminal tabs (one per shell) after a divider, then `+`; on the
        // right, kill-terminal next to the panel's close button.
        if b.tab == BottomTab::Terminal {
            let hot_at = |bx: f32, bw: f32| mouse.is_some_and(|(mx, my)| mx >= bx && mx < bx + bw && my >= tby && my < tby + tb);
            let kx = tbx - tb - space::XS;
            if !b.terminals.is_empty() {
                let k_hot = hot_at(kx, tb);
                if k_hot {
                    self.quads.push_rrect(kx, tby, tb, tb, quad::all(radius::SM), th.bg_active);
                }
                self.draw_icon(icons::TRASH, kx + tb * 0.5, tby + tb * 0.5, 12.0, if k_hot { th.fg_text } else { th.fg_faint });
                self.push_zone(kx, tby, tb, tb, OverlayHit::KillTerminal);
            }
            let limit = kx - space::MD - tb - space::SM;
            tx += space::SM;
            self.quads.push_rect(tx, y + 7.0, 1.0, TERMINAL_HEADER_H - 14.0, th.border);
            tx += space::MD;
            let n = b.terminals.len();
            // Tabs share what room there is; labels shrink first.
            let room = (limit - tx).max(0.0);
            let max_tab = if n > 0 { (room / n as f32 - space::XS).clamp(44.0, 180.0) } else { 0.0 };
            for (i, label) in b.terminals.iter().enumerate() {
                let active = i == b.active_terminal;
                let lw = self.text.measure_width(label, font_size::XS, FontKind::Ui);
                let tw = (space::SM + 12.0 + space::SM + lw + space::SM + 14.0 + space::SM).min(max_tab);
                if tx + tw > limit {
                    break;
                }
                let hot = hot_at(tx, tw);
                if active {
                    self.quads.push_rrect(tx, tby, tw, tb, quad::all(radius::SM), th.bg_active);
                } else if hot {
                    self.quads.push_rrect(tx, tby, tw, tb, quad::all(radius::SM), th.bg_hover);
                }
                let tint = if active { th.fg_text } else { th.fg_muted };
                self.draw_icon(icons::TERMINAL, tx + space::SM + 6.0, tby + tb * 0.5, 12.0, tint);
                let label_x = tx + space::SM + 12.0 + space::SM;
                let avail = tw - (label_x - tx) - 14.0 - space::SM;
                let shown = self.fit_ui(label, font_size::XS, avail.max(8.0));
                self.text.draw_text_kind(&self.queue, &shown, label_x, y + 5.0, font_size::XS, tint, FontKind::Ui);
                self.push_zone(tx, tby, tw, tb, OverlayHit::TerminalTab(i));
                if active || hot {
                    let cx = tx + tw - space::SM - 7.0;
                    let c_hot = hot_at(cx - 7.0, 14.0);
                    if c_hot {
                        self.quads.push_rrect(cx - 7.0, tby + (tb - 14.0) * 0.5, 14.0, 14.0, quad::all(3.0), th.bg_hover);
                    }
                    self.draw_icon(icons::X, cx, tby + tb * 0.5, 10.0, if c_hot { th.fg_text } else { th.fg_faint });
                    self.push_zone(cx - 7.0, tby, 14.0, tb, OverlayHit::TerminalTabClose(i));
                }
                tx += tw + space::XS;
            }
            let p_hot = hot_at(tx, tb);
            if p_hot {
                self.quads.push_rrect(tx, tby, tb, tb, quad::all(radius::SM), th.bg_active);
            }
            self.draw_icon(icons::PLUS, tx + tb * 0.5, tby + tb * 0.5, 12.0, if p_hot { th.fg_text } else { th.fg_faint });
            self.push_zone(tx, tby, tb, tb, OverlayHit::NewTerminal);
        }
        let t_hot = mouse
            .is_some_and(|(mx, my)| mx >= tbx && mx < tbx + tb && my >= tby && my < tby + tb);
        if t_hot {
            self.quads
                .push_rrect(tbx, tby, tb, tb, quad::all(radius::SM), th.bg_active);
        }
        self.draw_icon(icons::X, tbx + tb * 0.5,
            tby + tb * 0.5,
            11.0,
            if t_hot { th.fg_text } else { th.fg_faint },
        );
        self.push_zone(tbx, tby, tb, tb, OverlayHit::CloseTerminal);

        match b.tab {
            BottomTab::Problems => {
                // The filter row on top (`problems_filter_view.rs`).
                let fh = match &b.problems_filter {
                    Some(f) if f.total > 0 => self.draw_problems_filter(x, y + TERMINAL_HEADER_H, w, self.terminal_panel_h - TERMINAL_HEADER_H, f, mouse),
                    _ => 0.0,
                };
                if b.problems.is_empty() && b.problems_filter.as_ref().is_some_and(|f| f.total > 0) {
                    self.text.draw_text_kind(&self.queue, "No problems match the filter", x + space::XXL + space::MD, y + TERMINAL_HEADER_H + fh + space::MD + 2.0, font_size::SM, th.fg_muted, FontKind::Ui);
                    return;
                }
                self.draw_problems(x, y + TERMINAL_HEADER_H + fh, w, self.terminal_panel_h - TERMINAL_HEADER_H - fh, b.problems, b.problems_scroll, b.ts_checking, mouse);
                return;
            }
            BottomTab::DebugConsole => {
                self.draw_debug_console(x, y + TERMINAL_HEADER_H, w, self.terminal_panel_h - TERMINAL_HEADER_H, b);
                return;
            }
            BottomTab::Output => {
                self.draw_output(x, y + TERMINAL_HEADER_H, w, self.terminal_panel_h - TERMINAL_HEADER_H, &b.output, mouse);
                return;
            }
            BottomTab::Timeline => {
                self.draw_timeline(x, y + TERMINAL_HEADER_H, w, self.terminal_panel_h - TERMINAL_HEADER_H, b.timeline, mouse);
                return;
            }
            BottomTab::Resources => {
                self.draw_resources(x, y + TERMINAL_HEADER_H, w, self.terminal_panel_h - TERMINAL_HEADER_H, b.resources, mouse);
                return;
            }
            BottomTab::HotSpots => {
                self.draw_hot_spots(x, y + TERMINAL_HEADER_H, w, self.terminal_panel_h - TERMINAL_HEADER_H, b.hot_spots.as_ref(), mouse);
                return;
            }
            BottomTab::Terminal => {}
        }
        let Some(snap) = b.terminal else {
            self.text.draw_text_kind(
                &self.queue,
                "Starting shell…",
                x + space::LG,
                y + TERMINAL_HEADER_H + space::MD,
                font_size::SM,
                th.fg_faint,
                FontKind::Ui,
            );
            return;
        };

        // Cell pitch: x advances by the measured monospace advance, y by
        // TERMINAL_LINE_H. Origin: top-left of the grid area.
        let cw = self.text.monospace_char_width(TERMINAL_FONT_SIZE);
        let grid_x0 = x + TERMINAL_PAD_X;
        let grid_y0 = y + TERMINAL_HEADER_H + TERMINAL_PAD_Y;
        let grid_h = snap.rows as f32 * TERMINAL_LINE_H;
        self.terminal_grid = Some((grid_x0, grid_y0, cw, TERMINAL_LINE_H, snap.rows, snap.cols));
        self.push_zone(x, y + TERMINAL_HEADER_H, w, self.terminal_panel_h - TERMINAL_HEADER_H, OverlayHit::TerminalBody);

        let light = th.is_light;
        let resolve = |c: TermColor| -> Option<[f32; 4]> {
            match c {
                TermColor::Fg => Some(th.fg_terminal),
                TermColor::Bg => None,
                TermColor::Indexed(i) => Some(if light { terminal::palette_light(i) } else { terminal::palette(i) }),
                TermColor::Rgb(r, g, b) => Some([r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0, 1.0]),
            }
        };
        let text_y_off = ((TERMINAL_LINE_H - (TERMINAL_FONT_SIZE * 1.3).round()) * 0.5).floor();
        // Text never runs under the scrollback indicator.
        self.text.clip_x = Some((x, x + w - TERMINAL_SCROLL_W));
        let mut run = String::new();
        for row in 0..snap.rows {
            let row_y = grid_y0 + row as f32 * TERMINAL_LINE_H;
            // Backgrounds first, merged into runs of one colour.
            let mut col = 0u16;
            while col < snap.cols {
                let cell = snap.cell(row, col);
                let bg = if cell.attrs & term_attr::SELECTED != 0 { Some(th.selection) } else { resolve(cell.bg) };
                let Some(bg) = bg else {
                    col += 1;
                    continue;
                };
                let start = col;
                while col < snap.cols {
                    let c = snap.cell(row, col);
                    let cbg = if c.attrs & term_attr::SELECTED != 0 { Some(th.selection) } else { resolve(c.bg) };
                    if cbg != Some(bg) {
                        break;
                    }
                    col += 1;
                }
                self.quads.push_rect(grid_x0 + start as f32 * cw, row_y, (col - start) as f32 * cw, TERMINAL_LINE_H, bg);
            }
            // Then text, in runs that share colour and style. Anything that
            // isn't plain ASCII is drawn alone in its own cell, so a glyph
            // from a fallback font can't push its neighbours off the grid.
            const STYLE: u8 = term_attr::BOLD | term_attr::ITALIC | term_attr::DIM | term_attr::UNDERLINE | term_attr::STRIKE;
            let mut col = 0u16;
            while col < snap.cols {
                let cell = snap.cell(row, col);
                if cell.ch == ' ' && cell.attrs & (term_attr::UNDERLINE | term_attr::STRIKE) == 0 {
                    col += 1;
                    continue;
                }
                let start = col;
                let style = cell.attrs & STYLE;
                run.clear();
                run.push(cell.ch);
                col += 1;
                if cell.ch.is_ascii() {
                    while col < snap.cols {
                        let c = snap.cell(row, col);
                        if !c.ch.is_ascii() || c.fg != cell.fg || c.attrs & STYLE != style {
                            break;
                        }
                        run.push(c.ch);
                        col += 1;
                    }
                }
                // A cell with a background but default-background text
                // (inverse video) falls back to the panel colour.
                let mut fg = resolve(cell.fg).unwrap_or(th.bg_terminal);
                if style & term_attr::DIM != 0 {
                    fg[3] *= 0.6;
                }
                let kind = if style & term_attr::BOLD != 0 {
                    FontKind::MonoBold
                } else if style & term_attr::ITALIC != 0 {
                    FontKind::MonoItalic
                } else {
                    FontKind::Mono
                };
                let rx = grid_x0 + start as f32 * cw;
                let trimmed = run.trim_end_matches(' ');
                if !trimmed.is_empty() {
                    self.text.draw_text_kind(&self.queue, trimmed, rx, row_y + text_y_off, TERMINAL_FONT_SIZE, fg, kind);
                }
                let rw = (col - start) as f32 * cw;
                if style & term_attr::UNDERLINE != 0 {
                    self.quads.push_rect(rx, row_y + TERMINAL_LINE_H - 2.0, rw, 1.0, fg);
                }
                if style & term_attr::STRIKE != 0 {
                    self.quads.push_rect(rx, row_y + (TERMINAL_LINE_H * 0.5).floor(), rw, 1.0, fg);
                }
            }
        }
        self.text.clip_x = None;
        if !snap.marks.is_empty() {
            self.draw_term_marks(snap, grid_x0, grid_y0, cw, TERMINAL_LINE_H, th.accent);
        }

        // Cursor: solid while the terminal has the keyboard, hollow otherwise.
        if let Some((crow, ccol, kind)) = snap.cursor {
            let cur_x = grid_x0 + ccol as f32 * cw;
            let cur_y = grid_y0 + crow as f32 * TERMINAL_LINE_H;
            if b.focused {
                self.ime_caret = Some((cur_x, cur_y, TERMINAL_LINE_H));
            }
            match (kind, b.focused) {
                (_, false) => {
                    self.quads.push_rrect_border(cur_x, cur_y, cw, TERMINAL_LINE_H, quad::all(1.5), [0.0; 4], th.terminal_cursor, 1.0);
                }
                (TermCursor::Beam, true) => self.quads.push_rect(cur_x, cur_y, 2.0, TERMINAL_LINE_H, th.terminal_cursor),
                (TermCursor::Underline, true) => {
                    self.quads.push_rect(cur_x, cur_y + TERMINAL_LINE_H - 2.0, cw, 2.0, th.terminal_cursor)
                }
                (TermCursor::Block, true) => {
                    self.quads.push_rrect(cur_x, cur_y, cw, TERMINAL_LINE_H, quad::all(1.5), th.terminal_cursor);
                    // Re-draw the character on top in the panel colour so
                    // it stays readable.
                    let cell = snap.cell(crow, ccol);
                    if cell.ch != ' ' {
                        let mut buf = [0u8; 4];
                        self.text.draw_text(&self.queue, cell.ch.encode_utf8(&mut buf), cur_x, cur_y + text_y_off, TERMINAL_FONT_SIZE, th.bg_terminal);
                    }
                }
            }
        }

        // Scrollback indicator: where the view sits in the history.
        if snap.history > 0 {
            let total = (snap.history + snap.rows as usize) as f32;
            let thumb_h = (grid_h * snap.rows as f32 / total).max(24.0).min(grid_h);
            let top_line = (snap.history - snap.display_offset.min(snap.history)) as f32;
            let travel = (grid_h - thumb_h).max(0.0);
            let ty = grid_y0 + travel * (top_line / snap.history as f32);
            let hot = snap.display_offset > 0 || mouse.is_some_and(|(mx, my)| mx >= x + w - TERMINAL_SCROLL_W - 4.0 && my >= grid_y0 && my < grid_y0 + grid_h);
            self.quads.push_rrect(
                x + w - TERMINAL_SCROLL_W + 2.0,
                ty,
                TERMINAL_SCROLL_W - 5.0,
                thumb_h,
                quad::all(3.0),
                if hot { th.scrollbar_thumb_hover } else { th.scrollbar_thumb },
            );
        }
        if let Some(f) = b.term_find.filter(|f| f.visible) {
            self.draw_term_find(x, y + TERMINAL_HEADER_H, w - TERMINAL_SCROLL_W, f, mouse);
        }
        if let Some(f) = b.term_assist {
            self.draw_term_assist(x, y + TERMINAL_HEADER_H, w - TERMINAL_SCROLL_W, f, mouse);
        }
    }

    /// Marked (uncommitted) input-method text at the caret: on an opaque
    /// chip so it reads over whatever follows the caret, underlined the way
    /// macOS marks composition.
    fn draw_preedit(&mut self, text: &str, x: f32, y: f32, h: f32, screen_w: f32) {
        let th = self.theme;
        let size = (h / 1.3).floor().clamp(10.0, self.font_size.max(10.0));
        let tw = self.text.measure_width(text, size, FontKind::Mono);
        let x = x.min(screen_w - tw - 4.0).max(0.0);
        self.quads.push_rrect(x - 1.0, y, tw + 3.0, h, quad::all(2.0), th.bg_editor);
        let ty = y + ((h - (size * 1.3).round()) * 0.5).floor();
        self.text.draw_text_kind(&self.queue, text, x, ty, size, th.fg_text, FontKind::Mono);
        self.quads.push_rect(x, y + h - 2.0, tw, 1.0, th.fg_text);
        self.quads.push_rect(x + tw, y, CURSOR_W, h, th.cursor);
    }

    /// Truncate `text` (UI font, `size`) with a trailing ellipsis so it fits in
    /// `max_w` pixels.
    fn fit_ui(&mut self, text: &str, size: f32, max_w: f32) -> String {
        if self.text.measure_width(text, size, FontKind::Ui) <= max_w {
            return text.to_string();
        }
        let chars: Vec<char> = text.chars().collect();
        let mut n = chars.len();
        while n > 1 {
            n -= 1;
            let mut cand: String = chars[..n].iter().collect();
            cand.push('…');
            if self.text.measure_width(&cand, size, FontKind::Ui) <= max_w {
                return cand;
            }
        }
        "…".to_string()
    }

    /// Bottom of the find bar while it shows (`draw_find_bar`: the top right
    /// of the focused pane): a native view there (a PDF tab) starts below
    /// it, or the bar would be drawn under the view.
    pub fn find_bar_bottom(&self, replace: bool) -> f32 {
        self.ed_top() + space::SM + 10.0 + if replace { 2.0 } else { 1.0 } * 26.0
    }

    /// `right` is the editor's right edge (the window's, or the side panel's
    /// left edge when one is open).
    fn draw_find_bar(&mut self, right: f32, fb: &FindBar, mouse: Option<(f32, f32)>) {
        let screen_w = right;
        // Within the pane: a narrow one gets a narrower bar, its field
        // shrinks, then the option toggles go, then the match count.
        let left = self.ed().0;
        let room = (right - left - space::SM * 2.0).max(120.0);
        let bar_w = (right - left - space::XL * 2.0).clamp(324.0, 484.0).min(room);
        #[allow(non_snake_case)]
        let BAR_W = bar_w;
        const ROW_H: f32 = 26.0;
        const TOGGLE_W: f32 = 24.0;
        const FIELD_MIN: f32 = 96.0;
        let show_toggles = BAR_W - 24.0 - 4.0 * TOGGLE_W - 150.0 >= FIELD_MIN;
        let show_count = show_toggles || BAR_W - 24.0 - 150.0 >= FIELD_MIN;
        let th = self.theme;
        let cw = self.text.monospace_char_width(12.0);

        let rows = if fb.replace_mode { 2 } else { 1 };
        let bar_h = 10.0 + rows as f32 * ROW_H;
        let x = (screen_w - BAR_W - space::XL).max(self.sidebar_w + space::XL).max(left + space::SM).min(right - BAR_W - space::SM).max(left);
        let y = self.ed_top() + space::SM;
        self.surface(x, y, BAR_W, bar_h, radius::MD, elevation::MED);
        self.push_zone(x, y, BAR_W, bar_h, OverlayHit::FindBarBody);
        self.overlay_close_button(x, y, BAR_W, OverlayHit::CloseFind, mouse);

        // Replace-mode chevron at the far left.
        {
            let cx = x + 10.0;
            let cy = y + 6.0 + 11.0;
            let icon = if fb.replace_mode { icons::CHEVRON_DOWN } else { icons::CHEVRON_RIGHT };
            self.draw_icon(icon, cx, cy, 12.0, th.fg_muted);
            self.push_zone(x + 2.0, y + 2.0, 18.0, ROW_H, OverlayHit::FindToggleReplace);
        }

        // Option toggles (Aa / ab / .* / in selection) right after the
        // field, then the count and prev/next arrows.
        let field_x = x + 24.0;
        let field_w = if show_toggles {
            BAR_W - 24.0 - 4.0 * TOGGLE_W - 150.0
        } else if show_count {
            BAR_W - 24.0 - 150.0
        } else {
            (BAR_W - 24.0 - 84.0 - space::SM).max(40.0)
        };
        let toggles_x = field_x + field_w + space::SM;
        let toggles: [(&str, bool, OverlayHit); 4] = [
            ("Aa", fb.case_sensitive, OverlayHit::FindToggleCase),
            ("ab", fb.whole_word, OverlayHit::FindToggleWord),
            (".*", fb.regex, OverlayHit::FindToggleRegex),
            ("", fb.in_selection, OverlayHit::FindToggleSelection),
        ];
        for (i, (label, on, hit)) in toggles.iter().enumerate().filter(|_| show_toggles) {
            let tx = toggles_x + i as f32 * TOGGLE_W;
            let ty = y + 5.0;
            let hovered = mouse.is_some_and(|(mx, my)| mx >= tx && mx < tx + TOGGLE_W && my >= ty && my < ty + 22.0);
            if *on || hovered {
                self.quads.push_rrect(
                    tx,
                    ty,
                    TOGGLE_W - 2.0,
                    22.0,
                    quad::all(radius::SM),
                    if *on { th.accent_soft } else { th.bg_hover },
                );
            }
            let color = if *on { th.fg_text } else { th.fg_muted };
            if label.is_empty() {
                // Find in selection: codicon `list-selection`.
                self.draw_icon(icons::Icon(icons::LIST.0, '\u{eb85}'), tx + (TOGGLE_W - 2.0) * 0.5, ty + 11.0, 16.0, color);
            } else {
                let lw = self.text.measure_width(label, font_size::SM, FontKind::Ui);
                self.text.draw_text_kind(&self.queue, label, tx + (TOGGLE_W - 2.0 - lw) * 0.5, ty + 4.0, font_size::SM, color, FontKind::Ui);
            }
            self.push_zone(tx, ty, TOGGLE_W, 22.0, *hit);
        }
        // Underline the ".*" toggle red when the pattern is invalid.
        if fb.regex && fb.regex_error && show_toggles {
            let tx = toggles_x + 2.0 * TOGGLE_W;
            self.quads.push_rect(tx + 3.0, y + 25.0, TOGGLE_W - 8.0, 2.0, th.error);
        }

        // Count label + prev/next arrows.
        let count_label = if fb.matches.is_empty() {
            if fb.query.is_empty() {
                String::new()
            } else if fb.regex_error {
                "Bad regex".to_string()
            } else {
                "No results".to_string()
            }
        } else {
            format!("{} of {}", fb.current + 1, fb.matches.len())
        };
        let count_label = if show_count { count_label } else { String::new() };
        let count_w = self.text.measure_width(&count_label, font_size::SM, FontKind::Ui);
        let arrows_x = x + BAR_W - 40.0 - 44.0;
        self.text.draw_text_kind(
            &self.queue,
            &count_label,
            arrows_x - count_w - space::SM,
            y + 8.0,
            font_size::SM,
            if fb.matches.is_empty() && !fb.query.is_empty() {
                th.warning
            } else {
                th.fg_muted
            },
            FontKind::Ui,
        );
        for (i, (icon, hit)) in [(icons::CHEVRON_UP, OverlayHit::FindPrev), (icons::CHEVRON_DOWN, OverlayHit::FindNext)].iter().enumerate() {
            let ax = arrows_x + i as f32 * 22.0;
            let hovered = mouse.is_some_and(|(mx, my)| mx >= ax && mx < ax + 20.0 && my >= y + 5.0 && my < y + 27.0);
            if hovered {
                self.quads.push_rrect(ax, y + 5.0, 20.0, 22.0, quad::all(radius::SM), th.bg_hover);
            }
            self.draw_icon(*icon, ax + 10.0, y + 16.0, 12.0, th.fg_muted);
            self.push_zone(ax, y + 5.0, 20.0, 22.0, *hit);
        }

        // One input field row. `focused` draws a blue border + caret.
        let draw_field =
            |this: &mut Self, row: usize, text: &str, field: FieldState, placeholder: &str, focused: bool| {
                let fy = y + 6.0 + row as f32 * ROW_H;
                this.quads.push_rrect_border(
                    field_x,
                    fy - 2.0,
                    field_w,
                    22.0,
                    quad::all(radius::SM),
                    th.bg_input,
                    if focused { th.border_focus } else { th.border },
                    1.0,
                );
                if text.is_empty() {
                    this.text.draw_text_kind(
                        &this.queue,
                        placeholder,
                        field_x + space::SM,
                        fy + 2.0,
                        font_size::SM,
                        th.fg_faint,
                        FontKind::Ui,
                    );
                }
                if !text.is_empty() || focused {
                    this.draw_field_line(field_x + space::SM, fy + 2.0, field_w - space::SM * 2.0, 15.0, text, field, 12.0, FontKind::Mono, th.fg_text, focused);
                }
            };

        draw_field(self, 0, &fb.query, fb.query_field, "Search", !fb.focus_replace);
        if fb.replace_mode {
            draw_field(self, 1, &fb.replace, fb.replace_field, "Replace  (Enter one · ⌘Enter all)", fb.focus_replace);
        }
    }

    fn draw_menu_dropdown(
        &mut self,
        x: f32,
        y: f32,
        menu: &crate::menu::Menu,
        selected: Option<usize>,
        mouse: Option<(f32, f32)>,
    ) {
        let items = menu.items;
        let h = items.len() as f32 * MENU_ITEM_H + space::MD;
        let w = MENU_DROPDOWN_W;
        self.floating.push((x, y, w, h));
        self.surface(x, y, w, h, radius::MD, elevation::MED);
        let th = self.theme;
        for (i, item) in items.iter().enumerate() {
            let iy = y + space::XS + i as f32 * MENU_ITEM_H;
            // The keyboard highlight, or else the row under the pointer.
            let hot = match selected {
                Some(s) => s == i,
                None => mouse.is_some_and(|(mx, my)| mx >= x && mx < x + w && my >= iy && my < iy + MENU_ITEM_H),
            };
            if hot {
                self.quads.push_rrect(
                    x + space::XS,
                    iy,
                    w - space::MD,
                    MENU_ITEM_H,
                    quad::all(radius::SM),
                    if selected.is_some() { th.bg_selected } else { th.bg_hover },
                );
            }
            let label = item.label();
            self.text.draw_text_kind(
                &self.queue,
                &label,
                x + MENU_LABEL_PAD,
                iy + 5.0,
                font_size::MD,
                if hot { th.fg_text } else { th.fg_muted },
                FontKind::Ui,
            );
            if let Some(sc) = item.shortcut() {
                let sc = sc.as_str();
                let sw = self.text.measure_width(sc, font_size::SM, FontKind::Ui);
                self.text.draw_text_kind(
                    &self.queue,
                    sc,
                    x + w - sw - MENU_LABEL_PAD,
                    iy + 6.0,
                    font_size::SM,
                    th.fg_faint,
                    FontKind::Ui,
                );
            }
        }
    }

    /// Hit-test the menu bar area. Returns `Some(MenuLabel(idx))` if the
    /// click was on a label, `Some(MenuItem(menu, item))` if inside an open
    /// dropdown, or None.
    /// Advance of each ASCII character in the UI font at `size`, for layout
    /// that has to wrap a lot of prose without shaping every candidate line.
    fn ui_advances(&mut self, size: f32) -> [f32; 128] {
        let key = (size * 100.0) as u32;
        if let Some((_, t)) = self.ui_adv.iter().find(|(k, _)| *k == key) {
            return **t;
        }
        let mut t = Box::new([0.0f32; 128]);
        let mut buf = [0u8; 4];
        let n = self.text.measure_width("n", size, FontKind::Ui);
        // Slot 1: the monospace advance inline code is drawn with.
        t[1] = self.text.monospace_char_width(size - 0.5);
        for c in 32u8..127 {
            let s = (c as char).encode_utf8(&mut buf);
            // A lone space has no ink to measure; take it from between
            // two letters.
            t[c as usize] = if c == b' ' {
                self.text.measure_width("n n", size, FontKind::Ui) - 2.0 * n
            } else {
                self.text.measure_width(s, size, FontKind::Ui)
            };
        }
        let out = *t;
        self.ui_adv.push((key, t));
        out
    }

    /// Text top for a code row starting at `row_y`: the font's own line box
    /// centered in the (configurable) editor line height.
    fn code_text_y(&self, row_y: f32) -> f32 {
        let text_h = (self.font_size * 1.3).round();
        row_y + ((line_height() - text_h) * 0.5).floor().max(0.0)
    }

    /// Start a new z-layer in both the shape and text pipelines.
    fn begin_layer(&mut self) {
        self.quads.mark_layer();
        self.text.mark_layer();
        self.image.set_layer(self.quads.layer_count() as u32 - 1);
    }

    /// Width of a menu-bar label's hover pill. Measured in the UI font the
    /// label is drawn with, so drawing and hit-testing agree.
    fn menu_label_w(&mut self, label: &str) -> f32 {
        self.text.measure_width(label, MENU_LABEL_FONT, FontKind::Ui).ceil() + MENU_LABEL_PAD_X * 2.0
    }

    /// Left edge of menu-bar label `idx`.
    fn menu_label_x(&mut self, idx: usize) -> f32 {
        let mut x = MENU_START_X;
        for m in MENUS.iter().take(idx) {
            x += self.menu_label_w(m.label) + MENU_GAP;
        }
        x
    }

    pub fn hit_test_menu(
        &mut self,
        x: f32,
        y: f32,
        menu_bar: &MenuBar,
    ) -> Option<HitTarget> {
        // Label row.
        if y < MENU_BAR_H && !self.native_menus {
            for i in 0..MENUS.len() {
                let mx = self.menu_label_x(i);
                if x >= mx && x < mx + self.menu_label_w(MENUS[i].label) {
                    return Some(HitTarget::MenuLabel(i));
                }
            }
            return Some(HitTarget::None);
        }
        // Open dropdown.
        if let Some(menu_idx) = menu_bar.open {
            let menu = &MENUS[menu_idx];
            let mx = self.menu_label_x(menu_idx);
            let dropdown_h = menu.items.len() as f32 * MENU_ITEM_H + 8.0;
            if x >= mx && x < mx + MENU_DROPDOWN_W
                && y >= MENU_BAR_H && y < MENU_BAR_H + dropdown_h
            {
                let item_idx = ((y - MENU_BAR_H - 4.0) / MENU_ITEM_H).floor() as i32;
                if item_idx >= 0 && (item_idx as usize) < menu.items.len() {
                    return Some(HitTarget::MenuItem(menu_idx, item_idx as usize));
                }
                return Some(HitTarget::None);
            }
        }
        None
    }

    /// Settings page: category list on the left, searchable rows with a
    /// title, a description and a live control on the right. The list
    /// scrolls by whole rows, so nothing is ever drawn half-clipped.
    fn draw_settings_panel(
        &mut self,
        screen_w: f32,
        screen_h: f32,
        s: &Settings,
        panel: &crate::settings::SettingsPanel,
        mouse: Option<(f32, f32)>,
    ) {
        use crate::settings::{Control, CATEGORIES, SCHEMA};
        const NAV_W: f32 = 196.0;
        const HEADER_H: f32 = 60.0;
        const FOOTER_H: f32 = 44.0;
        const ROW_H: f32 = 64.0;
        // Description lines a row shows before the rest is cut (hover shows it all).
        const DESC_LINES: usize = 4;
        const DESC_LINE_H: f32 = 15.0;
        let th = self.theme;
        let scrim = if th.is_light { srgb(0x1b, 0x1f, 0x26, 0x3d) } else { srgb(0x00, 0x00, 0x00, 0x8c) };
        // The page follows the window: at least 720 x 520 (less only in a
        // smaller window), at most 1100 wide, as tall as the window allows.
        let pw = (screen_w - 160.0).clamp(720.0, 1100.0).min(screen_w - 48.0).max(420.0);
        let ph = (screen_h - 96.0).max(520.0).min(screen_h - 48.0).max(260.0);
        let px = ((screen_w - pw) / 2.0).round();
        let py = ((screen_h - ph) / 2.0).max(24.0).round();
        let hot = |x: f32, y: f32, w: f32, h: f32| mouse.is_some_and(|(mx, my)| mx >= x && mx < x + w && my >= y && my < y + h);

        self.quads.push_rect(0.0, 0.0, screen_w, screen_h, scrim);
        self.push_zone(0.0, 0.0, screen_w, screen_h, OverlayHit::ModalBackdrop);
        self.surface(px, py, pw, ph, radius::LG, elevation::HIGH);
        self.push_zone(px, py, pw, ph, OverlayHit::Consume);

        // ---- Header: title + search field + close ----
        self.text.draw_text_kind(&self.queue, "Settings", px + space::XXL, py + 19.0, font_size::LG + 3.0, th.fg_text, FontKind::UiBold);
        let sw = (pw * 0.42).clamp(200.0, 360.0);
        let sx = px + pw - sw - 52.0;
        let sy = py + 14.0;
        let sh = 32.0;
        self.quads.push_rrect_border(sx, sy, sw, sh, quad::all(radius::MD), th.bg_input, th.border_focus, 1.0);
        self.draw_icon(icons::SEARCH, sx + 16.0, sy + sh * 0.5, 13.0, th.fg_muted);
        let qx = sx + 32.0;
        if panel.query.is_empty() {
            self.text.draw_text_kind(&self.queue, "Search settings", qx, sy + 8.0, font_size::MD, th.fg_faint, FontKind::Ui);
        }
        self.draw_field_line(qx, sy + 8.0, sw - 44.0, 17.0, &panel.query, panel.query_field, font_size::MD, FontKind::Ui, th.fg_text, true);
        self.overlay_close_button(px, py + 6.0, pw, OverlayHit::CloseSettings, mouse);
        self.quads.push_rect(px + 1.0, py + HEADER_H, pw - 2.0, 1.0, th.border);

        // ---- Category nav ----
        let body_top = py + HEADER_H + 1.0;
        let body_h = ph - HEADER_H - FOOTER_H - 1.0;
        self.quads.push_rect(px + NAV_W, body_top, 1.0, body_h, th.border);
        let searching = !panel.query.trim().is_empty();
        for (ci, name) in CATEGORIES.iter().enumerate() {
            let ry = body_top + space::LG + ci as f32 * 34.0;
            let rx = px + space::MD;
            let rw = NAV_W - space::MD * 2.0;
            let active = !searching && ci == panel.category;
            if active {
                self.quads.push_rrect(rx, ry, rw, 30.0, quad::all(radius::SM), th.bg_selected);
            } else if hot(rx, ry, rw, 30.0) {
                self.quads.push_rrect(rx, ry, rw, 30.0, quad::all(radius::SM), th.bg_hover);
            }
            self.text.draw_text_kind(&self.queue, name, rx + space::LG, ry + 7.0, font_size::MD, if active { th.fg_text } else { th.fg_muted }, if active { FontKind::UiMedium } else { FontKind::Ui });
            self.push_zone(rx, ry, rw, 30.0, OverlayHit::SettingCat(ci));
        }

        // ---- Rows ----
        let list_x = px + NAV_W + space::XXL;
        let list_r = px + pw - space::XXL;
        let rows = crate::settings::visible_settings(&panel.query, panel.category);
        let heading = if searching { format!("Results for \u{201c}{}\u{201d}", panel.query.trim()) } else { CATEGORIES[panel.category.min(CATEGORIES.len() - 1)].to_string() };
        self.text.draw_text_kind(&self.queue, &heading, list_x, body_top + space::LG + 2.0, font_size::LG, th.fg_text, FontKind::UiBold);
        let rows_top = body_top + 48.0;
        let rows_bottom = body_top + body_h - space::MD;
        // Each row as tall as its description (up to `DESC_LINES` lines):
        // `(control width, description lines, height)`. A choice's box is
        // as wide as its longest label needs.
        let layout: Vec<(f32, Vec<String>, f32)> = rows
            .iter()
            .map(|&idx| {
                let def = &SCHEMA[idx];
                let ctl_w = match def.control {
                    Control::Toggle => 40.0,
                    Control::Number { .. } => 112.0,
                    Control::Choice(opts) => {
                        let widest = opts.iter().map(|(_, l)| self.text.measure_width(l, font_size::MD, FontKind::Ui)).fold(0.0f32, f32::max);
                        (widest + 2.0 * 28.0 + space::LG).ceil().clamp(210.0, 300.0)
                    }
                    Control::Font(_) => 210.0,
                };
                let text_w = list_r - ctl_w - list_x - space::XL;
                let lines = self.wrap_ui(def.desc, font_size::SM, text_w);
                let n = lines.len().min(DESC_LINES) as f32;
                (ctl_w, lines, ROW_H.max(28.0 + n * DESC_LINE_H + 12.0))
            })
            .collect();
        // Scrolled by whole rows: the first row shown, no further than the
        // last screenful.
        let avail = rows_bottom - rows_top;
        let mut max_start = rows.len();
        let mut acc = 0.0;
        while max_start > 0 && acc + layout[max_start - 1].2 <= avail {
            acc += layout[max_start - 1].2;
            max_start -= 1;
        }
        let start = panel.scroll.min(max_start);
        let mut shown = 0;
        if rows.is_empty() {
            self.text.draw_text_kind(&self.queue, "No settings match.", list_x, rows_top + 8.0, font_size::MD, th.fg_faint, FontKind::Ui);
        }
        let mut ry = rows_top;
        for (k, &idx) in rows.iter().enumerate().skip(start) {
            let def = &SCHEMA[idx];
            let (ctl_w, ref lines, row_h) = layout[k];
            if ry + row_h > rows_bottom && k > start {
                break;
            }
            shown += 1;
            if k > start {
                self.quads.push_rect(list_x, ry - 1.0, list_r - list_x, 1.0, th.border);
            }
            let ctl_x = list_r - ctl_w;
            let text_w = ctl_x - list_x - space::XL;
            // Where a project, a language block or .editorconfig sets this
            // one: a pill after the title ("Project [python]: 2").
            let note = panel.overrides.iter().find(|(id, _, _)| id == def.id).map(|(_, src, v)| format!("{src}: {v}"));
            let note_w = note.as_ref().map_or(0.0, |n| (self.text.measure_width(n, font_size::SM, FontKind::Ui) + space::LG * 2.0).min(text_w * 0.6));
            let title = self.fit_ui(def.title, font_size::MD, text_w - if note_w > 0.0 { note_w + space::MD } else { 0.0 });
            self.text.draw_text_kind(&self.queue, &title, list_x, ry + 8.0, font_size::MD, th.fg_text, FontKind::UiMedium);
            if let Some(note) = &note {
                let nx = list_x + self.text.measure_width(&title, font_size::MD, FontKind::UiMedium) + space::MD;
                let note = self.fit_ui(note, font_size::SM, note_w - space::LG * 2.0);
                self.quads.push_rrect_border(nx, ry + 5.0, note_w, 20.0, quad::all(radius::FULL), th.bg_hover, th.warning, 1.0);
                self.text.draw_text_kind(&self.queue, &note, nx + space::LG, ry + 7.0, font_size::SM, th.warning, FontKind::Ui);
            }
            // The description on as many lines as it needs, up to
            // `DESC_LINES`; past that the last one ends in an ellipsis and
            // the pointer over it shows the whole text.
            let cut = lines.len() > DESC_LINES;
            for (li, line) in lines.iter().take(DESC_LINES).enumerate() {
                let line = if cut && li + 1 == DESC_LINES { self.fit_ui(&format!("{line} {}", lines[DESC_LINES..].join(" ")), font_size::SM, text_w) } else { line.clone() };
                self.text.draw_text_kind(&self.queue, &line, list_x, ry + 28.0 + li as f32 * DESC_LINE_H, font_size::SM, th.fg_muted, FontKind::Ui);
            }
            if cut && hot(list_x, ry + 26.0, text_w, DESC_LINES as f32 * DESC_LINE_H) {
                self.late_tip = Some((list_x, ry + 28.0 + DESC_LINES as f32 * DESC_LINE_H, def.desc.to_string()));
            }
            let cy = ry + ROW_H * 0.5;
            match def.control {
                Control::Toggle => {
                    let on = s.is_on(def.id);
                    let (tw, tht) = (40.0, 22.0);
                    let ty = cy - tht * 0.5;
                    self.quads.push_rrect(ctl_x, ty, tw, tht, quad::all(radius::FULL), if on { th.accent } else { th.bg_active });
                    let kx = if on { ctl_x + tw - tht + 2.0 } else { ctl_x + 2.0 };
                    self.quads.push_circle(kx + (tht - 4.0) * 0.5, cy, (tht - 4.0) * 0.5, if on { [1.0, 1.0, 1.0, 1.0] } else { th.fg_muted });
                    self.push_zone(ctl_x, ty, tw, tht, OverlayHit::SettingAct(idx, 0));
                }
                Control::Number { .. } => {
                    const B: f32 = 28.0;
                    let by = cy - B * 0.5;
                    self.quads.push_rrect_border(ctl_x, by, ctl_w, B, quad::all(radius::MD), th.bg_input, th.border, 1.0);
                    for (bx, d, icon) in [(ctl_x, -1i8, icons::MINUS), (ctl_x + ctl_w - B, 1i8, icons::PLUS)] {
                        if hot(bx, by, B, B) {
                            self.quads.push_rrect(bx + 2.0, by + 2.0, B - 4.0, B - 4.0, quad::all(radius::SM), th.bg_hover);
                        }
                        self.draw_icon(icon, bx + B * 0.5, cy, 12.0, th.fg_text);
                        self.push_zone(bx, by, B, B, OverlayHit::SettingAct(idx, d));
                    }
                    let v = s.value_label(def);
                    let vw = self.text.measure_width(&v, font_size::MD, FontKind::Ui);
                    self.text.draw_text_kind(&self.queue, &v, ctl_x + (ctl_w - vw) * 0.5, cy - 8.0, font_size::MD, th.fg_text, FontKind::Ui);
                }
                Control::Choice(_) | Control::Font(_) => {
                    // ‹ value ›  — click the arrows (or the body) to cycle.
                    const B: f32 = 28.0;
                    let by = cy - B * 0.5;
                    let body_hot = hot(ctl_x, by, ctl_w, B);
                    self.quads.push_rrect_border(ctl_x, by, ctl_w, B, quad::all(radius::MD), if body_hot { th.bg_hover } else { th.bg_input }, th.border, 1.0);
                    self.draw_icon(icons::CHEVRON_LEFT, ctl_x + 14.0, cy, 11.0, th.fg_muted);
                    self.draw_icon(icons::CHEVRON_RIGHT, ctl_x + ctl_w - 14.0, cy, 11.0, th.fg_muted);
                    let mut v = s.value_label(def);
                    if let Control::Font(code) = def.control {
                        if s.value(def.id).is_empty() {
                            let f = if code { &self.text.families().0 } else { &self.text.families().1 };
                            let name = f.trim_start_matches('.').to_string();
                            v = format!("Default ({name})");
                        }
                    }
                    let v = self.fit_ui(&v, font_size::MD, ctl_w - 2.0 * B);
                    let vw = self.text.measure_width(&v, font_size::MD, FontKind::Ui);
                    self.text.draw_text_kind(&self.queue, &v, ctl_x + (ctl_w - vw) * 0.5, cy - 8.0, font_size::MD, th.fg_text, FontKind::Ui);
                    self.push_zone(ctl_x, by, B, B, OverlayHit::SettingAct(idx, -1));
                    self.push_zone(ctl_x + B, by, ctl_w - B, B, OverlayHit::SettingAct(idx, 1));
                }
            }
            ry += row_h;
        }
        // Rows hidden above or below: a scrollbar at the list's edge and a
        // hint (the wheel, arrows, Page Up / Down, Home / End scroll).
        self.settings_list = (shown.max(1), max_start);
        if start > 0 || start + shown < rows.len() {
            let more = if start + shown < rows.len() { format!("{} more \u{2193}", rows.len() - start - shown) } else { format!("{} above \u{2191}", start) };
            let mw = self.text.measure_width(&more, font_size::SM, FontKind::Ui);
            self.text.draw_text_kind(&self.queue, &more, list_r - mw, body_top + space::LG + 4.0, font_size::SM, th.fg_faint, FontKind::Ui);
            let track = rows_bottom - rows_top;
            let n = rows.len().max(1) as f32;
            let thumb = (track * shown as f32 / n).max(24.0).min(track);
            let ty = rows_top + (track - thumb) * if max_start == 0 { 0.0 } else { start as f32 / max_start as f32 };
            let sx = px + pw - 12.0;
            self.quads.push_rrect(sx, rows_top, 5.0, track, quad::all(2.5), th.scrollbar_track);
            self.quads.push_rrect(sx, ty, 5.0, thumb, quad::all(2.5), if hot(sx - 4.0, rows_top, 13.0, track) { th.scrollbar_thumb_hover } else { th.scrollbar_thumb });
        }

        // ---- Footer ----
        let fy = py + ph - FOOTER_H;
        // Toasts keep above it while the page is open (`draw_toasts`).
        self.settings_footer = Some(fy);
        self.quads.push_rect(px + 1.0, fy, pw - 2.0, 1.0, th.border);
        let path = format!("{}", Settings::path().display());
        let path = self.fit_ui(&path, font_size::SM, pw - 460.0);
        self.text.draw_text_kind(&self.queue, &path, px + space::XL, fy + 14.0, font_size::SM, th.fg_faint, FontKind::Ui);
        let label = "Edit settings.json";
        let lw = self.text.measure_width(label, font_size::SM, FontKind::Ui) + space::XL * 2.0;
        let bx = px + pw - lw - space::LG;
        let by = fy + 8.0;
        self.quads.push_rrect(bx, by, lw, 28.0, quad::all(radius::MD), if hot(bx, by, lw, 28.0) { th.bg_active } else { th.bg_hover });
        self.text.draw_text_kind(&self.queue, label, bx + space::XL, by + 7.0, font_size::SM, th.fg_text, FontKind::Ui);
        self.push_zone(bx, by, lw, 28.0, OverlayHit::SettingsOpenJson);
        // The project's own file, beside it ("Create" when it has none).
        let plabel = if panel.project_file.is_some() { "Edit project settings" } else { "Create project settings" };
        let pw2 = self.text.measure_width(plabel, font_size::SM, FontKind::Ui) + space::XL * 2.0;
        let pbx = bx - pw2 - space::MD;
        self.quads.push_rrect(pbx, by, pw2, 28.0, quad::all(radius::MD), if hot(pbx, by, pw2, 28.0) { th.bg_active } else { th.bg_hover });
        self.text.draw_text_kind(&self.queue, plabel, pbx + space::XL, by + 7.0, font_size::SM, th.fg_text, FontKind::Ui);
        self.push_zone(pbx, by, pw2, 28.0, OverlayHit::SettingsOpenProjectJson);
        // The Keyboard category: the Keyboard Shortcuts editor.
        if !searching && CATEGORIES.get(panel.category) == Some(&"Keyboard") {
            let klabel = match crate::commands::Command::OpenKeyboardShortcuts.shortcut() {
                Some(k) => format!("Keyboard Shortcuts  {k}"),
                None => "Keyboard Shortcuts".to_string(),
            };
            let kw = self.text.measure_width(&klabel, font_size::SM, FontKind::Ui) + space::XL * 2.0;
            let kbx = pbx - kw - space::MD;
            self.quads.push_rrect(kbx, by, kw, 28.0, quad::all(radius::MD), if hot(kbx, by, kw, 28.0) { th.bg_active } else { th.accent });
            self.text.draw_text_kind(&self.queue, &klabel, kbx + space::XL, by + 7.0, font_size::SM, if hot(kbx, by, kw, 28.0) { th.fg_text } else { [1.0, 1.0, 1.0, 1.0] }, FontKind::UiMedium);
            self.push_zone(kbx, by, kw, 28.0, OverlayHit::Keymap(crate::keymap_editor::KmHit::Open));
        }
    }

    /// Font families offered by the settings page: "" (default) first, then
    /// installed candidates.
    pub fn font_options(&mut self, code: bool) -> Vec<String> {
        self.text.font_options(code)
    }

    fn draw_chat_panel(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        chat: &ChatPanel,
        mouse: Option<(f32, f32)>,
        ctx_name: &str,
    ) {
        // Opaque background, then a hairline on the shared edge with the editor.
        let th = self.theme;
        self.quads.push_rect(x, y, w, h, th.bg_chat);
        self.quads.push_rect(x, y, 1.0, h, th.border);
        // Header.
        self.quads.push_rect(x, y, w, CHAT_HEADER_H, th.bg_title);
        self.quads
            .push_rect(x, y + CHAT_HEADER_H - 1.0, w, 1.0, th.border);
        self.draw_icon(icons::SPARKLE, x + space::XL,
            y + CHAT_HEADER_H * 0.5,
            14.0,
            th.accent,
        );
        self.push_zone(x, y, w, h, OverlayHit::Consume);

        // Provider name doubles as the switch between Claude and Copilot.
        let prov = chat.provider.label();
        let prov_x = x + space::XXL + space::XS;
        let prov_w = self.text.measure_width(prov, font_size::MD, FontKind::UiBold) + space::LG;
        let prov_y = y + (CHAT_HEADER_H - 20.0) * 0.5;
        let prov_hot = mouse.is_some_and(|(mx, my)| {
            mx >= prov_x && mx < prov_x + prov_w && my >= prov_y && my < prov_y + 20.0
        });
        if prov_hot {
            self.quads.push_rrect(
                prov_x,
                prov_y,
                prov_w,
                20.0,
                quad::all(radius::SM),
                th.bg_hover,
            );
        }
        self.text.draw_text_kind(
            &self.queue,
            prov,
            prov_x + space::SM,
            y + 9.0,
            font_size::MD,
            th.fg_text,
            FontKind::UiBold,
        );
        self.push_zone(prov_x, prov_y, prov_w, 20.0, OverlayHit::ToggleAiProvider);

        // Model chip, right of the provider — Copilot only. Claude's model
        // sits with the other per-message choices under the prompt.
        let is_claude = matches!(chat.provider, crate::ai::Provider::Claude);
        // How full the context window is, once known.
        if let (true, Some(pct)) = (is_claude, chat.context_pct) {
            let label = format!("{pct}% context");
            let tint = if pct >= 85 { th.error } else if pct >= 60 { th.warning } else { th.fg_faint };
            self.text.draw_text_kind(&self.queue, &label, prov_x + prov_w + space::SM, y + 10.0, font_size::XS, tint, FontKind::Ui);
        }
        let model = chat.model_label();
        let model_x = prov_x + prov_w + space::XS;
        // Label + padding + room for the disclosure chevron.
        let model_w = (self.text.measure_width(&model, font_size::SM, FontKind::Ui)
            + space::XL
            + 12.0)
            .min((x + w - 90.0) - model_x);
        if model_w > 40.0 && !is_claude {
            let m_hot = mouse.is_some_and(|(mx, my)| {
                mx >= model_x && mx < model_x + model_w && my >= prov_y && my < prov_y + 20.0
            });
            self.quads.push_rrect(
                model_x,
                prov_y,
                model_w,
                20.0,
                quad::all(radius::SM),
                if m_hot { th.bg_active } else { th.bg_hover },
            );
            let shown = self.fit_ui(&model, font_size::SM, model_w - space::XL - 12.0);
            self.text.draw_text_kind(
                &self.queue,
                &shown,
                model_x + space::SM,
                y + 10.0,
                font_size::SM,
                th.fg_muted,
                FontKind::Ui,
            );
            self.draw_icon(icons::CHEVRON_DOWN, model_x + model_w - space::MD,
                y + CHAT_HEADER_H * 0.5,
                9.0,
                th.fg_faint,
            );
            let pickable = match chat.provider {
                crate::ai::Provider::Copilot => true,
                crate::ai::Provider::Claude => crate::claude_cli::available(),
            };
            if pickable {
                self.push_zone(
                    model_x,
                    prov_y,
                    model_w,
                    20.0,
                    OverlayHit::ToggleModelPicker,
                );
            }
        }

        let cb = 22.0;
        let cbx = x + w - cb - space::MD;
        let cby = y + (CHAT_HEADER_H - cb) * 0.5;
        // "New conversation" sits just left of the close button.
        {
            let nx = cbx - cb - space::XS;
            let n_hot = mouse
                .is_some_and(|(mx, my)| mx >= nx && mx < nx + cb && my >= cby && my < cby + cb);
            if n_hot {
                self.quads
                    .push_rrect(nx, cby, cb, cb, quad::all(radius::SM), th.bg_active);
            }
            self.draw_icon(icons::NEW_CHAT, nx + cb * 0.5,
                cby + cb * 0.5,
                13.0,
                if n_hot { th.fg_text } else { th.fg_muted },
            );
            self.push_zone(nx, cby, cb, cb, OverlayHit::ChatNew);
            // Past conversations, left of it (Claude Code keeps them).
            if is_claude && crate::claude_cli::available() {
                let hx = nx - cb - space::XS;
                let h_hot = mouse.is_some_and(|(mx, my)| mx >= hx && mx < hx + cb && my >= cby && my < cby + cb);
                if h_hot {
                    self.quads.push_rrect(hx, cby, cb, cb, quad::all(radius::SM), th.bg_active);
                }
                self.draw_icon(icons::HISTORY, hx + cb * 0.5, cby + cb * 0.5, 13.0, if h_hot { th.fg_text } else { th.fg_muted });
                self.push_zone(hx, cby, cb, cb, OverlayHit::ChatMenuOpen(crate::ai::MenuKind::History));
                // Follow the agent, left of it (`threads_view`).
                self.draw_threads_follow(hx - cb - space::XS, cby, cb, chat, mouse);
            }
        }
        let c_hot = mouse
            .is_some_and(|(mx, my)| mx >= cbx && mx < cbx + cb && my >= cby && my < cby + cb);
        if c_hot {
            self.quads
                .push_rrect(cbx, cby, cb, cb, quad::all(radius::SM), th.bg_active);
        }
        self.draw_icon(icons::X, cbx + cb * 0.5,
            cby + cb * 0.5,
            12.0,
            if c_hot { th.fg_text } else { th.fg_faint },
        );
        self.push_zone(cbx, cby, cb, cb, OverlayHit::CloseChat);
        // Past conversations take the panel's body (`threads_view`).
        if chat.threads_ui.history.is_some() {
            self.draw_threads_history(x, y + CHAT_HEADER_H, w, h - CHAT_HEADER_H, chat, mouse);
            return;
        }

        // Copilot device-code flow takes over the body: the user must visit a
        // URL and type a short code, so both are shown as large as they fit.
        if let crate::ai::CopilotAuth::AwaitingUser {
            user_code,
            verification_uri,
        } = &chat.copilot_auth
        {
            if matches!(chat.provider, crate::ai::Provider::Copilot) {
                let bx = x + space::XL;
                let bw = w - space::XL * 2.0;
                let by = y + CHAT_HEADER_H + space::XXL;
                self.text.draw_text_kind(
                    &self.queue,
                    "Sign in to GitHub Copilot",
                    bx,
                    by,
                    font_size::LG,
                    th.fg_text,
                    FontKind::Ui,
                );
                self.text.draw_text_kind(
                    &self.queue,
                    "1 — Open this URL in your browser:",
                    bx,
                    by + 30.0,
                    font_size::SM,
                    th.fg_muted,
                    FontKind::Ui,
                );
                let url = self.fit_ui(verification_uri, font_size::MD, bw);
                self.text.draw_text_kind(
                    &self.queue,
                    &url,
                    bx,
                    by + 50.0,
                    font_size::MD,
                    th.accent,
                    FontKind::Ui,
                );
                self.push_zone(bx, by + 46.0, bw, 20.0, OverlayHit::CopilotOpenVerification);
                self.text.draw_text_kind(
                    &self.queue,
                    "2 — Enter this code:",
                    bx,
                    by + 84.0,
                    font_size::SM,
                    th.fg_muted,
                    FontKind::Ui,
                );
                // The code is the thing being copied by hand, so give it a
                // monospace face and a boxed background.
                let code_w = self.text.monospace_char_width(20.0)
                    * user_code.chars().count() as f32
                    + space::XL * 2.0;
                self.quads.push_rrect_border(
                    bx,
                    by + 104.0,
                    code_w.min(bw),
                    38.0,
                    quad::all(radius::MD),
                    th.bg_input,
                    th.border_strong,
                    1.0,
                );
                self.text.draw_text(
                    &self.queue,
                    user_code,
                    bx + space::XL,
                    by + 113.0,
                    20.0,
                    th.fg_text,
                );
                self.text.draw_text_kind(
                    &self.queue,
                    "Waiting for authorization…",
                    bx,
                    by + 158.0,
                    font_size::SM,
                    th.fg_faint,
                    FontKind::Ui,
                );
                return;
            }
        }

        // Signed out of the provider: offer the one action that unblocks it.
        if !chat.provider_ready() {
            let bx = x + space::XL;
            let by = y + CHAT_HEADER_H + space::XXL;
            if let Some(reason) = chat.blocked_reason() {
                self.text.draw_text_kind(
                    &self.queue,
                    reason,
                    bx,
                    by,
                    font_size::MD,
                    th.fg_muted,
                    FontKind::Ui,
                );
            }
            if matches!(chat.provider, crate::ai::Provider::Copilot) {
                let btn_w = 150.0;
                let btn_h = 30.0;
                let byy = by + 28.0;
                let hot = mouse.is_some_and(|(mx, my)| {
                    mx >= bx && mx < bx + btn_w && my >= byy && my < byy + btn_h
                });
                self.quads.push_rrect(
                    bx,
                    byy,
                    btn_w,
                    btn_h,
                    quad::all(radius::MD),
                    if hot { th.accent } else { th.accent_soft },
                );
                let label = "Sign in to Copilot";
                let lw = self.text.measure_width(label, font_size::MD, FontKind::Ui);
                self.text.draw_text_kind(
                    &self.queue,
                    label,
                    bx + (btn_w - lw) * 0.5,
                    byy + 8.0,
                    font_size::MD,
                    if hot { th.fg_status_text } else { th.accent },
                    FontKind::Ui,
                );
                self.push_zone(bx, byy, btn_w, btn_h, OverlayHit::CopilotSignIn);
            }
            // Fall through: any existing transcript still renders below.
        }
        // The blocked notice (and its button) occupies the top of the body.
        let blocked_h = if chat.provider_ready() {
            0.0
        } else if matches!(chat.provider, crate::ai::Provider::Copilot) {
            space::XXL + 28.0 + 30.0 + space::XL
        } else {
            space::XXL + 20.0 + space::MD
        };

        // The conversations strip under the header, the find bar under it
        // (`threads_view`).
        let strip_h = self.draw_threads_strip(x, y + CHAT_HEADER_H, w, chat, mouse);
        let find_h = self.threads_find_h(chat);
        // Messages area.
        let msg_top = y + CHAT_HEADER_H + 4.0 + blocked_h + strip_h + find_h;
        let msg_bottom = y + h - CHAT_INPUT_H;
        let max_h = msg_bottom - msg_top;
        let cw = self.text.monospace_char_width(CHAT_TEXT_SIZE);
        let inner_w = w - 24.0;
        let max_chars = (inner_w / cw).max(8.0) as usize;

        // ---- Transcript rows ----
        // Every row is `CHAT_LINE_H` tall; cards (your messages, code blocks,
        // tool calls, approval prompts) are runs of rows sharing a
        // background, so scrolling stays a plain row offset.
        let adv = self.ui_advances(CHAT_TEXT_SIZE);
        // Status lines are drawn smaller: wrapped at their own size.
        let adv_sm = self.ui_advances(font_size::SM);
        // Text column: card inset + padding on both sides, plus a little
        // slack for kerning the advance table can't see.
        let prose_w = (w - 46.0).max(60.0);
        let prose_chars = (prose_w / adv[b'n' as usize].max(1.0)).max(8.0) as usize;
        let mono_chars = ((w - 52.0) / cw).max(8.0) as usize;
        let mut rows: Vec<ChatRow> = Vec::new();
        let push_text = |rows: &mut Vec<ChatRow>, group: usize, text: String, kind: RowKind, bg: RowBg, indent: f32| {
            rows.push(ChatRow::Text { group, text, kind, bg, indent });
        };
        for (mi, msg) in chat.messages.iter().enumerate() {
            match msg.role {
                ChatRole::User => {
                    rows.push(ChatRow::Gap);
                    for para in msg.content.split('\n') {
                        for l in wrap_px_max(para, prose_w - 20.0, &adv, 400) {
                            push_text(&mut rows, mi, l, RowKind::Prose, RowBg::User, 10.0);
                        }
                    }
                }
                ChatRole::Assistant => {
                    rows.push(ChatRow::Gap);
                    let mut md = Vec::new();
                    render_markdown(&msg.content, msg.role, prose_w, &adv, mono_chars, &mut md);
                    for l in md {
                        let (kind, bg, indent) = match l.style {
                            LineStyle::Code => (RowKind::Code, RowBg::Code, 10.0),
                            LineStyle::Table => (RowKind::Code, RowBg::Card, 10.0),
                            LineStyle::Heading => (RowKind::Heading, RowBg::None, 0.0),
                            LineStyle::Quote if l.text.starts_with("```") => (RowKind::Faint, RowBg::Code, 10.0),
                            LineStyle::Quote => (RowKind::Muted, RowBg::None, 12.0),
                            _ => (RowKind::Prose, RowBg::None, 0.0),
                        };
                        let text = if l.text.starts_with("```") { l.text.trim_start_matches('`').to_string() } else { l.text };
                        push_text(&mut rows, mi, text, kind, bg, indent);
                    }
                }
                // A failed turn: what went wrong and Retry (`chat_extras_view`).
                ChatRole::System if chat.extra.failure.as_ref().is_some_and(|f| f.msg == mi) => self.chat_fail_rows(&mut rows, mi, chat, prose_w, &adv),
                ChatRole::System => {
                    let kind = if msg.content.starts_with('✗') { RowKind::Error } else { RowKind::Faint };
                    for l in wrap_px_max(&msg.content, prose_w, if kind == RowKind::Faint { &adv_sm } else { &adv }, 6) {
                        push_text(&mut rows, mi, l, kind, RowBg::None, 0.0);
                    }
                }
                // `AskUserQuestion` as a form (`chat_extras_view`).
                ChatRole::Tool if chat.extra.forms.contains_key(&mi) => self.chat_form_rows(&mut rows, mi, &chat.extra.forms[&mi], prose_w, &adv),
                ChatRole::Tool if chat.shots.contains_key(&mi) => {
                    let shot = &chat.shots[&mi];
                    rows.push(ChatRow::Gap);
                    push_text(&mut rows, mi, truncate(&shot.caption, prose_chars), RowKind::Faint, RowBg::Card, 10.0);
                    match self.image.size(shot.key) {
                        Some((iw, ih)) => {
                            // Fit the card's width; tall pages are capped.
                            let max_w = (w - space::XL - space::LG * 2.0).max(40.0);
                            let scale = (max_w / iw as f32).min(320.0 / ih as f32).min(1.0);
                            let (disp_w, disp_h) = ((iw as f32 * scale).round(), (ih as f32 * scale).round());
                            let n = ((disp_h + 4.0) / CHAT_LINE_H).ceil().max(1.0) as usize;
                            for i in 0..n {
                                rows.push(ChatRow::Image { group: mi, key: shot.key, i, disp_w, disp_h });
                            }
                        }
                        None => push_text(&mut rows, mi, "(image no longer in memory)".to_string(), RowKind::Faint, RowBg::Card, 10.0),
                    }
                }
                ChatRole::Tool if chat.cards.contains_key(&mi) => {
                    let card = &chat.cards[&mi];
                    rows.push(ChatRow::Gap);
                    push_text(&mut rows, mi, card.title.clone(), RowKind::Heading, RowBg::Card, 10.0);
                    for r in &card.rows {
                        match r {
                            crate::ai::InfoRow::Item { label, value, frac, tint } => {
                                rows.push(ChatRow::Info { group: mi, label: label.clone(), value: value.clone(), frac: *frac, tint: *tint });
                            }
                            crate::ai::InfoRow::Note(t) => {
                                for l in wrap_px_max(t, prose_w - 24.0, &adv, 4) {
                                    push_text(&mut rows, mi, l, RowKind::Faint, RowBg::Card, 10.0);
                                }
                            }
                        }
                    }
                }
                ChatRole::Tool => {
                    let pending_ask = chat.asks.get(&mi).filter(|a| a.state == crate::ai::AskState::Pending);
                    if let (None, Some(card)) = (pending_ask, chat.tools.get(&mi)) {
                        // Tool cards stack tightly with each other but stand
                        // apart from prose.
                        if !matches!(rows.last(), Some(ChatRow::Tool { .. }) | Some(ChatRow::Text { bg: RowBg::Card, .. })) {
                            rows.push(ChatRow::Gap);
                        }
                        rows.push(ChatRow::Tool { group: mi, status: card.status, name: card.name.clone(), summary: card.summary.clone(), expanded: card.expanded });
                        if card.expanded && card.name == "Thinking" {
                            // The reasoning summary reads as prose.
                            for para in card.output.lines() {
                                for l in wrap_px_max(para, prose_w - 28.0, &adv, 200) {
                                    push_text(&mut rows, mi, l, RowKind::Muted, RowBg::Card, 12.0);
                                }
                            }
                        } else if card.expanded {
                            for d in &card.detail {
                                let kind = if d.starts_with("+ ") { RowKind::DiffAdd } else if d.starts_with("- ") { RowKind::DiffDel } else { RowKind::Code };
                                push_text(&mut rows, mi, truncate(d, mono_chars), kind, RowBg::Card, 12.0);
                            }
                            let out: Vec<&str> = card.output.lines().collect();
                            if !out.is_empty() && !matches!(card.name.as_str(), "Read") {
                                for l in out.iter().take(14) {
                                    push_text(&mut rows, mi, truncate(l, mono_chars), if card.status == ToolStatus::Failed { RowKind::Error } else { RowKind::Faint }, RowBg::Card, 12.0);
                                }
                                if out.len() > 14 {
                                    push_text(&mut rows, mi, format!("… {} more lines", out.len() - 14), RowKind::Faint, RowBg::Card, 12.0);
                                }
                            }
                        }
                    } else if let Some(ask) = chat.asks.get(&mi) {
                        rows.push(ChatRow::Gap);
                        let head = match ask.tool.as_str() {
                            "Bash" => "Claude wants to run this command".to_string(),
                            "Edit" | "MultiEdit" => format!("Claude wants to edit {}", ask.summary),
                            "Write" => format!("Claude wants to create {}", ask.summary),
                            "WebFetch" => format!("Claude wants to fetch {}", ask.summary),
                            // The debugger words its own (`claude_debug_describe_ask`).
                            "Debugger" => ask.summary.clone(),
                            t => format!("Claude wants to use {t} {}", ask.summary),
                        };
                        push_text(&mut rows, mi, truncate(&head, prose_chars), RowKind::Warn, RowBg::Ask, 10.0);
                        for d in ask.detail.iter().take(16) {
                            let kind = if d.starts_with("+ ") { RowKind::DiffAdd } else if d.starts_with("- ") { RowKind::DiffDel } else { RowKind::Code };
                            push_text(&mut rows, mi, truncate(d, mono_chars), kind, RowBg::Ask, 12.0);
                        }
                        rows.push(ChatRow::Ask { group: mi, state: ask.state, can_always: ask.suggestion.is_some() });
                        if ask.state == crate::ai::AskState::Pending {
                            rows.push(ChatRow::Text { group: mi, text: String::new(), kind: RowKind::Faint, bg: RowBg::Ask, indent: 0.0 });
                        }
                    } else {
                        push_text(&mut rows, mi, format!("⚙ {}", truncate(&msg.content, prose_chars.saturating_sub(2))), RowKind::Faint, RowBg::None, 0.0);
                    }
                }
            }
        }
        // Working indicator while a turn runs and no text is streaming.
        if chat.streaming {
            let streaming_text = matches!(chat.messages.last(), Some(m) if m.role == ChatRole::Assistant && !m.content.is_empty());
            // Not while a card or a question waits for the user.
            let waiting = chat.extra.form_pending() || chat.asks.values().any(|a| a.state == crate::ai::AskState::Pending);
            if (!streaming_text || chat.thinking) && !waiting {
                let dots = [".", "..", "...", ""][((self.frame / 15) % 4) as usize];
                rows.push(ChatRow::Gap);
                let label = if chat.thinking { "Thinking" } else { "Working" };
                rows.push(ChatRow::Text { group: usize::MAX, text: format!("✻ {label}{dots}"), kind: RowKind::Accent, bg: RowBg::None, indent: 0.0 });
            }
        }

        // Input grows with its content (up to 6 lines), so lay it out first
        // and give the transcript whatever is left.
        let max_input_chars = ((w - 72.0) / cw).max(8.0) as usize;
        // Wrapped rows of the prompt, each with the character range of the
        // input it shows (`start`, `len`) and whether it ends its paragraph —
        // what the caret and the selection are placed by.
        let mut input_lines: Vec<String> = Vec::new();
        let mut input_spans: Vec<(usize, usize, bool)> = Vec::new();
        {
            let mut para_start = 0usize;
            for para in chat.input.split('\n') {
                let chars: Vec<char> = para.chars().collect();
                if chars.is_empty() {
                    input_lines.push(String::new());
                    input_spans.push((para_start, 0, true));
                } else {
                    let chunks: Vec<&[char]> = chars.chunks(max_input_chars.max(1)).collect();
                    let n = chunks.len();
                    let mut at = para_start;
                    for (i, c) in chunks.into_iter().enumerate() {
                        input_lines.push(c.iter().collect());
                        input_spans.push((at, c.len(), i + 1 == n));
                        at += c.len();
                    }
                }
                para_start += chars.len() + 1;
            }
        }
        let (caret_char, sel_chars) = {
            let mut st = chat.input_field;
            st.clamp(&chat.input);
            let to_chars = |b: usize| chat.input[..b].chars().count();
            (to_chars(st.cursor), st.selection(&chat.input).map(|(a, b)| (to_chars(a), to_chars(b))))
        };
        // The row the caret is on: the first whose range holds it (a caret
        // at a wrap point belongs to the start of the next row).
        let caret_row = input_spans
            .iter()
            .position(|&(start, len, last)| caret_char >= start && (caret_char < start + len || (last && caret_char == start + len)))
            .unwrap_or(input_spans.len().saturating_sub(1));
        let shown_input_lines = input_lines.len().clamp(1, 6);
        // Attached images sit as chips in a row above the text.
        let chips_h = if chat.images.is_empty() && chat.elements.is_empty() { 0.0 } else { 26.0 };
        let field_h = shown_input_lines as f32 * CHAT_LINE_H + space::LG + chips_h;
        // Field + a row of controls under it (context chip, hint, send/stop).
        const CTRL_H: f32 = 28.0;
        // Edited files and queued messages sit above the field.
        let bars_h = self.chat_bars_height(chat);
        let input_area_h = field_h + CTRL_H + space::MD * 2.0 + bars_h;
        let input_y = y + h - input_area_h;
        let msg_bottom = input_y;
        let max_h = (msg_bottom - msg_top).max(0.0);

        // Transcript window: `scroll_lines` up from the bottom.
        let visible_lines = (max_h / CHAT_LINE_H).floor() as usize;
        let total = rows.len();
        let max_scroll = total.saturating_sub(visible_lines);
        // Find in the transcript may scroll to its current match.
        let scroll = self.threads_find_scroll(&rows, chat, visible_lines, max_scroll).unwrap_or(chat.scroll_lines).min(max_scroll);
        let end_idx = total - scroll;
        let start = end_idx.saturating_sub(visible_lines);
        let win = &rows[start..end_idx];
        let row_y = |i: usize| msg_top + i as f32 * CHAT_LINE_H;
        // For the copy buttons: which code block of its message each code
        // row belongs to (a block starts at its language label, or where
        // the previous row wasn't code).
        let code_ord: Vec<Option<(usize, usize)>> = {
            let mut out = Vec::with_capacity(rows.len());
            let mut counts: std::collections::HashMap<usize, usize> = std::collections::HashMap::new();
            let mut prev: Option<usize> = None;
            for r in &rows {
                match r {
                    ChatRow::Text { group, bg: RowBg::Code, kind, .. } => {
                        if prev != Some(*group) || *kind == RowKind::Faint {
                            *counts.entry(*group).or_insert(0) += 1;
                        }
                        prev = Some(*group);
                        out.push(Some((*group, counts[group] - 1)));
                    }
                    _ => {
                        prev = None;
                        out.push(None);
                    }
                }
            }
            out
        };
        let hot_at = |bx: f32, by: f32, bw: f32, bh: f32| mouse.is_some_and(|(mx, my)| mx >= bx && mx < bx + bw && my >= by && my < by + bh);
        let card_x = x + space::MD;
        let card_w = w - space::XL;
        // Card backgrounds: one rounded rect per run of rows with the same
        // (message, background).
        let mut k = 0;
        while k < win.len() {
            let key = win[k].bg_key();
            if key.1 == RowBg::None {
                k += 1;
                continue;
            }
            let mut e = k + 1;
            while e < win.len() && win[e].bg_key() == key {
                e += 1;
            }
            let (fill, border) = match key.1 {
                RowBg::User => (th.bg_overlay, th.border),
                RowBg::Code => (th.bg_code_block, th.border),
                RowBg::Card => (th.bg_code_block, th.border),
                RowBg::Ask => ([th.warning[0], th.warning[1], th.warning[2], 0.08], [th.warning[0], th.warning[1], th.warning[2], 0.45]),
                RowBg::Question => ([th.accent[0], th.accent[1], th.accent[2], 0.06], [th.accent[0], th.accent[1], th.accent[2], 0.45]),
                RowBg::None => unreachable!(),
            };
            let y0 = row_y(k) - 2.0;
            let hh = (e - k) as f32 * CHAT_LINE_H + 4.0;
            self.quads.push_shadow(card_x, y0 + 3.0, card_w, hh, quad::all(radius::MD), 12.0, -3.0, th.shadow);
            self.quads.push_rrect_border(card_x, y0, card_w, hh, quad::all(radius::MD), fill, border, 1.0);
            self.quads.push_rect(card_x + radius::MD, y0 + 1.0, card_w - radius::MD * 2.0, 1.0, th.highlight());
            // Code blocks get a copy button in their corner.
            if let (RowBg::Code, Some((mi, ord))) = (key.1, code_ord.get(start + k).copied().flatten()) {
                let (bx, by) = (card_x + card_w - 24.0, y0 + 2.0);
                let hot = hot_at(bx, by, 22.0, 20.0);
                if hot {
                    self.quads.push_rrect(bx, by, 22.0, 20.0, quad::all(radius::SM), th.bg_active);
                }
                self.draw_icon(icons::COPY, bx + 11.0, by + 10.0, 12.0, if hot { th.fg_text } else { th.fg_faint });
                self.push_zone(bx, by, 22.0, 20.0, OverlayHit::ChatCopyCode(mi, ord));
            }
            k = e;
        }
        self.text.clip_x = Some((x + space::MD, x + w - space::MD));
        for (i, row) in win.iter().enumerate() {
            let ry = row_y(i);
            match row {
                ChatRow::Gap => {}
                ChatRow::Extra { group, row, .. } => self.draw_chat_xrow(*group, row, ry, card_x, card_w, chat, mouse),
                ChatRow::Image { key, i, disp_w, disp_h, .. } => {
                    let top = *i as f32 * CHAT_LINE_H;
                    let band = (disp_h - top).min(CHAT_LINE_H);
                    if band > 0.0 {
                        self.image.push_band(*key, card_x + space::LG, ry, *disp_w, band, top / disp_h, (top + band) / disp_h);
                    }
                }
                ChatRow::Info { label, value, frac, tint, .. } => {
                    let color = match tint {
                        1 => th.git_added,
                        2 => th.warning,
                        3 => th.error,
                        4 => th.fg_faint,
                        _ => th.accent,
                    };
                    let lx = card_x + space::LG;
                    let right = card_x + card_w - space::LG;
                    let ty = ry + 2.0;
                    match frac {
                        // label · meter · value
                        Some(f) => {
                            let vw = self.text.measure_width(value, font_size::SM, FontKind::Ui);
                            self.text.draw_text_kind(&self.queue, value, right - vw, ty, font_size::SM, th.fg_muted, FontKind::Ui);
                            let label_w = (card_w * 0.40).floor();
                            let shown = self.fit_ui(label, font_size::SM, label_w - space::MD);
                            self.text.draw_text_kind(&self.queue, &shown, lx, ty, font_size::SM, th.fg_text, FontKind::Ui);
                            // Values differ in width; the meters still line up.
                            let bx = lx + label_w;
                            let bw = (right - 96.0 - bx).max(24.0);
                            let by = ry + CHAT_LINE_H * 0.5 - 3.0;
                            self.quads.push_rrect(bx, by, bw, 5.0, quad::all(2.5), th.bg_hover);
                            let fill = (bw * f.clamp(0.0, 1.0)).max(if *f > 0.0 { 2.0 } else { 0.0 });
                            if fill > 0.0 {
                                self.quads.push_rrect(bx, by, fill, 5.0, quad::all(2.5), color);
                            }
                        }
                        // ● label                value
                        None => {
                            let vw_max = (card_w * 0.55).floor();
                            let val = self.fit_ui(value, font_size::SM, vw_max);
                            let vw = self.text.measure_width(&val, font_size::SM, FontKind::Ui);
                            self.text.draw_text_kind(&self.queue, &val, right - vw, ty, font_size::SM, if *tint == 3 { th.error } else { th.fg_muted }, FontKind::Ui);
                            self.quads.push_circle(lx + 3.0, ry + CHAT_LINE_H * 0.5 - 1.0, 3.0, color);
                            let shown = self.fit_ui(label, font_size::SM, (right - vw - space::LG - lx - 12.0).max(30.0));
                            self.text.draw_text_kind(&self.queue, &shown, lx + 12.0, ty, font_size::SM, th.fg_text, FontKind::Ui);
                        }
                    }
                }
                ChatRow::Text { text, kind, indent, .. } => {
                    if text.is_empty() {
                        continue;
                    }
                    let tx = x + space::LG + indent;
                    let (color, mono, size) = match kind {
                        RowKind::Prose => (th.fg_text, false, CHAT_TEXT_SIZE),
                        RowKind::Heading => (th.fg_text, false, CHAT_TEXT_SIZE + 1.5),
                        RowKind::Muted => (th.fg_muted, false, CHAT_TEXT_SIZE),
                        RowKind::Faint => (th.fg_faint, false, font_size::SM),
                        RowKind::Accent => (th.accent, false, CHAT_TEXT_SIZE),
                        RowKind::Warn => (th.warning, false, CHAT_TEXT_SIZE),
                        RowKind::Error => (th.error, false, CHAT_TEXT_SIZE),
                        RowKind::Code => (th.fg_text, true, CHAT_TEXT_SIZE - 0.5),
                        RowKind::DiffAdd => (th.git_added, true, CHAT_TEXT_SIZE - 0.5),
                        RowKind::DiffDel => (th.git_deleted, true, CHAT_TEXT_SIZE - 0.5),
                    };
                    if matches!(kind, RowKind::DiffAdd | RowKind::DiffDel) {
                        let c = if *kind == RowKind::DiffAdd { th.git_added } else { th.git_deleted };
                        self.quads.push_rect(card_x + 1.0, ry - 1.0, card_w - 2.0, CHAT_LINE_H, [c[0], c[1], c[2], 0.10]);
                    }
                    let kind_font = if mono {
                        FontKind::Mono
                    } else if matches!(kind, RowKind::Heading | RowKind::Warn) {
                        FontKind::UiBold
                    } else {
                        FontKind::Ui
                    };
                    self.threads_find_mark(start + i, text, tx, ry, size, mono, kind_font);
                    if mono {
                        self.text.draw_text_kind(&self.queue, text, tx, ry, size, color, kind_font);
                    } else {
                        self.draw_rich_line(text, tx, ry, size, color, kind_font, CHAT_LINE_H);
                    }
                }
                ChatRow::Tool { group, status, name, summary, expanded } => {
                    let hy = ry - 2.0;
                    let hh = CHAT_LINE_H - 1.0;
                    let hot = mouse.is_some_and(|(mx, my)| mx >= card_x && mx < card_x + card_w && my >= hy && my < hy + hh);
                    if !expanded {
                        self.quads.push_rrect_border(card_x, hy, card_w, hh, quad::all(radius::SM), if hot { th.bg_hover } else { th.bg_code_block }, th.border, 1.0);
                    } else if hot {
                        self.quads.push_rect(card_x + 1.0, hy + 1.0, card_w - 2.0, hh - 2.0, th.bg_hover);
                    }
                    let cy = ry + CHAT_LINE_H * 0.5 - 1.0;
                    let ix = card_x + space::LG;
                    match status {
                        ToolStatus::Running => {
                            // Spinner: an arc rotating with the frame counter.
                            let a = (self.frame % 60) as f32 / 60.0 * std::f32::consts::TAU;
                            self.quads.push_arc(ix, cy, 4.5, 1.6, a, 1.9, th.accent);
                        }
                        ToolStatus::Done => self.draw_icon(icons::CHECK, ix, cy, 11.0, th.git_added),
                        ToolStatus::Failed => self.draw_icon(icons::X, ix, cy, 10.0, th.error),
                    }
                    let nx = ix + 12.0;
                    self.text.draw_text_kind(&self.queue, name, nx, ry, CHAT_TEXT_SIZE, th.fg_text, FontKind::UiMedium);
                    let nw = self.text.measure_width(name, CHAT_TEXT_SIZE, FontKind::UiMedium);
                    let avail = card_x + card_w - 24.0 - (nx + nw + space::MD);
                    let sum = self.fit_ui(summary, font_size::SM, avail.max(10.0));
                    self.text.draw_text_kind(&self.queue, &sum, nx + nw + space::MD, ry + 1.0, font_size::SM, th.fg_muted, FontKind::Ui);
                    let chev = if *expanded { icons::CHEVRON_DOWN } else { icons::CHEVRON_RIGHT };
                    self.draw_icon(chev, card_x + card_w - 12.0, cy, 9.0, th.fg_faint);
                    self.push_zone(card_x, hy, card_w, hh, OverlayHit::ChatToolToggle(*group));
                }
                ChatRow::Ask { group, state, can_always } => {
                    use crate::ai::AskState;
                    let by = ry + 1.0;
                    let bh = CHAT_LINE_H * 2.0 - 6.0;
                    let mut bx = x + space::LG + 10.0;
                    match state {
                        AskState::Pending => {
                            let mut buttons: Vec<(&str, u8, bool)> = vec![("Allow", 1, true)];
                            if *can_always {
                                buttons.push(("Always allow", 2, false));
                            }
                            buttons.push(("Deny", 0, false));
                            for (label, decision, primary) in buttons {
                                // The keys that answer it, from the keymap (context
                                // bindings: allow only from the prompt, deny anywhere).
                                use crate::keymap::{widget_shortcut_static as wkey, Widget as Wg};
                                let key = match decision {
                                    1 if chat.focused => wkey(Wg::ChatAllowOnce).unwrap_or(""),
                                    2 if chat.focused => wkey(Wg::ChatAllowAlways).unwrap_or(""),
                                    1 | 2 => "",
                                    _ => wkey(Wg::ChatDeny).unwrap_or(""),
                                };
                                let kw = self.text.measure_width(key, font_size::XS, FontKind::Ui);
                                let label_w = self.text.measure_width(label, font_size::SM, FontKind::UiMedium);
                                let lw = label_w + if key.is_empty() { 0.0 } else { kw + space::SM } + space::XL;
                                let hot = mouse.is_some_and(|(mx, my)| mx >= bx && mx < bx + lw && my >= by && my < by + bh);
                                let fill = if primary { th.accent } else if hot { th.bg_active } else { th.bg_hover };
                                self.quads.push_rrect(bx, by, lw, bh, quad::all(radius::MD), fill);
                                let tc = if primary { [1.0, 1.0, 1.0, 1.0] } else { th.fg_text };
                                self.text.draw_text_kind(&self.queue, label, bx + space::LG * 0.5 + 2.0, by + (bh - 15.0) * 0.5, font_size::SM, tc, FontKind::UiMedium);
                                self.text.draw_text_kind(&self.queue, key, bx + space::LG * 0.5 + 2.0 + label_w + space::SM, by + (bh - 13.0) * 0.5, font_size::XS, [tc[0], tc[1], tc[2], 0.6], FontKind::Ui);
                                self.push_zone(bx, by, lw, bh, OverlayHit::ChatPermission(*group, decision));
                                bx += lw + space::SM;
                            }
                        }
                        other => {
                            let (label, color) = match other {
                                AskState::Allowed => ("✓ Allowed", th.git_added),
                                AskState::AlwaysAllowed => ("✓ Allowed (won't ask again this session)", th.git_added),
                                AskState::Denied => ("✗ Denied", th.error),
                                _ => ("Expired", th.fg_faint),
                            };
                            self.text.draw_text_kind(&self.queue, label, bx, ry, font_size::SM, color, FontKind::Ui);
                        }
                    }
                }
            }
        }
        self.text.clip_x = None;
        // Copy button for the reply under the pointer, beside its first row.
        if let Some((_, my)) = mouse.filter(|(mx, my)| *mx >= x && *mx < x + w && *my >= msg_top && *my < msg_bottom) {
            let i = ((my - msg_top) / CHAT_LINE_H).floor() as usize;
            let group = match win.get(i) {
                Some(ChatRow::Text { group, bg: RowBg::None | RowBg::Code, .. }) => Some(*group),
                _ => None,
            };
            if let Some(g) = group.filter(|g| chat.messages.get(*g).is_some_and(|m| m.role == ChatRole::Assistant)) {
                if let Some(first) = win.iter().position(|r| matches!(r, ChatRow::Text { group, .. } if *group == g)) {
                    let (bx, by) = (x + w - 28.0, row_y(first));
                    let hot = hot_at(bx, by, 22.0, 20.0);
                    self.quads.push_rrect(bx, by, 22.0, 20.0, quad::all(radius::SM), if hot { th.bg_active } else { th.bg_chat });
                    self.draw_icon(icons::COPY, bx + 11.0, by + 10.0, 12.0, if hot { th.fg_text } else { th.fg_muted });
                    self.push_zone(bx, by, 22.0, 20.0, OverlayHit::ChatCopyMessage(g));
                }
            }
        }
        // Scrolled-up hint: a small "↓ newest" pill at the bottom edge.
        if scroll > 0 {
            let label = "↓ newest";
            let lw = self.text.measure_width(label, font_size::XS, FontKind::Ui);
            let pw = lw + space::LG;
            let px0 = x + (w - pw) * 0.5;
            let py0 = msg_bottom - 22.0;
            self.quads.push_rrect(px0, py0, pw, 18.0, quad::all(9.0), th.bg_overlay);
            self.text.draw_text_kind(&self.queue, label, px0 + space::SM, py0 + 3.0, font_size::XS, th.fg_muted, FontKind::Ui);
            self.push_zone(px0, py0, pw, 18.0, OverlayHit::ChatScroll(-(scroll as i32)));
        }
        // Empty state.
        if chat.messages.is_empty() && !chat.streaming && chat.provider_ready() {
            let cy = msg_top + max_h * 0.4;
            self.draw_icon(icons::SPARKLE, x + w * 0.5, cy - 24.0, 28.0, th.fg_faint);
            let t1 = match chat.provider {
                crate::ai::Provider::Claude => "Ask Claude Code about this project",
                crate::ai::Provider::Copilot => "Ask Copilot",
            };
            let tw = self.text.measure_width(t1, font_size::MD, FontKind::Ui);
            self.text.draw_text_kind(&self.queue, t1, x + (w - tw) * 0.5, cy + 8.0, font_size::MD, th.fg_muted, FontKind::Ui);
            let t2 = "It can read and edit files in the workspace";
            let tw2 = self.text.measure_width(t2, font_size::XS, FontKind::Ui);
            self.text.draw_text_kind(&self.queue, t2, x + (w - tw2) * 0.5, cy + 28.0, font_size::XS, th.fg_faint, FontKind::Ui);
            if matches!(chat.provider, crate::ai::Provider::Claude) {
                let mut ty = cy + 58.0;
                for tip in ["@  mention a file      /  commands and skills", "+  attach files or images      ⌘V  paste an image", "⇧Tab  switch permission mode      ↑  previous prompt"] {
                    let tw = self.text.measure_width(tip, font_size::XS, FontKind::Ui);
                    if tw < w - space::XL {
                        self.text.draw_text_kind(&self.queue, tip, x + (w - tw) * 0.5, ty, font_size::XS, th.fg_faint, FontKind::Ui);
                    }
                    ty += 18.0;
                }
                if !chat.claude_account.is_empty() {
                    let acct = self.fit_ui(&format!("Signed in: {}", chat.claude_account), font_size::XS, w - space::XL * 2.0);
                    let tw = self.text.measure_width(&acct, font_size::XS, FontKind::Ui);
                    self.text.draw_text_kind(&self.queue, &acct, x + (w - tw) * 0.5, ty + 10.0, font_size::XS, th.fg_faint, FontKind::Ui);
                }
            }
        }

        if find_h > 0.0 {
            self.draw_threads_find(x, msg_top - find_h - 4.0, w, chat, mouse);
        }
        // ---- Input area ----
        self.quads.push_rect(x, input_y, w, 1.0, th.border);
        self.quads
            .push_rect(x, input_y + 1.0, w, input_area_h - 1.0, th.bg_chat);
        let fx = x + space::MD;
        let fw = w - space::XL;
        if bars_h > 0.0 {
            self.draw_chat_bars(fx, input_y + space::MD, fw, chat, mouse);
        }
        let fy = input_y + space::MD + bars_h;
        self.quads.push_rrect_border(
            fx,
            fy,
            fw,
            field_h,
            quad::all(radius::MD),
            th.bg_input,
            // Not while the strip's rename or the find field has the keys.
            if chat.focused && !crate::threads::field_elsewhere(chat) { th.border_focus } else { th.border },
            1.0,
        );
        self.edge_shadow(fx + radius::MD, fy + 1.0, fw - radius::MD * 2.0, 2, 4.0);
        self.push_zone(fx, fy, fw, field_h, OverlayHit::ChatFocusInput);
        let input_text_x = fx + space::MD;
        let text_top = fy + space::SM + chips_h;
        let over = |bx: f32, by: f32, bw: f32, bh: f32| mouse.is_some_and(|(mx, my)| mx >= bx && mx < bx + bw && my >= by && my < by + bh);
        // Elements picked in the browser panel (Inspect to Source), then
        // image chips: icon, name, size, and an × to remove.
        let elements_end = if chat.elements.is_empty() { fx + space::SM } else { self.draw_element_chips(&chat.elements, fx + space::SM, fy + space::SM - 1.0, fx + fw - space::SM, mouse) };
        if !chat.images.is_empty() {
            let mut cx = elements_end;
            let chip_y = fy + space::SM - 1.0;
            let limit = fx + fw - space::SM;
            for (i, img) in chat.images.iter().enumerate() {
                let name = self.fit_ui(&img.name, font_size::XS, 120.0);
                let label = if img.width > 0 { format!("{name}  {}×{}", img.width, img.height) } else { name };
                let lw = self.text.measure_width(&label, font_size::XS, FontKind::Ui);
                let chip_w = lw + 20.0 + 18.0 + space::SM;
                if cx + chip_w > limit {
                    let more = format!("+{}", chat.images.len() - i);
                    self.text.draw_text_kind(&self.queue, &more, cx + 2.0, chip_y + 4.0, font_size::XS, th.fg_muted, FontKind::Ui);
                    break;
                }
                self.quads.push_rrect_border(cx, chip_y, chip_w, 22.0, quad::all(radius::SM), th.bg_hover, th.border, 1.0);
                self.draw_icon(icons::IMAGE, cx + 11.0, chip_y + 11.0, 12.0, th.accent);
                self.text.draw_text_kind(&self.queue, &label, cx + 20.0, chip_y + 4.0, font_size::XS, th.fg_text, FontKind::Ui);
                let xx = cx + chip_w - 18.0;
                let x_hot = over(xx, chip_y, 18.0, 22.0);
                self.draw_icon(icons::X, xx + 8.0, chip_y + 11.0, 9.0, if x_hot { th.fg_text } else { th.fg_faint });
                self.push_zone(xx, chip_y, 18.0, 22.0, OverlayHit::ChatRemoveImage(i));
                cx += chip_w + space::XS;
            }
        }
        if chat.input.is_empty() {
            self.text.draw_text_kind(
                &self.queue,
                match chat.provider {
                    crate::ai::Provider::Claude if chat.streaming => "Queue a message…  sent when Claude finishes",
                    crate::ai::Provider::Claude => "Ask Claude…  @ to add files, / for commands",
                    crate::ai::Provider::Copilot => "Ask Copilot…  (Enter to send, Shift+Enter for a new line)",
                },
                input_text_x,
                text_top + 2.0,
                font_size::SM,
                th.fg_faint,
                FontKind::Ui,
            );
            if chat.focused {
                self.quads.push_rect(input_text_x, text_top, CURSOR_W, CHAT_LINE_H, th.cursor);
                self.ime_caret = Some((input_text_x, text_top, CHAT_LINE_H));
            }
        } else {
            // Show a window of N rows that keeps the caret's row in view.
            let first = input_lines.len().saturating_sub(shown_input_lines).min(caret_row).max((caret_row + 1).saturating_sub(shown_input_lines));
            for (i, l) in input_lines[first..].iter().take(shown_input_lines).enumerate() {
                let row = first + i;
                let ry = text_top + i as f32 * CHAT_LINE_H;
                let (start, len, _) = input_spans[row];
                if let (true, Some((a, b))) = (chat.focused, sel_chars) {
                    // The part of the selection on this row (plus the
                    // newline, shown as half a cell).
                    let (ra, rb) = (a.max(start), b.min(start + len));
                    let through_eol = b > start + len && a <= start + len;
                    if ra < rb || through_eol {
                        let x0 = input_text_x + (ra.max(start) - start) as f32 * cw;
                        let x1 = input_text_x + (rb.max(ra) - start) as f32 * cw + if through_eol { cw * 0.5 } else { 0.0 };
                        self.quads.push_rect(x0, ry, (x1 - x0).max(2.0), CHAT_LINE_H, th.selection);
                    }
                }
                self.text.draw_text(&self.queue, l, input_text_x, ry, CHAT_TEXT_SIZE, th.fg_text);
            }
            if chat.focused && !crate::threads::field_elsewhere(chat) && caret_row >= first && caret_row < first + shown_input_lines {
                let (start, _, _) = input_spans[caret_row];
                let caret_x = input_text_x + (caret_char - start) as f32 * cw;
                let caret_y = text_top + (caret_row - first) as f32 * CHAT_LINE_H;
                self.quads.push_rect(caret_x, caret_y, CURSOR_W, CHAT_LINE_H, th.cursor);
                self.ime_caret = Some((caret_x, caret_y, CHAT_LINE_H));
            }
        }

        // Controls row:  [+] [/] [file]  ………  [model ▾] [mode ▾] [send]
        let cy = fy + field_h + space::MD;
        let cli = is_claude && crate::claude_cli::available();
        const CHIP_H: f32 = 22.0;
        // Right group, laid out from the right edge inward.
        let mut rx = fx + fw;
        {
            let can_send = !chat.input.trim().is_empty() || !chat.images.is_empty() || !chat.elements.is_empty();
            let (icon, hit, bg, fg) = if chat.streaming {
                (icons::STOP, OverlayHit::ChatStop, th.error, [1.0, 1.0, 1.0, 1.0])
            } else if can_send {
                (icons::ARROW_UP, OverlayHit::ChatSend, th.accent, [1.0, 1.0, 1.0, 1.0])
            } else {
                (icons::ARROW_UP, OverlayHit::ChatSend, th.bg_hover, th.fg_faint)
            };
            let (bw, bh) = (30.0, 24.0);
            let bx = rx - bw;
            let by = cy - 1.0;
            let hot = over(bx, by, bw, bh);
            let bg = if hot && !chat.streaming && can_send { th.border_focus } else { bg };
            self.raised(bx, by, bw, bh, quad::all(radius::MD), bg);
            self.draw_icon(icon, bx + bw * 0.5, by + bh * 0.5, 13.0, fg);
            if chat.streaming || can_send {
                self.push_zone(bx, by, bw, bh, hit);
            }
            rx = bx - space::SM;
        }
        if cli {
            // Permission mode: a tinted dot, a short name, a chevron.
            let (short, tint) = match chat.claude_mode.as_str() {
                "acceptEdits" => ("Auto-edit", th.warning),
                "plan" => ("Plan", th.info),
                "auto" => ("Auto", th.git_added),
                "bypassPermissions" => ("Bypass", th.error),
                _ => ("Ask", th.fg_muted),
            };
            let lw = self.text.measure_width(short, font_size::XS, FontKind::Ui);
            let mw = lw + space::MD * 2.0 + 10.0 + 12.0;
            let mx0 = rx - mw;
            let open = chat.menu.as_ref().is_some_and(|m| m.kind == crate::ai::MenuKind::Mode);
            let hot = over(mx0, cy, mw, CHIP_H);
            self.raised(mx0, cy, mw, CHIP_H, quad::all(radius::MD), if hot || open { th.bg_active } else { th.bg_hover });
            self.quads.push_circle(mx0 + space::MD + 3.0, cy + CHIP_H * 0.5, 3.0, tint);
            self.text.draw_text_kind(&self.queue, short, mx0 + space::MD + 10.0, cy + 4.0, font_size::XS, if chat.claude_mode == "default" { th.fg_muted } else { tint }, FontKind::Ui);
            self.draw_icon(icons::CHEVRON_DOWN, mx0 + mw - space::MD - 2.0, cy + CHIP_H * 0.5, 9.0, th.fg_faint);
            self.push_zone(mx0, cy, mw, CHIP_H, OverlayHit::ChatMenuOpen(crate::ai::MenuKind::Mode));
            rx = mx0 - space::XS;

            // Reasoning effort.
            if !chat.claude_effort.is_empty() {
                let label = match chat.claude_effort.as_str() {
                    "xhigh" => "X-High",
                    other => crate::ai::effort_label(other),
                };
                let lw = self.text.measure_width(label, font_size::XS, FontKind::Ui);
                let mw = lw + space::MD * 2.0 + 12.0;
                let mx0 = rx - mw;
                if mx0 > fx + 60.0 {
                    let open = chat.menu.as_ref().is_some_and(|m| m.kind == crate::ai::MenuKind::Effort);
                    let hot = over(mx0, cy, mw, CHIP_H);
                    self.raised(mx0, cy, mw, CHIP_H, quad::all(radius::MD), if hot || open { th.bg_active } else { th.bg_hover });
                    self.text.draw_text_kind(&self.queue, label, mx0 + space::MD, cy + 4.0, font_size::XS, th.fg_muted, FontKind::Ui);
                    self.draw_icon(icons::CHEVRON_DOWN, mx0 + mw - space::MD - 2.0, cy + CHIP_H * 0.5, 9.0, th.fg_faint);
                    self.push_zone(mx0, cy, mw, CHIP_H, OverlayHit::ChatMenuOpen(crate::ai::MenuKind::Effort));
                    rx = mx0 - space::XS;
                }
            }

            // Model.
            let name = chat.claude_model_name();
            let shown = self.fit_ui(&name, font_size::XS, 110.0);
            let lw = self.text.measure_width(&shown, font_size::XS, FontKind::Ui);
            let mw = lw + space::MD * 2.0 + 12.0;
            let mx0 = rx - mw;
            // Leave room for the + and / buttons on a narrow panel.
            if mx0 > fx + 60.0 {
                let open = chat.menu.as_ref().is_some_and(|m| m.kind == crate::ai::MenuKind::Model);
                let hot = over(mx0, cy, mw, CHIP_H);
                self.raised(mx0, cy, mw, CHIP_H, quad::all(radius::MD), if hot || open { th.bg_active } else { th.bg_hover });
                self.text.draw_text_kind(&self.queue, &shown, mx0 + space::MD, cy + 4.0, font_size::XS, th.fg_muted, FontKind::Ui);
                self.draw_icon(icons::CHEVRON_DOWN, mx0 + mw - space::MD - 2.0, cy + CHIP_H * 0.5, 9.0, th.fg_faint);
                self.push_zone(mx0, cy, mw, CHIP_H, OverlayHit::ChatMenuOpen(crate::ai::MenuKind::Model));
                rx = mx0 - space::XS;
            }
        }
        // Left group.
        if is_claude {
            let mut lx = fx;
            let bw = 24.0;
            // "+": attach files and images, context, history.
            {
                let open = chat.menu.as_ref().is_some_and(|m| m.kind == crate::ai::MenuKind::Attach);
                let hot = over(lx, cy, bw, CHIP_H);
                self.raised(lx, cy, bw, CHIP_H, quad::all(radius::MD), if hot || open { th.bg_active } else { th.bg_hover });
                self.draw_icon(icons::PLUS, lx + bw * 0.5, cy + CHIP_H * 0.5, 12.0, if hot || open { th.fg_text } else { th.fg_muted });
                self.push_zone(lx, cy, bw, CHIP_H, OverlayHit::ChatMenuOpen(crate::ai::MenuKind::Attach));
                lx += bw + space::XS;
            }
            // "/": slash commands.
            if cli {
                let open = chat.menu.as_ref().is_some_and(|m| m.kind == crate::ai::MenuKind::Slash);
                let hot = over(lx, cy, bw, CHIP_H);
                self.raised(lx, cy, bw, CHIP_H, quad::all(radius::MD), if hot || open { th.bg_active } else { th.bg_hover });
                let sw = self.text.measure_width("/", font_size::MD, FontKind::UiMedium);
                self.text.draw_text_kind(&self.queue, "/", lx + (bw - sw) * 0.5, cy + 3.0, font_size::MD, if hot || open { th.fg_text } else { th.fg_muted }, FontKind::UiMedium);
                self.push_zone(lx, cy, bw, CHIP_H, OverlayHit::ChatMenuOpen(crate::ai::MenuKind::Slash));
                lx += bw + space::XS;
            }
            // Context chip: the file being edited, sent along when on.
            let room = rx - lx - space::XS;
            if room >= 64.0 {
                let on = chat.include_context;
                let shown = self.fit_ui(ctx_name, font_size::XS, (room - 30.0).min(150.0));
                let lw = self.text.measure_width(&shown, font_size::XS, FontKind::Ui);
                let cw2 = lw + 23.0 + space::MD;
                let hot = over(lx, cy, cw2, CHIP_H);
                self.raised(lx, cy, cw2, CHIP_H, quad::all(radius::MD), if on { th.accent_soft } else if hot { th.bg_active } else { th.bg_hover });
                self.draw_icon(icons::FILE, lx + space::SM + 7.0, cy + CHIP_H * 0.5, 11.0, if on { th.accent } else { th.fg_faint });
                self.text.draw_text_kind(&self.queue, &shown, lx + 23.0, cy + 4.0, font_size::XS, if on { th.accent } else { th.fg_faint }, FontKind::Ui);
                if !on {
                    // Struck through: this file is not being sent.
                    self.quads.push_rect(lx + 23.0, cy + CHIP_H * 0.5, lw, 1.0, th.fg_faint);
                }
                self.push_zone(lx, cy, cw2, CHIP_H, OverlayHit::ChatToggleContext);
            }
        }

        // Popup above the prompt: slash commands, @files, model, mode, +,
        // history. On its own layer so the transcript can't show through.
        if let Some(menu) = chat.menu.as_ref().filter(|m| !m.items.is_empty()) {
            self.begin_layer();
            const ROW: f32 = 26.0;
            const MAX_ROWS: usize = 9;
            let n = menu.items.len();
            let visible = n.min(MAX_ROWS);
            let title_h = if menu.title.is_empty() { 0.0 } else { 22.0 };
            let ph = visible as f32 * ROW + space::MD + title_h;
            let (px0, pw) = (fx, fw);
            let py0 = (input_y - space::XS - ph).max(y + CHAT_HEADER_H + 2.0);
            self.surface(px0, py0, pw, ph, radius::MD, elevation::MED);
            self.push_zone(px0, py0, pw, ph, OverlayHit::ChatMenuBody);
            if !menu.title.is_empty() {
                self.text.draw_text_kind(&self.queue, menu.title, px0 + space::LG, py0 + 7.0, font_size::XS, th.fg_faint, FontKind::UiMedium);
            }
            // Keep the selected row in view.
            let first = (menu.sel + 1).saturating_sub(visible).min(n - visible);
            let checks = menu.items.iter().any(|i| i.checked) || matches!(menu.kind, crate::ai::MenuKind::Model | crate::ai::MenuKind::Mode | crate::ai::MenuKind::Effort);
            let text_x0 = px0 + space::LG + if checks { 18.0 } else { 0.0 };
            let right = px0 + pw - space::LG;
            for (row, item) in menu.items.iter().enumerate().skip(first).take(visible) {
                let ry = py0 + title_h + space::XS + (row - first) as f32 * ROW;
                let hot = over(px0, ry, pw, ROW);
                let selected = row == menu.sel;
                if selected || hot {
                    self.quads.push_rrect(px0 + space::XS, ry, pw - space::MD, ROW, quad::all(radius::SM), if selected { th.bg_selected } else { th.bg_hover });
                }
                if item.checked {
                    self.draw_icon(icons::CHECK, px0 + space::LG + 6.0, ry + ROW * 0.5, 12.0, th.accent);
                }
                let mut tx = text_x0;
                let label = self.fit_ui(&item.label, font_size::MD, (right - tx).max(20.0));
                self.text.draw_text_kind(&self.queue, &label, tx, ry + 5.0, font_size::MD, th.fg_text, FontKind::Ui);
                tx += self.text.measure_width(&label, font_size::MD, FontKind::Ui) + space::MD;
                if !item.hint.is_empty() && right - tx > 40.0 {
                    let hint = self.fit_ui(&item.hint, font_size::SM, (right - tx).min(130.0));
                    self.text.draw_text_kind(&self.queue, &hint, tx, ry + 6.0, font_size::SM, th.fg_faint, FontKind::Ui);
                    tx += self.text.measure_width(&hint, font_size::SM, FontKind::Ui) + space::MD;
                }
                if !item.detail.is_empty() && right - tx > 48.0 {
                    let detail = self.fit_ui(&item.detail, font_size::SM, right - tx);
                    self.text.draw_text_kind(&self.queue, &detail, tx, ry + 6.0, font_size::SM, th.fg_muted, FontKind::Ui);
                }
                self.push_zone(px0, ry, pw, ROW, OverlayHit::ChatMenuPick(row));
            }
            // More rows than fit: a thumb shows where the window is.
            if n > visible {
                let track = visible as f32 * ROW;
                let thumb = (track * visible as f32 / n as f32).max(18.0);
                let ty = py0 + title_h + space::XS + (track - thumb) * first as f32 / (n - visible) as f32;
                self.quads.push_rrect(px0 + pw - 5.0, ty, 3.0, thumb, quad::all(1.5), th.fg_faint);
            }
        }

        // Copilot's model picker, drawn last so it floats above the transcript.
        if chat.model_picker_open && matches!(chat.provider, crate::ai::Provider::Copilot) {
            self.begin_layer();
        }
        if chat.model_picker_open && matches!(chat.provider, crate::ai::Provider::Copilot) {
            const ROW: f32 = 26.0;
            const MAX_ROWS: usize = 12;
            let rows = chat.copilot_models.len().min(MAX_ROWS);
            let pw = (w - space::XXL * 2.0).min(320.0).max(160.0);
            let px0 = x + space::XXL;
            let py0 = y + CHAT_HEADER_H + space::XS;
            let ph = if rows == 0 {
                ROW + space::MD
            } else {
                rows as f32 * ROW + space::MD
            };
            self.surface(px0, py0, pw, ph, radius::MD, elevation::MED);
            self.push_zone(px0, py0, pw, ph, OverlayHit::Consume);

            if rows == 0 {
                self.text.draw_text_kind(
                    &self.queue,
                    "No models available",
                    px0 + space::LG,
                    py0 + space::MD,
                    font_size::SM,
                    th.fg_faint,
                    FontKind::Ui,
                );
            }
            for (i, m) in chat.copilot_models.iter().take(rows).enumerate() {
                let ry = py0 + space::XS + i as f32 * ROW;
                let hot = mouse.is_some_and(|(mx, my)| {
                    mx >= px0 && mx < px0 + pw && my >= ry && my < ry + ROW
                });
                // Selected = explicit choice, or the server default when the
                // user has not chosen one.
                let selected = match &chat.copilot_model {
                    Some(id) => id == &m.id,
                    None => m.is_default,
                };
                if hot || selected {
                    self.quads.push_rrect(
                        px0 + space::XS,
                        ry,
                        pw - space::MD,
                        ROW,
                        quad::all(radius::SM),
                        if selected { th.bg_selected } else { th.bg_hover },
                    );
                }
                if selected {
                    self.draw_icon(icons::CHECK, px0 + space::XL,
                        ry + ROW * 0.5,
                        12.0,
                        th.accent,
                    );
                }
                let label_x = px0 + space::XXL + space::XS;
                let label = self.fit_ui(&m.name, font_size::MD, px0 + pw - space::LG - label_x);
                self.text.draw_text_kind(
                    &self.queue,
                    &label,
                    label_x,
                    ry + 5.0,
                    font_size::MD,
                    if hot || selected { th.fg_text } else { th.fg_muted },
                    FontKind::Ui,
                );
                self.push_zone(px0, ry, pw, ROW, OverlayHit::SelectModel(i));
            }
        }
    }

    /// Signature popup: the signature label with the active parameter in the
    /// accent color, plus the first line of its docs when present.
    fn draw_signature(&mut self, x: f32, line_y: f32, screen_w: f32, sp: &SignaturePopup) {
        let th = self.theme;
        let cw = self.text.monospace_char_width(POPUP_TEXT_SIZE);
        let label = &sp.sig.label;
        let doc_line = sp.sig.doc.as_deref().and_then(|d| d.lines().find(|l| !l.trim().is_empty()));
        let label_w = label.chars().count() as f32 * cw;
        let doc_w = doc_line
            .map(|d| self.text.measure_width(d, font_size::SM, FontKind::Ui))
            .unwrap_or(0.0);
        let inner_w = label_w.max(doc_w).min(POPUP_MAX_W - POPUP_PAD * 2.0);
        let pw = inner_w + POPUP_PAD * 2.0;
        let rows = 1.0 + if doc_line.is_some() { 1.0 } else { 0.0 };
        let ph = rows * POPUP_LINE_H + POPUP_PAD * 2.0;
        let px = x.min(screen_w - pw).max(4.0);
        // Above the line; if there's no room, below it.
        let py = if line_y - ph - 4.0 > self.ed_top() {
            line_y - ph - 4.0
        } else {
            line_y + line_height() + 2.0
        };
        self.surface(px, py, pw, ph, radius::MD, elevation::MED);
        let ty = py + POPUP_PAD;
        self.text
            .draw_text(&self.queue, label, px + POPUP_PAD, ty, POPUP_TEXT_SIZE, th.fg_muted);
        if let Some((a, b)) = sp.sig.active_param {
            if a < b && b <= label.len() {
                // Byte offsets → char columns for the x position.
                let prefix_chars = label[..a].chars().count() as f32;
                let seg = &label[a..b];
                // Overdraw the active parameter in the accent, on a soft pill.
                let sx = px + POPUP_PAD + prefix_chars * cw;
                let sw = seg.chars().count() as f32 * cw;
                self.quads.push_rrect(
                    sx - 2.0,
                    ty - 1.0,
                    sw + 4.0,
                    POPUP_LINE_H,
                    quad::all(3.0),
                    th.accent_soft,
                );
                self.text.draw_text(&self.queue, seg, sx, ty, POPUP_TEXT_SIZE, th.accent);
            }
        }
        if let Some(d) = doc_line {
            let shown = self.fit_ui(d, font_size::SM, inner_w);
            self.text.draw_text_kind(
                &self.queue,
                &shown,
                px + POPUP_PAD,
                ty + POPUP_LINE_H,
                font_size::SM,
                th.fg_faint,
                FontKind::Ui,
            );
        }
    }

    /// Inline rename field drawn over the symbol's start.
    fn draw_rename_box(&mut self, x: f32, line_y: f32, screen_w: f32, rb: &RenameBox) {
        let th = self.theme;
        let cw = self.text.monospace_char_width(self.font_size);
        let text_w = rb.text.chars().count().max(6) as f32 * cw;
        let bw = (text_w + space::XL).min(screen_w - x - 8.0).max(80.0);
        let bh = line_height() + 6.0;
        let bx = x - space::SM;
        let by = line_y - 3.0;
        self.quads
            .push_shadow(bx, by + 2.0, bw, bh, quad::all(radius::SM), 10.0, -2.0, th.shadow);
        self.quads.push_rrect_border(
            bx,
            by,
            bw,
            bh,
            quad::all(radius::SM),
            th.bg_overlay,
            th.border_focus,
            1.0,
        );
        let text_y = self.code_text_y(line_y);
        self.draw_field_line(x, text_y, bw - space::SM, line_height() - 2.0, &rb.text, rb.field, self.font_size, FontKind::Mono, th.fg_text, true);
        // Hint under the box.
        self.text.draw_text_kind(
            &self.queue,
            "Enter to rename · Esc to cancel",
            bx,
            by + bh + space::XS,
            font_size::XS,
            th.fg_faint,
            FontKind::Ui,
        );
    }

    /// Code-action menu: a list of titles; the preferred one is marked.
    fn draw_code_actions(
        &mut self,
        x: f32,
        y: f32,
        screen_w: f32,
        screen_h: f32,
        m: &CodeActionMenu,
        mouse: Option<(f32, f32)>,
    ) {
        let th = self.theme;
        const ROW: f32 = 24.0;
        const MIN_W: f32 = 240.0;
        let titles: Vec<&str> = m.actions.iter().map(|a| a.title.as_str()).collect();
        let text_w = titles
            .iter()
            .map(|t| self.text.measure_width(t, font_size::MD, FontKind::Ui))
            .fold(0.0, f32::max);
        let pw = (text_w + 40.0 + space::XL).clamp(MIN_W, 520.0);
        let rows = if m.loading || m.actions.is_empty() { 1 } else { m.actions.len().min(12) };
        let ph = rows as f32 * ROW + space::MD;
        let px = x.min(screen_w - pw - 4.0).max(4.0);
        let py = y.min(screen_h - ph - 4.0).max(4.0);
        self.surface(px, py, pw, ph, radius::MD, elevation::MED);
        self.push_zone(px, py, pw, ph, OverlayHit::Consume);

        if m.loading || m.actions.is_empty() {
            self.text.draw_text_kind(
                &self.queue,
                if m.loading { "Loading actions…" } else { "No code actions available" },
                px + space::LG,
                py + space::MD,
                font_size::SM,
                th.fg_faint,
                FontKind::Ui,
            );
            return;
        }
        for (i, a) in m.actions.iter().take(rows).enumerate() {
            let ry = py + space::XS + i as f32 * ROW;
            let selected = i == m.selected;
            let hot = mouse.is_some_and(|(mx, my)| mx >= px && mx < px + pw && my >= ry && my < ry + ROW);
            if selected || hot {
                self.quads.push_rrect(
                    px + space::XS,
                    ry,
                    pw - space::MD,
                    ROW,
                    quad::all(radius::SM),
                    if selected { th.bg_selected } else { th.bg_hover },
                );
            }
            // Bulb for quick fixes, sparkle for refactors, dot otherwise.
            let (icon, tint) = match a.kind.as_deref() {
                Some(k) if k.starts_with("quickfix") => (icons::ALERT_CIRCLE, th.warning),
                Some(k) if k.starts_with("refactor") => (icons::SPARKLE, th.accent),
                _ => (icons::DOT, th.fg_faint),
            };
            self.draw_icon(icon, px + space::LG + 6.0, ry + ROW * 0.5, 12.0, tint);
            let shown = self.fit_ui(&a.title, font_size::MD, pw - 40.0 - space::XL);
            self.text.draw_text_kind(
                &self.queue,
                &shown,
                px + space::XXL + space::XS,
                ry + 5.0,
                font_size::MD,
                if a.edits.is_empty() { th.fg_faint } else if selected { th.fg_text } else { th.fg_muted },
                FontKind::Ui,
            );
            self.push_zone(px, ry, pw, ROW, OverlayHit::CodeAction(i));
        }
    }

    /// Problems tab: every diagnostic across open files, worst first, with a
    /// severity icon, message, and file:line. Rows jump to the diagnostic.
    /// Debug Console: output, newest at the bottom, over an expression
    /// prompt.
    fn draw_debug_console(&mut self, x: f32, y: f32, w: f32, h: f32, b: &BottomArgs<'_>) {
        use crate::dap::ConsoleKind;
        let th = self.theme;
        let c = b.console;
        let size = TERMINAL_FONT_SIZE;
        let line_h = TERMINAL_LINE_H;
        let input_h = (line_h + 10.0).round();
        let pad = TERMINAL_PAD_X;
        // The prompt row.
        let iy = y + h - input_h;
        self.quads.push_rect(x, iy, w, 1.0, th.border);
        let focused = b.focused;
        if focused {
            self.quads.push_rect(x, iy + 1.0, w, input_h - 1.0, th.bg_hover);
        }
        let prompt_color = if b.debugging { th.accent } else { th.fg_faint };
        self.draw_icon(icons::CHEVRON_RIGHT, x + pad + 6.0, iy + input_h * 0.5, 12.0, prompt_color);
        let tx = x + pad + 18.0;
        let text_y = iy + ((input_h - (size * 1.3).round()) * 0.5).floor();
        if c.input.is_empty() && !focused {
            let hint = if b.debugging { "Evaluate an expression in the current frame   ↑↓ history · ⌘K clear" } else { "Start debugging (F5) to evaluate expressions" };
            self.text.draw_text_kind(&self.queue, hint, tx, text_y, size, th.fg_faint, FontKind::Ui);
        } else {
            self.draw_field_line(tx, text_y, w - (tx - x) - pad, (size * 1.3).round(), &c.input, c.field, size, FontKind::Mono, th.fg_text, focused);
        }
        // Output, bottom-up, from the scroll position.
        let top = y + space::XS;
        let rows = ((iy - top) / line_h).floor().max(0.0) as usize;
        let end = c.lines.len().saturating_sub(c.scroll);
        let start = end.saturating_sub(rows);
        let text_off = ((line_h - (size * 1.3).round()) * 0.5).floor();
        let outer_clip = self.text.clip_x;
        self.text.clip_x = Some((x, x + w - TERMINAL_SCROLL_W));
        if c.lines.is_empty() {
            let msg = "Program output and debugger messages appear here.";
            self.text.draw_text_kind(&self.queue, msg, x + pad, top + text_off, size, th.fg_faint, FontKind::Ui);
        }
        let mut ry = iy - (end - start) as f32 * line_h - space::XS;
        for line in &c.lines[start..end] {
            let (color, kind, lead) = match line.kind {
                ConsoleKind::Out => (th.fg_terminal, FontKind::Mono, None),
                ConsoleKind::Err => (th.error, FontKind::Mono, None),
                ConsoleKind::Info => (th.fg_muted, FontKind::Mono, None),
                ConsoleKind::Input => (th.fg_text, FontKind::MonoBold, Some((icons::CHEVRON_RIGHT, th.accent))),
                ConsoleKind::Result => (th.syntax[19], FontKind::Mono, Some((icons::ARROW_LEFT, th.fg_faint))),
            };
            let lx = x + pad + if lead.is_some() { 18.0 } else { 0.0 };
            if let Some((icon, tint)) = lead {
                self.draw_icon(icon, x + pad + 6.0, ry + line_h * 0.5, 12.0, tint);
            }
            if !line.text.is_empty() {
                self.text.draw_text_kind(&self.queue, &line.text, lx, ry + text_off, size, color, kind);
            }
            ry += line_h;
        }
        self.text.clip_x = outer_clip;
        // Scroll indicator when not following the end.
        if c.lines.len() > rows && rows > 0 {
            let track = iy - top;
            let total = c.lines.len() as f32;
            let th_h = (track * rows as f32 / total).max(16.0);
            let pos = start as f32 / (total - rows as f32).max(1.0);
            let ty = top + (track - th_h) * pos.clamp(0.0, 1.0);
            self.quads.push_rrect(x + w - TERMINAL_SCROLL_W + 3.0, ty, TERMINAL_SCROLL_W - 6.0, th_h, quad::all(3.0), th.scrollbar_thumb);
        }
        // Clicking anywhere in the console focuses the prompt.
        self.push_zone(x, y, w, h, OverlayHit::BottomTab(BottomTab::DebugConsole));
    }

    /// The Output tab: one chip per channel, then the shown channel's
    /// last lines (scrolled with the wheel).
    fn draw_output(&mut self, x: f32, y: f32, w: f32, h: f32, o: &OutputView<'_>, mouse: Option<(f32, f32)>) {
        let th = self.theme;
        let size = TERMINAL_FONT_SIZE;
        let line_h = TERMINAL_LINE_H;
        let pad = TERMINAL_PAD_X;
        let mut top = y + space::XS;
        if o.channels.is_empty() {
            self.text.draw_text_kind(&self.queue, "Extensions write their logs here. Nothing yet.", x + pad, top + 4.0, size, th.fg_faint, FontKind::Ui);
            return;
        }
        // Channel chips.
        let chip_h = 20.0;
        let mut cx = x + pad;
        for (i, name) in o.channels.iter().enumerate() {
            let tw = self.text.measure_width(name, font_size::XS, FontKind::UiMedium);
            let cw = tw + space::MD * 2.0;
            if cx + cw > x + w - pad {
                break;
            }
            let active = i == o.active;
            let hot = mouse.is_some_and(|(mx, my)| mx >= cx && mx < cx + cw && my >= top && my < top + chip_h);
            if active {
                self.quads.push_rrect(cx, top, cw, chip_h, quad::all(radius::SM), th.bg_selected);
            } else if hot {
                self.quads.push_rrect(cx, top, cw, chip_h, quad::all(radius::SM), th.bg_hover);
            }
            self.text.draw_text_kind(&self.queue, name, cx + space::MD, top + 4.0, font_size::XS, if active { th.fg_text } else { th.fg_muted }, FontKind::UiMedium);
            self.push_zone(cx, top, cw, chip_h, OverlayHit::OutputChannel(i));
            cx += cw + space::XS;
        }
        top += chip_h + space::XS;
        self.quads.push_rect(x, top, w, 1.0, th.border);
        top += space::XS;
        // Lines, bottom-up from the scroll position.
        let bottom = y + h - space::XS;
        let rows = ((bottom - top) / line_h).floor().max(0.0) as usize;
        let total = o.text.lines().count();
        let end = total.saturating_sub(o.scroll.min(total.saturating_sub(rows.min(total))));
        let start = end.saturating_sub(rows);
        let text_off = ((line_h - (size * 1.3).round()) * 0.5).floor();
        let outer_clip = self.text.clip_x;
        self.text.clip_x = Some((x, x + w - TERMINAL_SCROLL_W));
        if total == 0 {
            self.text.draw_text_kind(&self.queue, "This channel is empty.", x + pad, top + text_off, size, th.fg_faint, FontKind::Ui);
        }
        let mut ry = top;
        for line in o.text.lines().skip(start).take(end - start) {
            if !line.is_empty() {
                let lower = line.get(..80.min(line.len())).map(str::to_ascii_lowercase).unwrap_or_default();
                let color = if lower.contains("[error]") {
                    th.error
                } else if lower.contains("[warn") {
                    th.warning
                } else {
                    th.fg_terminal
                };
                // Very long lines (minified dumps) are cut for the shaper.
                let shown = match line.char_indices().nth(600) {
                    Some((cut, _)) => &line[..cut],
                    None => line,
                };
                self.text.draw_text_kind(&self.queue, shown, x + pad, ry + text_off, size, color, FontKind::Mono);
            }
            ry += line_h;
        }
        self.text.clip_x = outer_clip;
        if total > rows && rows > 0 {
            let track = bottom - top;
            let th_h = (track * rows as f32 / total as f32).max(16.0);
            let pos = start as f32 / (total - rows) as f32;
            let ty = top + (track - th_h) * pos.clamp(0.0, 1.0);
            self.quads.push_rrect(x + w - TERMINAL_SCROLL_W + 3.0, ty, TERMINAL_SCROLL_W - 6.0, th_h, quad::all(3.0), th.scrollbar_thumb);
        }
    }

    fn draw_problems(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        rows: &[ProblemRow],
        scroll: usize,
        checking: bool,
        mouse: Option<(f32, f32)>,
    ) {
        let th = self.theme;
        const ROW: f32 = 22.0;
        if rows.is_empty() {
            self.draw_icon(icons::CHECK_CIRCLE, x + space::LG + 7.0, y + space::MD + 9.0, 14.0, th.git_added);
            let msg = if checking { "Checking the project…" } else { "No problems detected" };
            self.text.draw_text_kind(&self.queue, msg, x + space::XXL + space::MD, y + space::MD + 2.0, font_size::SM, th.fg_muted, FontKind::Ui);
            return;
        }
        let visible = ((h - space::XS) / ROW).floor().max(1.0) as usize;
        let scroll = scroll.min(rows.len().saturating_sub(visible));
        let mut ry = y + space::XS;
        let bottom = y + h;
        for (i, p) in rows.iter().enumerate().skip(scroll) {
            if ry + ROW > bottom {
                break;
            }
            let hot = mouse.is_some_and(|(mx, my)| mx >= x && mx < x + w && my >= ry && my < ry + ROW);
            if hot {
                self.quads.push_rrect(x + space::XS, ry, w - space::MD, ROW, quad::all(radius::SM), th.bg_hover);
            }
            let (icon, tint) = match p.severity {
                1 => (icons::ALERT_CIRCLE, th.error),
                2 => (icons::ALERT_TRIANGLE, th.warning),
                _ => (icons::INFO, th.info),
            };
            self.draw_icon(icon, x + space::LG + 6.0, ry + ROW * 0.5, 13.0, tint);
            let loc_w = self.text.measure_width(&p.where_, font_size::XS, FontKind::Ui).min(w * 0.4);
            let loc = self.fit_ui(&p.where_, font_size::XS, loc_w + 1.0);
            let msg_x = x + space::XXL + space::XS;
            let msg_avail = (w - (msg_x - x) - loc_w - space::XL).max(40.0);
            let msg = self.fit_ui(&p.message, font_size::SM, msg_avail);
            self.text.draw_text_kind(&self.queue, &msg, msg_x, ry + 4.0, font_size::SM, if hot { th.fg_text } else { th.fg_muted }, FontKind::Ui);
            self.text.draw_text_kind(&self.queue, &loc, x + w - loc_w - space::LG, ry + 5.0, font_size::XS, th.fg_faint, FontKind::Ui);
            self.push_zone(x, ry, w, ROW, OverlayHit::ProblemOpen(i, 0));
            ry += ROW;
        }
        // Scroll thumb when the list is longer than the panel.
        if rows.len() > visible {
            let track = h - space::XS * 2.0;
            let thumb = (track * visible as f32 / rows.len() as f32).max(18.0);
            let top = y + space::XS + (track - thumb) * scroll as f32 / (rows.len() - visible).max(1) as f32;
            self.quads.push_rrect(x + w - 8.0, top, 5.0, thumb, quad::all(2.5), th.scrollbar_thumb);
        }
    }

    /// The activity bar: a vertical strip of view switchers on the far left,
    /// with settings pinned to the bottom. The active view gets an accent bar
    /// on its left edge; Source Control carries a change-count badge.
    fn draw_activity_bar(
        &mut self,
        screen_h: f32,
        active: SidebarView,
        git: &RepoStatus,
        chat_open: bool,
        browser_open: bool,
        ext: &crate::ext_surface::Surface,
        mouse: Option<(f32, f32)>,
    ) {
        let th = self.theme;
        let top = MENU_BAR_H;
        let bottom = screen_h - STATUS_BAR_H;
        self.quads
            .push_rect(0.0, top, ACTIVITY_W, bottom - top, th.bg_sidebar);
        self.quads
            .push_rect(ACTIVITY_W - 1.0, top, 1.0, bottom - top, th.border);

        const BTN: f32 = 40.0;
        const ICON: f32 = 20.0;

        // (icon, hit, is-active, badge)
        let changed = git.entries.len();
        let canvas_icon = icons::Icon(icons::BOX.0, icons::codicon("map").unwrap_or(icons::BOX.1));
        let outline_icon = icons::Icon(icons::LIST.0, icons::codicon("list-tree").unwrap_or(icons::LIST.1));
        let beaker = icons::Icon(&[], icons::codicon("beaker").unwrap_or(icons::FLAME.1));
        let items: [(icons::Icon, OverlayHit, bool, usize); 10] = [
            (icons::FILES, OverlayHit::Activity(SidebarView::Explorer), active == SidebarView::Explorer, 0),
            (icons::SEARCH, OverlayHit::Activity(SidebarView::Search), active == SidebarView::Search, 0),
            (icons::SOURCE_CONTROL, OverlayHit::Activity(SidebarView::SourceControl), active == SidebarView::SourceControl, changed),
            (icons::BUG, OverlayHit::Activity(SidebarView::Debug), active == SidebarView::Debug, 0),
            (beaker, OverlayHit::Activity(SidebarView::Tests), active == SidebarView::Tests, 0),
            (icons::EXTENSIONS, OverlayHit::Activity(SidebarView::Extensions), active == SidebarView::Extensions, 0),
            (icons::SPARKLE, OverlayHit::ActivityChat, chat_open, 0),
            (icons::BROWSER, OverlayHit::ActivityBrowser, browser_open, 0),
            (canvas_icon, OverlayHit::Canvas(crate::canvas::CanvasHit::Toggle), self.canvas_active, 0),
            (outline_icon, OverlayHit::Activity(SidebarView::Outline), active == SidebarView::Outline, 0),
        ];
        let mut y = top + space::MD;
        // A short window: the buttons close up (down to 30 px apart) rather
        // than run into the settings gear; any that still do not fit are
        // left out (their commands and keys still work).
        let gear_y = bottom - BTN - space::MD;
        let room = gear_y - space::XS - y;
        let step = (BTN + space::XS).min((room / items.len() as f32).floor()).max(30.0);
        let btn = (step - space::XS).min(BTN);
        let bx = (ACTIVITY_W - btn) * 0.5;
        for (icon, hit, is_active, badge) in items {
            if y + btn > gear_y - space::XS {
                break;
            }
            let hot = mouse
                .is_some_and(|(mx, my)| mx >= 0.0 && mx < ACTIVITY_W && my >= y && my < y + btn);
            if hot && !is_active {
                self.quads
                    .push_rrect(bx, y, btn, btn, quad::all(radius::MD), th.bg_hover);
            }
            if is_active {
                self.quads
                    .push_rrect(0.0, y + 6.0, 2.0, btn - 12.0, quad::all(1.0), th.accent);
            }
            let tint = if is_active || hot { th.fg_text } else { th.fg_muted };
            self.draw_icon(icon, ACTIVITY_W * 0.5, y + btn * 0.5, ICON, tint);
            if badge > 0 {
                let label = if badge > 99 { "99+".to_string() } else { badge.to_string() };
                let tw = self.text.measure_width(&label, font_size::XS, FontKind::Ui);
                let bw = (tw + space::SM).max(16.0);
                let bxx = ACTIVITY_W * 0.5 + 4.0;
                let byy = y + 4.0;
                self.quads.push_rrect(bxx, byy, bw, 16.0, quad::all(8.0), th.accent);
                self.text.draw_text_kind(
                    &self.queue,
                    &label,
                    bxx + (bw - tw) * 0.5,
                    byy + 2.0,
                    font_size::XS,
                    th.fg_status_text,
                    FontKind::Ui,
                );
            }
            self.push_zone(0.0, y, ACTIVITY_W, btn, hit);
            y += step;
        }
        // Extensions' own containers follow the built-in views.
        self.draw_ext_activity(y, bottom - BTN - space::MD * 2.0, ext, active == SidebarView::Extension, mouse);

        // Settings, pinned to the bottom.
        let sy = gear_y;
        let bx = (ACTIVITY_W - BTN) * 0.5;
        let hot = mouse
            .is_some_and(|(mx, my)| mx >= 0.0 && mx < ACTIVITY_W && my >= sy && my < sy + BTN);
        if hot {
            self.quads
                .push_rrect(bx, sy, BTN, BTN, quad::all(radius::MD), th.bg_hover);
        }
        self.draw_icon(icons::SETTINGS, ACTIVITY_W * 0.5,
            sy + BTN * 0.5,
            ICON,
            if hot { th.fg_text } else { th.fg_muted },
        );
        self.push_zone(0.0, sy, ACTIVITY_W, BTN, OverlayHit::ActivitySettings);
    }

    /// Draw one row of marked-up prose (see `MK_*`): bold and italic runs in
    /// their faces, inline code in the monospace face on a faint pill.
    #[allow(clippy::too_many_arguments)]
    fn draw_rich_line(&mut self, text: &str, x: f32, y: f32, size: f32, color: [f32; 4], base: FontKind, row_h: f32) {
        if !text.chars().any(is_marker) {
            self.text.draw_text_kind(&self.queue, text, x, y, size, color, base);
            return;
        }
        let th = self.theme;
        let (mut bold, mut italic, mut code) = (false, false, false);
        let mut pen = x;
        let mut seg = String::new();
        let mut flush = |me: &mut Self, seg: &mut String, pen: &mut f32, bold: bool, italic: bool, code: bool| {
            if seg.is_empty() {
                return;
            }
            if code {
                let csize = size - 0.5;
                let w = seg.chars().count() as f32 * me.text.monospace_char_width(csize);
                me.quads.push_rrect(*pen - 2.0, y - 1.0, w + 4.0, row_h - 2.0, quad::all(3.0), th.bg_hover);
                me.text.draw_text_kind(&me.queue, seg, *pen, y, csize, th.fg_text, FontKind::Mono);
                *pen += w;
            } else {
                let kind = if bold { FontKind::UiBold } else if italic { FontKind::UiItalic } else { base };
                me.text.draw_text_kind(&me.queue, seg, *pen, y, size, color, kind);
                *pen += me.text.measure_width(seg, size, kind);
            }
            seg.clear();
        };
        for c in text.chars() {
            if is_marker(c) {
                flush(self, &mut seg, &mut pen, bold, italic, code);
                match c {
                    MK_BOLD_ON => bold = true,
                    MK_BOLD_OFF => bold = false,
                    MK_ITALIC_ON => italic = true,
                    MK_ITALIC_OFF => italic = false,
                    MK_CODE_ON => code = true,
                    _ => code = false,
                }
            } else {
                seg.push(c);
            }
        }
        flush(self, &mut seg, &mut pen, bold, italic, code);
    }

    /// Text of a one-line input with its selection and caret, scrolled
    /// sideways so the caret stays in view. `(x, w)` is the text area, `y`
    /// the top of the text's line box, `caret_h` the caret's height.
    #[allow(clippy::too_many_arguments)]
    fn draw_field_line(&mut self, x: f32, y: f32, w: f32, caret_h: f32, text: &str, field: FieldState, size: f32, kind: FontKind, color: [f32; 4], focused: bool) {
        let th = self.theme;
        let mut st = field;
        st.clamp(text);
        let mono = matches!(kind, FontKind::Mono | FontKind::MonoBold | FontKind::MonoItalic);
        let cw = if mono { self.text.monospace_char_width(size) } else { 0.0 };
        let mut px = |me: &mut Self, upto: usize| -> f32 {
            if mono { text[..upto].chars().count() as f32 * cw } else { me.text.measure_width(&text[..upto], size, kind) }
        };
        let caret = px(self, st.cursor);
        let scroll = (caret - (w - 6.0)).max(0.0);
        let outer_clip = self.text.clip_x;
        self.text.clip_x = Some((x, x + w));
        if focused {
            if let Some((a, b)) = st.selection(text) {
                let x0 = (x + px(self, a) - scroll).max(x);
                let x1 = (x + px(self, b) - scroll).min(x + w);
                if x1 > x0 {
                    self.quads.push_rect(x0, y - 1.0, x1 - x0, caret_h, th.selection);
                }
            }
        }
        if !text.is_empty() {
            self.text.draw_text_kind(&self.queue, text, x - scroll, y, size, color, kind);
        }
        if focused {
            let cx = (x + caret - scroll).clamp(x, x + w - CURSOR_W);
            self.quads.push_rect(cx, y - 1.0, CURSOR_W, caret_h, th.cursor);
            self.ime_caret = Some((cx, y - 1.0, caret_h));
        }
        self.text.clip_x = outer_clip;
    }

    /// `text` broken into lines no wider than `w` (UI font, at spaces).
    fn wrap_ui(&mut self, text: &str, size: f32, w: f32) -> Vec<String> {
        let mut lines: Vec<String> = Vec::new();
        let mut cur = String::new();
        for word in text.split(' ') {
            let candidate = if cur.is_empty() { word.to_string() } else { format!("{cur} {word}") };
            if !cur.is_empty() && self.text.measure_width(&candidate, size, FontKind::Ui) > w {
                lines.push(std::mem::take(&mut cur));
                cur = word.to_string();
            } else {
                cur = candidate;
            }
        }
        if !cur.is_empty() {
            lines.push(cur);
        }
        lines
    }

    /// A single-line text field: bordered box, placeholder, caret when focused.
    /// Returns nothing; callers register their own zones.
    #[allow(clippy::too_many_arguments)]
    fn text_field(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        text: &str,
        field: FieldState,
        placeholder: &str,
        focused: bool,
    ) {
        let th = self.theme;
        self.quads.push_rrect_border(
            x,
            y,
            w,
            h,
            quad::all(radius::SM),
            th.bg_input,
            if focused { th.border_focus } else { th.border },
            1.0,
        );
        let ty = y + (h - 14.0) * 0.5;
        if text.is_empty() {
            self.text.draw_text_kind(
                &self.queue,
                placeholder,
                x + space::SM,
                ty,
                font_size::SM,
                th.fg_faint,
                FontKind::Ui,
            );
        }
        if !text.is_empty() || focused {
            self.draw_field_line(x + space::SM, ty, w - space::SM * 2.0, 16.0, text, field, 12.0, FontKind::Mono, th.fg_text, focused);
        }
    }

    /// Source Control view: commit box, then Staged / Changes lists with
    /// per-row stage/unstage buttons that appear on hover.
    fn draw_git_view(
        &mut self,
        sx: f32,
        screen_h: f32,
        git: &RepoStatus,
        panel: &GitPanel,
        mouse: Option<(f32, f32)>,
    ) {
        let th = self.theme;
        let pw = self.sidebar_w - sx;
        self.section_label(sx + space::LG, SIDEBAR_TOP + 9.0, "SOURCE CONTROL");
        let bottom = screen_h - STATUS_BAR_H;
        // Header actions, right-aligned: pull, push, fetch.
        if git.branch.is_some() {
            let bw = 22.0;
            let by = SIDEBAR_TOP + (TREE_HEADER_H - bw) * 0.5;
            let mut bx = self.sidebar_w - space::MD - bw;
            let busy = git.busy.is_some();
            for (icon, op) in [
                (icons::REFRESH, crate::git::RemoteOp::Fetch),
                (icons::REPO_PUSH, crate::git::RemoteOp::Push),
                (icons::REPO_PULL, crate::git::RemoteOp::Pull),
            ] {
                let hot = !busy && mouse.is_some_and(|(mx, my)| mx >= bx && mx < bx + bw && my >= by && my < by + bw);
                if hot {
                    self.quads.push_rrect(bx, by, bw, bw, quad::all(radius::SM), th.bg_active);
                }
                self.draw_icon(icon, bx + bw * 0.5, by + bw * 0.5, 16.0, if busy { th.fg_faint } else if hot { th.fg_text } else { th.fg_muted });
                if !busy {
                    self.push_zone(bx, by, bw, bw, OverlayHit::GitRemote(op));
                }
                bx -= bw + 2.0;
            }
            // Every uncommitted change in one tab (`diff_tab.rs`).
            let hot = mouse.is_some_and(|(mx, my)| mx >= bx && mx < bx + bw && my >= by && my < by + bw);
            if hot {
                self.quads.push_rrect(bx, by, bw, bw, quad::all(radius::SM), th.bg_active);
            }
            self.draw_icon(icons::DIFF, bx + bw * 0.5, by + bw * 0.5, 16.0, if hot { th.fg_text } else { th.fg_muted });
            self.push_zone(bx, by, bw, bw, OverlayHit::DiffTab(crate::diff_tab::DiffHit::OpenProject));
        }

        // Branch line.
        let mut y = SIDEBAR_TOP + TREE_HEADER_H;
        if let Some(b) = &git.branch {
            self.draw_icon(icons::GIT_BRANCH, sx + space::LG + 6.0,
                y + 10.0,
                13.0,
                th.fg_muted,
            );
            // Sync button at the right of the branch line: counts, or
            // "Publish" for a branch with no upstream yet.
            let sync_label = match git.busy {
                Some(b) => b.to_string(),
                None if !git.has_upstream => "Publish".to_string(),
                None if git.ahead == 0 && git.behind == 0 => "Sync".to_string(),
                None => format!("{}↓ {}↑", git.behind, git.ahead),
            };
            let lw = self.text.measure_width(&sync_label, font_size::SM, FontKind::Ui);
            let sw = lw + 16.0 + space::SM * 3.0;
            let sbx = self.sidebar_w - space::MD - sw;
            let sby = y;
            let s_hot = git.busy.is_none() && mouse.is_some_and(|(mx, my)| mx >= sbx && mx < sbx + sw && my >= sby && my < sby + 20.0);
            self.quads.push_rrect(sbx, sby, sw, 20.0, quad::all(radius::SM), if s_hot { th.bg_active } else { th.bg_hover });
            self.draw_icon(icons::SYNC, sbx + space::SM + 8.0, sby + 10.0, 16.0, th.fg_muted);
            self.text.draw_text_kind(&self.queue, &sync_label, sbx + space::SM * 2.0 + 16.0, sby + 3.0, font_size::SM, th.fg_text, FontKind::Ui);
            if git.busy.is_none() {
                self.push_zone(sbx, sby, sw, 20.0, OverlayHit::GitRemote(crate::git::RemoteOp::Sync));
            }
            let shown = self.fit_ui(b, font_size::MD, (sbx - (sx + space::LG + 18.0) - space::SM).max(20.0));
            self.text.draw_text_kind(
                &self.queue,
                &shown,
                sx + space::LG + 18.0,
                y + 3.0,
                font_size::MD,
                th.fg_text,
                FontKind::Ui,
            );
        } else {
            self.text.draw_text_kind(
                &self.queue,
                "Not a git repository",
                sx + space::LG,
                y + 3.0,
                font_size::MD,
                th.fg_faint,
                FontKind::Ui,
            );
            if self.no_folder {
                self.draw_no_folder(sx, y + 22.0, mouse);
            } else {
                self.draw_init_repo(sx, y + 28.0, mouse);
            }
            return;
        }
        y += 26.0;

        // Commit message box + button (`git_view.rs`).
        y = self.draw_commit_box(sx, y, git, panel, mouse) + space::LG;

        // Two groups. Each: header with count + bulk action, then rows.
        const ROW: f32 = 22.0;
        let groups: [(&str, bool, OverlayHit); 2] = [
            ("STAGED CHANGES", true, OverlayHit::GitUnstageAll),
            ("CHANGES", false, OverlayHit::GitStageAll),
        ];
        for (title, staged, bulk) in groups {
            let count = git.entries.iter().filter(|e| e.staged == staged).count();
            if y + ROW > bottom {
                break;
            }
            self.section_label(sx + space::LG, y + 5.0, title);
            let cnt = count.to_string();
            let tw = self.text.measure_width(title, font_size::XS, FontKind::Ui);
            self.text.draw_text_kind(
                &self.queue,
                &cnt,
                sx + space::LG + tw + space::SM,
                y + 5.0,
                font_size::XS,
                th.fg_faint,
                FontKind::Ui,
            );
            // Bulk action button (stage all / unstage all) on the right,
            // and Discard All beside it for unstaged changes.
            if count > 0 && !staged {
                let bw = 18.0;
                let bx = self.sidebar_w - space::MD - bw * 2.0 - 2.0;
                let hot = mouse.is_some_and(|(mx, my)| mx >= bx && mx < bx + bw && my >= y && my < y + ROW);
                if hot {
                    self.quads.push_rrect(bx, y + 2.0, bw, bw, quad::all(radius::SM), th.bg_active);
                }
                self.draw_icon(icons::DISCARD, bx + bw * 0.5, y + 2.0 + bw * 0.5, 16.0, if hot { th.fg_text } else { th.fg_muted });
                self.push_zone(bx, y, bw, ROW, OverlayHit::GitDiscardAllBtn);
            }
            if count > 0 {
                let bw = 18.0;
                let bx = self.sidebar_w - space::MD - bw;
                let hot = mouse.is_some_and(|(mx, my)| {
                    mx >= bx && mx < bx + bw && my >= y && my < y + ROW
                });
                if hot {
                    self.quads
                        .push_rrect(bx, y + 2.0, bw, bw, quad::all(radius::SM), th.bg_active);
                }
                let icon = if staged { icons::MINUS } else { icons::PLUS };
                self.draw_icon(icon, bx + bw * 0.5,
                    y + 2.0 + bw * 0.5,
                    12.0,
                    if hot { th.fg_text } else { th.fg_muted },
                );
                self.push_zone(bx, y, bw, ROW, bulk);
            }
            y += ROW;

            if count == 0 {
                self.text.draw_text_kind(
                    &self.queue,
                    if staged { "Nothing staged" } else { "No changes" },
                    sx + space::XL,
                    y + 3.0,
                    font_size::SM,
                    th.fg_faint,
                    FontKind::Ui,
                );
                y += ROW;
                continue;
            }

            for (i, e) in git.entries.iter().enumerate() {
                if e.staged != staged {
                    continue;
                }
                if y + ROW > bottom {
                    break;
                }
                let hot = mouse.is_some_and(|(mx, my)| {
                    mx >= sx && mx < self.sidebar_w && my >= y && my < y + ROW
                });
                if hot {
                    self.quads.push_rrect(
                        sx + space::XS,
                        y,
                        pw - space::MD,
                        ROW,
                        quad::all(radius::SM),
                        th.bg_hover,
                    );
                }
                let name = e
                    .path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("?");
                let (letter, tint) = match e.status {
                    FileStatus::Modified => ("M", th.git_modified),
                    FileStatus::Added => ("A", th.git_added),
                    FileStatus::Untracked => ("U", th.git_added),
                    FileStatus::Deleted => ("D", th.git_deleted),
                    FileStatus::Conflicted => ("!", th.git_conflict),
                };
                self.draw_file_icon(name, sx + space::LG + 6.5, y + ROW * 0.5, None);
                // Name, then a dim relative dir, then the status letter and
                // (on hover) the stage/unstage button at the far right.
                let action_w = if hot { if staged { 44.0 } else { 66.0 } } else { 0.0 };
                let right = self.sidebar_w - space::MD - 14.0 - action_w;
                let name_x = sx + space::LG + 13.0 + space::SM;
                let shown = self.fit_ui(name, font_size::MD, (right - name_x) * 0.6);
                self.text.draw_text_kind(
                    &self.queue,
                    &shown,
                    name_x,
                    y + 4.0,
                    font_size::MD,
                    tint,
                    FontKind::Ui,
                );
                let nw = self.text.measure_width(&shown, font_size::MD, FontKind::Ui);
                let dir = e
                    .path
                    .parent()
                    .and_then(|d| d.file_name())
                    .and_then(|n| n.to_str())
                    .unwrap_or("");
                if !dir.is_empty() {
                    let dx = name_x + nw + space::SM;
                    let dshown = self.fit_ui(dir, font_size::XS, (right - dx).max(0.0));
                    self.text.draw_text_kind(
                        &self.queue,
                        &dshown,
                        dx,
                        y + 6.0,
                        font_size::XS,
                        th.fg_faint,
                        FontKind::Ui,
                    );
                }
                self.text.draw_text_kind(
                    &self.queue,
                    letter,
                    right + 2.0,
                    y + 5.0,
                    font_size::XS,
                    tint,
                    FontKind::Ui,
                );
                self.push_zone(sx, y, pw, ROW, OverlayHit::GitOpen(i));
                if hot {
                    let bw = 18.0;
                    let bx = self.sidebar_w - space::MD - bw;
                    let on_btn = mouse.is_some_and(|(mx, my)| {
                        mx >= bx && mx < bx + bw && my >= y && my < y + ROW
                    });
                    if on_btn {
                        self.quads
                            .push_rrect(bx, y + 2.0, bw, bw, quad::all(radius::SM), th.bg_active);
                    }
                    let icon = if staged { icons::MINUS } else { icons::PLUS };
                    self.draw_icon(icon, bx + bw * 0.5,
                        y + 2.0 + bw * 0.5,
                        12.0,
                        if on_btn { th.fg_text } else { th.fg_muted },
                    );
                    let hit = if staged {
                        OverlayHit::GitUnstage(i)
                    } else {
                        OverlayHit::GitStage(i)
                    };
                    self.push_zone(bx, y, bw, ROW, hit);
                    // Then, leftwards: discard (unstaged only), open file.
                    let mut ax = bx - bw - 2.0;
                    let extra: &[(icons::Icon, OverlayHit)] = if staged {
                        &[(icons::GO_TO_FILE, OverlayHit::GitOpenFileAt(i))]
                    } else {
                        &[(icons::DISCARD, OverlayHit::GitDiscardAt(i)), (icons::GO_TO_FILE, OverlayHit::GitOpenFileAt(i))]
                    };
                    for &(icon, hit) in extra {
                        let on = mouse.is_some_and(|(mx, my)| mx >= ax && mx < ax + bw && my >= y && my < y + ROW);
                        if on {
                            self.quads.push_rrect(ax, y + 2.0, bw, bw, quad::all(radius::SM), th.bg_active);
                        }
                        self.draw_icon(icon, ax + bw * 0.5, y + 2.0 + bw * 0.5, 16.0, if on { th.fg_text } else { th.fg_muted });
                        self.push_zone(ax, y, bw, ROW, hit);
                        ax -= bw + 2.0;
                    }
                }
                y += ROW;
            }
            y += space::MD;
        }
    }

    /// Upload a bitmap for the chat transcript (a screenshot, an image a
    /// tool returned) under `key`; rows refer to it by that key.
    pub fn upload_image(&mut self, key: u64, w: u32, h: u32, rgba: &[u8]) {
        self.image.set_rgba(&self.device, &self.queue, key, w, h, rgba);
    }

    /// Upload a decoded picture (premultiplied pixels and its mipmaps) for
    /// an image tab.
    pub fn upload_image_levels(&mut self, key: u64, w: u32, h: u32, level0: &[u8], mips: &[Vec<u8>]) {
        // A picture too large for one texture is held at whatever fits.
        let max = self.device.limits().max_texture_dimension_2d;
        if w > max || h > max {
            tracing::warn!("image {w}x{h} exceeds the texture limit {max}");
            return;
        }
        self.image.set_levels(&self.device, &self.queue, key, w, h, level0, mips);
    }

    /// Replace the pixels of a picture already uploaded (the next frame of
    /// an animation).
    pub fn update_image(&mut self, key: u64, w: u32, h: u32, rgba: &[u8]) {
        if !self.image.write_sub(&self.queue, key, 0, 0, w, h, rgba) {
            self.image.set_levels(&self.device, &self.queue, key, w, h, rgba, &[]);
        }
    }

    pub fn has_image(&self, key: u64) -> bool {
        self.image.contains(key)
    }

    pub fn remove_image(&mut self, key: u64) {
        self.image.remove(key);
    }

    /// The area an image tab in editor group `group` draws its picture in.
    pub fn image_view_rect(&self, group: usize) -> crate::imageview::ViewRect {
        let (x0, x1) = self.group_rect(group);
        let r = self.pane_rect(group);
        let (bottom, top) = (r.3, r.1 + TAB_H + BREADCRUMB_H);
        crate::imageview::ViewRect { x: x0, y: top, w: (x1 - x0).max(1.0), h: (bottom - top).max(1.0) }
    }

    /// An image tab's content: the picture at its zoom and position, on a
    /// checkerboard where it is transparent. Fills the group's whole
    /// editor area (a picture has no gutter, scrollbar or minimap).
    fn draw_image_view(&mut self, file: &OpenFile, group: usize) {
        use crate::imageview::{Load, PIXELATE_FROM};
        let Some(v) = file.image.as_ref() else { return };
        let th = self.theme;
        let rect = self.image_view_rect(group);
        // The canvas is a shade off the editor colour so the picture's own
        // edges read against it.
        let canvas = mix(th.bg_editor, if th.is_light { [0.0, 0.0, 0.0, 1.0] } else { [0.0, 0.0, 0.0, 1.0] }, if th.is_light { 0.04 } else { 0.22 });
        self.quads.push_rect(rect.x, rect.y, rect.w, rect.h, canvas);
        let centre_note = |this: &mut Self, text: &str, color: [f32; 4]| {
            let lines = this.wrap_ui(text, font_size::MD, (rect.w - 48.0).max(80.0));
            let mut y = rect.y + rect.h * 0.5 - lines.len() as f32 * 9.0;
            for l in &lines {
                let tw = this.text.measure_width(l, font_size::MD, FontKind::Ui);
                this.text.draw_text_kind(&this.queue, l, (rect.x + (rect.w - tw) * 0.5).round(), y.round(), font_size::MD, color, FontKind::Ui);
                y += 18.0;
            }
        };
        match &v.load {
            Load::Loading if !self.image.contains(v.key) => {
                centre_note(self, "Loading…", th.fg_faint);
                return;
            }
            Load::Failed(why) => {
                self.draw_icon(icons::FILE_MEDIA, rect.x + rect.w * 0.5, rect.y + rect.h * 0.5 - 34.0, 24.0, th.fg_faint);
                centre_note(self, why, th.fg_muted);
                return;
            }
            _ => {}
        }
        if v.w == 0 || v.h == 0 {
            return;
        }
        let l = v.layout(rect);
        let clip = (rect.x, rect.y, rect.w, rect.h);
        // A hairline frame and soft shadow around a picture that doesn't
        // fill the view, so a dark picture doesn't melt into the canvas.
        if l.x > rect.x || l.y > rect.y {
            let (fx, fy, fw, fh) = (l.x.max(rect.x), l.y.max(rect.y), l.w.min(rect.w), l.h.min(rect.h));
            let (blur, spread, dy) = elevation::LOW;
            self.quads.push_shadow(fx, fy + dy, fw, fh, quad::all(0.0), blur, spread, th.shadow);
            self.quads.push_rect(fx - 1.0, fy - 1.0, fw + 2.0, fh + 2.0, th.border);
        }
        if let Some(b) = crate::image::Blit::full(l.x, l.y, l.w, l.h).clipped(clip) {
            // Hard pixel edges once single pixels are clearly visible.
            let per_texel = l.scale * self.scale * v.w as f32 / v.tex_w.max(1) as f32;
            let nearest = per_texel >= PIXELATE_FROM && v.svg.is_none();
            let checker = v.has_alpha.then_some((l.x, l.y, 8.0));
            self.image.push(v.key, b, nearest, checker);
        }
    }

    /// The zoom controls of an image tab, at the right end of its group's
    /// part of the breadcrumb strip. Returns the x where they start.
    fn draw_image_toolbar(&mut self, file_idx: usize, file: &OpenFile, group: usize, mouse: Option<(f32, f32)>) -> f32 {
        use crate::image_tabs::ImageAct;
        let (gx0, gx1) = self.group_rect(group);
        let Some(v) = file.image.as_ref().filter(|v| v.is_ready()) else { return gx1 };
        let th = self.theme;
        let rect = self.image_view_rect(group);
        let strip_y = self.pane_rect(group).1 + TAB_H;
        const BTN: f32 = 22.0;
        let by = strip_y + 1.0;
        let bh = BREADCRUMB_H - 3.0;
        let cy = strip_y + BREADCRUMB_H * 0.5;
        let zoom = v.zoom_label(rect);
        let zoom_w = self.text.measure_width("1600%", font_size::SM, FontKind::Ui).ceil() + space::MD;
        let dims = format!("{} × {}", v.w, v.h);
        let dims_w = self.text.measure_width(&dims, font_size::SM, FontKind::Ui).ceil();
        let fitted = matches!(v.zoom, crate::imageview::Zoom::Fit);
        let animated = v.is_animated();
        let total = space::MD + BTN + space::XS + BTN + zoom_w + BTN + if animated { BTN + space::SM } else { 0.0 } + space::LG + dims_w + space::LG;
        // Too narrow for the lot: drop the dimensions (the status bar has
        // them), then give up.
        let show_dims = gx1 - gx0 > total + 120.0;
        let total = if show_dims { total } else { total - dims_w - space::LG };
        if gx1 - gx0 < total + 8.0 {
            return gx1;
        }
        let x_start = gx1 - total;
        // Covers breadcrumbs that run this far.
        self.quads.push_rect(x_start, strip_y, total - 1.0, BREADCRUMB_H - 1.0, th.bg_editor);
        let mut x = x_start + space::LG;
        if show_dims {
            self.text.draw_text_kind(&self.queue, &dims, x, strip_y + 5.0, font_size::SM, th.fg_faint, FontKind::Ui);
            x += dims_w + space::LG;
        }
        let mut button = |this: &mut Self, x: f32, w: f32, icon: Option<icons::Icon>, label: Option<&str>, act: ImageAct, on: bool| {
            let hot = mouse.is_some_and(|(mx, my)| mx >= x && mx < x + w && my >= by && my < by + bh);
            if hot || on {
                this.quads.push_rrect(x, by + 1.0, w, bh - 2.0, quad::all(radius::SM), if hot { th.bg_active } else { th.bg_hover });
            }
            if let Some(icon) = icon {
                this.draw_icon(icon, x + w * 0.5, cy, 16.0, if hot { th.fg_text } else { th.fg_muted });
            }
            if let Some(label) = label {
                let tw = this.text.measure_width(label, font_size::SM, FontKind::Ui);
                this.text.draw_text_kind(&this.queue, label, (x + (w - tw) * 0.5).round(), strip_y + 5.0, font_size::SM, if hot { th.fg_text } else { th.fg_muted }, FontKind::Ui);
            }
            this.push_zone(x, by, w, bh, OverlayHit::ImageAct(file_idx, act));
        };
        if animated {
            button(self, x, BTN, Some(if v.playing { icons::PAUSE } else { icons::PLAY }), None, ImageAct::PlayPause, false);
            x += BTN + space::SM;
        }
        button(self, x, BTN, Some(icons::ZOOM_OUT), None, ImageAct::ZoomOut, false);
        x += BTN;
        button(self, x, zoom_w, None, Some(&zoom), ImageAct::Menu, false);
        x += zoom_w;
        button(self, x, BTN, Some(icons::ZOOM_IN), None, ImageAct::ZoomIn, false);
        x += BTN + space::XS;
        button(self, x, BTN, Some(if fitted { icons::SCREEN_FULL } else { icons::SCREEN_NORMAL }), None, ImageAct::ToggleFit, false);
        x_start
    }

    /// Embedded browser: toolbar (back/forward/reload + URL field), the live
    /// mirror of the tab aspect-fitted in the middle, and a Console | Network
    /// strip along the bottom.
    fn draw_browser_panel(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        b: &BrowserPanel,
        mouse: Option<(f32, f32)>,
    ) {
        let th = self.theme;
        self.quads.push_rect(x, y, w, h, th.bg_chat);
        self.quads.push_rect(x, y, 1.0, h, th.border);
        self.push_zone(x, y, w, h, OverlayHit::Consume);
        let hot = |bx: f32, by: f32, bw: f32, bh: f32| mouse.is_some_and(|(mx, my)| mx >= bx && mx < bx + bw && my >= by && my < by + bh);

        // ---- Toolbar ----
        const BAR_H: f32 = 36.0;
        self.quads.push_rect(x, y, w, BAR_H, th.bg_title);
        self.quads.push_rect(x, y + BAR_H - 1.0, w, 1.0, th.border);
        const B: f32 = 24.0;
        let by = y + (BAR_H - B) * 0.5;
        let mut bx = x + space::MD;
        let reload = if b.loading { (icons::X, OverlayHit::BrowserStop) } else { (icons::REFRESH, OverlayHit::BrowserReload) };
        for (icon, hit) in [(icons::ARROW_LEFT, OverlayHit::BrowserBack), (icons::ARROW_RIGHT, OverlayHit::BrowserForward), reload] {
            let on = hot(bx, by, B, B);
            if on && b.connected {
                self.quads.push_rrect(bx, by, B, B, quad::all(radius::SM), th.bg_active);
            }
            self.draw_icon(icon, bx + B * 0.5, by + B * 0.5, 14.0, if b.connected { if on { th.fg_text } else { th.fg_muted } } else { th.fg_faint });
            if b.connected {
                self.push_zone(bx, by, B, B, hit);
            }
            bx += B + space::XXS;
        }
        // Inspect to Source: the crosshair.
        bx = self.draw_inspect_button(bx, by, B, b, mouse);
        // Right side, from the edge in: close, DevTools, open outside,
        // device width.
        let mut rx = x + w - space::MD;
        let device_on = b.device != crate::BrowserDevice::Responsive;
        for (icon, hit, enabled, size) in [
            (icons::X, OverlayHit::CloseBrowser, true, 12.0),
            (icons::BRACES, OverlayHit::BrowserDevtools, b.connected, 13.0),
            (icons::LINK_EXTERNAL, OverlayHit::BrowserExternal, b.connected, 14.0),
            (icons::DEVICE_MOBILE, OverlayHit::BrowserDevice, true, 14.0),
        ] {
            rx -= B;
            let on = hot(rx, by, B, B);
            let active = hit == OverlayHit::BrowserDevice && device_on;
            if (on && enabled) || active {
                self.quads.push_rrect(rx, by, B, B, quad::all(radius::SM), if active { th.accent_soft } else { th.bg_active });
            }
            let tint = if !enabled { th.fg_faint } else if active { th.accent } else if on { th.fg_text } else { th.fg_muted };
            self.draw_icon(icon, rx + B * 0.5, by + B * 0.5, size, tint);
            if enabled {
                self.push_zone(rx, by, B, B, hit);
            }
            rx -= space::XXS;
        }

        let fx = bx + space::SM;
        let fw = (rx - space::SM - fx).max(40.0);
        let fh = 26.0;
        let fy = y + (BAR_H - fh) * 0.5;
        // Show the live URL unless the user is editing.
        let shown = if b.url_focused || !b.url_input.is_empty() { &b.url_input } else { &b.current_url };
        let url_field = if b.url_focused || !b.url_input.is_empty() { b.url_field } else { FieldState::default() };
        self.text_field(fx, fy, fw, fh, shown, url_field, "Search or enter a URL", b.url_focused);
        self.push_zone(fx, fy, fw, fh, OverlayHit::BrowserFocusUrl);
        // Thin progress line under the toolbar while a page loads.
        if b.loading {
            let t = (self.frame % 60) as f32 / 60.0;
            let seg = w * 0.3;
            self.quads.push_rect(x + (w + seg) * t - seg, y + BAR_H - 2.0, seg, 2.0, th.accent);
        }

        // ---- Console / Network strip ----
        const TAB_ROW: f32 = 28.0;
        const TOOL_ROW: f32 = 28.0;
        let max_strip = (h - BAR_H - 120.0).max(TAB_ROW);
        let strip_h = if b.strip_collapsed { TAB_ROW } else { b.strip_h.clamp(64.0, max_strip.max(64.0)) };
        let strip_y = y + h - strip_h;
        self.browser_span = Some((y + BAR_H, y + h));
        self.browser_strip = Some((x, strip_y, w, strip_h));
        self.quads.push_rect(x, strip_y, w, strip_h, th.bg_terminal);
        // Drag the top edge to resize.
        let edge_hot = hot(x, strip_y - 3.0, w, 6.0);
        self.quads.push_rect(x, strip_y, w, 1.0, if edge_hot { th.accent } else { th.border });
        self.push_zone(x, strip_y, w, 1.0, OverlayHit::Consume);

        // Tabs.
        let errors = b.console.iter().filter(|m| m.level == "error").count();
        let warns = b.console.iter().filter(|m| matches!(m.level.as_str(), "warn" | "warning")).count();
        let mut tx = x + space::SM;
        let tab_specs = [("CONSOLE", BrowserTab::Console, b.console.len()), ("NETWORK", BrowserTab::Network, b.network.len()), ("ELEMENT", BrowserTab::Element, 0)];
        // A narrow panel: tighter tabs, then no count badges, so the three
        // tabs stay clear of the fold / clear buttons at the right.
        let (tab_pad, tab_badges) = {
            let room = (x + w - space::SM - 22.0 - 24.0 - space::XS) - tx;
            let labels: f32 = tab_specs.iter().map(|(l, _, _)| self.text.measure_width(l, font_size::XS, FontKind::UiMedium) + space::XXS).sum();
            let console_badges = if errors > 0 || warns > 0 { vec![errors, warns] } else { vec![b.console.len()] };
            let badges: f32 = console_badges.into_iter().chain([b.network.len()]).filter(|&n| n > 0).map(|n| self.text.measure_width(&n.to_string(), font_size::XS, FontKind::UiMedium) + 10.0 + space::XS).sum();
            if labels + badges + space::MD * 6.0 <= room {
                (space::MD, true)
            } else if labels + badges + space::XS * 6.0 <= room {
                (space::XS, true)
            } else {
                (space::XS, false)
            }
        };
        for (label, tab, count) in tab_specs {
            let active = b.tab == tab && !b.strip_collapsed;
            let lw = self.text.measure_width(label, font_size::XS, FontKind::UiMedium);
            let mut tw = lw + tab_pad * 2.0;
            let badges: Vec<(String, [f32; 4], [f32; 4])> = if !tab_badges {
                Vec::new()
            } else if tab == BrowserTab::Console {
                let mut v = Vec::new();
                if errors > 0 {
                    v.push((errors.to_string(), th.error, th.bg_terminal));
                }
                if warns > 0 {
                    v.push((warns.to_string(), th.warning, th.bg_terminal));
                }
                if v.is_empty() && count > 0 {
                    v.push((count.to_string(), th.bg_hover, th.fg_muted));
                }
                v
            } else if count > 0 {
                vec![(count.to_string(), th.bg_hover, th.fg_muted)]
            } else {
                Vec::new()
            };
            let badge_w: Vec<f32> = badges.iter().map(|(t, _, _)| self.text.measure_width(t, font_size::XS, FontKind::UiMedium) + 10.0).collect();
            tw += badge_w.iter().map(|bw| bw + space::XS).sum::<f32>();
            if hot(tx, strip_y, tw, TAB_ROW) && !active {
                self.quads.push_rrect(tx, strip_y + 4.0, tw, TAB_ROW - 8.0, quad::all(radius::SM), th.bg_hover);
            }
            if active {
                self.quads.push_rect(tx + space::XS, strip_y + TAB_ROW - 2.0, tw - space::SM, 2.0, th.accent);
            }
            self.text.draw_text_kind(&self.queue, label, tx + tab_pad, strip_y + 8.0, font_size::XS, if active { th.fg_text } else { th.fg_muted }, FontKind::UiMedium);
            let mut bxx = tx + tab_pad + lw + space::XS;
            for ((t, bg, fg), bw) in badges.iter().zip(&badge_w) {
                self.quads.push_rrect(bxx, strip_y + 7.0, *bw, 15.0, quad::all(7.5), *bg);
                let fg = if *bg == th.error || *bg == th.warning { th.bg_terminal } else { *fg };
                self.text.draw_text_kind(&self.queue, t, bxx + 5.0, strip_y + 8.0, font_size::XS, fg, FontKind::UiMedium);
                bxx += bw + space::XS;
            }
            self.push_zone(tx, strip_y, tw, TAB_ROW, OverlayHit::BrowserTab(tab));
            tx += tw + space::XXS;
        }
        self.browser_tabs_end = tx;
        // Fold and clear, at the right of the tab row.
        {
            let mut ix = x + w - space::SM - 22.0;
            let fold_icon = if b.strip_collapsed { icons::CHEVRON_UP } else { icons::CHEVRON_DOWN };
            for (icon, hit) in [(fold_icon, OverlayHit::BrowserStripToggle), (icons::CLEAR_ALL, OverlayHit::BrowserClear)] {
                let on = hot(ix, strip_y + 3.0, 22.0, 22.0);
                if on {
                    self.quads.push_rrect(ix, strip_y + 3.0, 22.0, 22.0, quad::all(radius::SM), th.bg_active);
                }
                self.draw_icon(icon, ix + 11.0, strip_y + 14.0, 14.0, if on { th.fg_text } else { th.fg_muted });
                self.push_zone(ix, strip_y + 3.0, 22.0, 22.0, hit);
                ix -= 24.0;
            }
        }
        // The edge zone goes last so it wins over the tabs' top pixels.
        self.push_zone(x, strip_y - 3.0, w, 6.0, OverlayHit::BrowserStripResize);

        self.browser_rows_rect = None;
        self.browser_rows = (0, 0);
        if !b.strip_collapsed && b.tab == BrowserTab::Element {
            self.draw_inspect_tab(x, strip_y + TAB_ROW, w, y + h - strip_y - TAB_ROW, b, mouse);
        } else if !b.strip_collapsed {
            // Filter chips and the text filter.
            let ty = strip_y + TAB_ROW;
            self.quads.push_rect(x, ty + TOOL_ROW - 1.0, w, 1.0, th.border);
            let filter_w = (w * 0.32).clamp(110.0, 220.0);
            let filter_x = x + w - space::SM - filter_w;
            let mut cx = x + space::SM;
            let chips: Vec<(&str, bool, OverlayHit)> = match b.tab {
                BrowserTab::Console => crate::LogFilter::ALL.iter().enumerate().map(|(i, f)| (f.label(), *f == b.level_filter, OverlayHit::BrowserLevel(i as u8))).collect(),
                BrowserTab::Network => crate::NetFilter::ALL.iter().enumerate().map(|(i, f)| (f.label(), *f == b.net_filter, OverlayHit::BrowserNetFilter(i as u8))).collect(),
                BrowserTab::Element => Vec::new(),
            };
            for (label, active, hit) in chips {
                let cw = self.text.measure_width(label, font_size::XS, FontKind::Ui) + space::MD * 2.0;
                if cx + cw > filter_x - space::SM {
                    break;
                }
                let on = hot(cx, ty + 4.0, cw, 20.0);
                if active {
                    self.quads.push_rrect(cx, ty + 4.0, cw, 20.0, quad::all(radius::SM), th.accent_soft);
                } else if on {
                    self.quads.push_rrect(cx, ty + 4.0, cw, 20.0, quad::all(radius::SM), th.bg_hover);
                }
                self.text.draw_text_kind(&self.queue, label, cx + space::MD, ty + 7.0, font_size::XS, if active { th.fg_text } else { th.fg_muted }, FontKind::Ui);
                self.push_zone(cx, ty + 4.0, cw, 20.0, hit);
                cx += cw + space::XXS;
            }
            self.text_field(filter_x, ty + 3.0, filter_w, 22.0, &b.filter, b.filter_field, "Filter", b.filter_focused);
            self.push_zone(filter_x, ty + 3.0, filter_w, 22.0, OverlayHit::BrowserFilterFocus);

            let rows_top = ty + TOOL_ROW;
            match b.tab {
                BrowserTab::Console => self.draw_browser_console(x, rows_top, w, y + h - rows_top, b, mouse),
                BrowserTab::Network => self.draw_browser_network(x, rows_top, w, y + h - rows_top, b, mouse),
                BrowserTab::Element => {}
            }
        }

        // ---- Live view ----
        let vx = x + 1.0;
        let vy = y + BAR_H;
        let vw = w - 1.0;
        let vh = strip_y - vy;
        if let Some((url, reason)) = &b.failed {
            // The page can't be reached: say so (the web view stays
            // hidden, since it would just be blank).
            let cx = x + w * 0.5;
            let cy = vy + vh * 0.5 - 20.0;
            self.draw_icon(icons::ALERT_CIRCLE, cx, cy - 44.0, 32.0, th.fg_faint);
            let title = "This page can\u{2019}t be reached";
            let tw = self.text.measure_width(title, font_size::LG, FontKind::UiBold);
            self.text.draw_text_kind(&self.queue, title, cx - tw * 0.5, cy - 14.0, font_size::LG, th.fg_text, FontKind::UiBold);
            let shown = self.fit_ui(url, font_size::SM, w - space::XXL * 2.0);
            let uw = self.text.measure_width(&shown, font_size::SM, FontKind::Ui);
            self.text.draw_text_kind(&self.queue, &shown, cx - uw * 0.5, cy + 10.0, font_size::SM, th.fg_muted, FontKind::Ui);
            let adv = self.ui_advances(font_size::SM);
            let mut ry = cy + 32.0;
            for line in wrap_px_max(reason, w - space::XXL * 2.0, &adv, 3) {
                let lw = self.text.measure_width(&line, font_size::SM, FontKind::Ui);
                self.text.draw_text_kind(&self.queue, &line, cx - lw * 0.5, ry, font_size::SM, th.fg_faint, FontKind::Ui);
                ry += 18.0;
            }
            let label = "Try again";
            let bw = self.text.measure_width(label, font_size::SM, FontKind::UiMedium) + space::XL * 2.0;
            let (bx0, by0, bh) = (cx - bw * 0.5, ry + 10.0, 28.0);
            let on = hot(bx0, by0, bw, bh);
            self.quads.push_rrect(bx0, by0, bw, bh, quad::all(radius::MD), if on { th.bg_active } else { th.bg_hover });
            self.text.draw_text_kind(&self.queue, label, bx0 + space::XL, by0 + 6.0, font_size::SM, th.fg_text, FontKind::UiMedium);
            self.push_zone(bx0, by0, bw, bh, OverlayHit::BrowserGo);
        } else if b.has_frame {
            // The native web view is placed over this rect by the app; a
            // device width narrower than the panel is centred.
            match b.device.width() {
                Some(dw) if dw + 16.0 < vw => {
                    let px = (vx + (vw - dw) * 0.5).round();
                    self.quads.push_rect(vx, vy, vw, vh, th.bg_terminal);
                    let label = format!("{dw:.0} px");
                    let lw = self.text.measure_width(&label, font_size::XS, FontKind::Ui);
                    if px - vx > lw + space::LG {
                        self.text.draw_text_kind(&self.queue, &label, px - lw - space::MD, vy + space::MD, font_size::XS, th.fg_faint, FontKind::Ui);
                    }
                    self.browser_page = Some((px, vy, dw, vh));
                }
                _ => self.browser_page = Some((vx, vy, vw, vh)),
            }
        } else {
            // Empty / launching state.
            let cy = vy + vh * 0.5;
            self.draw_icon(icons::GLOBE, x + w * 0.5, cy - 30.0, 32.0, th.fg_faint);
            let msg = if b.status.is_empty() { "Enter a URL to open a page here".to_string() } else { b.status.clone() };
            let msg = self.fit_ui(&msg, font_size::MD, w - space::XL * 2.0);
            let mw = self.text.measure_width(&msg, font_size::MD, FontKind::Ui);
            self.text.draw_text_kind(&self.queue, &msg, x + (w - mw) * 0.5, cy + 4.0, font_size::MD, if b.status_error { th.error } else { th.fg_muted }, FontKind::Ui);
            let hint = "Console and network activity appear below";
            let hw = self.text.measure_width(hint, font_size::XS, FontKind::Ui);
            self.text.draw_text_kind(&self.queue, hint, x + (w - hw) * 0.5, cy + 26.0, font_size::XS, th.fg_faint, FontKind::Ui);
        }
    }

    /// A vertical scrollbar for a list of `total` rows showing `visible`,
    /// `first` being the top one.
    fn strip_scrollbar(&mut self, x: f32, y: f32, h: f32, total: usize, visible: usize, first: usize) {
        if total <= visible || visible == 0 {
            return;
        }
        let th = self.theme;
        let thumb_h = (h * visible as f32 / total as f32).max(16.0);
        let t = first as f32 / (total - visible) as f32;
        self.quads.push_rrect(x, y + (h - thumb_h) * t, 4.0, thumb_h, quad::all(2.0), th.scrollbar_thumb);
    }

    /// Console rows (newest at the bottom), and the input line under them.
    fn draw_browser_console(&mut self, x: f32, top: f32, w: f32, h: f32, b: &BrowserPanel, mouse: Option<(f32, f32)>) {
        let th = self.theme;
        const ROW: f32 = 18.0;
        const INPUT_H: f32 = 30.0;
        let size = font_size::SM;
        let cw = self.text.monospace_char_width(size);
        let list_h = (h - INPUT_H).max(0.0);
        let hot = |bx: f32, by: f32, bw: f32, bh: f32| mouse.is_some_and(|(mx, my)| mx >= bx && mx < bx + bw && my >= by && my < by + bh);
        // Display rows: (entry, text of this row, first row of the entry).
        let text_x = x + 32.0;
        let mut rows: Vec<(&crate::ConsoleEntry, String, bool)> = Vec::new();
        for m in b.visible_console() {
            let src_w = m.source.as_ref().map(|s| self.text.measure_width(s, font_size::XS, FontKind::Ui) + space::MD).unwrap_or(0.0);
            let count_w = if m.count > 1 { 28.0 } else { 0.0 };
            let avail = (w - (text_x - x) - space::MD - src_w - count_w - 6.0).max(cw * 8.0);
            let per_line = ((avail / cw).floor() as usize).max(8);
            if b.expanded.contains(&m.id) {
                let mut first = true;
                'lines: for line in m.text.split('\n') {
                    let chars: Vec<char> = line.chars().collect();
                    let mut i = 0;
                    loop {
                        let end = (i + per_line).min(chars.len());
                        rows.push((m, chars[i..end].iter().collect(), first));
                        first = false;
                        i = end;
                        if i >= chars.len() {
                            break;
                        }
                        if rows.len() > 20_000 {
                            break 'lines;
                        }
                    }
                }
            } else {
                let line = m.text.split('\n').next().unwrap_or("");
                let chars: Vec<char> = line.chars().collect();
                let mut shown: String = chars.iter().take(per_line).collect();
                if chars.len() > per_line {
                    shown.pop();
                    shown.push('…');
                }
                rows.push((m, shown, true));
            }
        }
        let visible = (list_h / ROW).floor().max(0.0) as usize;
        let total = rows.len();
        let scroll = b.console_scroll.min(total.saturating_sub(visible));
        let first = total.saturating_sub(visible + scroll);
        self.browser_rows_rect = Some((x, top, w, list_h));
        self.browser_rows = (visible, total);
        if rows.is_empty() {
            let msg = if b.console.is_empty() { "No console output" } else { "No messages match the filter" };
            self.text.draw_text_kind(&self.queue, msg, x + space::LG, top + space::SM, size, th.fg_faint, FontKind::Ui);
        }
        // Rows anchor to the bottom of the list, like a terminal.
        let shown_n = total.min(visible);
        let base_y = top + list_h - shown_n as f32 * ROW;
        for (k, (m, text, is_first)) in rows[first..first + shown_n].iter().enumerate() {
            let ry = base_y + k as f32 * ROW;
            let (tint, bg, icon): ([f32; 4], Option<[f32; 4]>, Option<(icons::Icon, [f32; 4])>) = match m.level.as_str() {
                "error" => (th.error, Some(with_alpha(th.error, 0.10)), Some((icons::ERROR, th.error))),
                "warn" | "warning" => (th.warning, Some(with_alpha(th.warning, 0.09)), Some((icons::WARNING, th.warning))),
                "info" => (th.fg_text, None, Some((icons::INFO, th.info))),
                "debug" => (th.fg_muted, None, None),
                "input" => (th.fg_text, None, None),
                "result" => (th.fg_muted, None, None),
                _ => (th.fg_text, None, None),
            };
            let selected = b.selected == Some(m.id);
            if selected {
                self.quads.push_rect(x + 1.0, ry, w - 1.0, ROW, th.bg_selected);
            } else if let Some(bg) = bg {
                self.quads.push_rect(x + 1.0, ry, w - 1.0, ROW, bg);
            } else if hot(x, ry, w, ROW) {
                self.quads.push_rect(x + 1.0, ry, w - 1.0, ROW, th.bg_hover);
            }
            if *is_first {
                // Entry separator.
                self.quads.push_rect(x + 1.0, ry, w - 1.0, 1.0, with_alpha(th.border, 0.55));
                let multi = m.text.contains('\n') || m.text.chars().count() > text.chars().count();
                let gx = x + space::SM;
                // A fold chevron in the margin for entries with more to show.
                if multi {
                    let chev = if b.expanded.contains(&m.id) { icons::CHEVRON_DOWN } else { icons::CHEVRON_RIGHT };
                    self.draw_icon(chev, x + 5.0, ry + ROW * 0.5, 12.0, th.fg_faint);
                }
                match m.level.as_str() {
                    "input" => self.text.draw_text_kind(&self.queue, "›", gx + 6.0, ry + 1.0, size, th.accent, FontKind::MonoBold),
                    "result" => self.text.draw_text_kind(&self.queue, "‹", gx + 6.0, ry + 1.0, size, th.fg_faint, FontKind::MonoBold),
                    _ => {
                        if let Some((ic, c)) = icon {
                            self.draw_icon(ic, gx + 10.0, ry + ROW * 0.5, 14.0, c);
                        }
                    }
                }
                // Right side: repeat count and where it was logged.
                let mut right = x + w - space::MD;
                if let Some(src) = &m.source {
                    let sw = self.text.measure_width(src, font_size::XS, FontKind::Ui);
                    right -= sw;
                    self.text.draw_text_kind(&self.queue, src, right, ry + 3.0, font_size::XS, th.fg_faint, FontKind::Ui);
                    right -= space::MD;
                }
                if m.count > 1 {
                    let c = m.count.to_string();
                    let bw = self.text.measure_width(&c, font_size::XS, FontKind::UiMedium) + 10.0;
                    right -= bw;
                    self.quads.push_rrect(right, ry + 2.0, bw, 14.0, quad::all(7.0), th.bg_active);
                    self.text.draw_text_kind(&self.queue, &c, right + 5.0, ry + 2.0, font_size::XS, th.fg_muted, FontKind::UiMedium);
                }
            }
            self.text.draw_text(&self.queue, text, text_x, ry + 1.0, size, tint);
            self.push_zone(x, ry, w - 8.0, ROW, OverlayHit::BrowserConsoleRow(m.id));
        }
        self.strip_scrollbar(x + w - 6.0, top + 2.0, list_h - 4.0, total, visible, first);

        // Input line.
        let iy = top + list_h;
        self.quads.push_rect(x + 1.0, iy, w - 1.0, 1.0, th.border);
        self.text.draw_text_kind(&self.queue, "›", x + space::SM + 4.0, iy + 7.0, size + 1.0, th.accent, FontKind::MonoBold);
        let fx = text_x - 6.0;
        let fw = w - (fx - x) - space::SM;
        self.text_field(fx, iy + 4.0, fw, INPUT_H - 8.0, &b.repl, b.repl_field, "Run JavaScript in the page  (↑ previous)", b.repl_focused);
        self.push_zone(fx, iy + 4.0, fw, INPUT_H - 8.0, OverlayHit::BrowserReplFocus);
    }

    /// Network requests (newest at the bottom), or one request's details.
    fn draw_browser_network(&mut self, x: f32, top: f32, w: f32, h: f32, b: &BrowserPanel, mouse: Option<(f32, f32)>) {
        let th = self.theme;
        const ROW: f32 = 20.0;
        let hot = |bx: f32, by: f32, bw: f32, bh: f32| mouse.is_some_and(|(mx, my)| mx >= bx && mx < bx + bw && my >= by && my < by + bh);
        if let Some(e) = b.net_selected.and_then(|id| b.network.iter().find(|e| e.id == id)) {
            self.draw_browser_request(x, top, w, h, b, e, mouse);
            return;
        }
        // Columns: status, method, name (flexible), type, size, time.
        let (c_status, c_method, c_type, c_size, c_time) = (46.0, 56.0, 70.0, 64.0, 58.0);
        let name_w = (w - space::SM * 2.0 - c_status - c_method - c_type - c_size - c_time - 8.0).max(60.0);
        let cols = [
            ("Status", x + space::SM, c_status),
            ("Method", x + space::SM + c_status, c_method),
            ("Name", x + space::SM + c_status + c_method, name_w),
            ("Type", x + space::SM + c_status + c_method + name_w, c_type),
            ("Size", x + space::SM + c_status + c_method + name_w + c_type, c_size),
            ("Time", x + space::SM + c_status + c_method + name_w + c_type + c_size, c_time),
        ];
        self.quads.push_rect(x + 1.0, top, w - 1.0, ROW, th.bg_title);
        for (label, cx, _) in cols {
            self.text.draw_text_kind(&self.queue, label, cx, top + 4.0, font_size::XS, th.fg_faint, FontKind::UiMedium);
        }
        let list_top = top + ROW;
        let list_h = (h - ROW).max(0.0);
        let entries: Vec<&crate::NetEntry> = b.visible_network().collect();
        let visible = (list_h / ROW).floor().max(0.0) as usize;
        let total = entries.len();
        let scroll = b.network_scroll.min(total.saturating_sub(visible));
        let first = total.saturating_sub(visible + scroll);
        self.browser_rows_rect = Some((x, list_top, w, list_h));
        self.browser_rows = (visible, total);
        if entries.is_empty() {
            let msg = if b.network.is_empty() { "No requests yet — reload the page to record them" } else { "No requests match the filter" };
            self.text.draw_text_kind(&self.queue, msg, x + space::LG, list_top + space::SM, font_size::SM, th.fg_faint, FontKind::Ui);
        }
        for (k, e) in entries[first..(first + visible).min(total)].iter().enumerate() {
            let ry = list_top + k as f32 * ROW;
            let bad = e.kind == "failed" || e.status.is_some_and(|s| s >= 400);
            if bad {
                self.quads.push_rect(x + 1.0, ry, w - 1.0, ROW, with_alpha(th.error, 0.10));
            } else if hot(x, ry, w, ROW) {
                self.quads.push_rect(x + 1.0, ry, w - 1.0, ROW, th.bg_hover);
            } else if k % 2 == 1 {
                self.quads.push_rect(x + 1.0, ry, w - 1.0, ROW, with_alpha(th.fg_text, 0.025));
            }
            let status = e.status.map(|s| s.to_string()).unwrap_or_else(|| "failed".into());
            let st_tint = match e.status {
                _ if e.kind == "failed" => th.error,
                Some(s) if s >= 400 => th.error,
                Some(s) if s >= 300 => th.warning,
                _ => th.git_added,
            };
            let fg = if bad { th.error } else { th.fg_text };
            let size_s = e.size.map(human_bytes).unwrap_or_else(|| "—".into());
            let time_s = e.duration_ms.map(|ms| if ms >= 1000.0 { format!("{:.2} s", ms / 1000.0) } else { format!("{ms:.0} ms") }).unwrap_or_else(|| "—".into());
            let typ = short_type(e);
            let vals: [(String, [f32; 4]); 6] = [
                (status, st_tint),
                (e.method.clone().unwrap_or_else(|| "GET".into()), th.fg_muted),
                (e.name(), fg),
                (typ, th.fg_muted),
                (size_s, th.fg_muted),
                (time_s, th.fg_muted),
            ];
            for ((v, c), (_, cx, cwid)) in vals.iter().zip(cols.iter()) {
                let shown = self.fit_ui(v, font_size::SM, cwid - space::SM);
                self.text.draw_text_kind(&self.queue, &shown, *cx, ry + 3.0, font_size::SM, *c, FontKind::Ui);
            }
            self.push_zone(x, ry, w - 8.0, ROW, OverlayHit::BrowserNetRow(e.id));
        }
        self.strip_scrollbar(x + w - 6.0, list_top + 2.0, list_h - 4.0, total, visible, first);
    }

    /// One request: general facts, headers, request body, response.
    #[allow(clippy::too_many_arguments)]
    fn draw_browser_request(&mut self, x: f32, top: f32, w: f32, h: f32, b: &BrowserPanel, e: &crate::NetEntry, mouse: Option<(f32, f32)>) {
        let th = self.theme;
        const ROW: f32 = 18.0;
        const HEAD: f32 = 26.0;
        // Header: back, method + name, status.
        self.quads.push_rect(x + 1.0, top, w - 1.0, HEAD, th.bg_title);
        let on = mouse.is_some_and(|(mx, my)| mx >= x && mx < x + 70.0 && my >= top && my < top + HEAD);
        if on {
            self.quads.push_rrect(x + space::XS, top + 3.0, 66.0, HEAD - 6.0, quad::all(radius::SM), th.bg_active);
        }
        self.draw_icon(icons::ARROW_LEFT, x + space::SM + 8.0, top + HEAD * 0.5, 14.0, th.fg_muted);
        self.text.draw_text_kind(&self.queue, "All", x + space::SM + 20.0, top + 6.0, font_size::SM, th.fg_muted, FontKind::Ui);
        self.push_zone(x, top, 70.0, HEAD, OverlayHit::BrowserDetailBack);
        let status = e.status.map(|s| s.to_string()).unwrap_or_else(|| "failed".into());
        let title = format!("{} {}", e.method.as_deref().unwrap_or("GET"), e.name());
        let sw = self.text.measure_width(&status, font_size::SM, FontKind::UiMedium) + 12.0;
        let title = self.fit_ui(&title, font_size::SM, w - 90.0 - sw - space::LG);
        self.text.draw_text_kind(&self.queue, &title, x + 80.0, top + 6.0, font_size::SM, th.fg_text, FontKind::UiMedium);
        let bad = e.kind == "failed" || e.status.is_some_and(|s| s >= 400);
        let pill = if bad { th.error } else { th.git_added };
        self.quads.push_rrect(x + w - space::MD - sw, top + 5.0, sw, 16.0, quad::all(8.0), with_alpha(pill, 0.2));
        self.text.draw_text_kind(&self.queue, &status, x + w - space::MD - sw + 6.0, top + 6.0, font_size::SM, pill, FontKind::UiMedium);

        // Body lines: (text, kind) — 0 heading, 1 key/value, 2 code.
        let mut lines: Vec<(String, u8)> = Vec::new();
        lines.push(("General".into(), 0));
        lines.push((format!("URL: {}", e.url.as_deref().unwrap_or("")), 1));
        lines.push((format!("Method: {}", e.method.as_deref().unwrap_or("GET")), 1));
        lines.push((format!("Status: {}", e.status.map(|s| s.to_string()).unwrap_or_else(|| "failed".into())), 1));
        if let Some(err) = &e.error_text {
            lines.push((format!("Error: {err}"), 1));
        }
        lines.push((format!("Type: {}", e.mime_type.clone().filter(|m| !m.is_empty()).unwrap_or_else(|| e.initiator.clone())), 1));
        if !e.initiator.is_empty() {
            lines.push((format!("Initiator: {}", e.initiator), 1));
        }
        if let Some(sz) = e.size {
            lines.push((format!("Size: {}", human_bytes(sz)), 1));
        }
        if let Some(ms) = e.duration_ms {
            lines.push((format!("Time: {ms:.1} ms"), 1));
        }
        if !e.response_headers.is_empty() {
            lines.push((String::new(), 1));
            lines.push(("Response Headers".into(), 0));
            for (k, v) in &e.response_headers {
                lines.push((format!("{k}: {v}"), 1));
            }
        }
        if !e.request_headers.is_empty() {
            lines.push((String::new(), 1));
            lines.push(("Request Headers".into(), 0));
            for (k, v) in &e.request_headers {
                lines.push((format!("{k}: {v}"), 1));
            }
        }
        if let Some(body) = &e.request_body {
            lines.push((String::new(), 1));
            lines.push(("Request Body".into(), 0));
            for l in body.lines() {
                lines.push((l.to_string(), 2));
            }
        }
        match &e.body {
            Some(body) => {
                lines.push((String::new(), 1));
                lines.push(("Response".into(), 0));
                // JSON: pretty-printed.
                let pretty = serde_json::from_str::<serde_json::Value>(body).ok().and_then(|v| serde_json::to_string_pretty(&v).ok());
                for l in pretty.as_deref().unwrap_or(body).lines().take(2000) {
                    lines.push((l.to_string(), 2));
                }
            }
            None if !matches!(e.initiator.as_str(), "fetch" | "xhr") => {
                lines.push((String::new(), 1));
                lines.push(("The response body is only recorded for fetch / XMLHttpRequest calls.".into(), 1));
            }
            None => {}
        }
        // Wrap to the width.
        let size = font_size::SM;
        let cw = self.text.monospace_char_width(size);
        let per_line = (((w - space::LG * 2.0) / cw).floor() as usize).max(10);
        let mut rows: Vec<(String, u8)> = Vec::new();
        for (t, k) in lines {
            let chars: Vec<char> = t.chars().collect();
            if chars.is_empty() {
                rows.push((String::new(), k));
                continue;
            }
            for chunk in chars.chunks(per_line) {
                rows.push((chunk.iter().collect(), k));
            }
        }
        let list_top = top + HEAD + space::XS;
        let list_h = (h - HEAD - space::XS).max(0.0);
        let visible = (list_h / ROW).floor().max(0.0) as usize;
        let total = rows.len();
        let first = b.detail_scroll.min(total.saturating_sub(visible));
        self.browser_rows_rect = Some((x, list_top, w, list_h));
        self.browser_rows = (visible, total);
        for (k, (t, kind)) in rows[first..(first + visible).min(total)].iter().enumerate() {
            let ry = list_top + k as f32 * ROW;
            match kind {
                0 => self.text.draw_text_kind(&self.queue, t, x + space::LG, ry + 2.0, font_size::SM, th.fg_text, FontKind::UiBold),
                1 => {
                    // Key in muted, value in text colour.
                    match t.split_once(": ") {
                        Some((k, v)) if !k.contains(' ') || k.len() < 24 => {
                            let kk = format!("{k}: ");
                            self.text.draw_text(&self.queue, &kk, x + space::LG, ry + 1.0, size, th.fg_muted);
                            self.text.draw_text(&self.queue, v, x + space::LG + kk.chars().count() as f32 * cw, ry + 1.0, size, th.fg_text);
                        }
                        _ => self.text.draw_text(&self.queue, t, x + space::LG, ry + 1.0, size, th.fg_muted),
                    }
                }
                _ => self.text.draw_text(&self.queue, t, x + space::LG, ry + 1.0, size, th.fg_text),
            }
        }
        self.strip_scrollbar(x + w - 6.0, list_top + 2.0, list_h - 4.0, total, visible, first);
    }

    /// Right-click menu at the pointer, flipped to stay on screen.
    fn draw_ctx_menu(&mut self, screen_w: f32, screen_h: f32, m: &crate::CtxMenu, mouse: Option<(f32, f32)>) {
        let th = self.theme;
        const ROW: f32 = 24.0;
        const SEP: f32 = 9.0;
        let width = 240.0;
        let height: f32 = m
            .items
            .iter()
            .map(|i| if *i == crate::CtxAction::Separator { SEP } else { ROW })
            .sum::<f32>()
            + space::MD;
        // The browser's page is a native view drawn over the window: a menu
        // opened beside it stays clear of it (else the page would have to
        // be hidden while the menu is open).
        let (mut right, mut top_limit) = (screen_w, 4.0f32);
        if let Some((bx, by, _bw, bh)) = self.browser_page {
            if m.x < bx {
                right = bx;
            } else if m.y >= by + bh {
                top_limit = by + bh;
            }
        }
        let px = if m.x + width > right - 4.0 { m.x - width } else { m.x }.max(4.0);
        let py = if m.y + height > screen_h - 4.0 { (m.y - height).max(top_limit) } else { m.y }.max(4.0);
        self.floating.push((px, py, width, height));

        // Invisible backdrop: a click anywhere else closes the menu without
        // acting on what's underneath.
        self.push_zone(0.0, 0.0, screen_w, screen_h, OverlayHit::ModalBackdrop);
        self.surface(px, py, width, height, radius::MD, elevation::MED);
        self.push_zone(px, py, width, height, OverlayHit::Consume);

        let mut y = py + space::XS;
        for (i, item) in m.items.iter().enumerate() {
            if *item == crate::CtxAction::Separator {
                self.quads.push_rect(px + space::MD, y + SEP * 0.5, width - space::XL, 1.0, th.border);
                y += SEP;
                continue;
            }
            let hot = mouse.is_some_and(|(mx, my)| mx >= px && mx < px + width && my >= y && my < y + ROW);
            if hot {
                self.quads.push_rrect(px + space::XS, y, width - space::MD, ROW, quad::all(radius::SM), th.bg_hover);
            }
            // A panel of the bottom strip: its icon, as on the strip.
            let mut lx = px + space::LG;
            if let crate::CtxAction::ShowPanel(t) = item {
                self.draw_icon(bottom_tab_icon(*t), lx + 8.0, y + ROW * 0.5, 16.0, if hot { th.fg_text } else { th.fg_muted });
                lx += 16.0 + space::SM;
            }
            self.text.draw_text_kind(
                &self.queue,
                item.label(),
                lx,
                y + 5.0,
                font_size::MD,
                if hot { th.fg_text } else { th.fg_muted },
                FontKind::Ui,
            );
            if let Some(sc) = item.shortcut() {
                let sw = self.text.measure_width(sc, font_size::SM, FontKind::Ui);
                self.text.draw_text_kind(
                    &self.queue,
                    sc,
                    px + width - sw - space::LG,
                    y + 6.0,
                    font_size::SM,
                    th.fg_faint,
                    FontKind::Ui,
                );
            }
            self.push_zone(px, y, width, ROW, OverlayHit::CtxItem(i));
            y += ROW;
        }
    }

    /// Toasts stack bottom-right above the status bar, newest at the bottom.
    fn draw_toasts(&mut self, screen_w: f32, screen_h: f32, toasts: &[Toast]) {
        if toasts.is_empty() {
            return;
        }
        let th = self.theme;
        const TW: f32 = 360.0;
        const LINE: f32 = 18.0;
        const PAD_Y: f32 = 11.0;
        let text_w = TW - 40.0 - space::LG;
        let adv = self.ui_advances(font_size::MD);
        let x = screen_w - TW - space::XL;
        let mut bottom = screen_h - STATUS_BAR_H - space::XL;
        // Over the settings page: above its footer's buttons.
        if let Some(fy) = self.settings_footer {
            bottom = bottom.min(fy - space::MD);
        }
        for t in toasts.iter().rev() {
            // Messages wrap (up to four lines) instead of being cut off.
            let lines = wrap_px_max(&t.text, text_w - if t.button.is_some() { 72.0 } else { 0.0 }, &adv, 4);
            let th_ = (PAD_Y * 2.0 + lines.len() as f32 * LINE).max(40.0);
            let y = bottom - th_;
            if y < TITLE_BAR_H {
                break;
            }
            self.surface(x, y, TW, th_, radius::MD, elevation::MED);
            let (icon, tint) = match t.kind {
                ToastKind::Info => (icons::INFO, th.info),
                ToastKind::Success => (icons::CHECK_CIRCLE, th.git_added),
                ToastKind::Error => (icons::ALERT_CIRCLE, th.error),
            };
            self.draw_icon(icon, x + space::LG + 7.0, y + PAD_Y + LINE * 0.5, 15.0, tint);
            for (k, l) in lines.iter().enumerate() {
                self.text.draw_text_kind(&self.queue, l, x + 40.0, y + PAD_Y + k as f32 * LINE + 1.0, font_size::MD, th.fg_text, FontKind::Ui);
            }
            if let Some((label, id)) = t.button {
                self.draw_toast_button(x + TW, y, th_, label, id);
            }
            bottom = y - space::MD;
        }
    }

    /// Glyph and tint for an LSP `SymbolKind`. Colors come from the syntax
    /// palette so the outline reads in the same language as the code.
    fn symbol_glyph(kind: u32, th: &Theme) -> (icons::Icon, [f32; 4]) {
        match kind {
            // Function, Method, Constructor.
            6 | 9 | 12 => (icons::BRACES, th.syntax[6]),
            // Class, Enum, Interface, Struct, TypeParameter.
            5 | 10 | 11 | 23 | 26 => (icons::HEXAGON, th.syntax[23]),
            // Property, Field, EnumMember, Key.
            7 | 8 | 20 | 22 => (icons::DIAMOND, th.syntax[14]),
            // Module, Namespace, Package, File.
            1..=4 => (icons::BOX, th.syntax[10]),
            // Constant, String, Number, Boolean.
            14 | 15 | 16 | 17 => (icons::DOT, th.syntax[2]),
            // Variable and everything else.
            _ => (icons::DOT, th.syntax[25]),
        }
    }

    fn draw_symbol_panel(
        &mut self,
        screen_w: f32,
        screen_h: f32,
        sp: &SymbolPanel,
        mouse: Option<(f32, f32)>,
    ) {
        const PANEL_W: f32 = 560.0;
        const INPUT_H: f32 = 44.0;
        const ROW_H: f32 = 26.0;
        const ROWS: usize = 14;
        let th = self.theme;
        let scrim = if th.is_light {
            srgb(0x1b, 0x1f, 0x26, 0x3d)
        } else {
            srgb(0x00, 0x00, 0x00, 0x80)
        };

        let panel_w = PANEL_W.min(screen_w - 40.0);
        let visible_rows = sp.matches.len().min(ROWS);
        // A status line stands in for the list while loading or when nothing
        // matched, so the panel never collapses to a bare input.
        let status = if sp.workspace {
            // ⌘T: symbols of the whole workspace (`lsp_ui.rs`).
            crate::lsp_ui::ws_panel_status(sp)
        } else if sp.loading {
            Some("Loading symbols…")
        } else if sp.all.is_empty() {
            Some("No symbols for this file")
        } else if sp.matches.is_empty() {
            Some("No matching symbols")
        } else {
            None
        };
        let body_rows = if status.is_some() { 1 } else { visible_rows };
        let panel_h = INPUT_H + body_rows as f32 * ROW_H + space::MD;

        let px = ((screen_w - panel_w) / 2.0).max(0.0);
        let py = (screen_h * 0.1).min(80.0).max(20.0);

        self.quads.push_rect(0.0, 0.0, screen_w, screen_h, scrim);
        self.push_zone(0.0, 0.0, screen_w, screen_h, OverlayHit::ModalBackdrop);
        self.surface(px, py, panel_w, panel_h, radius::LG, elevation::HIGH);
        self.push_zone(px, py, panel_w, panel_h, OverlayHit::Consume);
        self.overlay_close_button(px, py, panel_w, OverlayHit::CloseSymbols, mouse);
        self.quads
            .push_rect(px + 1.0, py + INPUT_H, panel_w - 2.0, 1.0, th.border);

        self.draw_icon(icons::LIST, px + space::XL + 7.0,
            py + INPUT_H * 0.5,
            15.0,
            th.fg_faint,
        );
        let input_x = px + 44.0;
        if sp.query.is_empty() {
            self.text.draw_text_kind(
                &self.queue,
                if sp.workspace { "Go to symbol in workspace…" } else { "Go to symbol…" },
                input_x,
                py + 14.0,
                font_size::LG,
                th.fg_faint,
                FontKind::Ui,
            );
        }
        self.draw_field_line(input_x, py + 13.0, (px + panel_w - 40.0 - input_x).max(40.0), 20.0, &sp.query, sp.field, 14.0, FontKind::Mono, th.fg_text, true);

        let rows_top = py + INPUT_H + space::XS;
        if let Some(msg) = status {
            self.text.draw_text_kind(
                &self.queue,
                msg,
                px + space::XXL,
                rows_top + (ROW_H - 14.0) * 0.5,
                font_size::MD,
                th.fg_faint,
                FontKind::Ui,
            );
            return;
        }

        // Window the list around the selection, as the palette does.
        let start = if sp.selected >= ROWS {
            sp.selected - ROWS + 1
        } else {
            0
        };
        let end = (start + ROWS).min(sp.matches.len());
        const SYM_ICON: f32 = 14.0;
        for (i, m) in (start..end).enumerate() {
            let Some(sym) = sp.matches.get(m).and_then(|&idx| sp.all.get(idx)) else {
                continue;
            };
            let row_y = rows_top + i as f32 * ROW_H;
            let selected = m == sp.selected;
            if selected {
                self.quads.push_rrect(
                    px + space::SM,
                    row_y,
                    panel_w - space::LG,
                    ROW_H,
                    quad::all(radius::SM),
                    th.bg_selected,
                );
            }
            // `:` grouping: the group's name on its first row (`outline_view.rs`).
            let group = sp.outline.as_ref().and_then(|o| o.group_label(m));
            if let Some(label) = group {
                self.draw_symbol_group_label(px, row_y, panel_w, label, i > 0);
            }
            // Nesting is shown by indent, capped so deep trees stay readable.
            let indent = (sym.depth.min(4) as f32) * space::LG;
            let icon_x = px + space::LG + indent;
            let (glyph, tint) = Self::symbol_glyph(sym.kind, &th);
            glyph.draw(
                &mut self.quads,
                icon_x,
                row_y + (ROW_H - SYM_ICON) * 0.5,
                SYM_ICON,
                tint,
            );

            let name_x = icon_x + SYM_ICON + space::MD;
            let text_y = row_y + (ROW_H - 14.0) * 0.5;
            let avail = (px + panel_w - space::XXL) - name_x;
            let name = self.fit_ui(&sym.name, font_size::MD, avail * 0.62);
            self.text.draw_text_kind(
                &self.queue,
                &name,
                name_x,
                text_y,
                font_size::MD,
                th.fg_text,
                FontKind::Ui,
            );
            // Signature/detail trails the name, right-aligned and muted.
            if let Some(detail) = sym.detail.as_ref().filter(|_| group.is_none()) {
                let dw = self.text.measure_width(detail, font_size::SM, FontKind::Ui);
                let max_dw = avail * 0.34;
                let shown = if dw > max_dw {
                    self.fit_ui(detail, font_size::SM, max_dw)
                } else {
                    detail.clone()
                };
                let sw = self.text.measure_width(&shown, font_size::SM, FontKind::Ui);
                self.text.draw_text_kind(
                    &self.queue,
                    &shown,
                    px + panel_w - space::XXL - sw,
                    text_y + 1.0,
                    font_size::SM,
                    th.fg_faint,
                    FontKind::Ui,
                );
            }
        }
    }

    fn draw_palette(
        &mut self,
        screen_w: f32,
        screen_h: f32,
        palette: &CommandPalette,
        all_files: &[std::path::PathBuf],
        mouse: Option<(f32, f32)>,
    ) {
        const PALETTE_W: f32 = 640.0;
        const INPUT_H: f32 = 44.0;
        const ROW_H: f32 = 26.0;
        const ROWS: usize = 12;
        let th = self.theme;
        // Scrim under the palette. Dark in both themes: it needs to recede,
        // and a white veil over a light UI reads as a disabled state.
        let scrim = if th.is_light {
            srgb(0x1b, 0x1f, 0x26, 0x3d)
        } else {
            srgb(0x00, 0x00, 0x00, 0x80)
        };

        let palette_w = PALETTE_W.min(screen_w - 40.0);
        let is_line = palette.mode == crate::PaletteMode::Line;
        let visible_rows = if is_line { 1 } else { palette.matches.len().min(ROWS) };
        // With no results but a live query, keep one row's worth of height so
        // the "no matches" line has somewhere to sit.
        // An input prompt (no items) always shows what it asks under the field.
        let input_prompt = matches!(palette.pick, Some(crate::PickKind::HostAsk | crate::PickKind::RunArgs(_) | crate::PickKind::GitBranch(1))) && palette.items.is_empty();
        let show_empty = !is_line && palette.matches.is_empty() && (!palette.query.is_empty() || input_prompt);
        let body_rows = if show_empty { 1 } else { visible_rows };
        let palette_h = INPUT_H
            + if body_rows > 0 {
                body_rows as f32 * ROW_H + space::MD
            } else {
                0.0
            };

        let px = ((screen_w - palette_w) / 2.0).max(0.0);
        let py = (screen_h * 0.1).min(80.0).max(20.0);

        self.quads.push_rect(0.0, 0.0, screen_w, screen_h, scrim);
        self.push_zone(0.0, 0.0, screen_w, screen_h, OverlayHit::ModalBackdrop);
        self.surface(px, py, palette_w, palette_h, radius::LG, elevation::HIGH);
        self.push_zone(px, py, palette_w, palette_h, OverlayHit::Consume);
        self.overlay_close_button(px, py, palette_w, OverlayHit::ClosePalette, mouse);

        // Hairline between the query field and the results.
        if body_rows > 0 {
            self.quads
                .push_rect(px + 1.0, py + INPUT_H, palette_w - 2.0, 1.0, th.border);
        }

        self.draw_icon(icons::SEARCH, px + space::XL + 7.0,
            py + INPUT_H * 0.5,
            15.0,
            th.fg_faint,
        );
        let input_x = px + 44.0;
        // Mode prefix shown before the query text.
        let prefix = match palette.mode {
            crate::PaletteMode::Files => "",
            crate::PaletteMode::Commands => ">",
            crate::PaletteMode::Line => ":",
            crate::PaletteMode::Branches | crate::PaletteMode::Pick => "",
        };
        let placeholder = match palette.mode {
            crate::PaletteMode::Files => "Search files by name  (> commands, : line)",
            crate::PaletteMode::Commands => "Type a command…",
            crate::PaletteMode::Line => "Line[:column]",
            crate::PaletteMode::Branches => "Switch branch — or type a new name to create one",
            crate::PaletteMode::Pick => palette.placeholder.as_str(),
        };
        let cw = self.text.monospace_char_width(14.0);
        let mut qx = input_x;
        if !prefix.is_empty() {
            self.text.draw_text(&self.queue, prefix, qx, py + 13.0, 14.0, th.fg_muted);
            qx += cw + 2.0;
        }
        if palette.query.is_empty() {
            self.text.draw_text_kind(
                &self.queue,
                placeholder,
                qx,
                py + 14.0,
                font_size::LG,
                th.fg_faint,
                FontKind::Ui,
            );
        }
        self.draw_field_line(qx, py + 13.0, (px + palette_w - 44.0 - qx).max(40.0), 20.0, &palette.query, palette.field, 14.0, FontKind::Mono, th.fg_text, true);

        // Go-to-line mode: a single info row.
        if is_line {
            let rows_top = py + INPUT_H + space::XS;
            let target: Option<usize> = palette.query.split([':', ',']).next().and_then(|t| t.trim().parse().ok());
            let msg = match target {
                Some(n) => format!("Go to line {n}  (Enter)"),
                None => "Type a line number to jump to".to_string(),
            };
            self.text.draw_text_kind(&self.queue, &msg, px + space::LG, rows_top + (ROW_H - 14.0) * 0.5, font_size::MD, th.fg_muted, FontKind::Ui);
            return;
        }

        // Pick-list rows: label, a faint detail on the right, `current` tag.
        if palette.mode == crate::PaletteMode::Pick {
            let total = palette.matches.len();
            let start = if palette.selected >= ROWS { palette.selected - ROWS + 1 } else { 0 };
            let end = (start + ROWS).min(total);
            let rows_top = py + INPUT_H + space::XS;
            for (i, m) in (start..end).enumerate() {
                let row_y = rows_top + i as f32 * ROW_H;
                if m == palette.selected {
                    self.quads.push_rrect(px + space::SM, row_y, palette_w - space::LG, ROW_H, quad::all(radius::SM), th.bg_selected);
                }
                self.push_zone(px + space::SM, row_y, palette_w - space::LG, ROW_H, OverlayHit::PaletteRow(m));
                let text_y = row_y + (ROW_H - 14.0) * 0.5;
                let idx = palette.matches[m];
                let Some(label) = palette.items.get(idx) else { continue };
                // A "go to" with several places: file, line and the code there.
                if palette.pick == Some(crate::PickKind::Location) {
                    self.draw_location_row(px, row_y, palette_w, ROW_H, label, palette.details.get(idx).map(String::as_str).unwrap_or(""));
                    continue;
                }
                let is_current = palette.current_item.as_deref() == Some(label.as_str());
                let label_w = self.text.measure_width(label, font_size::MD, FontKind::Ui);
                self.text.draw_text_kind(&self.queue, label, px + space::LG, text_y, font_size::MD, th.fg_text, FontKind::Ui);
                let mut right = px + palette_w - space::LG;
                if is_current {
                    let tag = "current";
                    let tw = self.text.measure_width(tag, font_size::SM, FontKind::Ui);
                    right -= tw;
                    self.text.draw_text_kind(&self.queue, tag, right, text_y + 1.0, font_size::SM, th.accent, FontKind::Ui);
                    right -= space::MD;
                }
                if let Some(d) = palette.details.get(idx).filter(|d| !d.is_empty()) {
                    let avail = (right - (px + space::LG + label_w + space::XL)).max(0.0);
                    if avail > 30.0 {
                        let shown = self.fit_ui(d, font_size::SM, avail);
                        let dw = self.text.measure_width(&shown, font_size::SM, FontKind::Ui);
                        self.text.draw_text_kind(&self.queue, &shown, right - dw, text_y + 1.0, font_size::SM, th.fg_faint, FontKind::Ui);
                    }
                }
            }
            if total == 0 {
                // An extension's input box has no rows: the line under the
                // field says what is being asked (the prompt is hidden as
                // soon as something is typed) and how to answer.
                let ask = matches!(palette.pick, Some(crate::PickKind::HostAsk | crate::PickKind::RunArgs(_) | crate::PickKind::GitBranch(1))) && palette.items.is_empty();
                let msg = if ask { format!("{}   ·   Enter to confirm, Esc to cancel", palette.placeholder) } else { "No matches".to_string() };
                let shown = self.fit_ui(&msg, font_size::MD, palette_w - space::LG * 2.0);
                self.text.draw_text_kind(&self.queue, &shown, px + space::LG, rows_top + (ROW_H - 14.0) * 0.5, font_size::MD, if ask { th.fg_muted } else { th.fg_faint }, FontKind::Ui);
            }
            return;
        }

        // Branch picker rows: branch icon + name, `current` tag; the last row
        // may offer to create the typed name.
        if palette.mode == crate::PaletteMode::Branches {
            let total = palette.matches.len();
            let start = if palette.selected >= ROWS { palette.selected - ROWS + 1 } else { 0 };
            let end = (start + ROWS).min(total);
            let rows_top = py + INPUT_H + space::XS;
            for (i, m) in (start..end).enumerate() {
                let row_y = rows_top + i as f32 * ROW_H;
                if m == palette.selected {
                    self.quads.push_rrect(px + space::SM, row_y, palette_w - space::LG, ROW_H, quad::all(radius::SM), th.bg_selected);
                }
                self.push_zone(px + space::SM, row_y, palette_w - space::LG, ROW_H, OverlayHit::PaletteRow(m));
                let text_y = row_y + (ROW_H - 14.0) * 0.5;
                let cy = row_y + ROW_H * 0.5;
                let idx = palette.matches[m];
                if idx == crate::PALETTE_CREATE {
                    self.draw_icon(icons::PLUS, px + space::LG + 7.0, cy, 13.0, th.accent);
                    let label = format!("Create branch \"{}\" from HEAD", palette.query.trim());
                    self.text.draw_text_kind(&self.queue, &label, px + space::LG + 22.0, text_y, font_size::MD, th.fg_text, FontKind::Ui);
                    continue;
                }
                let Some(name) = palette.items.get(idx) else { continue };
                let is_current = palette.current_item.as_deref() == Some(name.as_str());
                self.draw_icon(icons::GIT_BRANCH, px + space::LG + 7.0, cy, 13.0, if is_current { th.accent } else { th.fg_muted });
                self.text.draw_text_kind(&self.queue, name, px + space::LG + 22.0, text_y, font_size::MD, th.fg_text, FontKind::Ui);
                if is_current {
                    let tag = "current";
                    let tw = self.text.measure_width(tag, font_size::SM, FontKind::Ui);
                    self.text.draw_text_kind(&self.queue, tag, px + palette_w - space::LG - tw, text_y + 1.0, font_size::SM, th.fg_faint, FontKind::Ui);
                }
            }
            if total == 0 {
                self.text.draw_text_kind(&self.queue, "No branches", px + space::LG, rows_top + (ROW_H - 14.0) * 0.5, font_size::MD, th.fg_faint, FontKind::Ui);
            }
            return;
        }

        // Command mode rows: "Category: Label" with the shortcut on the right.
        if palette.mode == crate::PaletteMode::Commands {
            let total = palette.matches.len();
            let start = if palette.selected >= ROWS { palette.selected - ROWS + 1 } else { 0 };
            let end = (start + ROWS).min(total);
            let rows_top = py + INPUT_H + space::XS;
            for (i, m) in (start..end).enumerate() {
                let row_y = rows_top + i as f32 * ROW_H;
                let is_selected = m == palette.selected;
                if is_selected {
                    self.quads.push_rrect(px + space::SM, row_y, palette_w - space::LG, ROW_H, quad::all(radius::SM), th.bg_selected);
                }
                self.push_zone(px + space::SM, row_y, palette_w - space::LG, ROW_H, OverlayHit::PaletteRow(m));
                let text_y = row_y + (ROW_H - 14.0) * 0.5;
                // A command of an extension: its category and title.
                if let Some(ext) = palette.matches.get(m).filter(|&&i| i >= crate::PALETTE_EXT && i != crate::PALETTE_CREATE).and_then(|&i| palette.ext_commands.get(i - crate::PALETTE_EXT)) {
                    let cat = format!("{}: ", ext.category);
                    let cat_w = self.text.measure_width(&cat, font_size::MD, FontKind::Ui);
                    self.text.draw_text_kind(&self.queue, &cat, px + space::LG, text_y, font_size::MD, th.fg_muted, FontKind::Ui);
                    let avail = (palette_w - space::LG * 2.0 - cat_w).max(40.0);
                    let label = self.fit_ui(&ext.label, font_size::MD, avail);
                    self.text.draw_text_kind(&self.queue, &label, px + space::LG + cat_w, text_y, font_size::MD, th.fg_text, FontKind::Ui);
                    continue;
                }
                let Some(cmd) = palette.matches.get(m).and_then(|&i| palette.commands.get(i)) else { continue };
                // A label with its own prefix ("Debug: Stop") shows it muted,
                // like a category.
                let full = cmd.label();
                let (cat, label) = match cmd.palette_category() {
                    Some(c) => (format!("{c}: "), full),
                    None => match full.split_once(": ") {
                        Some((own, rest)) => (format!("{own}: "), rest.to_string()),
                        None => (String::new(), full),
                    },
                };
                let cat_w = self.text.measure_width(&cat, font_size::MD, FontKind::Ui);
                self.text.draw_text_kind(&self.queue, &cat, px + space::LG, text_y, font_size::MD, th.fg_muted, FontKind::Ui);
                self.text.draw_text_kind(&self.queue, &label, px + space::LG + cat_w, text_y, font_size::MD, th.fg_text, FontKind::Ui);
                if let Some(sc) = cmd.shortcut() {
                    let sw = self.text.measure_width(&sc, font_size::SM, FontKind::Ui);
                    self.text.draw_text_kind(&self.queue, &sc, px + palette_w - space::LG - sw, text_y + 1.0, font_size::SM, th.fg_faint, FontKind::Ui);
                }
            }
            if show_empty {
                self.text.draw_text_kind(&self.queue, "No matching commands", px + space::LG, rows_top + (ROW_H - 14.0) * 0.5, font_size::MD, th.fg_faint, FontKind::Ui);
            }
            return;
        }

        // Result rows. Selected window slides like the completion popup.
        let total = palette.matches.len();
        let start = if palette.selected >= ROWS {
            palette.selected - ROWS + 1
        } else {
            0
        };
        let end = (start + ROWS).min(total);
        let rows_top = py + INPUT_H + space::XS;
        let ws_root = workspace_root_from_files(all_files);
        let cw_label = self.text.monospace_char_width(12.0);
        const PAL_ICON: f32 = 14.0;
        let label_x0 = px + space::LG + PAL_ICON + space::MD;
        let max_chars = ((px + palette_w - space::LG - label_x0) / cw_label).max(8.0) as usize;
        for (i, m) in (start..end).enumerate() {
            let row_y = rows_top + i as f32 * ROW_H;
            let is_selected = m == palette.selected;
            if is_selected {
                self.quads.push_rrect(
                    px + space::SM,
                    row_y,
                    palette_w - space::LG,
                    ROW_H,
                    quad::all(radius::SM),
                    th.bg_selected,
                );
            }
            self.push_zone(px + space::SM, row_y, palette_w - space::LG, ROW_H, OverlayHit::PaletteRow(m));
            let idx = palette.matches[m];
            let Some(path) = all_files.get(idx) else { continue };
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("?");
            let rel_dir = if let Some(root) = &ws_root {
                let parent = path
                    .parent()
                    .and_then(|p| p.strip_prefix(root).ok())
                    .map(|p| p.to_string_lossy().to_string())
                    .unwrap_or_default();
                if parent.is_empty() {
                    String::new()
                } else {
                    format!("  {}", parent)
                }
            } else {
                String::new()
            };
            let mut combined = format!("{}{}", name, rel_dir);
            if combined.chars().count() > max_chars {
                combined = combined
                    .chars()
                    .take(max_chars.saturating_sub(1))
                    .collect::<String>()
                    + "…";
            }

            // Draw filename in bright text, the rest of the entry in muted.
            // Approximate by splitting at name.len() chars worth.
            let split_at = name.chars().count();
            let name_part: String = combined.chars().take(split_at).collect();
            let dir_part: String = combined.chars().skip(split_at).collect();
            self.draw_file_icon(name, px + space::LG + PAL_ICON * 0.5, row_y + ROW_H * 0.5, if is_selected { None } else { Some(th.fg_muted) });
            let text_y = row_y + (ROW_H - 14.0) * 0.5;
            self.text.draw_text(
                &self.queue,
                &name_part,
                label_x0,
                text_y,
                12.0,
                th.fg_text,
            );
            if !dir_part.is_empty() {
                let off = name_part.chars().count() as f32 * cw_label;
                self.text.draw_text(
                    &self.queue,
                    &dir_part,
                    label_x0 + off,
                    text_y,
                    12.0,
                    th.fg_muted,
                );
            }
        }

        if show_empty {
            self.text.draw_text_kind(
                &self.queue,
                "No matching files",
                label_x0,
                rows_top + (ROW_H - 14.0) * 0.5,
                font_size::MD,
                th.fg_faint,
                FontKind::Ui,
            );
        }
    }
}

/// Best-effort longest common parent of a workspace file set. Used only for
/// display-relative path computation in the sidebar; falls back to None.
/// Kept per file list: walking 200,000 paths every frame the finder was
/// open cost ~50 ms a frame.
fn workspace_root_from_files(files: &[std::path::PathBuf]) -> Option<std::path::PathBuf> {
    type Key = (usize, usize, u64);
    thread_local! {
        static LAST: std::cell::RefCell<Option<(Key, Option<std::path::PathBuf>)>> = const { std::cell::RefCell::new(None) };
    }
    let key = (files.as_ptr() as usize, files.len(), crate::file_filter::generation());
    if let Some(root) = LAST.with(|c| c.borrow().as_ref().filter(|(k, _)| *k == key).map(|(_, r)| r.clone())) {
        return root;
    }
    let root = common_parent(files);
    LAST.with(|c| *c.borrow_mut() = Some((key, root.clone())));
    root
}

fn common_parent(files: &[std::path::PathBuf]) -> Option<std::path::PathBuf> {
    // The longest common byte prefix, cut back to a `/`: the deepest
    // folder holding every file (comparing components path by path was
    // ~50 ms over 200,000 files).
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let first = files.first()?.as_os_str().as_bytes();
        let mut n = first.len();
        for f in &files[1..] {
            let b = f.as_os_str().as_bytes();
            n = first[..n].iter().zip(b).take_while(|(x, y)| x == y).count();
        }
        // Every path has a `/` at that last shared one: a folder they all
        // start with, and the deepest (any deeper `/` isn't shared).
        let cut = first[..n].iter().rposition(|&c| c == b'/')?;
        let root = std::path::PathBuf::from(std::ffi::OsStr::from_bytes(&first[..cut.max(1)]));
        return Some(root);
    }
    #[cfg(not(unix))]
    {
        let first = files.first()?;
        let mut root = first.parent()?.to_path_buf();
        for f in &files[1..] {
            while !f.starts_with(&root) {
                if !root.pop() {
                    return None;
                }
            }
        }
        Some(root)
    }
}

#[cfg(test)]
#[test]
fn common_parent_matches_the_component_walk() {
    fn walk(files: &[std::path::PathBuf]) -> Option<std::path::PathBuf> {
        let first = files.first()?;
        let mut root = first.parent()?.to_path_buf();
        for f in &files[1..] {
            while !f.starts_with(&root) {
                if !root.pop() {
                    return None;
                }
            }
        }
        Some(root)
    }
    let sets: &[&[&str]] = &[&["/a/b/c.rs"], &["/a/b/c.rs", "/a/b/d.rs"], &["/a/bc/x", "/a/b/y"], &["/a/b/c", "/a/b/c2"], &["/x/y", "/z/w"], &["/a/b/c/d.rs", "/a/b/e.rs", "/a/b/c/f/g.rs"], &["/w/s/é/a", "/w/s/é/b"], &["/w/s/a", "/w/s/a"]];
    for set in sets {
        let files: Vec<std::path::PathBuf> = set.iter().map(std::path::PathBuf::from).collect();
        assert_eq!(common_parent(&files), walk(&files), "{set:?}");
    }
}

// Re-export so `path: &Path` doesn't need a `std::path` import everywhere.
#[allow(dead_code)]
type _PathSink<'a> = &'a Path;

/// The bottom panel's tabs in strip order (bit `i` of
/// `OverlayHit::BottomTabMore`), and each one's icon.
pub const BOTTOM_TABS: [BottomTab; 7] = [BottomTab::Terminal, BottomTab::Problems, BottomTab::Output, BottomTab::DebugConsole, BottomTab::Timeline, BottomTab::Resources, BottomTab::HotSpots];

fn bottom_tab_icon(t: BottomTab) -> icons::Icon {
    match t {
        BottomTab::Terminal => icons::TERMINAL,
        BottomTab::Problems => icons::ALERT_CIRCLE,
        BottomTab::Output => icons::LIST,
        BottomTab::DebugConsole => icons::DEBUG_CONSOLE,
        BottomTab::Timeline => icons::HISTORY,
        BottomTab::Resources => resources_view::PULSE,
        BottomTab::HotSpots => icons::FLAME,
    }
}
