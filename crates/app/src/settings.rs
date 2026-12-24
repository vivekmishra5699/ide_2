//! User settings: `settings.json` in `config_dir()` (on macOS
//! `~/Library/Application Support/ide2`). Changes apply live, from the
//! settings page and from hand edits of the file (it is watched). The file
//! is JSON with comments; it is read and written through
//! `settings_layers`, which also layers `"[language]"` blocks, the
//! project's `.ide2/settings.json` and `.editorconfig` on top (see
//! `SettingsStore::settings_for`). Saving edits only the keys that changed,
//! in place, and never writes over a file that has a syntax error.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Settings {
    /// Editor font size in points.
    #[serde(default = "default_font_size")]
    pub font_size: f32,
    /// Visual line height in pixels. Should be ≥ font_size.
    #[serde(default = "default_line_height")]
    pub line_height: f32,
    /// Tab width in spaces.
    #[serde(default = "default_tab_width")]
    pub tab_width: u32,
    /// Tab inserts spaces (`false`: a tab character). Makefiles and Go
    /// always indent with tabs.
    #[serde(default = "default_true")]
    pub insert_spaces: bool,
    /// Guess each file's indentation (tabs or N spaces) from its text when
    /// it opens.
    #[serde(default = "default_true")]
    pub detect_indentation: bool,
    /// Line ending of new files: `auto` (the platform's), `lf` or `crlf`.
    /// Existing files keep their own.
    #[serde(default = "default_end_of_line")]
    pub end_of_line: String,
    /// Marks for spaces and tabs: `none`, `selection` (inside selections),
    /// `trailing` or `all`.
    #[serde(default = "default_render_whitespace")]
    pub render_whitespace: String,
    /// Columns that get a vertical wrap guide (`[80, 120]`).
    #[serde(default)]
    pub rulers: Vec<u32>,
    /// Theme name: "dark" (default) or "light". Applied to the editor surface
    /// and syntax palette via `Theme::from_name` on load and on settings change.
    #[serde(default = "default_theme")]
    pub theme: String,
    /// Show the minimap on the editor's right edge.
    #[serde(default = "default_minimap")]
    pub minimap: bool,
    /// Vim emulation (Normal/Insert/Visual modes, `:` commands…).
    #[serde(default)]
    pub vim_mode: bool,
    /// Gutter shows distances from the cursor line instead of absolute numbers.
    #[serde(default)]
    pub relative_line_numbers: bool,
    /// Soft wrap: `off`, `on`, or `prose` (Markdown and plain text only,
    /// VS Code's default for Markdown).
    #[serde(default = "default_word_wrap")]
    pub word_wrap: String,
    /// Line length Rewrap (and vim `gq`) reflows text to.
    #[serde(default = "default_preferred_line_length")]
    pub preferred_line_length: u32,
    /// Run the language server's formatter before writing the file.
    #[serde(default)]
    pub format_on_save: bool,
    /// Hot reload a Flutter app being debugged whenever a Dart file is saved.
    #[serde(default = "default_true")]
    pub flutter_hot_reload_on_save: bool,
    /// Strip trailing spaces/tabs on save.
    #[serde(default = "default_true")]
    pub trim_trailing_whitespace: bool,
    /// Make sure the file ends with a newline on save.
    #[serde(default = "default_true")]
    pub ensure_final_newline: bool,
    /// Auto-save dirty buffers this many ms after the last edit (0 = off).
    #[serde(default)]
    pub autosave_delay_ms: u64,
    /// Hot exit: unsaved and untitled buffers are kept when quitting and
    /// come back at the next launch, without asking (`hot_exit.rs`).
    #[serde(default = "default_true")]
    pub hot_exit: bool,
    /// Started without a folder: open the last one instead of the Welcome
    /// page (`onboarding.rs`).
    #[serde(default)]
    pub reopen_last_folder: bool,
    /// A file opened with a single click (explorer, search result, go to
    /// definition) reuses one preview tab until it is edited or kept.
    #[serde(default = "default_true")]
    pub preview_tabs: bool,
    /// Timeline: record what happens in the workspace (saves, Claude's
    /// edits, outside changes, commands, git…) so it can be scrubbed back.
    #[serde(default = "default_true")]
    pub timeline_enabled: bool,
    /// Timeline: days of history kept.
    #[serde(default = "default_timeline_days")]
    pub timeline_retention_days: u32,
    /// Timeline: most disk space one workspace's history may use, in MB.
    #[serde(default = "default_timeline_mb")]
    pub timeline_max_mb: u64,
    /// Timeline: start zsh in the terminal with the hook that reports each
    /// command and its exit status.
    #[serde(default = "default_true")]
    pub timeline_shell_integration: bool,
    /// Where ⌘-clicked URLs in the terminal open: `auto` (localhost pages
    /// in the browser panel, the rest in the system browser), `panel`,
    /// `system`.
    #[serde(default = "default_terminal_link_browser")]
    pub terminal_link_browser: String,
    /// New terminals activate the project's Python environment (`.venv`,
    /// `venv`, Poetry, conda from `environment.yml`).
    #[serde(default = "default_true")]
    pub terminal_activate_env: bool,
    /// The Option key sends Meta (ESC + key) in the terminal instead of
    /// typing special characters.
    #[serde(default)]
    pub terminal_option_as_meta: bool,
    /// The terminal's shell; empty = the login shell (`$SHELL`).
    #[serde(default)]
    pub terminal_shell: String,
    /// Blink the text cursor.
    #[serde(default = "default_true")]
    pub cursor_blink: bool,
    /// Seconds without input after which the cursor stops blinking and
    /// stays solid (0 = never stops).
    #[serde(default = "default_cursor_blink_idle_secs")]
    pub cursor_blink_idle_secs: u32,
    /// Show `git blame` for the cursor line at the end of the line.
    #[serde(default)]
    pub inline_blame: bool,
    /// Claude model that writes commit messages (`haiku`, `sonnet`).
    #[serde(default = "default_git_ai_model")]
    pub git_ai_model: String,
    /// Fetch from the remote in the background every N minutes (0 = off).
    #[serde(default)]
    pub git_auto_fetch_minutes: u32,
    /// How diff tabs show a change: `side_by_side`, `unified` or
    /// `structural` (side by side, syntax-aware).
    #[serde(default = "default_diff_view")]
    pub diff_view: String,
    /// Diff tabs leave whitespace-only changes unmarked.
    #[serde(default)]
    pub diff_ignore_whitespace: bool,
    /// Highlight other occurrences of the selected word.
    #[serde(default = "default_true")]
    pub selection_highlight: bool,
    /// Find and project search: a query with a capital letter matches case
    /// even with the case toggle off.
    #[serde(default)]
    pub search_smart_case: bool,
    /// Diagnostic messages at the end of their line ("error lens"):
    /// `off`, `errors` (default) or `all`.
    #[serde(default = "default_inline_diagnostics")]
    pub inline_diagnostics: String,
    /// Highlight the other occurrences of the symbol under the caret (the
    /// language server's, else the same word).
    #[serde(default = "default_true")]
    pub document_highlights: bool,
    /// A lightbulb in the gutter on the caret's line when the language
    /// server offers code actions there (`lightbulb.rs`).
    #[serde(default = "default_true")]
    pub lightbulb: bool,
    /// Words from the open files in the completion list: `off`, `fallback`
    /// (when no language server answers, or it answers with few items) or
    /// `always` (`word_complete.rs`).
    #[serde(default = "default_word_completions")]
    pub word_completions: String,
    /// Pin the headers of enclosing functions/classes at the top of the
    /// editor while scrolling through them.
    #[serde(default = "default_true")]
    pub sticky_scroll: bool,
    /// Keyboard and programmatic scrolls glide (`smooth_scroll.rs`).
    #[serde(default = "default_true")]
    pub smooth_scrolling: bool,
    /// Zen mode / centred layout: the editor column's width in columns
    /// (0 = full width).
    #[serde(default = "default_zen_width")]
    pub zen_centered_width: u32,
    /// Zen mode keeps the line numbers.
    #[serde(default = "default_true")]
    pub zen_line_numbers: bool,
    /// Zen mode makes the window full screen.
    #[serde(default)]
    pub zen_full_screen: bool,
    /// Sidebar visible (persisted so Cmd+B sticks across launches).
    #[serde(default = "default_true")]
    pub sidebar_visible: bool,
    /// Explorer: single-child folder chains on one row (`a/b/c`).
    #[serde(default = "default_true")]
    pub explorer_compact_folders: bool,
    /// Explorer: the file coming to the front is revealed and selected.
    #[serde(default = "default_true")]
    pub explorer_auto_reveal: bool,
    /// Editor/terminal font family; empty picks the best installed one
    /// (SF Mono on macOS).
    #[serde(default)]
    pub editor_font_family: String,
    /// Interface font family; empty = the system UI font.
    #[serde(default)]
    pub ui_font_family: String,
    /// Text cursor shape outside vim mode: "bar" | "block" | "underline".
    #[serde(default = "default_cursor_style")]
    pub cursor_style: String,
    /// Platform font smoothing (stem darkening): heavier, more legible text
    /// on standard-resolution displays. Off gives thinner strokes.
    #[serde(default = "default_true")]
    pub font_smoothing: bool,
    /// Show the language server's inlay hints (inferred types, parameter
    /// names) inline in the code.
    #[serde(default = "default_true")]
    pub inlay_hints: bool,
    /// Download a missing language server (npm-distributed ones) into the
    /// IDE's own folder the first time a file needs it.
    #[serde(default = "default_true")]
    pub lsp_auto_install: bool,
    /// Put a language server to sleep after this many idle minutes (0 =
    /// never); it wakes by itself when a file needs it (Resource Meter).
    #[serde(default = "default_lsp_sleep_minutes")]
    pub lsp_sleep_minutes: u32,
    /// When a language server starts: `lazy` (when one of its files is
    /// shown; Markdown and Emmet the first time they are used), `shown`,
    /// or `open` (every open file, restored tabs included).
    #[serde(default = "default_lsp_start")]
    pub lsp_start: String,
    /// When the machine is short of memory, idle servers with no file on
    /// screen sleep after a minute, the largest first.
    #[serde(default = "default_true")]
    pub lsp_sleep_on_pressure: bool,
    /// Run the code of installed extensions (in the extension host, a
    /// separate small process). Off: only their themes, icons, snippets
    /// and grammars are used.
    #[serde(default = "default_true")]
    pub extension_host: bool,
    /// Run ESLint's language server next to the main one in projects that
    /// have an ESLint config.
    #[serde(default = "default_true")]
    pub eslint: bool,
    /// Apply ESLint's fixes when saving a file.
    #[serde(default)]
    pub eslint_fix_on_save: bool,
    /// Tailwind CSS class completion, hovers and colours in Tailwind
    /// projects.
    #[serde(default = "default_true")]
    pub tailwind: bool,
    /// Emmet abbreviations (`ul>li*3`) in HTML, CSS and JSX.
    #[serde(default = "default_true")]
    pub emmet: bool,
    /// Which TypeScript server runs: `auto` (the native one for projects on
    /// TypeScript 7 or later, tsserver otherwise), `native`, `tsserver`.
    #[serde(default = "default_typescript_server")]
    pub typescript_server: String,
    /// tsserver: run its separate syntax server too (answers while the
    /// project loads; a second tsserver process).
    #[serde(default)]
    pub ts_syntax_server: bool,
    /// tsserver: download type definitions for JavaScript libraries that
    /// ship without them (JavaScript projects only).
    #[serde(default = "default_true")]
    pub ts_type_acquisition: bool,
    /// Python: report problems for `open` files (default) or the whole
    /// `workspace`.
    #[serde(default = "default_python_diagnostics")]
    pub python_diagnostics: String,
    /// Run Node.js language servers with a smaller young generation
    /// (`--max-semi-space-size=8`) and the native TypeScript server with
    /// `GOGC=50`.
    #[serde(default = "default_true")]
    pub lsp_node_compact: bool,
    /// Insert `</tag>` after typing an opening tag's `>`, and the tag name
    /// after `</`.
    #[serde(default = "default_true")]
    pub auto_close_tags: bool,
    /// Reload the live preview (and the browser panel on a local page) when
    /// a file is saved.
    #[serde(default = "default_true")]
    pub live_reload: bool,
    /// Run marks in the gutter beside tests and entry points (`test_ui.rs`).
    #[serde(default = "default_true")]
    pub test_gutter: bool,
    /// Live Values: show the browser panel page's console output, requests
    /// and React renders at the end of the source lines responsible.
    #[serde(default = "default_true")]
    pub live_values: bool,
    /// Copilot ghost text (inline completions) while typing, once signed
    /// in. Can be switched off per language (`"[markdown]": {…}`) and from
    /// the status bar.
    #[serde(default = "default_true")]
    pub inline_completions: bool,
    /// Files whose text is never sent for inline completions, not even as
    /// context for another file (globs; `**` crosses folders).
    #[serde(default = "default_inline_completions_disabled_globs")]
    pub inline_completions_disabled_globs: Vec<String>,
    /// Claude panel: the model picked last (empty = the account default).
    #[serde(default)]
    pub claude_model: String,
    /// Claude panel: the permission mode picked last (empty = ask first).
    #[serde(default)]
    pub claude_mode: String,
    /// Claude panel: the reasoning effort picked last (empty = the default
    /// from the user's Claude settings).
    #[serde(default)]
    pub claude_effort: String,
    /// Claude panel: when to post a desktop notification as a turn ends or
    /// Claude waits for an answer: `off`, `unfocused` (the window is not in
    /// front), `always`.
    #[serde(default = "default_claude_notifications")]
    pub claude_notifications: String,
    /// Show each of Claude's changes in the editor with Keep / Reject
    /// (`agent_review.rs`).
    #[serde(default = "default_true")]
    pub claude_review_in_editor: bool,
    /// The model of the inline assistant (⌘I): `haiku`, `sonnet`, `opus`.
    #[serde(default = "default_inline_assist_model")]
    pub inline_assist_model: String,
}

