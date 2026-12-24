//! LSP integration: bridges the sync winit event loop and the async
//! `ide_lsp_client::LspClient`.
//!
//! Owns a tokio runtime and a single LspClient. Public surface takes a URI
//! per request so the bridge can serve multiple files (Phase 5+).
//! Diagnostics flow back to the main thread as `UserEvent` via an
//! `EventLoopProxy`; App-side code routes them to the right open file by
//! comparing the `file_uri` field.

use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result};
use ide_lsp_client::client::NotificationHandler;
use ide_lsp_client::{LspClient, LspRegistry};
use serde_json::Value;
use winit::event_loop::EventLoopProxy;

use crate::UserEvent;

#[derive(Debug, Clone)]
pub struct Diagnostic {
    pub start_line: u32,
    pub start_col: u32,
    pub end_line: u32,
    pub end_col: u32,
    /// LSP severity: 1=Error, 2=Warning, 3=Info, 4=Hint.
    pub severity: u32,
    pub message: String,
    /// Registry key of the server that reported it (several servers can
    /// report on one file: TypeScript and ESLint).
    pub server: &'static str,
    /// Who produced it and the rule/error code (`eslint`, `no-unused-vars`;
    /// `ts`, `2304`).
    pub source: Option<String>,
    pub code: Option<String>,
    /// Tagged "unnecessary" (unused code): drawn faded.
    pub unnecessary: bool,
    /// The diagnostic as the server sent it: code actions need it back
    /// verbatim (ESLint and TypeScript match fixes on `code` and `data`).
    /// Shared: a publication is kept per open view and for the Problems
    /// panel, and cloning thousands of JSON trees took milliseconds.
    pub raw: std::sync::Arc<Value>,
}

/// Text the server wants shown inline but which isn't in the file: an
/// inferred type after a binding, a parameter name before an argument.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlayHint {
    pub line: u32,
    /// The hint sits just before the character at this column.
    pub col: u32,
    /// Label, including any padding space the server asked for.
    pub text: String,
    /// A colour swatch (`textDocument/documentColor`) instead of text: the
    /// colour, sRGB 0–255 with alpha. `text` is then blank space that
    /// reserves its cells.
    pub color: Option<[u8; 4]>,
}

/// Cells a colour swatch takes in the line (the swatch and a gap).
pub const SWATCH_TEXT: &str = "  ";

/// One LSP `TextEdit`, in line/character coordinates.
#[derive(Debug, Clone)]
pub struct TextEdit {
    pub start_line: u32,
    pub start_col: u32,
    pub end_line: u32,
    pub end_col: u32,
    pub new_text: String,
}

/// A symbol from `textDocument/documentSymbol`, flattened to a list with the
/// nesting level preserved so the outline can still be indented.
#[derive(Debug, Clone)]
pub struct SymbolInfo {
    pub name: String,
    pub detail: Option<String>,
    /// LSP `SymbolKind` (1=File, 5=Class, 6=Method, 12=Function, ...).
    pub kind: u32,
    pub line: u32,
    pub col: u32,
    pub depth: u32,
}

/// A location in some document (from references / definition results).
#[derive(Debug, Clone)]
pub struct Location {
    pub uri: String,
    pub line: u32,
    pub col: u32,
}

/// Edits grouped by document, from a `WorkspaceEdit`.
pub type WorkspaceEdits = Vec<(String, Vec<TextEdit>)>;

/// One entry from `textDocument/codeAction`. Either carries a workspace edit
/// we can apply, or only a command we can't (shown but disabled).
#[derive(Debug, Clone)]
pub struct CodeAction {
    pub title: String,
    pub kind: Option<String>,
    pub is_preferred: bool,
    pub edits: WorkspaceEdits,
    /// Server that offered it (commands and resolves go back there).
    pub server: &'static str,
    /// A command to run on the server after the edit (or instead of one).
    pub command: Option<(String, Value)>,
    /// The action as sent, for `codeAction/resolve` when it came without
    /// its edit.
    pub raw: Value,
    /// Why it can't be applied, when the server says so.
    pub disabled: Option<String>,
}

/// Signature help reduced to what the popup shows.
#[derive(Debug, Clone)]
pub struct SignatureInfo {
    pub label: String,
    /// Byte range within `label` of the active parameter, if known.
    pub active_param: Option<(usize, usize)>,
    pub doc: Option<String>,
}

#[derive(Debug, Clone)]
pub struct CompletionItem {
    pub label: String,
    /// Text to insert, with snippet syntax already expanded.
    pub insert_text: String,
    /// Where the caret goes inside `insert_text` — `(chars from its start,
    /// chars to select there)` — when the server marked a spot (a snippet's
    /// first placeholder). `None`: after the text.
    pub caret: Option<(usize, usize)>,
    /// The snippet's remaining tab stops, in the order Tab visits them:
    /// `(chars from the start of insert_text, chars selected there)`.
    pub stops: Vec<(usize, usize)>,
    /// What the typed prefix is matched against.
    pub filter_text: String,
    /// The server's ranking key.
    pub sort_text: String,
    pub detail: Option<String>,
    pub kind: u32,
    /// Start `(line, col)` of the text the server wants replaced (the word
    /// being completed). The end is wherever the caret is when accepted.
    pub replace_start: Option<(u32, u32)>,
    /// Edits elsewhere in the file that come with the item (auto-imports).
    pub additional_edits: Vec<TextEdit>,
    /// Registry key of the server it came from.
    pub server: &'static str,
    /// The item as sent, when the server can `completionItem/resolve` it
    /// (TypeScript only sends auto-import edits and docs on resolve).
    pub raw: Option<Value>,
    /// Documentation (Markdown or plain), once known.
    pub documentation: Option<String>,
    /// A command the server wants run after the item is inserted.
    pub command: Option<(String, Value)>,
}

