//! The editor's side of the extension host.
//!
//! Extension code runs in a separate process (the `ide-exthost` crate:
//! QuickJS with LLRT's Node modules, started as `ide2 --extension-host`
//! when an enabled extension has code). It talks to the editor as a
//! language server — see `LspBridge::start_extension_host` — so what
//! extensions *provide* (completions, hovers, formatting, code actions,
//! diagnostics) reaches the editor through the same paths as any server.
//!
//! This module holds the rest: what extensions *show* and *ask* — commands
//! for the palette, status bar items, messages, pick lists and input boxes,
//! output channels, decorations — and what the editor tells them (which
//! file is in front, where the caret is, what the other servers found).

use std::collections::HashMap;
use std::path::PathBuf;

use serde_json::{json, Value};

use crate::lsp::{self, ReplySlot};
use crate::{App, BottomTab, PickKind, ToastKind};

/// The host's key in `App::lsps`.
pub const KEY: &str = "exthost";

/// Requests from the host that wait for an answer from the user or the app.
pub const ASK_METHODS: &[&str] = &[
    "ide2/showMessage",
    "ide2/quickPick",
    "ide2/inputBox",
    "ide2/executeCommand",
    "ide2/showDocument",
    "ide2/save",
    "ide2/openExternal",
    "ide2/clipboardRead",
    "ide2/clipboardWrite",
    "ide2/insertSnippet",
    "ide2/openDialog",
    "ide2/saveDialog",
    "ide2/updateSetting",
    "ide2/secret",
];

/// The id of the "Restart" button on the toast saying the host is stuck
/// (`App::toast_button`).
pub const RESTART_TOAST: u64 = u64::MAX - 7;
/// Restarts after the host ended on its own: the delay before each, and
/// how many within `CRASH_WINDOW` before giving up.
const RESTART_DELAYS_SECS: &[u64] = &[1, 5, 15];
const CRASH_WINDOW: std::time::Duration = std::time::Duration::from_secs(300);

/// Most text kept per output channel; older lines are dropped.
const CHANNEL_CAP: usize = 256 * 1024;

#[derive(Debug, Clone)]
pub enum HostEvent {
    Notify { method: String, params: Value },
    Ask { method: String, params: Value, reply: ReplySlot },
}

/// An item an extension put in the status bar.
#[derive(Debug, Clone, PartialEq)]
pub struct StatusItem {
    pub id: String,
    /// Text as written, `$(icon)` markers included.
    pub text: String,
    pub tooltip: String,
    /// The ticket to run when it is clicked.
    pub command: Option<Value>,
    pub right: bool,
    pub priority: f64,
    /// 0 plain, 1 warning, 2 error (its `backgroundColor`).
    pub level: u8,
    pub color: Option<[f32; 4]>,
}

/// An output channel (`window.createOutputChannel`).
#[derive(Debug, Clone, Default)]
pub struct Channel {
    pub name: String,
    pub text: String,
}

/// How one extension is doing in the host.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ExtStatus {
    /// `idle`, `activating`, `active`, `failed`, or `data` (no code).
    pub state: String,
    pub error: Option<String>,
    pub activation_ms: u64,
    pub activated_by: String,
    /// Features it asked for that the host doesn't have.
    pub missing: Vec<String>,
}

/// A command an extension offers in the palette.
#[derive(Debug, Clone, PartialEq)]
pub struct PaletteCommand {
    pub id: String,
    pub category: String,
    pub label: String,
}

/// How a decoration type looks (`window.createTextEditorDecorationType`),
/// reduced to what the editor draws.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DecoStyle {
    pub background: Option<[f32; 4]>,
    pub border: Option<[f32; 4]>,
    pub whole_line: bool,
    /// Text drawn after the range (`after.contentText`), and its colour.
    pub after_text: String,
    pub after_color: Option<[f32; 4]>,
    pub after_background: Option<[f32; 4]>,
}

/// One decorated range of a file, ready to draw. Columns are characters.
#[derive(Debug, Clone, PartialEq)]
pub struct Deco {
    pub key: String,
    pub start: (u32, u32),
    pub end: (u32, u32),
    pub style: DecoStyle,
}

/// A question from an extension the user is answering.
#[derive(Debug)]
pub enum Ask {
    /// A message with buttons; the list shows the buttons.
    Message,
    Pick { many: bool },
    Input,
}

#[derive(Default)]
pub struct HostUi {
    /// Command ids extensions have registered (the host is running them).
    pub commands: Vec<String>,
    pub status: Vec<StatusItem>,
    pub channels: Vec<Channel>,
    /// The channel the Output tab shows, and its scroll (lines from the end).
    pub channel: usize,
    pub output_scroll: usize,
    pub statuses: HashMap<String, ExtStatus>,
    /// JavaScript heap: used and allocated bytes.
    pub memory: (u64, u64),
    deco_types: HashMap<String, DecoStyle>,
    /// uri → decoration key → ranges (LSP positions, as sent).
    decorations: HashMap<String, HashMap<String, Vec<Value>>>,
    /// The question on screen, and where its answer goes.
    ask: Option<(Ask, ReplySlot)>,
    /// What the host was last told about the editor in front.
    last_editors: Option<(String, u64, Vec<(usize, usize)>, u32, u32)>,
    /// Terminal tab titles by the host's terminal ids.
    terminals: HashMap<String, String>,
    /// `setContext` values (for `when` clauses).
    pub contexts: HashMap<String, Value>,
    /// Containers, views, buttons, shortcuts and webviews of extensions.
    pub surface: crate::ext_surface::Surface,
    /// The host stopped answering (`ide2/hostBlocked`): the extension whose
    /// code was running, and since when.
    pub blocked: Option<(String, std::time::Instant)>,
    /// When the host ended on its own lately (restart back-off).
    pub crashes: Vec<std::time::Instant>,
    /// Bumped on every restart: a delayed restart only happens if nothing
    /// restarted the host meanwhile.
    pub restart_generation: u64,
}

impl HostUi {
    /// Forget everything the host said (it stopped or is restarting).
    pub fn reset(&mut self) {
        if let Some((_, reply)) = self.ask.take() {
            reply.send(Value::Null);
        }
        let channels = std::mem::take(&mut self.channels);
        let crashes = std::mem::take(&mut self.crashes);
        let restart_generation = self.restart_generation + 1;
        *self = HostUi { channels, crashes, restart_generation, ..HostUi::default() };
    }

    pub fn asking(&self) -> bool {
        self.ask.is_some()
    }

    /// The Output tab: channel names, the one shown, and its text.
    pub fn output_view(&self) -> (Vec<String>, usize, &str) {
        let names: Vec<String> = self.channels.iter().map(|c| c.name.clone()).collect();
        let idx = self.channel.min(names.len().saturating_sub(1));
        (names, idx, self.channels.get(idx).map(|c| c.text.as_str()).unwrap_or(""))
    }

    fn channel_mut(&mut self, name: &str) -> &mut Channel {
        if let Some(i) = self.channels.iter().position(|c| c.name == name) {
            return &mut self.channels[i];
        }
        self.channels.push(Channel { name: name.to_string(), text: String::new() });
        self.channels.last_mut().expect("just pushed")
    }
}