fn default_inline_assist_model() -> String {
    "sonnet".into()
}

fn default_claude_notifications() -> String {
    "unfocused".into()
}

fn default_inline_completions_disabled_globs() -> Vec<String> {
    crate::inline_policy::DEFAULT_DISABLED_GLOBS.iter().map(|g| g.to_string()).collect()
}

fn default_terminal_link_browser() -> String {
    "auto".into()
}

fn default_cursor_style() -> String {
    "bar".into()
}

fn default_true() -> bool {
    true
}

fn default_timeline_days() -> u32 {
    30
}

fn default_timeline_mb() -> u64 {
    512
}

fn default_cursor_blink_idle_secs() -> u32 {
    20
}

fn default_lsp_sleep_minutes() -> u32 {
    5
}

fn default_lsp_start() -> String {
    "lazy".into()
}

fn default_git_ai_model() -> String {
    "haiku".into()
}

fn default_typescript_server() -> String {
    "auto".into()
}

fn default_python_diagnostics() -> String {
    "open".into()
}

fn default_inline_diagnostics() -> String {
    "errors".into()
}

fn default_minimap() -> bool {
    true
}

fn default_zen_width() -> u32 {
    100
}

fn default_font_size() -> f32 {
    14.0
}
fn default_line_height() -> f32 {
    20.0
}
fn default_tab_width() -> u32 {
    4
}
fn default_end_of_line() -> String {
    "auto".to_string()
}
fn default_render_whitespace() -> String {
    "selection".to_string()
}
fn default_theme() -> String {
    "midnight".to_string()
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            font_size: default_font_size(),
            line_height: default_line_height(),
            tab_width: default_tab_width(),
            insert_spaces: true,
            detect_indentation: true,
            end_of_line: default_end_of_line(),
            render_whitespace: default_render_whitespace(),
            rulers: Vec::new(),
            theme: default_theme(),
            minimap: default_minimap(),
            vim_mode: false,
            relative_line_numbers: false,
            word_wrap: default_word_wrap(),
            preferred_line_length: default_preferred_line_length(),
            format_on_save: false,
            flutter_hot_reload_on_save: true,
            trim_trailing_whitespace: true,
            ensure_final_newline: true,
            autosave_delay_ms: 0,
            hot_exit: true,
            reopen_last_folder: false,
            preview_tabs: true,
            timeline_enabled: true,
            timeline_retention_days: default_timeline_days(),
            timeline_max_mb: default_timeline_mb(),
            timeline_shell_integration: true,
            terminal_link_browser: default_terminal_link_browser(),
            terminal_activate_env: true,
            terminal_option_as_meta: false,
            terminal_shell: String::new(),
            cursor_blink: true,
            cursor_blink_idle_secs: default_cursor_blink_idle_secs(),
            inline_blame: false,
            git_ai_model: default_git_ai_model(),
            git_auto_fetch_minutes: 0,
            diff_view: default_diff_view(),
            diff_ignore_whitespace: false,
            selection_highlight: true,
            search_smart_case: false,
            inline_diagnostics: default_inline_diagnostics(),
            document_highlights: true,
            lightbulb: true,
            word_completions: default_word_completions(),
            sticky_scroll: true,
            smooth_scrolling: true,
            zen_centered_width: default_zen_width(),
            zen_line_numbers: true,
            zen_full_screen: false,
            sidebar_visible: true,
            explorer_compact_folders: true,
            explorer_auto_reveal: true,
            editor_font_family: String::new(),
            ui_font_family: String::new(),
            cursor_style: default_cursor_style(),
            font_smoothing: true,
            inlay_hints: true,
            lsp_auto_install: true,
            lsp_sleep_minutes: default_lsp_sleep_minutes(),
            lsp_start: default_lsp_start(),
            lsp_sleep_on_pressure: true,
            extension_host: true,
            eslint: true,
            eslint_fix_on_save: false,
            tailwind: true,
            emmet: true,
            typescript_server: default_typescript_server(),
            ts_syntax_server: false,
            ts_type_acquisition: true,
            python_diagnostics: default_python_diagnostics(),
            lsp_node_compact: true,
            auto_close_tags: true,
            live_reload: true,
            test_gutter: true,
            live_values: true,
            inline_completions: true,
            inline_completions_disabled_globs: default_inline_completions_disabled_globs(),
            claude_model: String::new(),
            claude_mode: String::new(),
            claude_effort: String::new(),
            claude_notifications: default_claude_notifications(),
            claude_review_in_editor: true,
            inline_assist_model: default_inline_assist_model(),
        }
    }
}