/// Expand LSP snippet syntax to plain text: `$1`, `${1:default}`,
/// `${1|a,b|}`, `$0` and backslash escapes. Returns the text and where the
/// first tab stop is — `(char offset, chars of placeholder text)` — so the
/// caller can put the caret there with the placeholder selected.
/// `[text](url)` → `text`: server messages are Markdown, toasts are plain.
fn strip_md_links(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(open) = rest.find('[') {
        let after = &rest[open + 1..];
        let link = after.find("](").and_then(|close| after[close + 2..].find(')').map(|end| (close, close + 2 + end)));
        match link {
            Some((close, end)) => {
                out.push_str(&rest[..open]);
                out.push_str(&after[..close]);
                rest = &after[end + 1..];
            }
            None => {
                out.push_str(&rest[..=open]);
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod md_tests {
    #[test]
    fn strips_links() {
        assert_eq!(super::strip_md_links("add to [`linkedProjects`](https://x.y/a) now"), "add to `linkedProjects` now");
        assert_eq!(super::strip_md_links("a [b] c"), "a [b] c");
    }
}

pub fn expand_snippet(src: &str) -> (String, Option<(usize, usize)>) {
    let (text, caret, _) = expand_snippet_stops(src);
    (text, caret)
}

/// `expand_snippet`, plus the tab stops after the first in the order Tab
/// should visit them (`$2`, `$3`, …, then `$0`). A number that appears
/// several times stops at its first occurrence.
pub fn expand_snippet_stops(src: &str) -> (String, Option<(usize, usize)>, Vec<(usize, usize)>) {
    let chars: Vec<char> = src.chars().collect();
    let mut out = String::new();
    let mut out_len = 0usize;
    // (tab stop number, offset, placeholder length)
    let mut stops: Vec<(u32, usize, usize)> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '\\' && i + 1 < chars.len() {
            out.push(chars[i + 1]);
            out_len += 1;
            i += 2;
        } else if c == '$' && i + 1 < chars.len() && chars[i + 1].is_ascii_digit() {
            let mut j = i + 1;
            let mut n = 0u32;
            while j < chars.len() && chars[j].is_ascii_digit() {
                n = n * 10 + chars[j].to_digit(10).unwrap_or(0);
                j += 1;
            }
            stops.push((n, out_len, 0));
            i = j;
        } else if c == '$' && i + 1 < chars.len() && chars[i + 1] == '{' {
            // `${n}`, `${n:default}`, `${n|a,b|}` — find the matching brace.
            let mut depth = 0;
            let mut end = None;
            for (k, &ch) in chars.iter().enumerate().skip(i + 1) {
                match ch {
                    '{' => depth += 1,
                    '}' => {
                        depth -= 1;
                        if depth == 0 {
                            end = Some(k);
                            break;
                        }
                    }
                    _ => {}
                }
            }
            let Some(end) = end else {
                out.push(c);
                out_len += 1;
                i += 1;
                continue;
            };
            let body: String = chars[i + 2..end].iter().collect();
            let digits: String = body.chars().take_while(|ch| ch.is_ascii_digit()).collect();
            let rest = &body[digits.len()..];
            let placeholder = if let Some(default) = rest.strip_prefix(':') {
                // A default may itself hold snippet syntax.
                expand_snippet(default).0
            } else if let Some(choices) = rest.strip_prefix('|') {
                choices.trim_end_matches('|').split(',').next().unwrap_or("").to_string()
            } else {
                String::new()
            };
            let len = placeholder.chars().count();
            if let Ok(n) = digits.parse::<u32>() {
                stops.push((n, out_len, len));
            }
            out.push_str(&placeholder);
            out_len += len;
            i = end + 1;
        } else {
            out.push(c);
            out_len += 1;
            i += 1;
        }
    }
    // The first real tab stop; `$0` (the final caret) only when there is no
    // other.
    let caret = stops.iter().filter(|s| s.0 > 0).min_by_key(|s| s.0).or_else(|| stops.iter().find(|s| s.0 == 0)).map(|s| (s.1, s.2));
    // One stop per number, numbered ones ascending, `$0` last.
    let mut ordered: Vec<(u32, usize, usize)> = Vec::new();
    for s in &stops {
        if !ordered.iter().any(|o| o.0 == s.0) {
            ordered.push(*s);
        }
    }
    ordered.sort_by_key(|s| if s.0 == 0 { u32::MAX } else { s.0 });
    // A snippet with placeholders but no `$0` ends, by convention, at its
    // end: the last Tab leaves the caret after the inserted text.
    if ordered.iter().any(|s| s.0 > 0) && !ordered.iter().any(|s| s.0 == 0) && !ordered.iter().any(|s| s.1 == out_len && s.2 == 0) {
        ordered.push((0, out_len, 0));
    }
    let later: Vec<(usize, usize)> = ordered.iter().map(|s| (s.1, s.2)).filter(|s| Some(*s) != caret).collect();
    (out, caret, later)
}

pub struct LspBridge {
    client: Arc<LspClient>,
    language_id: String,
    server_name: String,
    key: &'static str,
}

/// Install npm `packages` into the managed directory if any is missing.
fn ensure_npm_packages(packages: &[String]) -> std::result::Result<(), String> {
    let dir = managed_npm_dir().join("node_modules");
    // `name` or `name@exact-version` (`@scope/name@1.2.3`): missing, or not
    // that version.
    let missing: Vec<String> = packages
        .iter()
        .filter(|spec| {
            let (name, version) = match spec.rfind('@') {
                Some(i) if i > 0 => (&spec[..i], Some(&spec[i + 1..])),
                _ => (spec.as_str(), None),
            };
            let pj = dir.join(name).join("package.json");
            let Ok(text) = std::fs::read_to_string(&pj) else { return true };
            match version {
                Some(want) if want.chars().next().is_some_and(|c| c.is_ascii_digit()) => {
                    let have = serde_json::from_str::<Value>(&text).ok().and_then(|v| v.get("version").and_then(Value::as_str).map(str::to_string));
                    have.as_deref() != Some(want)
                }
                _ => false,
            }
        })
        .cloned()
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    let cfg = ide_lsp_client::LspServerConfig {
        language_id: String::new(),
        server_name: missing.join(", "),
        command: String::new(),
        args: Vec::new(),
        file_extensions: Vec::new(),
        npm_packages: missing,
        go_install: String::new(),
        download_url: String::new(),
        install_hint: String::new(),
    };
    install_npm_server(&cfg)
}

/// The IDE's own npm install (servers and plugins it installed itself).
pub fn managed_npm_root() -> std::path::PathBuf {
    managed_npm_dir()
}

/// Where the answer to a server's request goes (`workspace/applyEdit`).
/// Cloneable so it can ride in a `UserEvent`; the first `send` wins.
#[derive(Clone)]
pub struct ReplySlot(Arc<std::sync::Mutex<Option<tokio::sync::oneshot::Sender<Value>>>>);

impl ReplySlot {
    pub fn new(tx: tokio::sync::oneshot::Sender<Value>) -> Self {
        Self(Arc::new(std::sync::Mutex::new(Some(tx))))
    }

    pub fn send(&self, v: Value) {
        if let Some(tx) = self.0.lock().ok().and_then(|mut t| t.take()) {
            let _ = tx.send(v);
        }
    }
}

impl std::fmt::Debug for ReplySlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ReplySlot")
    }
}

/// Why a server could not be started.
pub enum StartError {
    /// Not installed and not something the IDE can install. Carries the
    /// server's name and how to get it (may be empty).
    Missing { server: String, hint: String },
    Failed(String),
}

/// The IDE's own language-server installs (`<config>/lsp-servers/npm`).
fn managed_npm_dir() -> std::path::PathBuf {
    crate::settings::config_dir().join("lsp-servers").join("npm")
}

/// Native language servers the IDE installed (`go install`, downloads).
fn managed_bin_dir() -> std::path::PathBuf {
    crate::settings::config_dir().join("lsp-servers").join("bin")
}

/// `go`: from `$PATH`, else the usual install locations (a GUI launch may
/// not have the user's shell PATH).
pub fn find_go() -> Option<std::path::PathBuf> {
    find_on_path("go").or_else(|| {
        let home = std::env::var_os("HOME").map(std::path::PathBuf::from).unwrap_or_default();
        [home.join(".local/opt/go/bin/go"), home.join("go/bin/go"), "/usr/local/go/bin/go".into(), "/opt/homebrew/bin/go".into()]
            .into_iter()
            .find(|p| p.is_file())
    })
}

/// `go install <pkg>` into `bin` (GOBIN). Blocking.
pub fn go_install(pkg: &str, bin: &std::path::Path) -> std::result::Result<(), String> {
    let go = find_go().ok_or_else(|| "Go is not installed (go not found)".to_string())?;
    std::fs::create_dir_all(bin).map_err(|e| e.to_string())?;
    let out = std::process::Command::new(&go)
        .args(["install", pkg])
        .env("GOBIN", bin)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("go: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        let err = String::from_utf8_lossy(&out.stderr);
        Err(err.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("go install failed").trim().to_string())
    }
}

/// Download one executable from `url` to `dest`. Blocking.
pub fn download_binary(url: &str, dest: &std::path::Path) -> std::result::Result<(), String> {
    if let Some(d) = dest.parent() {
        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    let part = dest.with_extension("part");
    let out = std::process::Command::new("curl")
        .args(["-fsSL", "--retry", "2", "-o"])
        .arg(&part)
        .arg(url)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("curl: {e}"))?;
    if !out.status.success() {
        let _ = std::fs::remove_file(&part);
        return Err(format!("download failed: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&part, std::fs::Permissions::from_mode(0o755)).map_err(|e| e.to_string())?;
    }
    std::fs::rename(&part, dest).map_err(|e| e.to_string())
}

/// Install `config`'s server the way it is distributed.
fn install_server(config: &ide_lsp_client::LspServerConfig) -> std::result::Result<(), String> {
    if !config.go_install.is_empty() {
        return go_install(&config.go_install, &managed_bin_dir());
    }
    if !config.download_url.is_empty() {
        return download_binary(&config.download_url, &managed_bin_dir().join(&config.command));
    }
    install_npm_server(config)
}

fn can_install(config: &ide_lsp_client::LspServerConfig) -> bool {
    !config.npm_packages.is_empty() || !config.go_install.is_empty() || !config.download_url.is_empty()
}

fn find_on_path(cmd: &str) -> Option<std::path::PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).map(|d| d.join(cmd)).find(|c| c.is_file())
}

/// `node` / `npm`: from `$PATH`, else the copy bundled in the config dir.
pub fn find_node_tool(tool: &str) -> Option<std::path::PathBuf> {
    find_on_path(tool).or_else(|| {
        let bundled = crate::settings::config_dir().join("node").join("bin").join(tool);
        bundled.is_file().then_some(bundled)
    })
}

/// The program and arguments that start `config`'s server: the user's own
/// install if there is one, else the IDE-managed npm install.
fn resolve_server(config: &ide_lsp_client::LspServerConfig) -> Option<(String, Vec<String>)> {
    if find_on_path(&config.command).is_some() {
        return Some((config.command.clone(), config.args.clone()));
    }
    let native = managed_bin_dir().join(&config.command);
    if native.is_file() {
        return Some((native.to_string_lossy().into_owned(), config.args.clone()));
    }
    let bin = managed_npm_dir().join("node_modules").join(".bin").join(&config.command);
    if bin.is_file() {
        // Run the script with an explicit node so a GUI launch without node
        // on PATH still works (`#!/usr/bin/env node` would fail there).
        if let Some(node) = find_node_tool("node") {
            let script = std::fs::canonicalize(&bin).unwrap_or(bin);
            let mut args = vec![script.to_string_lossy().into_owned()];
            args.extend(config.args.iter().cloned());
            return Some((node.to_string_lossy().into_owned(), args));
        }
    }
    None
}

/// Install `config`'s npm packages into the managed directory.
fn install_npm_server(config: &ide_lsp_client::LspServerConfig) -> std::result::Result<(), String> {
    let npm = find_node_tool("npm").ok_or_else(|| "npm not found (install Node.js)".to_string())?;
    let dir = managed_npm_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let mut cmd = std::process::Command::new(&npm);
    cmd.arg("install").arg("--prefix").arg(&dir).args(["--no-audit", "--no-fund", "--loglevel", "error"]).args(&config.npm_packages);
    // npm is a node script: make sure its interpreter is reachable.
    if let (Some(node), Some(path)) = (find_node_tool("node"), std::env::var_os("PATH")) {
        if let Some(node_dir) = node.parent() {
            let mut dirs: Vec<std::path::PathBuf> = vec![node_dir.to_path_buf()];
            dirs.extend(std::env::split_paths(&path));
            if let Ok(joined) = std::env::join_paths(dirs) {
                cmd.env("PATH", joined);
            }
        }
    }
    let out = cmd.stdin(std::process::Stdio::null()).output().map_err(|e| format!("npm: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        let err = String::from_utf8_lossy(&out.stderr);
        Err(err.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("npm install failed").trim().to_string())
    }
}

/// `$/progress` → the short text shown in the status bar (`None` when the
/// work has ended).
fn progress_text(params: &Value) -> Option<Option<String>> {
    let v = params.get("value")?;
    match v.get("kind").and_then(Value::as_str)? {
        "end" => Some(None),
        _ => {
            let title = v.get("title").and_then(Value::as_str).unwrap_or("");
            let msg = v.get("message").and_then(Value::as_str).unwrap_or("");
            let pct = v.get("percentage").and_then(Value::as_u64);
            let mut t = String::new();
            if !title.is_empty() {
                t.push_str(title);
            }
            if !msg.is_empty() {
                if !t.is_empty() {
                    t.push(' ');
                }
                t.push_str(msg);
            }
            if let Some(p) = pct {
                t.push_str(&format!(" {p}%"));
            }
            // "begin" carries the title; later reports only a message. An
            // empty report keeps whatever is shown.
            if t.is_empty() {
                return None;
            }
            Some(Some(t))
        }
    }
}

/// Files whose diagnostics to ask for again because `stale` ones changed:
/// every other open document of a server with `interFileDependencies`
/// that serves a stale one, with that server's key. `files[i]` is (an open
/// document, its running servers).
pub fn inter_file_pulls(stale: &[usize], files: &[(bool, Vec<&LspBridge>)]) -> Vec<(usize, &'static str)> {
    let keys: Vec<&'static str> = stale.iter().filter_map(|&i| files.get(i)).flat_map(|(_, s)| s.iter().filter(|b| b.inter_file_diagnostics()).map(|b| b.key())).collect();
    if keys.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for (i, (doc, servers)) in files.iter().enumerate() {
        if !*doc || stale.contains(&i) {
            continue;
        }
        for b in servers {
            if keys.contains(&b.key()) && !out.contains(&(i, b.key())) {
                out.push((i, b.key()));
            }
        }
    }
    out
}

impl Drop for LspBridge {
    /// Ask the server to exit (it would otherwise only be killed when the
    /// last handle to the client goes away), bounded so a hung server can't
    /// keep the task alive.
    fn drop(&mut self) {
        let client = self.client.clone();
        self.spawn_ordered(async move {
            let _ = tokio::time::timeout(std::time::Duration::from_secs(2), client.shutdown()).await;
        });
    }
}

impl LspBridge {
    /// Start the LSP server for `language_id` (a registry key) at
    /// `workspace_root`. Forwards diagnostics and progress back to the main
    /// thread. The server comes from `$PATH`, else from the IDE's own npm
    /// install, which is created on first use when `auto_install` is set.
    /// Blocks (process spawn, `initialize`, possibly `npm install`): call it
    /// off the UI thread.
    pub fn start(
        proxy: EventLoopProxy<UserEvent>,
        workspace_root: &Path,
        language_id: &'static str,
        auto_install: bool,
        setup: crate::webdev::ServerSetup,
    ) -> std::result::Result<Self, StartError> {
        let registry = LspRegistry::new();
        let Some(config) = registry.get(language_id).cloned() else {
            return Err(StartError::Missing { server: language_id.to_string(), hint: String::new() });
        };
        let status = |text: Option<String>| {
            let _ = proxy.send_event(UserEvent::LspProgress { lang: language_id, text });
        };

        // A program chosen for this project (the native TypeScript server):
        // the project's own copy, or the IDE's, installed on first use.
        let mut config = config;
        if let Some(p) = &setup.program {
            if !p.path.is_file() && auto_install && !p.install.is_empty() {
                status(Some(format!("Installing {}…", p.name)));
                if let Err(e) = ensure_npm_packages(&p.install) {
                    status(None);
                    return Err(StartError::Failed(format!("could not install {}: {e}", p.name)));
                }
            }
            if !p.path.is_file() {
                status(None);
                return Err(StartError::Missing { server: p.name.clone(), hint: "turn on Install language servers, or pick tsserver (Settings › TypeScript server)".into() });
            }
            config.server_name = p.name.clone();
            config.command = p.path.to_string_lossy().into_owned();
            config.args = p.args.clone();
            config.npm_packages.clear();
        }
        let mut resolved = if setup.program.is_some() { Some((config.command.clone(), config.args.clone())) } else { resolve_server(&config) };
        if resolved.is_none() && auto_install && can_install(&config) {
            status(Some(format!("Installing {}…", config.server_name)));
            tracing::info!("installing {} into {}", config.server_name, managed_npm_dir().parent().unwrap_or(Path::new("")).display());
            match install_server(&config) {
                Ok(()) => resolved = resolve_server(&config),
                Err(e) => {
                    status(None);
                    return Err(StartError::Failed(format!("could not install {}: {e}", config.server_name)));
                }
            }
        }
        let Some((command, args)) = resolved else {
            tracing::warn!("LSP server '{}' (command '{}') not found", config.server_name, config.command);
            status(None);
            return Err(StartError::Missing { server: config.server_name.clone(), hint: config.install_hint.clone() });
        };
        // Plugins the server loads from the IDE's install (Vue's TypeScript
        // plugin). Missing ones only cost that integration, not the server.
        if !setup.extra_npm.is_empty() && auto_install {
            status(Some(format!("Installing {}…", setup.extra_npm.join(", "))));
            if let Err(e) = ensure_npm_packages(&setup.extra_npm) {
                tracing::warn!("could not install {:?}: {e}", setup.extra_npm);
            }
        }
        status(Some(format!("Starting {}…", config.server_name)));

        let client = Arc::new(LspClient::new(&config.server_name, language_id));
        client.set_settings(setup.settings.clone());
        // Edits the server wants made (ESLint "fix all", TypeScript's
        // organize-imports command) are applied by the app; the reply
        // waits for it.
        {
            let proxy = proxy.clone();
            client.set_request_handler(Arc::new(move |method: &str, params: &Value| {
                if method != "workspace/applyEdit" {
                    return None;
                }
                let (tx, rx) = tokio::sync::oneshot::channel();
                let edits = params.get("edit").map(parse_workspace_edit).unwrap_or_default();
                let label = params.get("label").and_then(Value::as_str).unwrap_or("").to_string();
                let _ = proxy.send_event(UserEvent::LspApplyEdit { edits, label, reply: ReplySlot::new(tx) });
                Some(rx)
            }));
        }

        // Handler forwards ALL publishDiagnostics events — App routes by URI.
        let proxy_for_handler = proxy.clone();
        let server_label = config.server_name.clone();
        // Bumped by every progress message (see the stale-report timer).
        let progress_gen = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let handler: NotificationHandler =
            Arc::new(move |method: String, params: Value| {
                match method.as_str() {
                    "$/progress" => {
                        tracing::debug!("progress {language_id}: {params}");
                        let seq = progress_gen.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                        if let Some(text) = progress_text(&params) {
                            let _ = proxy_for_handler.send_event(UserEvent::LspProgress { lang: language_id, text });
                        }
                        // A report followed by silence is stale: pyright
                        // (1.1.414, Python 3.14) reports "1 file to analyze"
                        // for a typeshed stub it never finishes, and never
                        // ends that progress; the status bar showed it for
                        // good. Titles of long `begin`s stay up.
                        if params.pointer("/value/kind").and_then(Value::as_str) == Some("report") {
                            if let Ok(rt) = tokio::runtime::Handle::try_current() {
                                let (gen_now, proxy) = (progress_gen.clone(), proxy_for_handler.clone());
                                rt.spawn(async move {
                                    tokio::time::sleep(std::time::Duration::from_secs(10)).await;
                                    if gen_now.load(std::sync::atomic::Ordering::Relaxed) == seq {
                                        let _ = proxy.send_event(UserEvent::LspProgress { lang: language_id, text: None });
                                    }
                                });
                            }
                        }
                    }
                    "textDocument/publishDiagnostics" => {
                        let Some(uri) = params.get("uri").and_then(|v| v.as_str()) else { return };
                        let diagnostics = parse_diagnostics(&params, language_id);
                        let _ = proxy_for_handler.send_event(UserEvent::Diagnostics { file_uri: normalize_uri(uri), server: language_id, diagnostics });
                    }
                    // A pull-model server's diagnostics are out of date
                    // (config changed): ask again for every open file.
                    "workspace/diagnostic/refresh" => {
                        let _ = proxy_for_handler.send_event(UserEvent::LspDiagnosticRefresh { lang: language_id });
                    }
                    // The process ended (crashed, or exited on its own).
                    "$/ide2/exited" => {
                        let _ = proxy_for_handler.send_event(UserEvent::LspExited { lang: language_id });
                    }
                    // Errors the server wants the user to see ("ESLint
                    // couldn't load the config").
                    "window/showMessage" => {
                        let kind = params.get("type").and_then(Value::as_u64).unwrap_or(4);
                        let text = strip_md_links(params.get("message").and_then(Value::as_str).unwrap_or("").trim());
                        // A loose .rs file (no Cargo.toml above it) still gets
                        // syntax features; say so plainly instead of the
                        // server's linkedProjects advice.
                        if text.starts_with("Failed to discover workspace") {
                            let _ = proxy_for_handler.send_event(UserEvent::LspError {
                                message: format!("{server_label}: no Cargo.toml found — open the crate's folder for full Rust support"),
                            });
                            return;
                        }
                        if kind == 1 && !text.is_empty() {
                            let _ = proxy_for_handler.send_event(UserEvent::LspError { message: format!("{server_label}: {text}") });
                        } else if !text.is_empty() {
                            tracing::info!("[{server_label}] {text}");
                        }
                    }
                    // Vue's server asks the TypeScript server (through us)
                    // about script blocks.
                    "tsserver/request" => {
                        for req in params.as_array().into_iter().flatten() {
                            let Some(parts) = req.as_array() else { continue };
                            if let (Some(id), Some(command)) = (parts.first().cloned(), parts.get(1).and_then(Value::as_str)) {
                                let args = parts.get(2).cloned().unwrap_or(Value::Null);
                                let _ = proxy_for_handler.send_event(UserEvent::TsserverRequest { from: language_id, id, command: command.to_string(), args });
                            }
                        }
                    }
                    _ => {}
                }
            });

        let client_for_init = client.clone();
        let workspace_root_str = workspace_root.to_string_lossy().to_string();
        let init_options = setup.init_options.clone();
        let push = setup.push_settings;
        // GUI launches can lack node on PATH; npm-installed servers spawn
        // node themselves (tsserver, ESLint's worker).
        let mut env = Vec::new();
        if let (Some(node), Some(path)) = (find_node_tool("node"), std::env::var_os("PATH")) {
            if let Some(dir) = node.parent() {
                let mut dirs = vec![dir.to_path_buf()];
                dirs.extend(std::env::split_paths(&path));
                if let Ok(j) = std::env::join_paths(dirs) {
                    env.push(("PATH".to_string(), j.to_string_lossy().into_owned()));
                }
            }
        }
        // Heap settings (setting `lsp_node_compact`); the user's own win.
        for (k, v) in &setup.env {
            let mine = std::env::var(k).unwrap_or_default();
            if k == "NODE_OPTIONS" {
                let flag = v.split('=').next().unwrap_or(v);
                let merged = if mine.contains(flag) { mine } else { format!("{mine} {v}").trim().to_string() };
                env.push((k.clone(), merged));
            } else if mine.is_empty() {
                env.push((k.clone(), v.clone()));
            }
        }
        let started: Result<()> = crate::rt::rt()
            .block_on(async move {
                client_for_init.set_notification_handler(handler).await;
                client_for_init
                    .start_with(&command, &args, &workspace_root_str, init_options, &env)
                    .await
                    .context("start LSP server")?;
                if push {
                    client_for_init.did_change_configuration().await?;
                }
                Ok::<_, anyhow::Error>(())
            })
            .with_context(|| format!("initialize {}", config.server_name));
        status(None);
        if let Err(e) = started {
            return Err(StartError::Failed(format!("{e:#}")));
        }

        tracing::info!(
            "LSP server '{}' started for {} at {}",
            config.server_name,
            language_id,
            workspace_root.display()
        );

        Ok(Self {
            client,
            language_id: language_id.to_string(),
            server_name: config.server_name.clone(),
            key: language_id,
        })
    }

    /// Start the extension host: this program again, as
    /// `ide2 --extension-host` (see the `ide-exthost` crate). It speaks LSP,
    /// so it sits in `App::lsps` under the key `exthost` beside the real
    /// language servers; what LSP has no words for arrives as `ide2/*`
    /// messages and is forwarded as `UserEvent::ExtHost`.
    /// Blocks (process spawn, `initialize`): call it off the UI thread.
    pub fn start_extension_host(proxy: EventLoopProxy<UserEvent>, workspace_root: &Path, init_options: Value, memory_limit_mb: u32) -> std::result::Result<Self, StartError> {
        use crate::exthost::{HostEvent, ASK_METHODS, KEY};
        // The small host program beside the editor (as the app bundle ships
        // it: ~4 MB less per host process), else the editor's own binary.
        let beside = std::env::current_exe().ok().and_then(|exe| exe.parent().map(|d| d.join("ide2-exthost"))).filter(|p| p.is_file());
        let program = std::env::var_os("IDE2_EXTHOST")
            .map(std::path::PathBuf::from)
            .or(beside)
            .or_else(|| std::env::current_exe().ok())
            .ok_or_else(|| StartError::Failed("could not find the editor's own program to start the extension host".into()))?;
        // The host's own binary (tests) takes the options directly.
        let own_binary = program.file_name().is_some_and(|n| n.to_string_lossy().contains("exthost"));
        let mut args: Vec<String> = if own_binary { Vec::new() } else { vec!["--extension-host".into()] };
        args.push("--memory-limit-mb".into());
        args.push(memory_limit_mb.max(16).to_string());

        let client = Arc::new(LspClient::new("Extension Host", KEY));
        {
            let proxy = proxy.clone();
            client.set_request_handler(Arc::new(move |method: &str, params: &Value| {
                let (tx, rx) = tokio::sync::oneshot::channel();
                if method == "workspace/applyEdit" {
                    let edits = params.get("edit").map(parse_workspace_edit).unwrap_or_default();
                    let label = params.get("label").and_then(Value::as_str).unwrap_or("").to_string();
                    let _ = proxy.send_event(UserEvent::LspApplyEdit { edits, label, reply: ReplySlot::new(tx) });
                    return Some(rx);
                }
                if ASK_METHODS.contains(&method) {
                    let _ = proxy.send_event(UserEvent::ExtHost(HostEvent::Ask { method: method.to_string(), params: params.clone(), reply: ReplySlot::new(tx) }));
                    return Some(rx);
                }
                None
            }));
        }
        let handler_proxy = proxy.clone();
        let handler: NotificationHandler = Arc::new(move |method: String, params: Value| match method.as_str() {
            "$/progress" => {
                if let Some(text) = progress_text(&params) {
                    let _ = handler_proxy.send_event(UserEvent::LspProgress { lang: KEY, text });
                }
            }
            "textDocument/publishDiagnostics" => {
                let Some(uri) = params.get("uri").and_then(|v| v.as_str()) else { return };
                let diagnostics = parse_diagnostics(&params, KEY);
                let _ = handler_proxy.send_event(UserEvent::Diagnostics { file_uri: normalize_uri(uri), server: KEY, diagnostics });
            }
            "$/ide2/exited" => {
                let _ = handler_proxy.send_event(UserEvent::LspExited { lang: KEY });
            }
            // Requests were answered through the request handler above;
            // this is called for them as well.
            m if m.starts_with("ide2/") && !ASK_METHODS.contains(&m) => {
                let _ = handler_proxy.send_event(UserEvent::ExtHost(HostEvent::Notify { method, params }));
            }
            _ => {}
        });

        let client_for_init = client.clone();
        let root = workspace_root.to_string_lossy().to_string();
        let command = program.to_string_lossy().to_string();
        let mut env = Vec::new();
        if let Some(node) = find_node_tool("node") {
            // What extensions get as `process.execPath`: the real node, for
            // the language servers they start.
            env.push(("IDE2_NODE".to_string(), node.to_string_lossy().into_owned()));
        }
        let started: Result<()> = crate::rt::rt().block_on(async move {
            client_for_init.set_notification_handler(handler).await;
            client_for_init.start_with(&command, &args, &root, Some(init_options), &env).await.context("start the extension host")?;
            Ok::<_, anyhow::Error>(())
        });
        if let Err(e) = started {
            return Err(StartError::Failed(format!("{e:#}")));
        }
        tracing::info!("extension host started at {}", workspace_root.display());
        Ok(Self { client, language_id: KEY.to_string(), server_name: "Extension Host".to_string(), key: KEY })
    }

    /// Ask the server something outside the usual set; `done` gets the
    /// result (or `None` when the request failed) on a worker thread.
    pub fn request_raw(&self, method: &str, params: Value, done: impl FnOnce(Option<Value>) + Send + 'static) {
        let client = self.client.clone();
        let method = method.to_string();
        self.spawn_ordered(async move {
            done(client.send_request(&method, params).await.ok());
        });
    }

    /// Languages a dynamic registration of `method` covers (`["*"]` = all),
    /// as the extension host reports them; `None` when it says nothing.
    pub fn registered_languages(&self, method: &str) -> Option<Vec<String>> {
        self.client.registration(method).and_then(|o| o.get("languages").and_then(Value::as_array).map(|a| a.iter().filter_map(|l| l.as_str().map(str::to_string)).collect()))
    }

    pub fn server_name(&self) -> &str {
        &self.server_name
    }

    /// Send a notification to the server.
    pub fn notify(&self, method: &str, params: Value) {
        let client = self.client.clone();
        let method = method.to_string();
        self.spawn_ordered(async move {
            let _ = client.send_notification(&method, params).await;
        });
    }

    /// Registry key (`typescript`, `eslint`…).
    /// Announce a sub-project's root (a monorepo package / crate) as a
    /// workspace folder, when the server takes them.
    pub fn add_folder(&self, root: &Path) {
        if !self.client.supports_workspace_folders() {
            return;
        }
        let client = self.client.clone();
        let uri = path_to_file_uri(root);
        let name = root.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        self.spawn_ordered(async move {
            match client.add_workspace_folder(&uri, &name).await {
                Ok(true) => tracing::info!("added workspace folder {uri}"),
                Ok(false) => {}
                Err(e) => tracing::warn!("didChangeWorkspaceFolders failed: {e:#}"),
            }
        });
    }

    pub fn key(&self) -> &'static str {
        self.key
    }

    /// Whether the server provides `method` (`textDocument/hover`…).
    pub fn supports(&self, method: &str) -> bool {
        self.client.supports(method)
    }

    /// `supports`, plus the methods whose capability lives elsewhere in
    /// the server's answer (`workspace/symbol`, file operations, …).
    pub fn provides(&self, method: &str) -> bool {
        if self.client.supports(method) || self.client.registration(method).is_some() {
            return true;
        }
        let pointer = match method {
            "textDocument/declaration" => "/declarationProvider",
            "workspace/symbol" => "/workspaceSymbolProvider",
            "workspace/willRenameFiles" => "/workspace/fileOperations/willRename",
            "workspace/didRenameFiles" => "/workspace/fileOperations/didRename",
            "textDocument/prepareRename" => "/renameProvider/prepareProvider",
            _ => return false,
        };
        match self.client.capability(pointer) {
            Some(Value::Bool(b)) => b,
            Some(Value::Null) | None => false,
            Some(_) => true,
        }
    }

    /// Characters that open completion for this server.
    pub fn completion_triggers(&self) -> Vec<String> {
        self.client.completion_triggers()
    }

    pub fn has_exited(&self) -> bool {
        self.client.has_exited()
    }

    /// The server's process (Resource Meter), how long it has been quiet,
    /// and how many requests it still owes an answer.
    pub fn pid(&self) -> Option<u32> {
        self.client.pid()
    }
    pub fn idle_for(&self) -> std::time::Duration {
        self.client.idle_for()
    }
    pub fn in_flight(&self) -> usize {
        self.client.in_flight()
    }

    /// Resolve a completion item (documentation, auto-import edits).
    /// `apply` = the item was already inserted and its extra edits should
    /// be applied when they arrive.
    pub fn resolve_completion(&self, proxy: EventLoopProxy<UserEvent>, uri: String, item: Value, apply: bool) {
        let client = self.client.clone();
        let key = self.key;
        self.spawn_ordered(async move {
            match client.send_request("completionItem/resolve", item.clone()).await {
                Ok(v) => {
                    let parsed = parse_completion_items(&Value::Array(vec![v.clone()]), key).into_iter().next();
                    let _ = proxy.send_event(UserEvent::CompletionResolved {
                        file_uri: uri,
                        server: key,
                        label: item.get("label").and_then(Value::as_str).unwrap_or("").to_string(),
                        documentation: parse_documentation(v.get("documentation")),
                        detail: v.get("detail").and_then(Value::as_str).map(str::to_string),
                        additional_edits: parsed.map(|p| p.additional_edits).unwrap_or_default(),
                        apply,
                    });
                }
                Err(e) => tracing::debug!("completionItem/resolve failed: {e:#}"),
            }
        });
    }

    /// Fill in a code action that came without its edit, then apply it.
    pub fn resolve_code_action(&self, proxy: EventLoopProxy<UserEvent>, action: Value) {
        let client = self.client.clone();
        let key = self.key;
        self.spawn_ordered(async move {
            match client.send_request("codeAction/resolve", action).await {
                Ok(v) => {
                    if let Some(a) = parse_code_actions(&Value::Array(vec![v]), key).into_iter().next() {
                        let _ = proxy.send_event(UserEvent::CodeActionResolved { action: a });
                    }
                }
                Err(e) => {
                    let _ = proxy.send_event(UserEvent::LspError { message: format!("Code action failed: {e}") });
                }
            }
        });
    }

    /// Run a server command (`workspace/executeCommand`). Any edits come
    /// back as `workspace/applyEdit`.
    pub fn execute_command(&self, proxy: EventLoopProxy<UserEvent>, command: String, arguments: Value) {
        let client = self.client.clone();
        self.spawn_ordered(async move {
            if let Err(e) = client.execute_command(&command, arguments).await {
                tracing::warn!("executeCommand {command} failed: {e:#}");
                let msg = e.to_string();
                if !msg.contains("timed out") {
                    let _ = proxy.send_event(UserEvent::LspError { message: format!("{command} failed: {msg}") });
                }
            }
        });
    }

    /// Whole-document source actions of `kinds` (`source.organizeImports`,
    /// `source.fixAll.eslint`): the first one found is applied (its edit,
    /// or its command). `then_save` saves the file afterwards.
    pub fn request_source_action(&self, proxy: EventLoopProxy<UserEvent>, uri: String, end: (u32, u32), kinds: Vec<String>, diagnostics: Value, then_save: bool) {
        let client = self.client.clone();
        let key = self.key;
        self.spawn_ordered(async move {
            let only: Vec<&str> = kinds.iter().map(String::as_str).collect();
            let actions = match client.code_action_only(&uri, end.0, end.1, &only, diagnostics).await {
                Ok(v) => parse_code_actions(&v, key),
                Err(e) => {
                    tracing::debug!("source action {kinds:?} failed: {e:#}");
                    Vec::new()
                }
            };
            let picked = actions.into_iter().find(|a| a.kind.as_deref().is_some_and(|k| kinds.iter().any(|want| k == want || k.starts_with(&format!("{want}.")))));
            let _ = proxy.send_event(UserEvent::SourceActionResult { file_uri: uri, server: key, action: picked, then_save });
        });
    }

    /// Whether the server reports diagnostics only when asked
    /// (`textDocument/diagnostic`, LSP 3.17) — ESLint's server does.
    pub fn pulls_diagnostics(&self) -> bool {
        self.client.capability("/diagnosticProvider").is_some_and(|v| !v.is_null())
    }

    /// A pull-model server whose diagnostics for one file depend on others
    /// (`interFileDependencies`: the native TypeScript server).
    pub fn inter_file_diagnostics(&self) -> bool {
        self.client.capability("/diagnosticProvider/interFileDependencies").and_then(|v| v.as_bool()).unwrap_or(false)
    }

    /// Ask for a document's diagnostics (pull model); they arrive as the
    /// same event pushed ones do.
    pub fn request_pull_diagnostics(&self, proxy: EventLoopProxy<UserEvent>, uri: String) {
        let client = self.client.clone();
        let key = self.key;
        self.spawn_ordered(async move {
            match client.send_request("textDocument/diagnostic", serde_json::json!({ "textDocument": { "uri": uri } })).await {
                Ok(v) => {
                    // `unchanged` reports keep what is shown.
                    if v.get("kind").and_then(Value::as_str) == Some("unchanged") {
                        return;
                    }
                    let items = v.get("items").cloned().unwrap_or(Value::Array(Vec::new()));
                    let diagnostics = parse_diagnostics(&serde_json::json!({ "diagnostics": items }), key);
                    let _ = proxy.send_event(UserEvent::Diagnostics { file_uri: normalize_uri(&uri), server: key, diagnostics });
                }
                Err(e) => tracing::debug!("textDocument/diagnostic failed: {e:#}"),
            }
        });
    }

    /// Colours in the document, as swatch hints.
    pub fn request_document_colors(&self, proxy: EventLoopProxy<UserEvent>, uri: String, version: u64) {
        let client = self.client.clone();
        let key = self.key;
        self.spawn_ordered(async move {
            match client.document_color(&uri).await {
                Ok(v) => {
                    let colors = parse_document_colors(&v);
                    let _ = proxy.send_event(UserEvent::DocumentColors { file_uri: uri, server: key, version, colors });
                }
                Err(e) => tracing::debug!("documentColor failed: {e:#}"),
            }
        });
    }

    /// Forward a Vue-server `tsserver/request` to this (TypeScript) server
    /// and send the answer back to `vue` as `tsserver/response`.
    pub fn forward_tsserver_request(&self, vue: &LspBridge, id: Value, command: String, args: Value) {
        let ts = self.client.clone();
        let vue = vue.client.clone();
        crate::rt::rt().spawn(async move {
            let r = ts.execute_command("typescript.tsserverRequest", serde_json::json!([command, args, { "isAsync": true, "lowPriority": true }])).await;
            let body = match r {
                Ok(v) => v.get("body").cloned().unwrap_or(v),
                Err(e) => {
                    tracing::debug!("tsserver/request {command} failed: {e:#}");
                    Value::Null
                }
            };
            let _ = vue.send_notification("tsserver/response", serde_json::json!([[id, body]])).await;
        });
    }

    /// Run `fut` on the shared runtime with its first message to the server
    /// sent in call order: an edit always reaches the server before the
    /// request typed after it, and edits never swap.
    fn spawn_ordered<F>(&self, fut: F)
    where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        let ticket = self.client.ticket();
        crate::rt::rt().spawn(ide_lsp_client::client::with_ticket(ticket, fut));
    }

    pub fn notify_did_open(&self, uri: String, text: String) {
        let client = self.client.clone();
        // The document's own language id (`typescriptreact` for a .tsx
        // file), not the server's registry key.
        let lang = match file_uri_to_path(&uri).map(|p| ide_lsp_client::registry::document_language_id_for_path(&p)) {
            // The extension host serves every file: one the editor has no
            // language for is plain text there (the host then looks among
            // the languages extensions contribute).
            Some("plaintext") | None if self.key == crate::exthost::KEY => "plaintext".to_string(),
            Some("plaintext") | None => self.language_id.clone(),
            Some(id) => id.to_string(),
        };
        self.spawn_ordered(async move {
            if let Err(e) = client.did_open(&uri, &lang, 0, &text).await {
                tracing::warn!("did_open failed for {uri}: {e:#}");
            }
        });
    }

    pub fn notify_did_close(&self, uri: String) {
        let client = self.client.clone();
        self.spawn_ordered(async move {
            if let Err(e) = client.did_close(&uri).await {
                tracing::warn!("did_close failed for {uri}: {e:#}");
            }
        });
    }

    /// Tell the server the document changed: just the changed range when
    /// it takes ranged changes and `change` is known, else the whole text.
    /// Whether the server takes ranged `didChange`s (else it gets the
    /// whole text each time).
    pub fn takes_ranges(&self) -> bool {
        self.client.incremental_sync()
    }

    pub fn notify_text_change(&self, uri: String, version: i32, change: Option<&TextChange>, full: &str) {
        match change.filter(|_| self.client.incremental_sync()) {
            Some(c) => {
                let client = self.client.clone();
                let c = c.clone();
                self.spawn_ordered(async move {
                    if let Err(e) = client.did_change_range(&uri, version, c.start, c.end, &c.text).await {
                        tracing::warn!("did_change failed for {uri}: {e:#}");
                    }
                });
            }
            None => self.notify_did_change(uri, version, full.to_string()),
        }
    }

    pub fn notify_did_change(&self, uri: String, version: i32, text: String) {
        let client = self.client.clone();
        self.spawn_ordered(async move {
            if let Err(e) = client.did_change(&uri, version, &text).await {
                tracing::warn!("did_change failed for {uri}: {e:#}");
            }
        });
    }

    pub fn request_hover(
        &self,
        proxy: EventLoopProxy<UserEvent>,
        uri: String,
        line: u32,
        col: u32,
        seq: u64,
    ) {
        let client = self.client.clone();
        let uri_for_event = uri.clone();
        let key = self.key;
        self.spawn_ordered(async move {
            match client.hover(&uri, line, col).await {
                Ok(v) => {
                    if let Some(contents) = parse_hover_contents(&v) {
                        let _ = proxy.send_event(UserEvent::HoverResult {
                            file_uri: uri_for_event,
                            line,
                            col,
                            contents,
                            seq,
                            server: key,
                        });
                    }
                }
                Err(e) => tracing::warn!("hover failed: {e:#}"),
            }
        });
    }

    pub fn request_completion(
        &self,
        proxy: EventLoopProxy<UserEvent>,
        uri: String,
        line: u32,
        col: u32,
    ) {
        let client = self.client.clone();
        let uri_for_event = uri.clone();
        let key = self.key;
        let resolvable = self.client.supports("completionItem/resolve");
        self.spawn_ordered(async move {
            match client.completion(&uri, line, col).await {
                Ok(v) => {
                    let mut items = parse_completion_items(&v, key);
                    if !resolvable {
                        for it in &mut items {
                            it.raw = None;
                        }
                    }
                    let incomplete = v.get("isIncomplete").and_then(Value::as_bool).unwrap_or(false);
                    let _ = proxy.send_event(UserEvent::CompletionResult {
                        file_uri: uri_for_event,
                        server: key,
                        anchor_line: line,
                        anchor_col: col,
                        items,
                        incomplete,
                    });
                }
                Err(e) => tracing::debug!("completion failed: {e:#}"),
            }
        });
    }

    /// Tell the server the file was written. Some servers only run their
    /// heavier checks (clippy, type-check-on-save) in response to this.
    pub fn notify_did_save(&self, uri: String, text: String) {
        let client = self.client.clone();
        self.spawn_ordered(async move {
            if let Err(e) = client.did_save(&uri, &text).await {
                tracing::warn!("didSave failed: {e:#}");
            }
        });
    }

    /// Ask the server to format the whole document.
    pub fn request_formatting(
        &self,
        proxy: EventLoopProxy<UserEvent>,
        uri: String,
        tab_size: u32,
        insert_spaces: bool,
        version: u64,
    ) {
        let client = self.client.clone();
        let uri_for_event = uri.clone();
        self.spawn_ordered(async move {
            let edits = match client.formatting(&uri, tab_size, insert_spaces).await {
                Ok(v) => parse_text_edits(&v),
                Err(e) => {
                    // Still answer: a save may be waiting on this.
                    tracing::warn!("formatting failed: {e:#}");
                    Vec::new()
                }
            };
            let _ = proxy.send_event(UserEvent::FormattingResult { file_uri: uri_for_event, edits, version });
        });
    }

    /// Fetch inlay hints for lines `[start_line, end_line)` of the document
    /// at `version`. The reply carries the version back so a stale one can
    /// be dropped.
    ///
    /// `end` is the position the range stops at — the caller passes the end
    /// of the last line rather than "one past it", which servers reject.
    pub fn request_inlay_hints(&self, proxy: EventLoopProxy<UserEvent>, uri: String, version: u64, start_line: u32, end_line: u32, end: (u32, u32)) {
        let client = self.client.clone();
        self.spawn_ordered(async move {
            match client.inlay_hints(&uri, start_line, end.0, end.1).await {
                Ok(v) => {
                    let hints = parse_inlay_hints(&v);
                    let _ = proxy.send_event(UserEvent::InlayHints { file_uri: uri, version, start_line, end_line, hints: Some(hints) });
                }
                Err(e) => {
                    // Servers without the feature answer "method not found"
                    // (not worth a warning on every scroll); one that is
                    // still starting may refuse too, so the app retries.
                    tracing::debug!("inlayHint failed: {e:#}");
                    let _ = proxy.send_event(UserEvent::InlayHints { file_uri: uri, version, start_line, end_line, hints: None });
                }
            }
        });
    }

    /// Fetch the document's symbol outline. (Go to Symbol now asks
    /// through `outline_ui.rs`, which keeps the ranges.)
    #[allow(dead_code)]
    pub fn request_document_symbols(&self, proxy: EventLoopProxy<UserEvent>, uri: String) {
        let client = self.client.clone();
        let uri_for_event = uri.clone();
        self.spawn_ordered(async move {
            match client.document_symbol(&uri).await {
                Ok(v) => {
                    let mut symbols = Vec::new();
                    parse_document_symbols(&v, 0, &mut symbols);
                    let _ = proxy.send_event(UserEvent::SymbolsResult {
                        file_uri: uri_for_event,
                        symbols,
                    });
                }
                Err(e) => tracing::warn!("documentSymbol failed: {e:#}"),
            }
        });
    }

    /// Every reference to the symbol at the cursor, including the declaration.
    pub fn request_references(
        &self,
        proxy: EventLoopProxy<UserEvent>,
        uri: String,
        line: u32,
        col: u32,
    ) {
        let client = self.client.clone();
        self.spawn_ordered(async move {
            match client.references(&uri, line, col).await {
                Ok(v) => {
                    let locations = parse_locations(&v);
                    let _ = proxy.send_event(UserEvent::ReferencesResult { locations });
                }
                Err(e) => tracing::warn!("references failed: {e:#}"),
            }
        });
    }

    /// Rename the symbol at the cursor across the workspace.
    pub fn request_rename(
        &self,
        proxy: EventLoopProxy<UserEvent>,
        uri: String,
        line: u32,
        col: u32,
        new_name: String,
    ) {
        let client = self.client.clone();
        self.spawn_ordered(async move {
            match client.rename(&uri, line, col, &new_name).await {
                Ok(v) => {
                    let edits = parse_workspace_edit(&v);
                    let _ = proxy.send_event(UserEvent::WorkspaceEditResult {
                        edits,
                        label: format!("Renamed to {new_name}"),
                    });
                }
                Err(e) => {
                    let _ = proxy.send_event(UserEvent::LspError {
                        message: format!("Rename failed: {e}"),
                    });
                }
            }
        });
    }

    /// Code actions available at the cursor (quick fixes, refactors).
    pub fn request_code_actions(
        &self,
        proxy: EventLoopProxy<UserEvent>,
        uri: String,
        line: u32,
        col: u32,
        diagnostics: Value,
    ) {
        let client = self.client.clone();
        let key = self.key;
        self.spawn_ordered(async move {
            match client.code_action(&uri, line, col, line, col, diagnostics).await {
                Ok(v) => {
                    let actions = parse_code_actions(&v, key);
                    let _ = proxy.send_event(UserEvent::CodeActionsResult {
                        anchor_line: line,
                        anchor_col: col,
                        actions,
                    });
                }
                Err(e) => tracing::warn!("codeAction failed: {e:#}"),
            }
        });
    }

    /// Code actions at a resting caret, reduced to whether there is a fix
    /// or another action (the gutter's lightbulb, `lightbulb.rs`).
    pub fn request_lightbulb(&self, proxy: EventLoopProxy<UserEvent>, seq: u64, uri: String, start: (u32, u32), end: (u32, u32), diagnostics: Value) {
        let client = self.client.clone();
        let key = self.key;
        self.spawn_ordered(async move {
            let actions = match client.code_action_auto(&uri, start.0, start.1, end.0, end.1, diagnostics).await {
                Ok(v) => parse_code_actions(&v, key),
                Err(e) => {
                    tracing::debug!("codeAction (lightbulb) failed: {e:#}");
                    Vec::new()
                }
            };
            crate::lightbulb::send(&proxy, seq, &actions);
        });
    }

    /// Signature help for the call the cursor is inside.
    pub fn request_signature_help(
        &self,
        proxy: EventLoopProxy<UserEvent>,
        uri: String,
        line: u32,
        col: u32,
    ) {
        let client = self.client.clone();
        let uri_for_event = uri.clone();
        self.spawn_ordered(async move {
            match client.signature_help(&uri, line, col).await {
                Ok(v) => {
                    let sig = parse_signature_help(&v);
                    let _ = proxy.send_event(UserEvent::SignatureHelpResult {
                        file_uri: uri_for_event,
                        line,
                        col,
                        signature: sig,
                    });
                }
                Err(e) => tracing::debug!("signatureHelp failed: {e:#}"),
            }
        });
    }

    pub fn request_definition(
        &self,
        proxy: EventLoopProxy<UserEvent>,
        uri: String,
        line: u32,
        col: u32,
    ) {
        let client = self.client.clone();
        self.spawn_ordered(async move {
            match client.goto_definition(&uri, line, col).await {
                Ok(v) => {
                    // Every location, for the picker when there are several.
                    let all = parse_locations(&v);
                    if let Some((target_uri, target_line, target_col)) = parse_first_location(&v) {
                        let _ = proxy.send_event(UserEvent::DefinitionResult {
                            target_uri,
                            line: target_line,
                            col: target_col,
                            all,
                        });
                    } else {
                        tracing::info!("goto-definition: no result");
                        // (An empty answer: the app may ask again when the
                        // server has only just started.)
                        let _ = proxy.send_event(UserEvent::DefinitionResult { target_uri: String::new(), line: 0, col: 0, all });
                    }
                }
                Err(e) => tracing::warn!("goto-definition failed: {e:#}"),
            }
        });
    }
}