/// `#rgb`, `#rrggbb`, `#rrggbbaa`, `rgb(…)` / `rgba(…)` as sRGB 0–1.
pub fn parse_css_color(s: &str) -> Option<[f32; 4]> {
    let s = s.trim();
    if let Some(hex) = s.strip_prefix('#') {
        let digit = |c: u8| (c as char).to_digit(16).map(|d| d as f32);
        let b = hex.as_bytes();
        let pair = |i: usize| Some((digit(*b.get(i)?)? * 16.0 + digit(*b.get(i + 1)?)?) / 255.0);
        return match b.len() {
            3 | 4 => {
                let one = |i: usize| digit(b[i]).map(|d| d * 17.0 / 255.0);
                Some([one(0)?, one(1)?, one(2)?, if b.len() == 4 { one(3)? } else { 1.0 }])
            }
            6 => Some([pair(0)?, pair(2)?, pair(4)?, 1.0]),
            8 => Some([pair(0)?, pair(2)?, pair(4)?, pair(6)?]),
            _ => None,
        };
    }
    let lower = s.to_ascii_lowercase();
    let inner = lower.strip_prefix("rgba(").or_else(|| lower.strip_prefix("rgb("))?.strip_suffix(')')?;
    let parts: Vec<f32> = inner.split([',', '/', ' ']).filter(|p| !p.is_empty()).filter_map(|p| p.trim().trim_end_matches('%').parse().ok()).collect();
    match parts.as_slice() {
        [r, g, b] => Some([r / 255.0, g / 255.0, b / 255.0, 1.0]),
        [r, g, b, a] => Some([r / 255.0, g / 255.0, b / 255.0, if *a > 1.0 { a / 100.0 } else { *a }]),
        _ => None,
    }
}

/// A colour from decoration / status bar options: a CSS string, or a theme
/// colour id (`{ "id": "editorError.foreground" }`) resolved against the
/// editor's theme.
pub fn resolve_color(v: Option<&Value>, th: &crate::theme::Theme) -> Option<[f32; 4]> {
    let v = v?;
    if let Some(s) = v.as_str() {
        return parse_css_color(s);
    }
    let id = v.get("id")?.as_str()?;
    let faded = |c: [f32; 4], a: f32| [c[0], c[1], c[2], a];
    let lower = id.to_ascii_lowercase();
    let base = if lower.contains("error") {
        th.error
    } else if lower.contains("warning") {
        th.warning
    } else if lower.contains("info") || lower.contains("hint") {
        th.info
    } else if lower.contains("foreground") || lower == "descriptionforeground" {
        th.fg_muted
    } else {
        th.accent
    };
    // Backgrounds and highlights are washes of the colour, not solid fills.
    Some(if lower.contains("background") || lower.contains("highlight") { faded(base, 0.18) } else { base })
}

fn deco_style(options: &Value, th: &crate::theme::Theme, dark: bool) -> DecoStyle {
    // `dark` / `light` blocks override the base for that kind of theme.
    let variant = options.get(if dark { "dark" } else { "light" });
    let pick = |key: &str| variant.and_then(|v| v.get(key)).or_else(|| options.get(key));
    let after = pick("after");
    DecoStyle {
        background: resolve_color(pick("backgroundColor"), th),
        border: resolve_color(pick("borderColor"), th).or_else(|| {
            // `border: "1px solid #f00"`
            pick("border").and_then(Value::as_str).and_then(|b| b.split_whitespace().find_map(parse_css_color))
        }),
        whole_line: pick("isWholeLine").and_then(Value::as_bool).unwrap_or(false),
        after_text: after.and_then(|a| a.get("contentText")).and_then(Value::as_str).unwrap_or("").to_string(),
        after_color: resolve_color(after.and_then(|a| a.get("color")), th),
        after_background: resolve_color(after.and_then(|a| a.get("backgroundColor")), th),
    }
}

/// `$(icon) text` → the text with icon markers removed (the status bar
/// draws known icons itself; see `status_segments`).
pub fn strip_icons(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(i) = rest.find("$(") {
        out.push_str(&rest[..i]);
        match rest[i..].find(')') {
            Some(j) => rest = &rest[i + j + 1..],
            None => {
                rest = &rest[i..];
                break;
            }
        }
    }
    out.push_str(rest);
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A status bar text as runs: `Ok(text)` or `Err(icon name)` for `$(name)`
/// (`$(sync~spin)` gives `sync`).
pub fn status_segments(text: &str) -> Vec<Result<String, String>> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(i) = rest.find("$(") {
        let Some(j) = rest[i..].find(')') else { break };
        if i > 0 {
            out.push(Ok(rest[..i].to_string()));
        }
        let name = &rest[i + 2..i + j];
        out.push(Err(name.split('~').next().unwrap_or(name).to_string()));
        rest = &rest[i + j + 1..];
    }
    if !rest.is_empty() {
        out.push(Ok(rest.to_string()));
    }
    out
}

/// Extensions that run a language server the editor also has built in.
/// Never two copies of one server: either the extension's client runs and
/// the built-in add-on steps aside (`extension_wins`: installing it is a
/// choice, and its commands, status item and `eslint.*` / `tailwindCSS.*`
/// settings come with it), or the extension is not run at all and the
/// built-in serves its files (Vue: the extension rewrites VS Code's own
/// TypeScript extension at load time, which does not exist here; ide_2's
/// Vue server is the same `@vue/language-server`).
pub struct Equivalent {
    pub ext_id: &'static str,
    /// The built-in server's key in `App::lsps`.
    pub lsp_key: &'static str,
    pub extension_wins: bool,
    /// Shown in the Extensions list when the built-in wins.
    pub note: &'static str,
}

pub const EQUIVALENTS: &[Equivalent] = &[
    Equivalent { ext_id: "dbaeumer.vscode-eslint", lsp_key: "eslint", extension_wins: true, note: "" },
    Equivalent { ext_id: "bradlc.vscode-tailwindcss", lsp_key: "tailwindcss", extension_wins: true, note: "" },
    Equivalent { ext_id: "vue.volar", lsp_key: "vue", extension_wins: false, note: "Not run: ide_2's built-in Vue support does this (same Vue language server; the extension needs VS Code's own TypeScript extension)" },
];

/// The built-in equivalent of extension `id`, if it has one.
pub fn equivalent_of(id: &str) -> Option<&'static Equivalent> {
    EQUIVALENTS.iter().find(|e| e.ext_id.eq_ignore_ascii_case(id))
}


/// Parts of extension setting keys a project may not set, beyond the
/// editor's own list (`settings_layers::PROJECT_DENIED_PARTS`): the Node
/// runtime a language client starts (`eslint.runtime`). Keys are compared
/// in lower case (`eslint.nodePath` names a path).
const EXT_PROJECT_DENIED_PARTS: &[&str] = &["runtime"];

/// Whether a project's settings file may set extension key `key`: none of
/// its parts after the extension's own name (`eslint.nodePath` → `nodepath`)
/// may contain a denied word (a program, a path, arguments, a URL…), so
/// `typescript.preferences.quoteStyle` passes and `rust-analyzer.server.path`
/// does not.
pub fn ext_key_allowed_in_project(key: &str) -> bool {
    let k = key.to_ascii_lowercase();
    let denied = |seg: &str| crate::settings_layers::PROJECT_DENIED_PARTS.iter().chain(EXT_PROJECT_DENIED_PARTS).any(|p| seg.contains(p));
    k.contains('.') && !k.split('.').skip(1).any(denied)
}

/// The extension keys of one settings file (`eslint.run`, `[javascript]`
/// blocks of them): dotted names, which the editor's own settings never
/// use. `project`: only what a project may set.
fn ext_keys_of(obj: &serde_json::Map<String, Value>, project: bool) -> serde_json::Map<String, Value> {
    let mut out = serde_json::Map::new();
    for (k, v) in obj {
        if k.starts_with('[') && k.ends_with(']') {
            if let Some(inner) = v.as_object() {
                let inner = ext_keys_of(inner, project);
                if !inner.is_empty() {
                    out.insert(k.clone(), Value::Object(inner));
                }
            }
        } else if k.contains('.') && (!project || ext_key_allowed_in_project(k)) {
            out.insert(k.clone(), v.clone());
        }
    }
    out
}

fn read_settings_object(path: &std::path::Path) -> serde_json::Map<String, Value> {
    std::fs::read_to_string(path).ok().and_then(|t| crate::settings_layers::parse_object(&t).ok()).unwrap_or_default()
}