/// Directory holding settings and session state. `IDE2_CONFIG_DIR` overrides
/// it, so test runs can't touch the real files.
pub fn config_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("IDE2_CONFIG_DIR").filter(|d| !d.is_empty()) {
        return PathBuf::from(dir);
    }
    dirs::config_dir().unwrap_or_else(|| PathBuf::from(".")).join("ide2")
}

impl Settings {
    /// Where the settings file lives (`config_dir()`: on macOS
    /// `~/Library/Application Support/ide2/settings.json`, on Linux
    /// `~/.config/ide2/settings.json`; `IDE2_CONFIG_DIR` overrides).
    /// Creates the parent directory if needed on save.
    pub fn path() -> PathBuf {
        config_dir().join("settings.json")
    }

    /// Load the user's file alone (no project or language layers; the app
    /// uses `SettingsStore` for those). If missing, return the defaults
    /// *and* write them so users can find the file. Comments and trailing
    /// commas are fine; a key with a wrong value falls back to its default;
    /// a syntax error gives the defaults and leaves the file alone.
    pub fn load_or_default() -> Self {
        use crate::settings_layers as layers;
        let path = Self::path();
        match std::fs::read_to_string(&path) {
            Ok(s) => match layers::parse_object(&s) {
                Ok(obj) => {
                    let mut top = layers::FileLayer::from_object(&obj).top;
                    let mut m = layers::defaults_object();
                    for p in layers::sanitize(&mut top, &m, "settings.json") {
                        tracing::warn!("settings: {p}");
                    }
                    layers::merge(&mut m, &top);
                    layers::settings_from(&m)
                }
                Err(e) => {
                    tracing::warn!("settings: {} has an error at {e}; using defaults (the file is left as it is)", path.display());
                    Settings::default()
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let default = Settings::default();
                if let Err(e) = default.save() {
                    tracing::warn!("settings: couldn't write defaults: {e}");
                } else {
                    tracing::info!("settings: wrote defaults to {}", path.display());
                }
                default
            }
            Err(e) => {
                tracing::warn!("settings: can't read {} ({e}); using defaults", path.display());
                Settings::default()
            }
        }
    }

    /// Write the settings that changed since they were last loaded or saved
    /// (`set_save_baseline`) into the user's file: each one in place, so
    /// comments, order and keys this version doesn't know are kept, and
    /// values that come from a project or language layer are never copied
    /// into it. Refuses (and writes nothing) when the file has a syntax
    /// error. A missing file is created with every setting.
    pub fn save(&self) -> std::io::Result<()> {
        use crate::settings_layers as layers;
        let path = Self::path();
        let now = match serde_json::to_value(self) {
            Ok(serde_json::Value::Object(m)) => m,
            _ => return Err(std::io::Error::other("settings did not serialize")),
        };
        let mut baseline = SAVE_BASELINE.lock().unwrap_or_else(|e| e.into_inner());
        let old = match std::fs::read_to_string(&path) {
            Ok(t) => Some(t),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        let new = match &old {
            None => serde_json::to_string_pretty(self).map_err(std::io::Error::other)? + "\n",
            Some(text) => {
                let base = match baseline.as_ref() {
                    Some(b) => b.clone(),
                    None => {
                        let mut m = layers::defaults_object();
                        if let Ok(obj) = layers::parse_object(text) {
                            let mut top = layers::FileLayer::from_object(&obj).top;
                            let _ = layers::sanitize(&mut top, &m, "settings.json");
                            layers::merge(&mut m, &top);
                        }
                        match serde_json::to_value(layers::settings_from(&m)) {
                            Ok(serde_json::Value::Object(b)) => b,
                            _ => serde_json::Map::new(),
                        }
                    }
                };
                let mut out = text.clone();
                for (k, v) in &now {
                    if base.get(k) != Some(v) {
                        out = layers::set_top_level(&out, k, v)
                            .map_err(|e| std::io::Error::other(format!("settings.json has an error at {e}; fix it first (nothing was written)")))?;
                    }
                }
                out
            }
        };
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        if old.as_deref() != Some(new.as_str()) {
            // In place (not write-and-rename), so a settings.json that is a
            // symlink into a dotfiles repository stays one.
            std::fs::write(&path, new)?;
        }
        *baseline = Some(now);
        Ok(())
    }
}

/// What `Settings::save` compares against: the settings as the app last
/// loaded them (every layer applied) or saved them.
static SAVE_BASELINE: std::sync::Mutex<Option<serde_json::Map<String, serde_json::Value>>> = std::sync::Mutex::new(None);

/// The app (re)loaded its settings: later saves write only what differs
/// from these.
pub fn set_save_baseline(s: &Settings) {
    if let Ok(serde_json::Value::Object(m)) = serde_json::to_value(s) {
        *SAVE_BASELINE.lock().unwrap_or_else(|e| e.into_inner()) = Some(m);
    }
}

/// State of the settings page.
#[derive(Default)]
pub struct SettingsPanel {
    pub visible: bool,
    /// Search text typed while the page is open.
    pub query: String,
    pub query_field: crate::field::FieldState,
    /// Selected category (index into `CATEGORIES`).
    pub category: usize,
    /// First visible row of the (filtered) list.
    pub scroll: usize,
    /// Settings whose value for the active file comes from somewhere other
    /// than the user's own top level: `(id, source, value as JSON)`, source
    /// "Project", "[python]", "Project [python]" or ".editorconfig".
    pub overrides: Vec<(String, String, String)>,
    /// The project's `.ide2/settings.json`, when it exists.
    pub project_file: Option<std::path::PathBuf>,
}

// ---------------------------------------------------------------------------
// Schema: every user-facing setting, described once. The settings page is a
// loop over this table, so adding a setting means adding a row here plus its
// `get`/`toggle`/`step` arms.

pub const CATEGORIES: &[&str] = &["Text Editor", "Appearance", "Files", "Source Control", "Keyboard", "Web", "Terminal", "Claude"];

#[derive(Clone, Copy, Debug)]
pub enum Control {
    Toggle,
    /// Numeric stepper.
    Number { min: f32, max: f32, step: f32 },
    /// One of a fixed set of `(stored value, label)` options.
    Choice(&'static [(&'static str, &'static str)]),
    /// An installed font family (`true` = code font); options come from the
    /// renderer.
    Font(bool),
}

pub struct SettingDef {
    pub id: &'static str,
    pub category: usize,
    pub title: &'static str,
    pub desc: &'static str,
    pub control: Control,
}

pub const THEMES: &[(&str, &str)] = &[
    ("midnight", "Midnight (black)"),
    ("dark-modern", "Dark Modern"),
    ("dark", "One Dark (grey)"),
    ("light", "Light"),
];
const CURSOR_STYLES: &[(&str, &str)] = &[("bar", "Line"), ("block", "Block"), ("underline", "Underline")];
const WORD_WRAP: &[(&str, &str)] = &[("off", "Off"), ("on", "On"), ("prose", "Markdown and text only")];
const END_OF_LINE: &[(&str, &str)] = &[("auto", "Automatic (LF)"), ("lf", "LF"), ("crlf", "CRLF")];
const RENDER_WHITESPACE: &[(&str, &str)] = &[("none", "None"), ("selection", "In selections"), ("trailing", "Trailing"), ("all", "All")];
const RULERS: &[(&str, &str)] = &[("", "None"), ("80", "80"), ("100", "100"), ("120", "120"), ("80,120", "80 and 120")];

fn default_word_completions() -> String {
    "fallback".into()
}

const WORD_COMPLETIONS: &[(&str, &str)] = &[("off", "Off"), ("fallback", "When no server answers"), ("always", "Always, below the server's")];

fn default_diff_view() -> String {
    "side_by_side".into()
}

fn default_word_wrap() -> String {
    "prose".to_string()
}

fn default_preferred_line_length() -> u32 {
    80
}
const LINE_LENGTHS: &[(&str, &str)] = &[("72", "72 characters"), ("80", "80 characters"), ("100", "100 characters"), ("120", "120 characters")];

impl Settings {
    /// Whether soft wrap applies to `path`.
    pub fn wraps(&self, path: &std::path::Path) -> bool {
        match self.word_wrap.as_str() {
            "on" => true,
            "off" => false,
            _ => matches!(
                path.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase()).as_deref(),
                Some("md" | "markdown" | "mdx" | "txt" | "text" | "rst" | "adoc" | "org" | "tex")
            ) || path.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("untitled")),
        }
    }
}
const GIT_AI_MODELS: &[(&str, &str)] = &[("haiku", "Haiku (fast)"), ("sonnet", "Sonnet"), ("opus", "Opus")];
const GIT_FETCH_MINUTES: &[(&str, &str)] = &[("0", "Off"), ("3", "Every 3 minutes"), ("10", "Every 10 minutes"), ("30", "Every 30 minutes")];
const DIFF_VIEWS: &[(&str, &str)] = &[("side_by_side", "Side by side"), ("unified", "Unified"), ("structural", "Structural (side by side, syntax-aware)")];
const TIMELINE_DAYS: &[(&str, &str)] = &[("1", "1 day"), ("7", "1 week"), ("30", "30 days"), ("90", "90 days"), ("365", "1 year")];
const TIMELINE_MB: &[(&str, &str)] = &[("128", "128 MB"), ("512", "512 MB"), ("1024", "1 GB"), ("4096", "4 GB")];
const LSP_SLEEP: &[(&str, &str)] = &[("0", "Never"), ("1", "After 1 minute idle"), ("5", "After 5 minutes idle"), ("10", "After 10 minutes idle"), ("15", "After 15 minutes idle"), ("30", "After 30 minutes idle"), ("60", "After an hour idle")];
const BLINK_IDLE: &[(&str, &str)] = &[("0", "Never stops"), ("5", "After 5 s idle"), ("10", "After 10 s idle"), ("20", "After 20 s idle"), ("60", "After a minute idle")];
const TS_SERVERS: &[(&str, &str)] = &[("auto", "Automatic"), ("native", "Native (TS 7)"), ("tsserver", "tsserver")];
const PY_DIAG: &[(&str, &str)] = &[("open", "Open files"), ("workspace", "Whole workspace")];
const INLINE_DIAG: &[(&str, &str)] = &[("off", "Off"), ("errors", "Errors"), ("all", "All problems")];
const LSP_START: &[(&str, &str)] = &[("lazy", "When shown or used"), ("shown", "When shown"), ("open", "When opened")];
const TERM_LINK_BROWSER: &[(&str, &str)] = &[("auto", "Automatic"), ("panel", "Browser panel"), ("system", "System browser")];
const TERM_SHELLS: &[(&str, &str)] = &[("", "Login shell ($SHELL)"), ("/bin/zsh", "zsh"), ("/bin/bash", "bash"), ("/opt/homebrew/bin/fish", "fish (Homebrew)"), ("/usr/local/bin/fish", "fish (/usr/local)"), ("/bin/sh", "sh")];
const CLAUDE_NOTIFY: &[(&str, &str)] = &[("unfocused", "When unfocused"), ("always", "Always"), ("off", "Off")];
const ZEN_WIDTH: &[(&str, &str)] = &[("0", "Full width"), ("80", "80 columns"), ("100", "100 columns"), ("120", "120 columns")];
const AUTOSAVE: &[(&str, &str)] = &[("0", "Off"), ("500", "After 0.5 s"), ("1000", "After 1 s"), ("3000", "After 3 s"), ("10000", "After 10 s")];

pub const SCHEMA: &[SettingDef] = &[
    SettingDef { id: "font_size", category: 0, title: "Font size", desc: "Size of code text in pixels.", control: Control::Number { min: 8.0, max: 32.0, step: 1.0 } },
    SettingDef { id: "line_height", category: 0, title: "Line height", desc: "Height of each editor line in pixels.", control: Control::Number { min: 12.0, max: 48.0, step: 1.0 } },
    SettingDef { id: "editor_font_family", category: 0, title: "Font family", desc: "Typeface for code and the terminal.", control: Control::Font(true) },
    SettingDef { id: "tab_width", category: 0, title: "Tab size", desc: "Spaces inserted for a Tab and used to draw tab characters.", control: Control::Number { min: 1.0, max: 8.0, step: 1.0 } },
    SettingDef { id: "insert_spaces", category: 0, title: "Insert spaces", desc: "Tab, Enter and indent insert spaces. Off: tab characters. Makefiles and Go always use tabs; a file's own indentation wins when it is detected, and the status bar's Spaces / Tab Size button changes one file.", control: Control::Toggle },
    SettingDef { id: "render_whitespace", category: 0, title: "Render whitespace", desc: "Show spaces as dots and tabs as arrows: inside selections, trailing ones only, or everywhere.", control: Control::Choice(RENDER_WHITESPACE) },
    SettingDef { id: "rulers", category: 0, title: "Rulers", desc: "Vertical wrap guides at these columns (any list in settings.json, e.g. \"rulers\": [72, 100]).", control: Control::Choice(RULERS) },
    SettingDef { id: "detect_indentation", category: 0, title: "Detect indentation", desc: "When a file opens, guess from its text whether it is indented with tabs or with spaces, and how many.", control: Control::Toggle },
    SettingDef { id: "end_of_line", category: 2, title: "Line endings of new files", desc: "LF or CRLF for files created here. Existing files keep theirs (the status bar's LF / CRLF button converts one).", control: Control::Choice(END_OF_LINE) },
    SettingDef { id: "cursor_style", category: 0, title: "Cursor style", desc: "Shape of the text cursor (vim mode picks its own).", control: Control::Choice(CURSOR_STYLES) },
    SettingDef { id: "cursor_blink", category: 0, title: "Cursor blinking", desc: "Blink the text cursor while idle.", control: Control::Toggle },
    SettingDef { id: "cursor_blink_idle_secs", category: 0, title: "Stop blinking when idle", desc: "After this long without a key press, click or scroll the cursor stays solid and the editor stops drawing altogether: an idle window uses no CPU and about half the memory (the graphics driver frees what it keeps for apps that draw). It blinks again at the next input. A window that isn't focused never blinks.", control: Control::Choice(BLINK_IDLE) },
    SettingDef { id: "word_wrap", category: 0, title: "Word wrap", desc: "Continue long lines on the next row instead of scrolling sideways (⌥Z toggles).", control: Control::Choice(WORD_WRAP) },
    SettingDef { id: "preferred_line_length", category: 0, title: "Rewrap line length", desc: "Rewrap (⌥Q) and vim's gq reflow comments and text to this many characters, keeping comment markers, indentation and list markers.", control: Control::Choice(LINE_LENGTHS) },
    SettingDef { id: "relative_line_numbers", category: 0, title: "Relative line numbers", desc: "Number lines by distance from the cursor.", control: Control::Toggle },
    SettingDef { id: "sticky_scroll", category: 0, title: "Sticky scroll", desc: "Pin enclosing function and class headers at the top while scrolling.", control: Control::Toggle },
    SettingDef { id: "smooth_scrolling", category: 0, title: "Smooth scrolling", desc: "Page Up / Down, go to line, find next, jumps and mouse-wheel notches glide for a moment instead of jumping (long jumps glide only at the end). Off while macOS \"Reduce motion\" is on.", control: Control::Toggle },
    SettingDef { id: "inlay_hints", category: 0, title: "Inlay hints", desc: "Show inferred types and parameter names inline, from the language server.", control: Control::Toggle },
    SettingDef { id: "inline_completions", category: 0, title: "Copilot inline completions", desc: "Suggest the rest of the line as ghost text while typing, once signed in to Copilot (Tab accepts). Files matching inline_completions_disabled_globs in settings.json (.env files, keys, certificates by default) are never sent; add \"[language]\": { \"inline_completions\": false } to switch it off for a language.", control: Control::Toggle },
    SettingDef { id: "selection_highlight", category: 0, title: "Highlight occurrences", desc: "Highlight other occurrences of the selected word.", control: Control::Toggle },
    SettingDef { id: "search_smart_case", category: 0, title: "Search: smart case", desc: "In find and project search, a query with a capital letter matches case even when Match Case (Aa) is off; an all-lowercase query matches any case.", control: Control::Toggle },
    SettingDef { id: "word_completions", category: 0, title: "Word completions", desc: "Offer words from the open files in the completion list: when no language server answers for the file (plain text, Markdown, a language without a server, a server still starting or asleep), in comments and strings, and below a server's suggestions when it has only a few. \"Always\" lists them below the server's every time. The current file's words come first, nearest first. ⌘P → Show Word Completions asks for them anywhere.", control: Control::Choice(WORD_COMPLETIONS) },
    SettingDef { id: "lightbulb", category: 0, title: "Code action lightbulb", desc: "A lightbulb in the gutter on the cursor's line (where run marks go; a line with a run mark keeps it) when the language server offers code actions there: yellow when one fixes a problem on the line, dimmer for refactorings only. Click it (or press ⌘.) for the list. Asked a quarter second after the cursor stops.", control: Control::Toggle },
    SettingDef { id: "document_highlights", category: 0, title: "Highlight symbol under cursor", desc: "Highlight the other places the symbol under the cursor is used (written ones in a warmer tint), as the language server reports them; without a server, the same word.", control: Control::Toggle },
    SettingDef { id: "inline_diagnostics", category: 0, title: "Inline problems", desc: "Show a problem's message at the end of its line, in the colour of its severity (errors only, every problem, or none). Hover the underline for the whole message.", control: Control::Choice(INLINE_DIAG) },
    SettingDef { id: "theme", category: 1, title: "Color theme", desc: "Colors for the editor and the interface.", control: Control::Choice(THEMES) },
    SettingDef { id: "ui_font_family", category: 1, title: "Interface font", desc: "Typeface for menus, tabs, panels and the status bar.", control: Control::Font(false) },
    SettingDef { id: "font_smoothing", category: 1, title: "Font smoothing", desc: "Thicken text slightly, as macOS does, so it reads well on standard-resolution displays.", control: Control::Toggle },
    SettingDef { id: "minimap", category: 1, title: "Minimap", desc: "Show a zoomed-out view of the file beside the scrollbar.", control: Control::Toggle },
    SettingDef { id: "zen_centered_width", category: 1, title: "Zen mode: text width", desc: "Zen mode (⌃⌘Z) and the centred layout keep the editor to a column this wide in the middle of the window. Full width: zen mode only hides the rest.", control: Control::Choice(ZEN_WIDTH) },
    SettingDef { id: "zen_line_numbers", category: 1, title: "Zen mode: line numbers", desc: "Keep the line numbers in zen mode.", control: Control::Toggle },
    SettingDef { id: "zen_full_screen", category: 1, title: "Zen mode: full screen", desc: "Zen mode also makes the window full screen (and leaving it, windowed again).", control: Control::Toggle },
    SettingDef { id: "sidebar_visible", category: 1, title: "Sidebar", desc: "Show the explorer / search / source control sidebar (⌘B).", control: Control::Toggle },
    SettingDef { id: "explorer_compact_folders", category: 1, title: "Explorer: compact folders", desc: "Show a chain of folders that each hold only one folder on a single row (src/main/java).", control: Control::Toggle },
    SettingDef { id: "explorer_auto_reveal", category: 1, title: "Explorer: reveal the active file", desc: "Expand the explorer to the file you switch to and select it.", control: Control::Toggle },
    SettingDef { id: "autosave_delay_ms", category: 2, title: "Auto save", desc: "Save changed files automatically after a pause in typing.", control: Control::Choice(AUTOSAVE) },
    SettingDef { id: "hot_exit", category: 2, title: "Hot exit", desc: "Quit without being asked about unsaved changes: unsaved and untitled files come back, still unsaved, the next time this folder is opened (also after a crash).", control: Control::Toggle },
    SettingDef { id: "reopen_last_folder", category: 2, title: "Open the last folder at start", desc: "Started without a folder, ide_2 opens the one you had open last instead of the Welcome page.", control: Control::Toggle },
    SettingDef { id: "preview_tabs", category: 1, title: "Preview tabs", desc: "A file opened with a single click in the explorer, a search result or Go to Definition shows in one reused tab (italic title) until you edit it, save it, double-click it or drag its tab.", control: Control::Toggle },
    SettingDef { id: "lsp_auto_install", category: 0, title: "Install language servers", desc: "Download a missing language server (TypeScript, Python, Go, JSON, CSS, HTML, YAML, Bash, Markdown, TOML) into the IDE's own folder when a file first needs it.", control: Control::Toggle },
    SettingDef { id: "lsp_start", category: 0, title: "Start language servers", desc: "A language server starts when one of its files is on screen (or edited, or asked something), not for tabs reopened in the background. The Markdown server (marksman, about 70 MB) and Emmet start the first time you edit or use code features in their files. The Resource Meter (⌃⇧M) lists what has not started and why. \"When shown\" starts Markdown and Emmet like the others; \"When opened\" starts every open file's servers at once, as before.", control: Control::Choice(LSP_START) },
    SettingDef { id: "lsp_sleep_minutes", category: 0, title: "Sleep idle language servers", desc: "Stop a language server that has had nothing to do for this long (no request, no edit, none of its files on screen) to free its memory. It wakes by itself, with your open files, the next time one of its files is opened, edited or hovered. One woken again soon after falling asleep waits twice as long the next time. The Resource Meter (⌃⇧M) shows what it saved.", control: Control::Choice(LSP_SLEEP) },
    SettingDef { id: "lsp_sleep_on_pressure", category: 0, title: "Sleep sooner when memory is short", desc: "When macOS reports memory pressure, idle language servers with none of their files on screen sleep after one minute, the largest first, one at a time (never one that started in the last five minutes).", control: Control::Toggle },
    SettingDef { id: "lsp_node_compact", category: 0, title: "Compact language servers", desc: "Run language servers written for Node.js (TypeScript's tsserver, Pyright, ESLint, Tailwind CSS, the HTML / CSS / JSON servers) with a smaller young-generation heap, and the native TypeScript server with more frequent garbage collection: a fifth less memory or more each (tsserver 560 → 435 MB, Pyright 155 → 113 MB, native TypeScript 355 → 293 MB on large projects), same load time; tsserver's completions take a few milliseconds longer. Applies to servers started from now on.", control: Control::Toggle },
    SettingDef { id: "python_diagnostics", category: 0, title: "Python: problems reported for", desc: "Open files: Pyright checks the files you have open (as VS Code's Pylance does). Whole workspace: every Python file in the folder appears in Problems, at a memory cost that grows with the project (134 → 542 MB on 400 modules). Restart Language Servers to apply.", control: Control::Choice(PY_DIAG) },
    SettingDef { id: "extension_host", category: 0, title: "Run extension code", desc: "Run the code of installed extensions in the extension host: a separate process on a small JavaScript engine (about 13 MB resident when idle — more once heavy extensions run; the Resource Meter, ⌃⇧M, shows it — started only when an extension with code is enabled). Off: extensions only contribute themes, icons, snippets and syntax.", control: Control::Toggle },
    SettingDef { id: "format_on_save", category: 2, title: "Format on save", desc: "Run the language server's formatter before writing a file.", control: Control::Toggle },
    SettingDef { id: "trim_trailing_whitespace", category: 2, title: "Trim trailing whitespace", desc: "Strip spaces and tabs at line ends when saving.", control: Control::Toggle },
    SettingDef { id: "ensure_final_newline", category: 2, title: "Insert final newline", desc: "Make sure saved files end with a newline.", control: Control::Toggle },
    SettingDef { id: "timeline_enabled", category: 2, title: "Timeline", desc: "Record saves, Claude's edits, changes made outside the editor, terminal commands, tasks, debug sessions and git operations, so the workspace can be dragged back to any moment and restored (⌃⇧T).", control: Control::Toggle },
    SettingDef { id: "timeline_retention_days", category: 2, title: "Timeline: keep history for", desc: "Older moments are forgotten, with their file snapshots.", control: Control::Choice(TIMELINE_DAYS) },
    SettingDef { id: "timeline_max_mb", category: 2, title: "Timeline: disk space per folder", desc: "When a folder's history grows past this, its oldest moments are forgotten first.", control: Control::Choice(TIMELINE_MB) },
    SettingDef { id: "terminal_link_browser", category: 6, title: "Open links in", desc: "Where a URL ⌘-clicked in the terminal opens. Automatic: local pages (localhost, 127.0.0.1, usually a dev server you want beside the code) in the browser panel, other sites in the system browser.", control: Control::Choice(TERM_LINK_BROWSER) },
    SettingDef { id: "terminal_activate_env", category: 6, title: "Activate Python environment", desc: "New terminals activate the project's Python environment, as if you had typed `source .venv/bin/activate`: a .venv or venv folder, a Poetry environment, or the conda environment named in environment.yml. Works in zsh, bash and fish; nothing changes in projects without one.", control: Control::Toggle },
    SettingDef { id: "terminal_option_as_meta", category: 6, title: "Option is Meta", desc: "The Option key sends Meta (Esc and the key) instead of typing special characters, for Emacs-style shortcuts in the shell: ⌥B / ⌥F move by word, ⌥D deletes one. ⌥← / ⌥→ move by word either way; ⌘← / ⌘→ go to the start / end of the line and ⌘⌫ deletes to its start.", control: Control::Toggle },
    SettingDef { id: "terminal_shell", category: 6, title: "Shell", desc: "The program new terminals run. The login shell is the one your account uses ($SHELL).", control: Control::Choice(TERM_SHELLS) },
    SettingDef { id: "timeline_shell_integration", category: 2, title: "Timeline: terminal shell integration", desc: "Start zsh with a small hook (it runs your own .zshrc first) that tells the Timeline each command and its exit status. Applies to new terminals.", control: Control::Toggle },
    SettingDef { id: "inline_blame", category: 3, title: "Inline blame", desc: "Show who last changed the cursor line, at the end of the line.", control: Control::Toggle },
    SettingDef { id: "git_ai_model", category: 3, title: "Commit message model", desc: "The Claude model that writes commit messages from the staged diff (the sparkle in the commit box). Runs the local claude CLI on your subscription.", control: Control::Choice(GIT_AI_MODELS) },
    SettingDef { id: "git_auto_fetch_minutes", category: 3, title: "Auto fetch", desc: "Fetch from the remote in the background so the ↓ count stays current. Never merges or pulls.", control: Control::Choice(GIT_FETCH_MINUTES) },
    SettingDef { id: "diff_view", category: 3, title: "Diff view", desc: "How diff tabs show changes: old and new side by side (unified when the tab is too narrow), unified, or structural — side by side and syntax-aware, so reformatting is not a change and moved code shows as moved. The switch in a diff tab's toolbar changes this too.", control: Control::Choice(DIFF_VIEWS) },
    SettingDef { id: "diff_ignore_whitespace", category: 3, title: "Diff: ignore whitespace", desc: "Diff tabs don't mark changes that only add, remove or change spaces and tabs.", control: Control::Toggle },
    SettingDef { id: "flutter_hot_reload_on_save", category: 2, title: "Flutter: hot reload on save", desc: "Hot reload the Flutter app being debugged when a Dart file is saved.", control: Control::Toggle },
    SettingDef { id: "vim_mode", category: 4, title: "Vim mode", desc: "Modal editing with Normal, Insert and Visual modes.", control: Control::Toggle },
    SettingDef { id: "eslint", category: 5, title: "ESLint", desc: "Lint JavaScript and TypeScript with the project's ESLint (projects with an ESLint config).", control: Control::Toggle },
    SettingDef { id: "eslint_fix_on_save", category: 5, title: "ESLint: fix on save", desc: "Apply ESLint's automatic fixes when a file is saved (through the ESLint extension when it is installed and enabled).", control: Control::Toggle },
    SettingDef { id: "tailwind", category: 5, title: "Tailwind CSS", desc: "Class name completion, hovers, colour swatches and lint in projects that use Tailwind.", control: Control::Toggle },
    SettingDef { id: "typescript_server", category: 5, title: "TypeScript server", desc: "Native: TypeScript 7's own server, one process of about 110 MB that answers in tens of milliseconds, but without refactorings (extract, move to file) and the Vue / Svelte plugins. tsserver: the Node.js server, about 300 MB, everything. Automatic picks native when the project's own TypeScript is 7 or later (tsserver cannot load it), tsserver otherwise. Restart Language Servers to apply.", control: Control::Choice(TS_SERVERS) },
    SettingDef { id: "ts_syntax_server", category: 5, title: "tsserver: syntax server", desc: "Run a second tsserver (about 200 MB) that answers hovers and completions while a large project loads, a few hundred milliseconds sooner on the first request. Off: those wait for the project.", control: Control::Toggle },
    SettingDef { id: "ts_type_acquisition", category: 5, title: "tsserver: download missing types", desc: "In JavaScript projects (no tsconfig.json), download type definitions for libraries that ship without them; costs a helper process of about 70 MB. TypeScript projects never use it.", control: Control::Toggle },
    SettingDef { id: "emmet", category: 5, title: "Emmet", desc: "Expand abbreviations such as ul>li*3 or .card>h2+p in HTML, CSS, JSX, Vue and Svelte.", control: Control::Toggle },
    SettingDef { id: "auto_close_tags", category: 5, title: "Auto-close tags", desc: "Insert the closing tag after typing an opening tag, and complete the name after </.", control: Control::Toggle },
    SettingDef { id: "live_reload", category: 5, title: "Live reload", desc: "Reload the live preview when a file is saved (only the stylesheets when only CSS changed).", control: Control::Toggle },
    SettingDef { id: "test_gutter", category: 0, title: "Test run marks", desc: "A play mark in the gutter beside each test, suite and main function: click runs it, right-click debugs it or runs it with coverage. After a run the mark shows whether it passed.", control: Control::Toggle },
    SettingDef { id: "claude_review_in_editor", category: 7, title: "Review Claude's changes in the editor", desc: "Show each change Claude made in this conversation inside the file, with its removed lines and Keep / Reject buttons (⌥⌘↩ keeps the change at the cursor, ⌥⌘⌫ rejects it, ⌥F5 goes to the next). Rejecting puts back only Claude's lines; your own edits stay.", control: Control::Toggle },
    SettingDef { id: "inline_assist_model", category: 7, title: "Inline assistant model", desc: "The Claude model that rewrites the selection when you press ⌘I in the editor (or writes a shell command in the terminal). Runs the local claude CLI on your subscription.", control: Control::Choice(GIT_AI_MODELS) },
    SettingDef { id: "claude_notifications", category: 7, title: "Notifications", desc: "Post a desktop notification when Claude finishes a reply, or waits for you to allow something or answer a question. The notification is titled with the project and says what happened; clicking it brings the editor forward.", control: Control::Choice(CLAUDE_NOTIFY) },
    SettingDef { id: "live_values", category: 5, title: "Live values", desc: "Show what the browser panel's page does in the code: console output, uncaught errors and requests at the end of the line that made them, React render counts at each component.", control: Control::Toggle },
];

impl Settings {
    pub fn is_on(&self, id: &str) -> bool {
        match id {
            "cursor_blink" => self.cursor_blink,
            "relative_line_numbers" => self.relative_line_numbers,
            "sticky_scroll" => self.sticky_scroll,
            "smooth_scrolling" => self.smooth_scrolling,
            "selection_highlight" => self.selection_highlight,
            "search_smart_case" => self.search_smart_case,
            "document_highlights" => self.document_highlights,
            "lightbulb" => self.lightbulb,
            "minimap" => self.minimap,
            "zen_line_numbers" => self.zen_line_numbers,
            "zen_full_screen" => self.zen_full_screen,
            "insert_spaces" => self.insert_spaces,
            "detect_indentation" => self.detect_indentation,
            "font_smoothing" => self.font_smoothing,
            "inlay_hints" => self.inlay_hints,
            "lsp_auto_install" => self.lsp_auto_install,
            "lsp_sleep_on_pressure" => self.lsp_sleep_on_pressure,
            "lsp_node_compact" => self.lsp_node_compact,
            "extension_host" => self.extension_host,
            "sidebar_visible" => self.sidebar_visible,
            "explorer_compact_folders" => self.explorer_compact_folders,
            "explorer_auto_reveal" => self.explorer_auto_reveal,
            "hot_exit" => self.hot_exit,
            "reopen_last_folder" => self.reopen_last_folder,
            "preview_tabs" => self.preview_tabs,
            "format_on_save" => self.format_on_save,
            "flutter_hot_reload_on_save" => self.flutter_hot_reload_on_save,
            "trim_trailing_whitespace" => self.trim_trailing_whitespace,
            "ensure_final_newline" => self.ensure_final_newline,
            "timeline_enabled" => self.timeline_enabled,
            "timeline_shell_integration" => self.timeline_shell_integration,
            "terminal_activate_env" => self.terminal_activate_env,
            "terminal_option_as_meta" => self.terminal_option_as_meta,
            "inline_blame" => self.inline_blame,
            "diff_ignore_whitespace" => self.diff_ignore_whitespace,
            "vim_mode" => self.vim_mode,
            "eslint" => self.eslint,
            "eslint_fix_on_save" => self.eslint_fix_on_save,
            "tailwind" => self.tailwind,
            "emmet" => self.emmet,
            "ts_syntax_server" => self.ts_syntax_server,
            "ts_type_acquisition" => self.ts_type_acquisition,
            "auto_close_tags" => self.auto_close_tags,
            "live_reload" => self.live_reload,
            "test_gutter" => self.test_gutter,
            "live_values" => self.live_values,
            "inline_completions" => self.inline_completions,
            "claude_review_in_editor" => self.claude_review_in_editor,
            _ => false,
        }
    }