/// Parse `Location | Location[] | LocationLink[]` into a flat list.
pub(crate) fn parse_locations(v: &Value) -> Vec<Location> {
    let items: Vec<&Value> = match v {
        Value::Array(a) => a.iter().collect(),
        Value::Null => Vec::new(),
        other => vec![other],
    };
    items
        .into_iter()
        .filter_map(|item| {
            // Location has `uri`+`range`; LocationLink has `targetUri`+`targetSelectionRange`.
            let uri = normalize_uri(item.get("uri").or_else(|| item.get("targetUri"))?.as_str()?);
            let range = item
                .get("range")
                .or_else(|| item.get("targetSelectionRange"))
                .or_else(|| item.get("targetRange"))?;
            let start = range.get("start")?;
            Some(Location {
                uri,
                line: start.get("line")?.as_u64()? as u32,
                col: start.get("character")?.as_u64()? as u32,
            })
        })
        .collect()
}

/// Parse a `WorkspaceEdit` in either of its shapes: the legacy `changes` map
/// or `documentChanges` (text-document edits only; create/rename/delete file
/// operations are skipped).
pub(crate) fn parse_workspace_edit(v: &Value) -> WorkspaceEdits {
    let mut out: WorkspaceEdits = Vec::new();
    if let Some(changes) = v.get("changes").and_then(|c| c.as_object()) {
        for (uri, edits) in changes {
            out.push((normalize_uri(uri), parse_text_edits(edits)));
        }
    }
    if let Some(doc_changes) = v.get("documentChanges").and_then(|d| d.as_array()) {
        for dc in doc_changes {
            let Some(uri) = dc
                .get("textDocument")
                .and_then(|t| t.get("uri"))
                .and_then(|u| u.as_str())
            else {
                continue;
            };
            if let Some(edits) = dc.get("edits") {
                out.push((normalize_uri(uri), parse_text_edits(edits)));
            }
        }
    }
    out
}