/// Set (or with `null`, remove) `key` in the settings file at `path`, in a
/// `[language]` block when given; comments elsewhere in the file are kept.
fn write_setting(path: &std::path::Path, key: &str, value: &Value, language: Option<&str>) -> Result<(), String> {
    use crate::settings_layers as layers;
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let obj = if text.trim().is_empty() { serde_json::Map::new() } else { layers::parse_object(&text).map_err(|e| format!("{} has an error at {e}", path.display()))? };
    let (top_key, top_value) = match language {
        Some(lang) => {
            let block_key = format!("[{lang}]");
            let mut block = obj.get(&block_key).and_then(Value::as_object).cloned().unwrap_or_default();
            if value.is_null() {
                block.remove(key);
            } else {
                block.insert(key.to_string(), value.clone());
            }
            (block_key, Value::Object(block))
        }
        None => (key.to_string(), value.clone()),
    };
    let new = if top_value.is_null() {
        if !obj.contains_key(&top_key) {
            return Ok(());
        }
        let mut o = obj;
        o.remove(&top_key);
        serde_json::to_string_pretty(&Value::Object(o)).map_err(|e| e.to_string())? + "\n"
    } else {
        layers::set_top_level(&text, &top_key, &top_value).map_err(|e| format!("{} has an error at {e}", path.display()))?
    };
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    std::fs::write(path, new).map_err(|e| e.to_string())
}

impl App {
    /// Whether any enabled extension has code to run (and running extension
    /// code is switched on).
    pub(crate) fn host_wanted(&self) -> bool {
        self.user_settings.extension_host && self.ext_registry.installed.iter().any(|e| e.enabled && e.manifest.main.is_some() && !Self::host_skips(&e.manifest.id))
    }

    /// An extension the host does not run: the built-in does its job.
    fn host_skips(id: &str) -> bool {
        equivalent_of(id).is_some_and(|q| !q.extension_wins)
    }

    /// Whether the built-in add-on server `key` steps aside for an enabled
    /// extension that runs the same server (see `EQUIVALENTS`).
    pub(crate) fn host_replaces_builtin(&self, key: &str) -> bool {
        self.user_settings.extension_host
            && EQUIVALENTS.iter().any(|q| q.extension_wins && q.lsp_key == key && self.ext_registry.installed.iter().any(|e| e.enabled && e.manifest.id.eq_ignore_ascii_case(q.ext_id)))
    }