    pub fn toggle(&mut self, id: &str) {
        let v = !self.is_on(id);
        match id {
            "cursor_blink" => self.cursor_blink = v,
            "relative_line_numbers" => self.relative_line_numbers = v,
            "sticky_scroll" => self.sticky_scroll = v,
            "smooth_scrolling" => self.smooth_scrolling = v,
            "selection_highlight" => self.selection_highlight = v,
            "search_smart_case" => self.search_smart_case = v,
            "document_highlights" => self.document_highlights = v,
            "lightbulb" => self.lightbulb = v,
            "minimap" => self.minimap = v,
            "zen_line_numbers" => self.zen_line_numbers = v,
            "zen_full_screen" => self.zen_full_screen = v,
            "insert_spaces" => self.insert_spaces = v,
            "detect_indentation" => self.detect_indentation = v,
            "font_smoothing" => self.font_smoothing = v,
            "inlay_hints" => self.inlay_hints = v,
            "lsp_auto_install" => self.lsp_auto_install = v,
            "lsp_sleep_on_pressure" => self.lsp_sleep_on_pressure = v,
            "lsp_node_compact" => self.lsp_node_compact = v,
            "extension_host" => self.extension_host = v,
            "sidebar_visible" => self.sidebar_visible = v,
            "explorer_compact_folders" => self.explorer_compact_folders = v,
            "explorer_auto_reveal" => self.explorer_auto_reveal = v,
            "hot_exit" => self.hot_exit = v,
            "reopen_last_folder" => self.reopen_last_folder = v,
            "preview_tabs" => self.preview_tabs = v,
            "format_on_save" => self.format_on_save = v,
            "flutter_hot_reload_on_save" => self.flutter_hot_reload_on_save = v,
            "trim_trailing_whitespace" => self.trim_trailing_whitespace = v,
            "ensure_final_newline" => self.ensure_final_newline = v,
            "timeline_enabled" => self.timeline_enabled = v,
            "timeline_shell_integration" => self.timeline_shell_integration = v,
            "terminal_activate_env" => self.terminal_activate_env = v,
            "terminal_option_as_meta" => self.terminal_option_as_meta = v,
            "inline_blame" => self.inline_blame = v,
            "diff_ignore_whitespace" => self.diff_ignore_whitespace = v,
            "vim_mode" => self.vim_mode = v,
            "eslint" => self.eslint = v,
            "eslint_fix_on_save" => self.eslint_fix_on_save = v,
            "tailwind" => self.tailwind = v,
            "emmet" => self.emmet = v,
            "ts_syntax_server" => self.ts_syntax_server = v,
            "ts_type_acquisition" => self.ts_type_acquisition = v,
            "auto_close_tags" => self.auto_close_tags = v,
            "live_reload" => self.live_reload = v,
            "test_gutter" => self.test_gutter = v,
            "live_values" => self.live_values = v,
            "inline_completions" => self.inline_completions = v,
            "claude_review_in_editor" => self.claude_review_in_editor = v,
            _ => {}
        }
    }