fn parse_command(v: Option<&Value>) -> Option<(String, Value)> {
    let c = v?;
    let name = c.get("command")?.as_str()?.to_string();
    Some((name, c.get("arguments").cloned().unwrap_or(Value::Array(Vec::new()))))
}

/// `(Command | CodeAction)[]`. A bare `Command` is run on the server; an
/// action without its edit is resolved first (see `CodeAction::raw`).
fn parse_code_actions(v: &Value, server: &'static str) -> Vec<CodeAction> {
    let Some(arr) = v.as_array() else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|a| {
            let title = a.get("title")?.as_str()?.to_string();
            // `Command` literal: `command` is a string.
            if let Some(cmd) = a.get("command").and_then(Value::as_str) {
                return Some(CodeAction {
                    title,
                    kind: None,
                    is_preferred: false,
                    edits: Vec::new(),
                    server,
                    command: Some((cmd.to_string(), a.get("arguments").cloned().unwrap_or(Value::Array(Vec::new())))),
                    raw: Value::Null,
                    disabled: None,
                });
            }
            let edits = a.get("edit").map(parse_workspace_edit).unwrap_or_default();
            Some(CodeAction {
                title,
                kind: a.get("kind").and_then(|k| k.as_str()).map(str::to_string),
                is_preferred: a
                    .get("isPreferred")
                    .and_then(|p| p.as_bool())
                    .unwrap_or(false),
                edits,
                server,
                command: parse_command(a.get("command")),
                raw: a.clone(),
                disabled: a.get("disabled").and_then(|d| d.get("reason")).and_then(Value::as_str).map(str::to_string),
            })
        })
        .collect()
}