    /// Who applies `eslint_fix_on_save` to the active file: the built-in
    /// ESLint server, or — when the ESLint extension replaced it — the
    /// extension host, if the extension's code actions serve the file's
    /// language (else saving would wait on a host that has nothing to say).
    pub(crate) fn eslint_fix_server(&self) -> Option<&'static str> {
        let servers = self.active_servers();
        if servers.iter().any(|b| b.key() == "eslint") {
            return Some("eslint");
        }
        if !self.host_replaces_builtin("eslint") {
            return None;
        }
        const METHOD: &str = "textDocument/codeAction";
        let host = servers.into_iter().find(|b| b.key() == KEY && b.supports(METHOD))?;
        let lang = ide_lsp_client::registry::document_language_id_for_path(&self.active_file().path);
        host.registered_languages(METHOD).is_none_or(|langs| langs.iter().any(|l| l == "*" || *l == lang)).then_some(KEY)
    }

    /// The extensions the host loads: enabled ones it does not skip.
    fn host_extension_list(&self) -> Vec<Value> {
        self.ext_registry.installed.iter().filter(|e| e.enabled && !Self::host_skips(&e.manifest.id)).map(|e| json!({ "dir": e.dir, "id": e.manifest.id })).collect()
    }

    /// Built-in servers that must stop because an extension now runs the
    /// same one (it was just installed or enabled).
    fn host_retire_replaced_builtins(&mut self) {
        let keys: Vec<&'static str> = self.lsps.keys().copied().filter(|k| *k != KEY && self.host_replaces_builtin(k)).collect();
        for k in keys {
            self.lsps.remove(k);
            self.lsp_progress.remove(k);
            for f in self.files.iter_mut() {
                f.diagnostics.retain(|d| d.server != k);
            }
        }
    }

    /// The Extensions list says why an installed extension is not run.
    fn host_note_skipped(&mut self) {
        for e in self.ext_registry.installed.iter().filter(|e| e.enabled) {
            if let Some(q) = equivalent_of(&e.manifest.id).filter(|q| !q.extension_wins) {
                self.ext.host_notes.insert(e.manifest.id.clone(), q.note.to_string());
            }
        }
    }

    /// Whether the active file is formatted by an extension (its formatter
    /// is preferred over a project's own Prettier run from the command line).
    pub(crate) fn host_formats_active(&self) -> bool {
        self.formatting_server().is_some_and(|b| b.key() == KEY)
    }

    /// What the host is told at start: the extensions to load, where they
    /// keep their data, and the editor settings extensions read.
    pub(crate) fn host_init_options(&self) -> Value {
        let config = crate::settings::config_dir().join("extensions");
        // Per-workspace storage, named after the folder's path.
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for b in self.workspace_root.to_string_lossy().bytes() {
            hash = (hash ^ b as u64).wrapping_mul(0x0000_0100_0000_01b3);
        }
        let extensions = self.host_extension_list();
        json!({
            "extensions": extensions,
            "globalStorage": config.join("storage"),
            "workspaceStorage": config.join("workspace-storage").join(format!("{hash:016x}")),
            "settingsFile": config.join("settings.json"),
            "settings": self.host_settings(),
            "ide2Layers": self.host_ext_layers(),
            // Node servers extensions fork get the built-in servers' memory
            // setting (`lsp_node_compact`: a capped young generation).
            "nodeCompact": self.user_settings.lsp_node_compact,
            "appName": "ide_2",
            "themeKind": if self.theme_is_light() { 1 } else { 2 },
        })
    }

    fn theme_is_light(&self) -> bool {
        let th = crate::theme::Theme::from_name(&self.user_settings.theme);
        // Perceived brightness of the editor background.
        let bg = th.bg_editor;
        0.299 * bg[0] + 0.587 * bg[1] + 0.114 * bg[2] > 0.5
    }

    /// The editor's own settings under the names extensions know them by.
    fn host_settings(&self) -> Value {
        let s = &self.user_settings;
        json!({
            "editor.tabSize": s.tab_width,
            "editor.insertSpaces": true,
            "editor.fontSize": s.font_size,
            "editor.lineHeight": s.line_height,
            "editor.formatOnSave": s.format_on_save,
            "editor.wordWrap": if s.word_wrap == "off" { "off" } else { "on" },
            "files.autoSave": if s.autosave_delay_ms > 0 { "afterDelay" } else { "off" },
            "files.trimTrailingWhitespace": s.trim_trailing_whitespace,
            "files.insertFinalNewline": s.ensure_final_newline,
            "workbench.colorTheme": s.theme,
        })
    }

    /// Extension settings from the editor's own files: the user's
    /// settings.json and the project's .ide2/settings.json (filtered), and
    /// what a project's .vscode/settings.json may not set (the host applies
    /// the same rule to it).
    fn host_ext_layers(&self) -> Value {
        let user = ext_keys_of(&read_settings_object(self.settings_store.user_path()), false);
        let project = self.settings_store.project_path().map(|p| ext_keys_of(&read_settings_object(&p), true)).unwrap_or_default();
        let deny: Vec<&str> = crate::settings_layers::PROJECT_DENIED_PARTS.iter().chain(EXT_PROJECT_DENIED_PARTS).copied().collect();
        json!({ "user": user, "project": project, "denyParts": deny })
    }

    /// The file where the user's extension settings live.
    pub(crate) fn host_settings_file() -> PathBuf {
        crate::settings::config_dir().join("extensions").join("settings.json")
    }

    /// Tell the host which extensions are installed and enabled now, or
    /// start it if the first extension with code just arrived.
    pub(crate) fn host_extensions_changed(&mut self) {
        if let Some(b) = self.lsps.get(KEY) {
            if !self.host_wanted() {
                // Nothing left to run: the process goes away.
                self.lsps.remove(KEY);
                self.host.reset();
                self.host_drop_contributions();
                return;
            }
            let extensions = self.host_extension_list();
            b.notify("ide2/extensionsChanged", json!({ "extensions": extensions }));
        } else if self.host_wanted() {
            self.lsp_unavailable.remove(KEY);
            self.host_start();
        }
        self.host_retire_replaced_builtins();
        self.host_note_skipped();
        self.request_redraw();
    }

    /// Start the host for the files that are open (it starts by itself
    /// when the first file opens; this is for "now").
    pub(crate) fn host_start(&mut self) {
        let paths: Vec<PathBuf> = self.files.iter().filter(|f| !f.untitled && f.is_doc()).map(|f| f.path.clone()).collect();
        if paths.is_empty() {
            // No text file open: start it for the folder alone.
            let root = self.workspace_root.clone();
            self.ensure_lsp_for(&root.join(".ide2-extension-host"));
        }
        for p in paths {
            self.ensure_lsp_for(&p);
        }
    }

    /// The host process ended on its own (a crash, the system's memory
    /// limit): start it again after a pause that grows — 1 s, 5 s, 15 s —
    /// and give up after the fourth time in five minutes.
    pub(crate) fn host_crashed(&mut self) {
        let now = std::time::Instant::now();
        self.host.crashes.retain(|t| now.duration_since(*t) < CRASH_WINDOW);
        self.host.crashes.push(now);
        let n = self.host.crashes.len();
        let Some(&delay) = RESTART_DELAYS_SECS.get(n - 1).filter(|_| self.host_wanted()) else {
            self.toast(ToastKind::Error, format!("The extension host stopped {n} times in five minutes and is not restarted. Run “Extensions: Restart Extension Host” to start it again."));
            return;
        };
        self.toast(ToastKind::Error, format!("The extension host stopped; restarting it in {delay} s…"));
        let (proxy, generation) = (self.proxy.clone(), self.host.restart_generation);
        let _ = std::thread::Builder::new().name("ide2-exthost-restart".into()).spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(delay));
            let _ = proxy.send_event(crate::UserEvent::ExtHost(HostEvent::Notify { method: "ide2/restartDue".into(), params: json!({ "generation": generation }) }));
        });
    }

    /// A toast button of the extension host's was clicked; `false` = not ours.
    pub(crate) fn host_toast_button(&mut self, id: u64) -> bool {
        if id != RESTART_TOAST {
            return false;
        }
        self.host.blocked = None;
        self.run_command(crate::commands::Command::RestartExtensionHost);
        true
    }

    /// What the host showed is gone with it.
    fn host_drop_contributions(&mut self) {
        for f in self.files.iter_mut() {
            f.diagnostics.retain(|d| d.server != KEY);
            f.ext_decos.clear();
        }
        self.project_diags.retain(|_, v| {
            v.1.retain(|d| d.server != KEY);
            !v.1.is_empty()
        });
        self.lsp_progress.remove(KEY);
    }

    /// The host process ended or is being restarted.
    pub(crate) fn host_stopped(&mut self) {
        self.surface_reset();
        self.host.reset();
        self.ext.host_notes.clear();
        self.host_drop_contributions();
    }

    /// Commands for the palette: what enabled extensions contribute. Those
    /// of an extension that hasn't started are listed too — running one
    /// starts it.
    pub(crate) fn host_palette_commands(&self) -> Vec<PaletteCommand> {
        if !self.user_settings.extension_host {
            return Vec::new();
        }
        let mut out = Vec::new();
        for e in self.ext_registry.installed.iter().filter(|e| e.enabled && e.manifest.main.is_some() && !Self::host_skips(&e.manifest.id)) {
            for c in &e.manifest.commands {
                out.push(PaletteCommand { id: c.id.clone(), category: c.category.clone().unwrap_or_else(|| e.manifest.display_name.clone()), label: c.title.clone() });
            }
        }
        out
    }

    /// Run an extension's command.
    pub(crate) fn host_run_command(&mut self, id: &str, arguments: Value) {
        if !self.lsps.contains_key(KEY) {
            if !self.host_wanted() {
                self.toast(ToastKind::Error, "No extension provides that command.");
                return;
            }
            // Not running yet (no file was open): start it, then run.
            self.host_pending_command = Some((id.to_string(), arguments));
            self.host_start();
            return;
        }
        let Some(b) = self.lsps.get(KEY) else { return };
        let proxy = self.proxy.clone();
        let name = id.to_string();
        b.request_raw("workspace/executeCommand", json!({ "command": id, "arguments": arguments }), move |result| {
            if result.is_none() {
                let _ = proxy.send_event(crate::UserEvent::ExtHost(HostEvent::Notify { method: "ide2/commandFailed".into(), params: json!({ "command": name }) }));
            }
        });
    }

    /// The host finished starting: run what was waiting for it.
    pub(crate) fn host_started(&mut self) {
        if let Some((id, args)) = self.host_pending_command.take() {
            self.host_run_command(&id, args);
        }
        self.host.last_editors = None;
        self.host_sync_editors();
        // What the other servers already found.
        let known: Vec<(String, Vec<Value>)> = self.files.iter().filter(|f| f.is_doc()).map(|f| (f.uri.clone(), f.diagnostics.iter().filter(|d| d.server != KEY).map(|d| (*d.raw).clone()).collect())).collect();
        if let Some(b) = self.lsps.get(KEY) {
            for (uri, diagnostics) in known {
                if !diagnostics.is_empty() {
                    b.notify("ide2/diagnostics", json!({ "uri": uri, "diagnostics": diagnostics }));
                }
            }
        }
    }

    /// Tell the host which file is in front and where the caret and the
    /// visible lines are — when any of that changed since last time.
    pub(crate) fn host_sync_editors(&mut self) {
        if !self.lsps.contains_key(KEY) {
            return;
        }
        let f = &self.files[self.active_idx];
        let shown = f.is_doc() && !f.untitled && f.last_lsp_version != u64::MAX;
        let key = if shown {
            let sels: Vec<(usize, usize)> = f.editor.buffer.selections.all().iter().map(|s| (s.anchor, s.head)).collect();
            Some((f.uri.clone(), f.editor.buffer.version(), sels, f.editor.viewport.top_line, f.editor.viewport.height_rows))
        } else {
            None
        };
        if key == self.host.last_editors && (shown || self.host.last_editors.is_none()) {
            return;
        }
        let params = match &key {
            None => json!({ "active": null, "editors": [] }),
            Some((uri, _, sels, top, rows)) => {
                let buf = &f.editor.buffer;
                let pos = |off: usize| {
                    let (l, c) = buf.offset_to_line_col(off);
                    json!({ "line": l, "character": lsp::char_to_utf16_col(&buf.line(l).unwrap_or_default(), c) })
                };
                let selections: Vec<Value> = sels.iter().map(|&(a, h)| json!({ "anchor": pos(a), "active": pos(h) })).collect();
                let last = (*top + (*rows).max(1)).min(buf.line_count().max(1) as u32);
                json!({
                    "active": "0",
                    "editors": [{
                        "id": "0",
                        "uri": uri,
                        "viewColumn": f.group + 1,
                        "selections": selections,
                        "visibleRanges": [{ "start": { "line": top, "character": 0 }, "end": { "line": last, "character": 0 } }],
                        "options": { "tabSize": f.editor.indent.size, "insertSpaces": !f.editor.indent.hard_tabs },
                    }],
                })
            }
        };
        self.host.last_editors = key;
        if let Some(b) = self.lsps.get(KEY) {
            b.notify("ide2/editors", params);
        }
    }

    /// Diagnostics from a language server, passed on so extensions that
    /// read them (`languages.getDiagnostics`) see what the editor shows.
    pub(crate) fn host_forward_diagnostics(&self, uri: &str, server: &str) {
        if server == KEY {
            return;
        }
        let Some(b) = self.lsps.get(KEY) else { return };
        let Some(f) = self.files.iter().find(|f| lsp::same_uri(&f.uri, uri) && f.is_doc()) else { return };
        let diagnostics: Vec<Value> = f.diagnostics.iter().filter(|d| d.server != KEY).map(|d| (*d.raw).clone()).collect();
        b.notify("ide2/diagnostics", json!({ "uri": f.uri, "diagnostics": diagnostics }));
    }

    /// The editor's settings changed: extensions that read them hear it.
    pub(crate) fn host_settings_changed(&self) {
        if let Some(b) = self.lsps.get(KEY) {
            b.notify("workspace/didChangeConfiguration", json!({ "settings": self.host_settings(), "ide2Layers": self.host_ext_layers() }));
        }
    }

    /// A status bar item of an extension was clicked.
    pub(crate) fn host_status_click(&mut self, idx: usize) {
        let Some(cmd) = self.host.status.get(idx).and_then(|s| s.command.clone()) else { return };
        let (Some(id), args) = (cmd.get("command").and_then(Value::as_str).map(str::to_string), cmd.get("arguments").cloned().unwrap_or_else(|| json!([]))) else { return };
        self.host_run_command(&id, args);
    }

    /// Rebuild the drawable decorations of every open copy of `uri`.
    fn host_rebuild_decorations(&mut self, uri: &str) {
        let th = self.renderer.as_ref().map(|r| r.theme).unwrap_or_else(|| crate::theme::Theme::from_name(&self.user_settings.theme));
        let Some(by_key) = self.host.decorations.get(uri) else {
            for f in self.files.iter_mut().filter(|f| lsp::same_uri(&f.uri, uri)) {
                f.ext_decos.clear();
            }
            return;
        };
        for f in self.files.iter_mut().filter(|f| lsp::same_uri(&f.uri, uri) && f.is_doc()) {
            let buf = &f.editor.buffer;
            let col = |line: u64, ch: u64| lsp::utf16_to_char_col(&buf.line(line as usize).unwrap_or_default(), ch as u32);
            let mut out: Vec<Deco> = Vec::new();
            let mut keys: Vec<&String> = by_key.keys().collect();
            keys.sort();
            for key in keys {
                let Some(base) = self.host.deco_types.get(key) else { continue };
                for r in &by_key[key] {
                    let p = |a: &str, b: &str| r["range"][a][b].as_u64().unwrap_or(0);
                    let (sl, el) = (p("start", "line"), p("end", "line"));
                    let mut style = base.clone();
                    // Per-range options (Error Lens puts the message here).
                    if let Some(o) = r.get("options") {
                        let extra = deco_style(o, &th, true);
                        if !extra.after_text.is_empty() {
                            style.after_text = extra.after_text;
                        }
                        style.after_color = extra.after_color.or(style.after_color);
                        style.after_background = extra.after_background.or(style.after_background);
                        style.background = extra.background.or(style.background);
                    }
                    out.push(Deco { key: key.clone(), start: (sl as u32, col(sl, p("start", "character"))), end: (el as u32, col(el, p("end", "character"))), style });
                }
            }
            out.sort_by_key(|d| d.start);
            f.ext_decos = out;
        }
    }

    pub(crate) fn on_host_event(&mut self, ev: HostEvent) {
        match ev {
            HostEvent::Notify { method, params } => self.on_host_notify(&method, params),
            HostEvent::Ask { method, params, reply } => self.on_host_ask(&method, params, reply),
        }
        self.request_redraw();
    }

    fn on_host_notify(&mut self, method: &str, p: Value) {
        if self.surface_notify(method, &p) {
            return;
        }
        let text = |k: &str| p.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        match method {
            "ide2/commands" => {
                self.host.commands = p["commands"].as_array().map(|a| a.iter().filter_map(|c| c.as_str().map(str::to_string)).collect()).unwrap_or_default();
            }
            "ide2/extensions" => {
                self.host.statuses = p["extensions"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|e| {
                        let id = e["id"].as_str()?.to_string();
                        Some((
                            id,
                            ExtStatus {
                                state: e["state"].as_str().unwrap_or("").to_string(),
                                error: e["error"].as_str().map(str::to_string),
                                activation_ms: e["activationMs"].as_u64().unwrap_or(0),
                                activated_by: e["activatedBy"].as_str().unwrap_or("").to_string(),
                                missing: e["missing"].as_array().map(|a| a.iter().filter_map(|m| m.as_str().map(str::to_string)).collect()).unwrap_or_default(),
                            },
                        ))
                    })
                    .collect();
                self.host.memory = (p["memory"]["used"].as_f64().unwrap_or(0.0) as u64, p["memory"]["allocated"].as_f64().unwrap_or(0.0) as u64);
                // The Extensions list says how each one is doing.
                self.ext.host_notes = self
                    .host
                    .statuses
                    .iter()
                    .filter_map(|(id, s)| {
                        let note = match s.state.as_str() {
                            "active" if s.missing.is_empty() => "Running".to_string(),
                            "active" => format!("Running, without: {}", s.missing.join(", ")),
                            "activating" => "Starting…".to_string(),
                            "failed" => format!("Could not start: {}", s.error.as_deref().and_then(|e| e.lines().next()).unwrap_or("unknown error")),
                            "idle" => "Starts when needed".to_string(),
                            _ => return None,
                        };
                        Some((id.clone(), note))
                    })
                    .collect();
                self.host_note_skipped();
                if self.sidebar_view == crate::SidebarView::Extensions {
                    self.ext_refresh_list();
                }
                // An extension that failed to start says so once.
                let failed: Vec<(String, String)> = self.host.statuses.iter().filter(|(_, s)| s.state == "failed").map(|(id, s)| (id.clone(), s.error.clone().unwrap_or_default())).collect();
                for (id, error) in failed {
                    if self.host_reported.insert(id.clone()) {
                        let name = self.ext_registry.get(&id).map(|e| e.manifest.display_name.clone()).unwrap_or(id);
                        let first = error.lines().next().unwrap_or("").to_string();
                        self.toast(ToastKind::Error, format!("{name} could not start: {first}"));
                    }
                }
            }
            "ide2/statusBar" => {
                let id = text("id");
                self.host.status.retain(|s| s.id != id);
                if p["disposed"].as_bool() != Some(true) && p["visible"].as_bool() == Some(true) {
                    let th = self.renderer.as_ref().map(|r| r.theme).unwrap_or_else(|| crate::theme::Theme::from_name(&self.user_settings.theme));
                    let bg = p["backgroundColor"]["id"].as_str().unwrap_or("");
                    self.host.status.push(StatusItem {
                        id,
                        text: text("text"),
                        tooltip: text("tooltip"),
                        command: p.get("command").filter(|c| c.is_object()).cloned(),
                        right: p["alignment"].as_str() == Some("right"),
                        priority: p["priority"].as_f64().unwrap_or(0.0),
                        level: if bg.contains("error") { 2 } else if bg.contains("warning") { 1 } else { 0 },
                        color: resolve_color(p.get("color"), &th),
                    });
                    // Higher priority sits further left, as in VS Code.
                    self.host.status.sort_by(|a, b| b.priority.partial_cmp(&a.priority).unwrap_or(std::cmp::Ordering::Equal));
                }
            }
            "ide2/output" => {
                let name = text("channel");
                match p["op"].as_str().unwrap_or("") {
                    "create" => {
                        self.host.channel_mut(&name);
                    }
                    "append" => {
                        let c = self.host.channel_mut(&name);
                        c.text.push_str(p["text"].as_str().unwrap_or(""));
                        if c.text.len() > CHANNEL_CAP {
                            // Drop the oldest lines, on a line boundary.
                            let mut cut = c.text.len() - CHANNEL_CAP * 3 / 4;
                            while !c.text.is_char_boundary(cut) {
                                cut += 1;
                            }
                            let cut = c.text[cut..].find('\n').map(|i| cut + i + 1).unwrap_or(cut);
                            c.text.drain(..cut);
                        }
                    }
                    "clear" => self.host.channel_mut(&name).text.clear(),
                    "show" => {
                        self.host.channel_mut(&name);
                        self.host.channel = self.host.channels.iter().position(|c| c.name == name).unwrap_or(0);
                        self.host.output_scroll = 0;
                        self.terminal_visible = true;
                        self.bottom_tab = BottomTab::Output;
                    }
                    "dispose" => {
                        // Kept while it has text: the reason an extension
                        // stopped is usually its last lines.
                        if self.host.channels.iter().any(|c| c.name == name && c.text.is_empty()) {
                            self.host.channels.retain(|c| c.name != name);
                            self.host.channel = self.host.channel.min(self.host.channels.len().saturating_sub(1));
                        }
                    }
                    _ => {}
                }
            }
            "ide2/decorationType" => {
                let key = text("key");
                if p["disposed"].as_bool() == Some(true) {
                    self.host.deco_types.remove(&key);
                    let uris: Vec<String> = self.host.decorations.iter_mut().filter_map(|(uri, m)| m.remove(&key).map(|_| uri.clone())).collect();
                    for uri in uris {
                        self.host_rebuild_decorations(&uri);
                    }
                } else {
                    let th = self.renderer.as_ref().map(|r| r.theme).unwrap_or_else(|| crate::theme::Theme::from_name(&self.user_settings.theme));
                    let dark = !self.theme_is_light();
                    self.host.deco_types.insert(key, deco_style(&p["options"], &th, dark));
                }
            }
            "ide2/decorations" => {
                let uri = lsp::normalize_uri(&text("uri"));
                let ranges = p["ranges"].as_array().cloned().unwrap_or_default();
                let by_key = self.host.decorations.entry(uri.clone()).or_default();
                if ranges.is_empty() {
                    by_key.remove(&text("key"));
                } else {
                    by_key.insert(text("key"), ranges);
                }
                if by_key.is_empty() {
                    self.host.decorations.remove(&uri);
                }
                self.host_rebuild_decorations(&uri);
            }
            "ide2/message" => {
                let kind = match p["type"].as_u64() {
                    Some(1) => ToastKind::Error,
                    _ => ToastKind::Info,
                };
                let source = text("source");
                let msg = text("message");
                self.toast(kind, if source.is_empty() { msg } else { format!("{source}: {msg}") });
            }
            "ide2/setContext" => {
                self.host.contexts.insert(text("key"), p["value"].clone());
            }
            "ide2/setSelections" => {
                let uri = text("uri");
                if lsp::same_uri(&self.files[self.active_idx].uri, &uri) {
                    let f = &mut self.files[self.active_idx];
                    let buf = &f.editor.buffer;
                    let off = |v: &Value| {
                        let line = v["line"].as_u64().unwrap_or(0) as usize;
                        let line = line.min(buf.line_count().saturating_sub(1));
                        let col = lsp::utf16_to_char_col(&buf.line(line).unwrap_or_default(), v["character"].as_u64().unwrap_or(0) as u32);
                        buf.line_col_to_offset(line, col as usize).unwrap_or(0)
                    };
                    let sels: Vec<ide_buffer::selection::Selection> = p["selections"].as_array().into_iter().flatten().map(|s| ide_buffer::selection::Selection { anchor: off(&s["anchor"]), head: off(&s["active"]) }).collect();
                    if !sels.is_empty() {
                        f.editor.set_selections(sels);
                        f.editor.reveal_cursor();
                    }
                }
            }
            "ide2/reveal" => {
                let uri = text("uri");
                if lsp::same_uri(&self.files[self.active_idx].uri, &uri) {
                    let line = p["range"]["start"]["line"].as_u64().unwrap_or(0) as u32;
                    let f = &mut self.files[self.active_idx];
                    let rows = f.editor.viewport.height_rows.max(1);
                    let top = f.editor.viewport.top_line;
                    if line < top || line >= top + rows {
                        f.editor.viewport.top_line = line.saturating_sub(rows / 2);
                    }
                }
            }
            "ide2/terminal" => {
                let id = text("id");
                match p["op"].as_str().unwrap_or("") {
                    "create" => {
                        self.host.terminals.insert(id, text("name"));
                    }
                    "sendText" => {
                        let name = self.host.terminals.get(&id).cloned().unwrap_or_else(|| "Extension".to_string());
                        let line = text("text");
                        self.run_in_terminal(&name, line.trim_end_matches('\n'));
                    }
                    "show" => {
                        self.terminal_visible = true;
                        self.bottom_tab = BottomTab::Terminal;
                    }
                    "dispose" => {
                        self.host.terminals.remove(&id);
                    }
                    _ => {}
                }
            }
            "ide2/commandFailed" => {
                tracing::warn!("extension command {} failed (see the Extension Host output)", text("command"));
            }
            "ide2/hostBlocked" => {
                // Extension code has kept the host busy for seconds: say
                // whose, and offer a restart (the host stops a turn by
                // itself after 20 s; an extension stuck in a loop of
                // shorter ones does not end).
                let id = text("extension");
                let name = self.ext_registry.get(&id).map(|e| e.manifest.display_name.clone()).unwrap_or_else(|| id.clone());
                let secs = p["seconds"].as_u64().unwrap_or(0);
                let msg = if name.is_empty() {
                    format!("The extension host is not responding ({secs} s).")
                } else {
                    format!("The extension host is not responding: {name} has been running for {secs} s.")
                };
                eprintln!("TOAST error: {msg} [Restart]");
                self.toasts.retain(|t| t.button.map(|b| b.1) != Some(RESTART_TOAST));
                self.toasts.push(crate::Toast { text: msg, kind: ToastKind::Error, until: std::time::Instant::now() + std::time::Duration::from_secs(120), button: Some(("Restart", RESTART_TOAST)) });
                self.host.blocked = Some((id, std::time::Instant::now()));
            }
            "ide2/hostResponsive" => {
                self.toasts.retain(|t| t.button.map(|b| b.1) != Some(RESTART_TOAST));
                if let Some((id, _)) = self.host.blocked.take() {
                    let name = self.ext_registry.get(&id).map(|e| e.manifest.display_name.clone()).unwrap_or(id);
                    self.toast(ToastKind::Info, if name.is_empty() { "The extension host is responding again.".to_string() } else { format!("The extension host is responding again ({name} finished).") });
                }
            }
            "ide2/restartDue" => {
                // A delayed restart after the host ended on its own.
                if p["generation"].as_u64() == Some(self.host.restart_generation) && !self.lsps.contains_key(KEY) && self.host_wanted() {
                    self.run_command(crate::commands::Command::RestartExtensionHost);
                }
            }
            "ide2/quickPickHide" => {
                if self.host.asking() && self.palette.as_ref().is_some_and(|pl| pl.pick == Some(PickKind::HostAsk)) {
                    self.palette = None;
                }
                self.host_cancel_ask();
            }
            _ => {}
        }
    }

    fn on_host_ask(&mut self, method: &str, p: Value, reply: ReplySlot) {
        let text = |k: &str| p.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        match method {
            "ide2/showMessage" => {
                let items: Vec<String> = p["items"].as_array().map(|a| a.iter().filter_map(|i| i.as_str().map(str::to_string)).collect()).unwrap_or_default();
                let source = text("source");
                let message = if source.is_empty() { text("message") } else { format!("{source}: {}", text("message")) };
                if items.is_empty() {
                    // A modal message with no choices: shown, then answered.
                    self.toast(if p["type"].as_u64() == Some(1) { ToastKind::Error } else { ToastKind::Info }, message);
                    reply.send(Value::Null);
                    return;
                }
                self.host_cancel_ask();
                self.host.ask = Some((Ask::Message, reply));
                self.open_pick(PickKind::HostAsk, &message, items, Vec::new(), None);
            }
            "ide2/quickPick" => {
                let rows = p["items"].as_array().cloned().unwrap_or_default();
                let items: Vec<String> = rows.iter().map(|i| i["label"].as_str().unwrap_or("").to_string()).collect();
                let details: Vec<String> = rows
                    .iter()
                    .map(|i| {
                        let (d, e) = (i["description"].as_str().unwrap_or(""), i["detail"].as_str().unwrap_or(""));
                        if d.is_empty() || e.is_empty() { format!("{d}{e}") } else { format!("{d} — {e}") }
                    })
                    .collect();
                let placeholder = [text("title"), text("placeHolder")].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" — ");
                self.host_cancel_ask();
                self.host.ask = Some((Ask::Pick { many: p["canPickMany"].as_bool().unwrap_or(false) }, reply));
                self.open_pick(PickKind::HostAsk, if placeholder.is_empty() { "Select an item" } else { &placeholder }, items, details, None);
            }
            "ide2/inputBox" => {
                let prompt = [text("validationMessage"), text("title"), text("prompt"), text("placeHolder")].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" — ");
                self.host_cancel_ask();
                self.host.ask = Some((Ask::Input, reply));
                self.open_pick(PickKind::HostAsk, if prompt.is_empty() { "Type a value and press Enter" } else { &prompt }, Vec::new(), Vec::new(), None);
                if let Some(pl) = self.palette.as_mut() {
                    pl.query = text("value");
                    pl.field.select_all(&pl.query);
                }
            }
            "ide2/executeCommand" => {
                let id = text("command");
                let args = p["arguments"].as_array().cloned().unwrap_or_default();
                let known = self.host_builtin_command(&id, &args);
                reply.send(match known {
                    Some(value) => json!({ "ok": true, "value": value }),
                    None => json!({ "ok": false }),
                });
            }
            "ide2/showDocument" => {
                let opened = lsp::file_uri_to_path(&text("uri")).filter(|path| path.is_file());
                match opened {
                    Some(path) => {
                        self.record_nav();
                        self.open_file(path);
                        if let Some(start) = p["selection"].get("start") {
                            let line = start["line"].as_u64().unwrap_or(0) as u32;
                            let text_line = self.active_file().editor.buffer.line(line as usize).unwrap_or_default();
                            let col = lsp::utf16_to_char_col(&text_line, start["character"].as_u64().unwrap_or(0) as u32);
                            self.goto_line_col(line, col);
                        }
                        self.host_sync_editors();
                        reply.send(json!(true));
                    }
                    None => reply.send(json!(false)),
                }
            }
            "ide2/save" => {
                let uri = text("uri");
                let ok = match self.files.iter().position(|f| lsp::same_uri(&f.uri, &uri) && f.is_doc()) {
                    Some(idx) if idx == self.active_idx => {
                        self.write_active_file();
                        true
                    }
                    _ => false,
                };
                reply.send(json!(ok));
            }
            "ide2/openExternal" => {
                let uri = text("uri");
                let ok = (uri.starts_with("http://") || uri.starts_with("https://") || uri.starts_with("mailto:")) && (crate::external_suppressed(format!("open {uri}")) || std::process::Command::new("open").arg(&uri).spawn().is_ok());
                reply.send(json!(ok));
            }
            "ide2/clipboardRead" => {
                let got = crate::clip::Clipboard::new().and_then(|mut c| c.get_text()).unwrap_or_default();
                reply.send(json!(got));
            }
            "ide2/clipboardWrite" => {
                let ok = crate::clip::Clipboard::new().and_then(|mut c| c.set_text(text("text"))).is_ok();
                reply.send(json!(ok));
            }
            "ide2/updateSetting" => {
                // `configuration.update` from an extension: into the user's
                // settings.json, or the project's .ide2/settings.json when
                // a project may hold that key.
                let key = text("key");
                let language = p["language"].as_str().map(str::to_string);
                let path = if p["target"].as_str() == Some("project") {
                    if !ext_key_allowed_in_project(&key) {
                        reply.send(json!({ "ok": false, "reason": "a project may not set this" }));
                        return;
                    }
                    self.settings_store.project_path()
                } else {
                    Some(self.settings_store.user_path().to_path_buf())
                };
                let Some(path) = path.filter(|_| !key.is_empty()) else {
                    reply.send(json!({ "ok": false }));
                    return;
                };
                match write_setting(&path, &key, &p["value"], language.as_deref()) {
                    Ok(()) => {
                        if path == self.settings_store.user_path() {
                            self.settings_user_file_changed();
                        } else {
                            self.settings_paths_changed(&[path.clone()]);
                        }
                        reply.send(json!({ "ok": true }));
                    }
                    Err(e) => {
                        tracing::warn!("extension setting {key}: {e}");
                        reply.send(json!({ "ok": false, "reason": e }));
                    }
                }
            }
            "ide2/secret" => {
                // `context.secrets`: the editor's store (the Keychain; a
                // file in test runs — `secrets::use_file_store`).
                let name = format!("ext.{}.{}", text("extension"), text("key"));
                let store = crate::secrets::store();
                match p["op"].as_str().unwrap_or("") {
                    "get" => reply.send(json!({ "ok": true, "value": store.get(&name) })),
                    "store" => reply.send(json!({ "ok": store.set(&name, &text("value")).is_ok() })),
                    "delete" => {
                        store.delete(&name);
                        reply.send(json!({ "ok": true }));
                    }
                    // Names are not listed by the store: the host keeps none.
                    _ => reply.send(json!({ "ok": true, "keys": [] })),
                }
            }
            // Not offered yet: the host falls back (plain insert, no dialog).
            _ => reply.send(Value::Null),
        }
    }

    /// VS Code command ids extensions run that this editor has its own
    /// command for. `None` = not one of them.
    fn host_builtin_command(&mut self, id: &str, _args: &[Value]) -> Option<Value> {
        use crate::commands::Command as C;
        let cmd = match id {
            "workbench.action.files.save" => C::Save,
            "workbench.action.files.saveAll" => C::SaveAll,
            "editor.action.formatDocument" => C::FormatDocument,
            "workbench.action.showCommands" => C::CommandPalette,
            "workbench.action.quickOpen" => C::FileFinder,
            "workbench.action.closeActiveEditor" => C::CloseTab,
            "workbench.action.toggleSidebarVisibility" => C::ToggleSidebar,
            "workbench.action.terminal.toggleTerminal" => C::ToggleTerminal,
            "editor.action.triggerSuggest" => C::TriggerCompletion,
            "editor.action.rename" => C::RenameSymbol,
            "editor.action.quickFix" => C::CodeActions,
            "editor.action.commentLine" => C::ToggleLineComment,
            "undo" => C::Undo,
            "redo" => C::Redo,
            "workbench.action.openSettings" | "workbench.action.openSettings2" => C::OpenSettings,
            "workbench.extensions.action.showInstalledExtensions" | "workbench.view.extensions" => C::ShowExtensions,
            "workbench.action.reloadWindow" => C::RestartLanguageServer,
            "workbench.action.output.toggleOutput" | "workbench.panel.output.focus" => {
                self.terminal_visible = true;
                self.bottom_tab = BottomTab::Output;
                return Some(Value::Null);
            }
            _ => return None,
        };
        self.run_command(cmd);
        Some(Value::Null)
    }

    /// The pick list an extension asked for was answered.
    pub(crate) fn host_pick_accept(&mut self, idx: usize) {
        let Some((ask, reply)) = self.host.ask.take() else { return };
        match ask {
            Ask::Message => reply.send(json!({ "index": idx })),
            Ask::Pick { .. } => reply.send(json!({ "picked": [idx] })),
            Ask::Input => reply.send(Value::Null),
        }
    }

    /// Enter in an input box an extension asked for.
    pub(crate) fn host_input_accept(&mut self, value: &str) {
        if let Some((_, reply)) = self.host.ask.take() {
            reply.send(json!({ "value": value }));
        }
    }

    /// Whether the open question is an input box (Enter returns the text).
    pub(crate) fn host_asking_input(&self) -> bool {
        matches!(self.host.ask, Some((Ask::Input, _)))
    }

    /// The question went away unanswered (Esc, a click elsewhere).
    pub(crate) fn host_cancel_ask(&mut self) {
        if let Some((_, reply)) = self.host.ask.take() {
            reply.send(Value::Null);
        }
    }

    /// Called every frame: a question whose list is no longer on screen
    /// was dismissed.
    pub(crate) fn host_tick(&mut self) {
        if self.host.asking() && !self.palette.as_ref().is_some_and(|p| p.pick == Some(PickKind::HostAsk)) {
            self.host_cancel_ask();
        }
        // Extensions that start with the editor (and the views they add)
        // do not wait for a file to be opened.
        if !self.host_boot_tried && self.window.is_some() {
            self.host_boot_tried = true;
            self.host_note_skipped();
            if self.host_wanted() && !self.lsps.contains_key(KEY) {
                self.host_start();
            }
        }
        self.host_sync_editors();
        self.surface_tick();
    }


    /// One line per extension for the status dump (tests) and the detail
    /// sheet: `publisher.name active 12ms`.
    pub(crate) fn host_state_lines(&self) -> Vec<String> {
        let mut out = Vec::new();
        out.push(format!(
            "STATE host running={} wanted={} heap={}KB commands={} status={} channels={} blocked={:?} crashes={}",
            self.lsps.contains_key(KEY),
            self.host_wanted(),
            self.host.memory.0 / 1024,
            self.host.commands.len(),
            self.host.status.len(),
            self.host.channels.len(),
            self.host.blocked.as_ref().map(|b| b.0.as_str()),
            self.host.crashes.len()
        ));
        let mut ids: Vec<&String> = self.host.statuses.keys().collect();
        ids.sort();
        for id in ids {
            let s = &self.host.statuses[id];
            out.push(format!("STATE host-ext {id} {} {}ms by={} missing={:?} error={:?}", s.state, s.activation_ms, s.activated_by, s.missing, s.error.as_deref().map(|e| e.lines().next().unwrap_or(""))));
        }
        for s in &self.host.status {
            out.push(format!("STATE host-status {:?} right={} command={}", s.text, s.right, s.command.is_some()));
        }
        for c in &self.host.channels {
            out.push(format!("STATE host-channel {:?} {} bytes last={:?}", c.name, c.text.len(), c.text.lines().last().unwrap_or("")));
        }
        for f in self.files.iter().filter(|f| !f.ext_decos.is_empty()) {
            out.push(format!("STATE host-decos {} {}", f.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(), f.ext_decos.iter().map(|d| format!("{}:{}-{}:{}{}", d.start.0, d.start.1, d.end.0, d.end.1, if d.style.after_text.is_empty() { String::new() } else { format!(" after={:?}", d.style.after_text) })).collect::<Vec<_>>().join(" | ")));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn built_in_equivalents_decide_who_runs_the_server() {
        // Installing the ESLint / Tailwind extension replaces the add-on;
        // Vue.volar (any case) is not run, the built-in Vue server is.
        assert!(equivalent_of("dbaeumer.vscode-eslint").is_some_and(|q| q.extension_wins && q.lsp_key == "eslint"));
        assert!(equivalent_of("bradlc.vscode-tailwindcss").is_some_and(|q| q.extension_wins && q.lsp_key == "tailwindcss"));
        assert!(equivalent_of("Vue.volar").is_some_and(|q| !q.extension_wins && q.lsp_key == "vue"));
        assert!(equivalent_of("esbenp.prettier-vscode").is_none());
        assert!(App::host_skips("vue.volar") && !App::host_skips("dbaeumer.vscode-eslint"));
    }

    #[test]
    fn project_extension_settings_cannot_name_programs() {
        for ok in ["eslint.run", "typescript.preferences.quoteStyle", "prettier.semi", "tailwindCSS.includeLanguages", "cSpell.words", "eslint.validate"] {
            assert!(ext_key_allowed_in_project(ok), "{ok}");
        }
        for bad in ["eslint.nodePath", "eslint.runtime", "eslint.execArgv", "prettier.prettierPath", "rust-analyzer.server.path", "python.defaultInterpreterPath", "terminal.integrated.shell.osx", "http.proxy", "noDots"] {
            assert!(!ext_key_allowed_in_project(bad), "{bad}");
        }
    }

    #[test]
    fn extension_keys_are_picked_from_a_settings_file() {
        let obj = serde_json::json!({ "tab_width": 2, "eslint.run": "onSave", "eslint.nodePath": "/x", "[javascript]": { "prettier.semi": false, "tab_width": 4 } });
        let user = ext_keys_of(obj.as_object().unwrap(), false);
        assert_eq!(serde_json::Value::Object(user), serde_json::json!({ "eslint.run": "onSave", "eslint.nodePath": "/x", "[javascript]": { "prettier.semi": false } }));
        let project = ext_keys_of(obj.as_object().unwrap(), true);
        assert_eq!(serde_json::Value::Object(project), serde_json::json!({ "eslint.run": "onSave", "[javascript]": { "prettier.semi": false } }));
    }

    #[test]
    fn settings_are_written_with_comments_kept() {
        let dir = std::env::temp_dir().join(format!("ide2-ext-setting-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let f = dir.join(".ide2").join("settings.json");
        write_setting(&f, "eslint.run", &serde_json::json!("onSave"), None).unwrap();
        std::fs::write(&f, "{\n  // mine\n  \"eslint.run\": \"onSave\"\n}\n").unwrap();
        write_setting(&f, "prettier.semi", &serde_json::json!(false), Some("javascript")).unwrap();
        let text = std::fs::read_to_string(&f).unwrap();
        assert!(text.contains("// mine") && text.contains("\"[javascript]\""), "{text}");
        write_setting(&f, "eslint.run", &serde_json::Value::Null, None).unwrap();
        let obj = crate::settings_layers::parse_object(&std::fs::read_to_string(&f).unwrap()).unwrap();
        assert!(!obj.contains_key("eslint.run") && obj["[javascript]"]["prettier.semi"] == serde_json::json!(false));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn css_colours_parse() {
        assert_eq!(parse_css_color("#ff8800"), Some([1.0, 136.0 / 255.0, 0.0, 1.0]));
        assert_eq!(parse_css_color("#f80"), Some([1.0, 136.0 / 255.0, 0.0, 1.0]));
        assert_eq!(parse_css_color("#00000080").map(|c| (c[3] * 255.0).round() as u8), Some(128));
        assert_eq!(parse_css_color("rgba(255, 0, 0, 0.5)"), Some([1.0, 0.0, 0.0, 0.5]));
        assert_eq!(parse_css_color("rgb(0 128 255)").map(|c| c[2]), Some(1.0));
        assert_eq!(parse_css_color("tomato"), None);
    }

    #[test]
    fn status_text_splits_into_icons_and_text() {
        assert_eq!(status_segments("$(check) Prettier"), vec![Err("check".to_string()), Ok(" Prettier".to_string())]);
        assert_eq!(status_segments("$(sync~spin) Working… $(x)"), vec![Err("sync".to_string()), Ok(" Working… ".to_string()), Err("x".to_string())]);
        assert_eq!(status_segments("plain"), vec![Ok("plain".to_string())]);
        assert_eq!(strip_icons("$(check)  Prettier $(x)"), "Prettier");
    }

    #[test]
    fn decoration_styles_take_the_theme_variant() {
        let th = crate::theme::Theme::from_name("midnight");
        let o = json!({ "backgroundColor": "#ff000040", "isWholeLine": true, "after": { "contentText": " note", "color": { "id": "editorError.foreground" } }, "light": { "backgroundColor": "#00ff00" } });
        let dark = deco_style(&o, &th, true);
        assert_eq!(dark.background.map(|c| c[0]), Some(1.0));
        assert!(dark.whole_line);
        assert_eq!(dark.after_text, " note");
        assert_eq!(dark.after_color, Some(th.error));
        let light = deco_style(&o, &th, false);
        assert_eq!(light.background.map(|c| c[1]), Some(1.0));
    }
}