    /// Stored value of a number / choice / font setting, as a string.
    pub fn value(&self, id: &str) -> String {
        match id {
            "font_size" => format!("{}", self.font_size),
            "line_height" => format!("{}", self.line_height),
            "tab_width" => self.tab_width.to_string(),
            "theme" => self.theme.clone(),
            "cursor_style" => self.cursor_style.clone(),
            "word_wrap" => self.word_wrap.clone(),
            "end_of_line" => self.end_of_line.clone(),
            "render_whitespace" => self.render_whitespace.clone(),
            "rulers" => self.rulers.iter().map(|c| c.to_string()).collect::<Vec<_>>().join(","),
            "preferred_line_length" => self.preferred_line_length.to_string(),
            "autosave_delay_ms" => self.autosave_delay_ms.to_string(),
            "timeline_retention_days" => self.timeline_retention_days.to_string(),
            "timeline_max_mb" => self.timeline_max_mb.to_string(),
            "lsp_sleep_minutes" => self.lsp_sleep_minutes.to_string(),
            "zen_centered_width" => self.zen_centered_width.to_string(),
            "cursor_blink_idle_secs" => self.cursor_blink_idle_secs.to_string(),
            "typescript_server" => self.typescript_server.clone(),
            "git_ai_model" => self.git_ai_model.clone(),
            "git_auto_fetch_minutes" => self.git_auto_fetch_minutes.to_string(),
            "diff_view" => self.diff_view.clone(),
            "lsp_start" => self.lsp_start.clone(),
            "word_completions" => self.word_completions.clone(),
            "python_diagnostics" => self.python_diagnostics.clone(),
            "terminal_link_browser" => self.terminal_link_browser.clone(),
            "terminal_shell" => self.terminal_shell.clone(),
            "claude_notifications" => self.claude_notifications.clone(),
            "inline_assist_model" => self.inline_assist_model.clone(),
            "inline_diagnostics" => self.inline_diagnostics.clone(),
            "editor_font_family" => self.editor_font_family.clone(),
            "ui_font_family" => self.ui_font_family.clone(),
            _ => String::new(),
        }
    }