/// `ColorInformation[]` → swatch hints at each colour's start.
fn parse_document_colors(v: &Value) -> Vec<InlayHint> {
    let Some(arr) = v.as_array() else { return Vec::new() };
    let mut out: Vec<InlayHint> = arr
        .iter()
        .filter_map(|c| {
            let start = c.get("range")?.get("start")?;
            let color = c.get("color")?;
            let ch = |k: &str| (color.get(k).and_then(Value::as_f64).unwrap_or(0.0).clamp(0.0, 1.0) * 255.0).round() as u8;
            Some(InlayHint {
                line: start.get("line")?.as_u64()? as u32,
                col: start.get("character")?.as_u64()? as u32,
                text: SWATCH_TEXT.to_string(),
                color: Some([ch("red"), ch("green"), ch("blue"), ch("alpha")]),
            })
        })
        .collect();
    out.sort_by_key(|h| (h.line, h.col));
    out.dedup_by_key(|h| (h.line, h.col));
    out
}

/// `string | MarkupContent` → text.
fn parse_documentation(v: Option<&Value>) -> Option<String> {
    let v = v?;
    let s = v.as_str().map(str::to_string).or_else(|| v.get("value").and_then(Value::as_str).map(str::to_string))?;
    let s = s.trim().to_string();
    (!s.is_empty()).then_some(s)
}