    fn set_value(&mut self, id: &str, v: &str) {
        match id {
            "theme" => self.theme = v.to_string(),
            "cursor_style" => self.cursor_style = v.to_string(),
            "word_wrap" => self.word_wrap = v.to_string(),
            "end_of_line" => self.end_of_line = v.to_string(),
            "render_whitespace" => self.render_whitespace = v.to_string(),
            "rulers" => self.rulers = v.split(',').filter_map(|c| c.trim().parse().ok()).collect(),
            "preferred_line_length" => self.preferred_line_length = v.parse().unwrap_or(80),
            "autosave_delay_ms" => self.autosave_delay_ms = v.parse().unwrap_or(0),
            "timeline_retention_days" => self.timeline_retention_days = v.parse().unwrap_or(30),
            "timeline_max_mb" => self.timeline_max_mb = v.parse().unwrap_or(512),
            "lsp_sleep_minutes" => self.lsp_sleep_minutes = v.parse().unwrap_or(0),
            "zen_centered_width" => self.zen_centered_width = v.parse().unwrap_or(100),
            "cursor_blink_idle_secs" => self.cursor_blink_idle_secs = v.parse().unwrap_or(20),
            "typescript_server" => self.typescript_server = v.to_string(),
            "git_ai_model" => self.git_ai_model = v.to_string(),
            "git_auto_fetch_minutes" => self.git_auto_fetch_minutes = v.parse().unwrap_or(0),
            "diff_view" => self.diff_view = v.to_string(),
            "lsp_start" => self.lsp_start = v.to_string(),
            "word_completions" => self.word_completions = v.to_string(),
            "python_diagnostics" => self.python_diagnostics = v.to_string(),
            "terminal_link_browser" => self.terminal_link_browser = v.to_string(),
            "terminal_shell" => self.terminal_shell = v.to_string(),
            "claude_notifications" => self.claude_notifications = v.to_string(),
            "inline_assist_model" => self.inline_assist_model = v.to_string(),
            "inline_diagnostics" => self.inline_diagnostics = v.to_string(),
            "editor_font_family" => self.editor_font_family = v.to_string(),
            "ui_font_family" => self.ui_font_family = v.to_string(),
            _ => {}
        }
    }

    /// Step a number by its increment, or move a choice to the previous /
    /// next option (wrapping). `fonts` lists the font options for `Font`.
    pub fn step(&mut self, def: &SettingDef, dir: i32, fonts: &[String]) {
        match def.control {
            Control::Number { min, max, step } => {
                let d = step * dir as f32;
                match def.id {
                    "font_size" => self.font_size = (self.font_size + d).clamp(min, max),
                    "line_height" => self.line_height = (self.line_height + d).clamp(min, max),
                    "tab_width" => self.tab_width = ((self.tab_width as f32 + d).clamp(min, max)) as u32,
                    _ => {}
                }
            }
            Control::Choice(opts) => {
                let cur = self.value(def.id);
                let i = opts.iter().position(|(v, _)| *v == cur).unwrap_or(0) as i32;
                let n = opts.len() as i32;
                let j = (i + dir).rem_euclid(n) as usize;
                self.set_value(def.id, opts[j].0);
            }
            Control::Font(_) => {
                if fonts.is_empty() {
                    return;
                }
                let cur = self.value(def.id);
                let i = fonts.iter().position(|f| *f == cur).unwrap_or(0) as i32;
                let j = (i + dir).rem_euclid(fonts.len() as i32) as usize;
                let v = fonts[j].clone();
                self.set_value(def.id, &v);
            }
            Control::Toggle => self.toggle(def.id),
        }
    }