fn parse_signature_help(v: &Value) -> Option<SignatureInfo> {
    let sigs = v.get("signatures")?.as_array()?;
    let active_sig = v
        .get("activeSignature")
        .and_then(|a| a.as_u64())
        .unwrap_or(0) as usize;
    let sig = sigs.get(active_sig).or_else(|| sigs.first())?;
    let label = sig.get("label")?.as_str()?.to_string();
    let active_param_idx = sig
        .get("activeParameter")
        .or_else(|| v.get("activeParameter"))
        .and_then(|a| a.as_u64())
        .map(|a| a as usize);
    // Parameter labels are either `[start, end]` offsets or a substring.
    let active_param = active_param_idx.and_then(|idx| {
        let p = sig.get("parameters")?.as_array()?.get(idx)?;
        let l = p.get("label")?;
        if let Some(pair) = l.as_array() {
            let a = pair.first()?.as_u64()? as usize;
            let b = pair.get(1)?.as_u64()? as usize;
            return Some((a, b));
        }
        let sub = l.as_str()?;
        let start = label.find(sub)?;
        Some((start, start + sub.len()))
    });
    let doc = sig.get("documentation").and_then(|d| {
        d.as_str()
            .map(str::to_string)
            .or_else(|| d.get("value").and_then(|x| x.as_str()).map(str::to_string))
    });
    Some(SignatureInfo {
        label,
        active_param,
        doc,
    })
}

/// Parse a `TextEdit[]` response. A null or non-array result means the server
/// had nothing to change, which is not an error.
fn parse_text_edits(v: &Value) -> Vec<TextEdit> {
    let Some(arr) = v.as_array() else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|e| {
            let range = e.get("range")?;
            let start = range.get("start")?;
            let end = range.get("end")?;
            Some(TextEdit {
                start_line: start.get("line")?.as_u64()? as u32,
                start_col: start.get("character")?.as_u64()? as u32,
                end_line: end.get("line")?.as_u64()? as u32,
                end_col: end.get("character")?.as_u64()? as u32,
                new_text: e
                    .get("newText")
                    .and_then(|t| t.as_str())
                    .unwrap_or("")
                    .to_string(),
            })
        })
        .collect()
}

/// Parse a `documentSymbol` response into a depth-tagged flat list.
///
/// Servers may answer with either shape: hierarchical `DocumentSymbol[]`
/// (nested `children`, position in `selectionRange`) or legacy flat
/// `SymbolInformation[]` (position in `location.range`). Both are handled.
#[allow(dead_code)]
fn parse_document_symbols(v: &Value, depth: u32, out: &mut Vec<SymbolInfo>) {
    let Some(arr) = v.as_array() else { return };
    for item in arr {
        let name = item
            .get("name")
            .and_then(|n| n.as_str())
            .unwrap_or("")
            .to_string();
        if name.is_empty() {
            continue;
        }
        let kind = item.get("kind").and_then(|k| k.as_u64()).unwrap_or(0) as u32;
        // Prefer `selectionRange` (the identifier) over the full `range`.
        let pos = item
            .get("selectionRange")
            .or_else(|| item.get("range"))
            .or_else(|| item.get("location").and_then(|l| l.get("range")))
            .and_then(|r| r.get("start"));
        let (line, col) = match pos {
            Some(p) => (
                p.get("line").and_then(|l| l.as_u64()).unwrap_or(0) as u32,
                p.get("character").and_then(|c| c.as_u64()).unwrap_or(0) as u32,
            ),
            None => (0, 0),
        };
        out.push(SymbolInfo {
            name,
            detail: item
                .get("detail")
                .and_then(|d| d.as_str())
                .filter(|d| !d.is_empty())
                .map(|d| d.to_string()),
            kind,
            line,
            col,
            depth,
        });
        if let Some(children) = item.get("children") {
            parse_document_symbols(children, depth + 1, out);
        }
    }
}

fn parse_diagnostics(params: &Value, server: &'static str) -> Vec<Diagnostic> {
    let Some(arr) = params.get("diagnostics").and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|d| {
            let range = d.get("range")?;
            let start = range.get("start")?;
            let end = range.get("end")?;
            let code = match d.get("code") {
                Some(Value::String(s)) => Some(s.clone()),
                Some(Value::Number(n)) => Some(n.to_string()),
                _ => None,
            };
            let tags: Vec<u64> = d.get("tags").and_then(Value::as_array).map(|t| t.iter().filter_map(Value::as_u64).collect()).unwrap_or_default();
            Some(Diagnostic {
                start_line: start.get("line")?.as_u64()? as u32,
                start_col: start.get("character")?.as_u64()? as u32,
                end_line: end.get("line")?.as_u64()? as u32,
                end_col: end.get("character")?.as_u64()? as u32,
                severity: d.get("severity").and_then(|s| s.as_u64()).unwrap_or(1) as u32,
                message: d
                    .get("message")
                    .and_then(|m| m.as_str())
                    .unwrap_or("")
                    .to_string(),
                server,
                source: d.get("source").and_then(Value::as_str).map(str::to_string),
                code,
                unnecessary: tags.contains(&1),
                raw: std::sync::Arc::new(d.clone()),
            })
        })
        .collect()
}

/// `InlayHint[]` → our hints, sorted by position. Labels made of parts are
/// joined; `paddingLeft` / `paddingRight` become a space.
fn parse_inlay_hints(v: &Value) -> Vec<InlayHint> {
    let Some(arr) = v.as_array() else { return Vec::new() };
    let mut out: Vec<InlayHint> = arr
        .iter()
        .filter_map(|h| {
            let pos = h.get("position")?;
            let line = pos.get("line")?.as_u64()? as u32;
            let col = pos.get("character")?.as_u64()? as u32;
            let label = h.get("label")?;
            let mut text = match label {
                Value::String(s) => s.clone(),
                Value::Array(parts) => parts.iter().filter_map(|p| p.get("value").and_then(Value::as_str)).collect::<String>(),
                _ => return None,
            };
            // One row only, and nothing that would swallow the line.
            text = text.replace(['\n', '\r', '\t'], " ");
            if text.trim().is_empty() {
                return None;
            }
            if text.chars().count() > 48 {
                text = text.chars().take(47).collect::<String>() + "…";
            }
            if h.get("paddingLeft").and_then(Value::as_bool).unwrap_or(false) {
                text.insert(0, ' ');
            }
            if h.get("paddingRight").and_then(Value::as_bool).unwrap_or(false) {
                text.push(' ');
            }
            Some(InlayHint { line, col, text, color: None })
        })
        .collect();
    out.sort_by_key(|h| (h.line, h.col));
    out
}

fn parse_hover_contents(v: &Value) -> Option<String> {
    let contents = v.get("contents")?;
    if contents.is_null() {
        return None;
    }
    if let Some(s) = contents.as_str() {
        return non_empty(s.to_string());
    }
    if let Some(s) = contents.get("value").and_then(|v| v.as_str()) {
        return non_empty(s.to_string());
    }
    if let Some(arr) = contents.as_array() {
        let mut out = String::new();
        for item in arr {
            if let Some(s) = item.as_str() {
                if !out.is_empty() {
                    out.push_str("\n\n");
                }
                out.push_str(s);
            } else if let Some(s) = item.get("value").and_then(|v| v.as_str()) {
                if !out.is_empty() {
                    out.push_str("\n\n");
                }
                out.push_str(s);
            }
        }
        return non_empty(out);
    }
    None
}

fn non_empty(s: String) -> Option<String> {
    if s.trim().is_empty() {
        None
    } else {
        Some(s)
    }
}

fn parse_completion_items(v: &Value, server: &'static str) -> Vec<CompletionItem> {
    let arr = if let Some(arr) = v.as_array() {
        arr
    } else if let Some(arr) = v.get("items").and_then(|a| a.as_array()) {
        arr
    } else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|item| {
            let label = item.get("label")?.as_str()?.to_string();
            // What to insert: the text edit if there is one, else
            // `insertText`, else the label.
            let edit = item.get("textEdit");
            let raw = edit
                .and_then(|e| e.get("newText"))
                .and_then(Value::as_str)
                .or_else(|| item.get("insertText").and_then(Value::as_str))
                .unwrap_or(&label);
            // A plain edit has `range`; an insert/replace edit has both, and
            // they start at the same place.
            let replace_start = edit
                .and_then(|e| e.get("range").or_else(|| e.get("insert")))
                .and_then(|r| r.get("start"))
                .and_then(|p| Some((p.get("line")?.as_u64()? as u32, p.get("character")?.as_u64()? as u32)));
            let is_snippet = item.get("insertTextFormat").and_then(Value::as_u64) == Some(2);
            let (insert_text, caret, stops) = if is_snippet { expand_snippet_stops(raw) } else { (raw.to_string(), None, Vec::new()) };
            let detail = item
                .get("detail")
                .and_then(Value::as_str)
                .or_else(|| item.get("labelDetails").and_then(|d| d.get("description").or_else(|| d.get("detail"))).and_then(Value::as_str))
                .map(str::to_string);
            Some(CompletionItem {
                filter_text: item.get("filterText").and_then(Value::as_str).unwrap_or(&label).to_string(),
                sort_text: item.get("sortText").and_then(Value::as_str).unwrap_or(&label).to_string(),
                insert_text,
                caret,
                stops,
                detail,
                kind: item.get("kind").and_then(|k| k.as_u64()).unwrap_or(1) as u32,
                replace_start,
                additional_edits: item.get("additionalTextEdits").map(parse_text_edits).unwrap_or_default(),
                server,
                raw: Some(item.clone()),
                documentation: parse_documentation(item.get("documentation")),
                command: parse_command(item.get("command")),
                label,
            })
        })
        .collect()
}

fn parse_first_location(v: &Value) -> Option<(String, u32, u32)> {
    fn from_location(loc: &Value) -> Option<(String, u32, u32)> {
        let uri = normalize_uri(loc.get("uri").and_then(|u| u.as_str())?);
        let range = loc.get("range")?;
        let start = range.get("start")?;
        let line = start.get("line")?.as_u64()? as u32;
        let col = start.get("character")?.as_u64()? as u32;
        Some((uri, line, col))
    }
    fn from_location_link(link: &Value) -> Option<(String, u32, u32)> {
        let uri = normalize_uri(link.get("targetUri").and_then(|u| u.as_str())?);
        let range = link
            .get("targetSelectionRange")
            .or_else(|| link.get("targetRange"))?;
        let start = range.get("start")?;
        let line = start.get("line")?.as_u64()? as u32;
        let col = start.get("character")?.as_u64()? as u32;
        Some((uri, line, col))
    }

    if v.is_null() {
        return None;
    }
    if let Some(arr) = v.as_array() {
        for item in arr {
            if let Some(loc) = from_location(item) {
                return Some(loc);
            }
            if let Some(loc) = from_location_link(item) {
                return Some(loc);
            }
        }
        return None;
    }
    from_location(v).or_else(|| from_location_link(v))
}

/// `file://` URI for a path, percent-encoded the way VS Code's `vscode-uri`
/// does it (everything but unreserved characters and `/`), which is what
/// most servers send back — so a path with a space, `@` or `é` round-trips.
pub fn path_to_file_uri(p: &Path) -> String {
    let s = p.to_string_lossy().replace('\\', "/");
    let mut out = String::with_capacity(s.len() + 8);
    out.push_str(if s.starts_with('/') { "file://" } else { "file:///" });
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b'/') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// The path a `file://` URI names (percent-decoded; `file://localhost/`
/// accepted).
pub fn file_uri_to_path(uri: &str) -> Option<std::path::PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let rest = rest.strip_prefix("localhost").unwrap_or(rest);
    let b = rest.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let hex = |c: u8| (c as char).to_digit(16);
            if let (Some(h), Some(l)) = (b.get(i + 1).copied().and_then(hex), b.get(i + 2).copied().and_then(hex)) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        Some(std::path::PathBuf::from(std::ffi::OsString::from_vec(out)))
    }
    #[cfg(not(unix))]
    {
        Some(std::path::PathBuf::from(String::from_utf8_lossy(&out).into_owned()))
    }
}

/// Character column `col` of `line` as an LSP column (UTF-16 code units).
/// A document change as one LSP range edit: `start`/`end` are (line,
/// UTF-16 column) in the old text, `text` replaces that range.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextChange {
    pub start: (u32, u32),
    pub end: (u32, u32),
    pub text: String,
}