    /// Label shown for the current value.
    pub fn value_label(&self, def: &SettingDef) -> String {
        match def.control {
            Control::Toggle => if self.is_on(def.id) { "On" } else { "Off" }.into(),
            Control::Number { .. } => self.value(def.id),
            Control::Choice(opts) => {
                let v = self.value(def.id);
                opts.iter().find(|(k, _)| *k == v).map(|(_, l)| l.to_string()).unwrap_or(v)
            }
            Control::Font(_) => {
                let v = self.value(def.id);
                if v.is_empty() { "Default".into() } else { v.trim_start_matches('.').to_string() }
            }
        }
    }
}

/// Indices into `SCHEMA` shown for a search `query` (all categories) or,
/// with an empty query, for `category`.
pub fn visible_settings(query: &str, category: usize) -> Vec<usize> {
    let q = query.trim().to_lowercase();
    SCHEMA
        .iter()
        .enumerate()
        .filter(|(_, d)| {
            if q.is_empty() {
                d.category == category
            } else {
                d.title.to_lowercase().contains(&q) || d.desc.to_lowercase().contains(&q) || d.id.contains(&q)
            }
        })
        .map(|(i, _)| i)
        .collect()
}

#[cfg(test)]
mod schema_tests {
    use super::*;

    #[test]
    fn every_setting_round_trips_through_the_schema() {
        let mut s = Settings::default();
        for d in SCHEMA {
            match d.control {
                Control::Toggle => {
                    let before = s.is_on(d.id);
                    s.toggle(d.id);
                    assert_ne!(before, s.is_on(d.id), "{} did not toggle", d.id);
                }
                Control::Number { .. } | Control::Choice(_) => {
                    let before = s.value(d.id);
                    s.step(d, 1, &[]);
                    assert_ne!(before, s.value(d.id), "{} did not step", d.id);
                    s.step(d, -1, &[]);
                    assert_eq!(before, s.value(d.id), "{} did not step back", d.id);
                }
                Control::Font(_) => {
                    s.step(d, 1, &["".into(), "Menlo".into()]);
                    assert_eq!(s.value(d.id), "Menlo");
                }
            }
            assert!(!s.value_label(d).is_empty() || matches!(d.control, Control::Font(_)));
        }
        assert!(visible_settings("blame", 0).iter().any(|&i| SCHEMA[i].id == "inline_blame"));
        assert_eq!(visible_settings("", 4).len(), 1);
    }
}