impl TextChange {
    /// The single edit turning `old` into `new` (their common prefix and
    /// suffix kept). Costs a scan of both texts, no allocation beyond the
    /// replacement — far cheaper than serialising the whole document.
    pub fn between(old: &str, new: &str) -> TextChange {
        let (ob, nb) = (old.as_bytes(), new.as_bytes());
        let mut pre = common_prefix(ob, nb);
        while !old.is_char_boundary(pre) || !new.is_char_boundary(pre) {
            pre -= 1;
        }
        let max_suf = ob.len().min(nb.len()) - pre;
        let mut suf = common_suffix(&ob[pre..], &nb[pre..]).min(max_suf);
        while !old.is_char_boundary(ob.len() - suf) || !new.is_char_boundary(nb.len() - suf) {
            suf -= 1;
        }
        // The end in the old text from the start: only the replaced part
        // is scanned again (a keystroke in a 1 MB file read it all twice).
        let start = lsp_position(old, pre);
        let old_end = ob.len() - suf;
        let removed = &old[pre..old_end];
        let end = match removed.rfind('\n') {
            None => (start.0, start.1 + removed.encode_utf16().count() as u32),
            Some(i) => (start.0 + removed.bytes().filter(|&b| b == b'\n').count() as u32, removed[i + 1..].encode_utf16().count() as u32),
        };
        TextChange { start, end, text: new[pre..nb.len() - suf].to_string() }
    }
}

/// Length of the common prefix of `a` and `b`, compared a block at a time.
fn common_prefix(a: &[u8], b: &[u8]) -> usize {
    const BLOCK: usize = 64;
    let n = a.len().min(b.len());
    let mut i = 0;
    while i + BLOCK <= n && a[i..i + BLOCK] == b[i..i + BLOCK] {
        i += BLOCK;
    }
    i + a[i..n].iter().zip(&b[i..n]).take_while(|(x, y)| x == y).count()
}

/// Length of the common suffix of `a` and `b`, compared a block at a time.
fn common_suffix(a: &[u8], b: &[u8]) -> usize {
    const BLOCK: usize = 64;
    let n = a.len().min(b.len());
    let (mut i, (la, lb)) = (0, (a.len(), b.len()));
    while i + BLOCK <= n && a[la - i - BLOCK..la - i] == b[lb - i - BLOCK..lb - i] {
        i += BLOCK;
    }
    i + a[..la - i].iter().rev().zip(b[..lb - i].iter().rev()).take_while(|(x, y)| x == y).count()
}

/// (line, UTF-16 column) of byte offset `at` (a char boundary) in `text`.
fn lsp_position(text: &str, at: usize) -> (u32, u32) {
    let before = &text[..at];
    let line = before.bytes().filter(|&b| b == b'\n').count() as u32;
    let line_start = before.rfind('\n').map(|i| i + 1).unwrap_or(0);
    let col = text[line_start..at].chars().map(|c| c.len_utf16() as u32).sum();
    (line, col)
}

pub fn char_to_utf16_col(line: &str, col: usize) -> u32 {
    if line.is_ascii() {
        return col as u32;
    }
    line.chars().take(col).map(|c| c.len_utf16() as u32).sum()
}

/// An LSP column (UTF-16 code units) on `line` as a character column.
pub fn utf16_to_char_col(line: &str, col16: u32) -> u32 {
    if line.is_ascii() {
        return col16;
    }
    let mut units = 0u32;
    let mut chars = 0u32;
    for c in line.chars() {
        if units >= col16 {
            break;
        }
        units += c.len_utf16() as u32;
        chars += 1;
    }
    // Past the end of the line: keep the overshoot (callers clamp).
    chars + col16.saturating_sub(units)
}

/// A server's URI in the form the editor uses for open files (servers
/// differ in what they percent-encode).
pub fn normalize_uri(uri: &str) -> String {
    match file_uri_to_path(uri) {
        Some(p) => path_to_file_uri(&p),
        None => uri.to_string(),
    }
}

/// Whether two URIs name the same file.
pub fn same_uri(a: &str, b: &str) -> bool {
    a == b || (a.starts_with("file:") && b.starts_with("file:") && file_uri_to_path(a) == file_uri_to_path(b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_change_matches_a_plain_scan_on_random_edits() {
        // The block-wise scan and the end worked out from the start give
        // what scanning both texts byte by byte gives.
        fn plain(old: &str, new: &str) -> TextChange {
            let (ob, nb) = (old.as_bytes(), new.as_bytes());
            let mut pre = ob.iter().zip(nb).take_while(|(a, b)| a == b).count();
            while !old.is_char_boundary(pre) || !new.is_char_boundary(pre) {
                pre -= 1;
            }
            let max_suf = ob.len().min(nb.len()) - pre;
            let mut suf = ob.iter().rev().zip(nb.iter().rev()).take(max_suf).take_while(|(a, b)| a == b).count();
            while !old.is_char_boundary(ob.len() - suf) || !new.is_char_boundary(nb.len() - suf) {
                suf -= 1;
            }
            TextChange { start: lsp_position(old, pre), end: lsp_position(old, ob.len() - suf), text: new[pre..nb.len() - suf].to_string() }
        }
        let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut rnd = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n.max(1) as u64) as usize
        };
        let pieces = ["a", "\n", "é", "😀", "  ", "x\ny", "\r\n", "abcdefghijklmnopqrstuvwxyz0123456789"];
        let mut text: String = (0..300).map(|i| pieces[i % pieces.len()]).collect();
        for _ in 0..600 {
            let chars: Vec<char> = text.chars().collect();
            let at = rnd(chars.len() + 1);
            let del = if rnd(3) == 0 { rnd(40).min(chars.len() - at) } else { 0 };
            let ins: String = (0..rnd(4)).map(|_| pieces[rnd(pieces.len())]).collect();
            let new: String = chars[..at].iter().collect::<String>() + &ins + &chars[at + del..].iter().collect::<String>();
            assert_eq!(TextChange::between(&text, &new), plain(&text, &new), "{text:?} -> {new:?}");
            text = new;
        }
    }

    #[test]
    fn text_change_is_the_minimal_range() {
        use super::TextChange;
        let c = TextChange::between("fn a() {}\nfn b() {}\n", "fn a() {}\nfn bc() {}\n");
        assert_eq!(c, TextChange { start: (1, 4), end: (1, 4), text: "c".into() });
        let c = TextChange::between("x\nyé😀z\n", "x\nyé😀\n");
        assert_eq!(c, TextChange { start: (1, 4), end: (1, 5), text: "".into() });
        let c = TextChange::between("aé", "aè");
        assert_eq!(c, TextChange { start: (0, 1), end: (0, 2), text: "è".into() });
        let c = TextChange::between("same", "same");
        assert_eq!(c, TextChange { start: (0, 4), end: (0, 4), text: "".into() });
    }

    #[test]
    fn utf16_columns_round_trip() {
        let line = "let s = \"😀x\"; // é";
        let x = line.chars().position(|c| c == 'x').unwrap();
        assert_eq!(char_to_utf16_col(line, x), x as u32 + 1);
        assert_eq!(utf16_to_char_col(line, x as u32 + 1), x as u32);
        assert_eq!(char_to_utf16_col("abc", 2), 2);
        let n = line.chars().count();
        assert_eq!(utf16_to_char_col(line, char_to_utf16_col(line, n)), n as u32);
    }

    #[test]
    fn uris_are_percent_encoded_and_compared_decoded() {
        let p = std::path::Path::new("/Users/me/My Project/@scope/é.ts");
        let u = path_to_file_uri(p);
        assert_eq!(u, "file:///Users/me/My%20Project/%40scope/%C3%A9.ts");
        assert_eq!(file_uri_to_path(&u).unwrap(), p);
        assert!(same_uri(&u, "file:///Users/me/My%20Project/@scope/%c3%a9.ts"));
        assert_eq!(normalize_uri("file:///Users/me/My%20Project/@scope/é.ts"), u);
    }

    #[test]
    fn snippets_expand_to_text_and_first_stop() {
        assert_eq!(expand_snippet("scale(${1:factor})$0"), ("scale(factor)".to_string(), Some((6, 6))));
        assert_eq!(expand_snippet("println!(\"$0\")"), ("println!(\"\")".to_string(), Some((10, 0))));
        assert_eq!(expand_snippet("plain"), ("plain".to_string(), None));
        // Later stops in visiting order: $2, $3, then $0; a repeated number
        // stops once.
        let (text, caret, later) = expand_snippet_stops("for (${1:i} = 0; $1 < ${2:n}; $1++) {\n\t$0\n}");
        assert_eq!(text, "for (i = 0;  < n; ++) {\n\t\n}");
        assert_eq!(caret, Some((5, 1)));
        assert_eq!(later, vec![(15, 1), (25, 0)]);
        // No `$0`: the last Tab goes to the end of the snippet.
        assert_eq!(expand_snippet_stops("log(${1:x}, $2)").2, vec![(7, 0), (8, 0)]);
        // Nothing further when the only stop is the final caret, or the
        // last placeholder already sits at the end.
        assert!(expand_snippet_stops("log($0)").2.is_empty());
        assert_eq!(expand_snippet_stops("let $1 = $2").2, vec![(7, 0)]);
        assert!(expand_snippet_stops("plain").2.is_empty());
        assert_eq!(expand_snippet("a\\$b ${2:x} ${1|one,two|}"), ("a$b x one".to_string(), Some((6, 3))));
        assert_eq!(expand_snippet("if ${1:cond} {\n    $0\n}").0, "if cond {\n    \n}");
    }

    #[test]
    fn completion_items_use_text_edits_and_ranking_keys() {
        let v = serde_json::json!({ "isIncomplete": true, "items": [
            { "label": "scale(…)", "kind": 3, "insertTextFormat": 2, "filterText": "scale", "sortText": "7fffffff",
              "textEdit": { "newText": "scale(${1:factor})$0", "insert": { "start": { "line": 3, "character": 10 }, "end": { "line": 3, "character": 12 } },
                            "replace": { "start": { "line": 3, "character": 10 }, "end": { "line": 3, "character": 14 } } },
              "additionalTextEdits": [ { "range": { "start": { "line": 0, "character": 0 }, "end": { "line": 0, "character": 0 } }, "newText": "use util::scale;\n" } ] },
            { "label": "radius" }
        ]});
        let items = parse_completion_items(&v, "test");
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].insert_text, "scale(factor)");
        assert_eq!(items[0].caret, Some((6, 6)));
        assert_eq!(items[0].filter_text, "scale");
        assert_eq!(items[0].replace_start, Some((3, 10)));
        assert_eq!(items[0].additional_edits.len(), 1);
        assert_eq!((items[1].insert_text.as_str(), items[1].filter_text.as_str()), ("radius", "radius"));
    }
}
