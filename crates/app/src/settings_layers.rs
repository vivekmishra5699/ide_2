//! Settings as layered JSON: the user's `settings.json`, its `"[language]"`
//! blocks, the project's `.ide2/settings.json` (and its blocks), and
//! `.editorconfig`, merged in that order over the defaults and then read
//! into `Settings`.
//!
//! The files are JSON with comments and trailing commas (as VS Code's are).
//! Reading never loses a file: a syntax error keeps the last good copy and
//! reports the line and column; a value of the wrong type drops only that
//! key (it falls back to its default). Writing edits the file's text in
//! place, one key at a time, so comments, key order and keys this version
//! doesn't know survive.
//!
//! `SettingsStore::settings_for(path)` is the one way to ask "which settings
//! apply to this file"; answers are cached per file until a layer changes.
//! Keys are matched by name, so a key added to `Settings` by anyone works in
//! every layer without changes here.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Map, Value};

use crate::settings::{Settings, SCHEMA};

// ---------------------------------------------------------------------------
// JSON with comments

/// Where a settings file stops being JSON (1-based, like the editor's
/// gutter).
#[derive(Debug, Clone, PartialEq)]
pub struct SyntaxError {
    pub line: usize,
    pub column: usize,
    pub message: String,
}

impl std::fmt::Display for SyntaxError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "line {}, column {}: {}", self.line, self.column, self.message)
    }
}

/// `src` with comments, trailing commas and a byte-order mark replaced by
/// spaces (newlines kept), so it parses as plain JSON and every byte keeps
/// its position: errors point at the user's own line and column, and spans
/// found in the result are spans of the original. Also returns where the
/// trailing commas were.
pub fn blank_jsonc(src: &str) -> (String, Vec<usize>) {
    let b = src.as_bytes();
    let mut out = b.to_vec();
    let mut trailing = Vec::new();
    let mut pending_comma: Option<usize> = None;
    let mut i = 0;
    if src.starts_with('\u{feff}') {
        out[..3].fill(b' ');
        i = 3;
    }
    while i < b.len() {
        match b[i] {
            b'"' => {
                pending_comma = None;
                i += 1;
                while i < b.len() {
                    match b[i] {
                        b'\\' => i += 2,
                        b'"' => {
                            i += 1;
                            break;
                        }
                        _ => i += 1,
                    }
                }
                continue;
            }
            b'/' if b.get(i + 1) == Some(&b'/') => {
                while i < b.len() && b[i] != b'\n' {
                    out[i] = b' ';
                    i += 1;
                }
                continue;
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                let start = i;
                i += 2;
                while i < b.len() && !(b[i] == b'*' && b.get(i + 1) == Some(&b'/')) {
                    i += 1;
                }
                i = (i + 2).min(b.len());
                for o in &mut out[start..i] {
                    if *o != b'\n' && *o != b'\r' {
                        *o = b' ';
                    }
                }
                continue;
            }
            b',' => pending_comma = Some(i),
            b' ' | b'\t' | b'\n' | b'\r' => {}
            b'}' | b']' => {
                if let Some(p) = pending_comma.take() {
                    out[p] = b' ';
                    trailing.push(p);
                }
            }
            _ => pending_comma = None,
        }
        i += 1;
    }
    // Only ASCII bytes were replaced, and whole characters at that (a
    // comment's multi-byte characters are blanked byte by byte, all of
    // them), so this is still UTF-8.
    (String::from_utf8(out).unwrap_or_default(), trailing)
}

/// Parse a settings file. An empty file is an empty object; anything but an
/// object at the top is an error.
pub fn parse_object(src: &str) -> Result<Map<String, Value>, SyntaxError> {
    let (clean, _) = blank_jsonc(src);
    if clean.trim().is_empty() {
        return Ok(Map::new());
    }
    match serde_json::from_str::<Value>(&clean) {
        Ok(Value::Object(m)) => Ok(m),
        Ok(_) => Err(SyntaxError { line: 1, column: 1, message: "the file must hold one object: { \u{2026} }".into() }),
        Err(e) => {
            let full = e.to_string();
            let message = match full.rfind(" at line ") {
                Some(i) => full[..i].to_string(),
                None => full,
            };
            Err(SyntaxError { line: e.line().max(1), column: e.column().max(1), message })
        }
    }
}

/// One member of the top-level object, as byte spans of the file.
#[derive(Debug)]
struct Member {
    key: String,
    key_start: usize,
    value_start: usize,
    value_end: usize,
    /// A comma right after the value (not a trailing one, which the blanked
    /// text no longer has).
    comma: bool,
}

struct TopObject {
    open: usize,
    close: usize,
    members: Vec<Member>,
}

fn skip_ws(b: &[u8], mut i: usize) -> usize {
    while i < b.len() && matches!(b[i], b' ' | b'\t' | b'\n' | b'\r') {
        i += 1;
    }
    i
}

fn skip_string(b: &[u8], mut i: usize) -> usize {
    i += 1;
    while i < b.len() {
        match b[i] {
            b'\\' => i += 2,
            b'"' => return i + 1,
            _ => i += 1,
        }
    }
    b.len()
}

fn skip_value(b: &[u8], i: usize) -> usize {
    match b.get(i) {
        Some(b'"') => skip_string(b, i),
        Some(b'{' | b'[') => {
            let mut depth = 0usize;
            let mut j = i;
            while j < b.len() {
                match b[j] {
                    b'"' => {
                        j = skip_string(b, j);
                        continue;
                    }
                    b'{' | b'[' => depth += 1,
                    b'}' | b']' => {
                        depth -= 1;
                        if depth == 0 {
                            return j + 1;
                        }
                    }
                    _ => {}
                }
                j += 1;
            }
            b.len()
        }
        _ => {
            let mut j = i;
            while j < b.len() && !matches!(b[j], b',' | b'}' | b']' | b' ' | b'\t' | b'\n' | b'\r') {
                j += 1;
            }
            j
        }
    }
}

/// The top-level members of a blanked (already valid) JSON object.
fn scan_top(clean: &str) -> Option<TopObject> {
    let b = clean.as_bytes();
    let open = skip_ws(b, 0);
    if b.get(open) != Some(&b'{') {
        return None;
    }
    let mut members = Vec::new();
    let mut i = open + 1;
    loop {
        i = skip_ws(b, i);
        match b.get(i)? {
            b'}' => return Some(TopObject { open, close: i, members }),
            b'"' => {
                let key_start = i;
                let key_end = skip_string(b, i);
                let key: String = serde_json::from_str(&clean[key_start..key_end]).ok()?;
                i = skip_ws(b, key_end);
                if b.get(i) != Some(&b':') {
                    return None;
                }
                let value_start = skip_ws(b, i + 1);
                let value_end = skip_value(b, value_start);
                i = skip_ws(b, value_end);
                let comma = b.get(i) == Some(&b',');
                if comma {
                    i += 1;
                }
                members.push(Member { key, key_start, value_start, value_end, comma });
            }
            _ => return None,
        }
    }
}

/// A value as it is written into the file at `indent` (nested lines
/// indented to match).
fn format_value(v: &Value, indent: &str) -> String {
    match v {
        Value::Array(a) if a.iter().all(|x| !x.is_object() && !x.is_array()) && serde_json::to_string(v).map_or(0, |s| s.len()) <= 72 => {
            // Short lists of scalars stay on one line: ["a", "b"].
            let items: Vec<String> = a.iter().map(|x| serde_json::to_string(x).unwrap_or_default()).collect();
            format!("[{}]", items.join(", "))
        }
        Value::Array(_) | Value::Object(_) => serde_json::to_string_pretty(v).unwrap_or_default().replace('\n', &format!("\n{indent}")),
        _ => serde_json::to_string(v).unwrap_or_default(),
    }
}

/// Set top-level `key` to `value` in the text of a settings file, changing
/// nothing else: the value is replaced where it stands, or the key is added
/// at the end of the object. Comments, order and other keys are kept. Fails
/// (and the caller must not write) when the text isn't valid JSONC.
pub fn set_top_level(src: &str, key: &str, value: &Value) -> Result<String, SyntaxError> {
    parse_object(src)?;
    let (clean, trailing) = blank_jsonc(src);
    let Some(top) = scan_top(&clean) else {
        // An empty (or all-comment) file.
        let mut out = src.trim_end().to_string();
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&format!("{{\n  {}: {}\n}}\n", serde_json::to_string(key).unwrap_or_default(), format_value(value, "  ")));
        return Ok(out);
    };
    let indent = top
        .members
        .first()
        .and_then(|m| {
            let line_start = clean[..m.key_start].rfind('\n').map_or(0, |i| i + 1);
            let lead = &clean[line_start..m.key_start];
            (line_start > top.open && lead.chars().all(|c| c == ' ' || c == '\t')).then(|| lead.to_string())
        })
        .unwrap_or_else(|| "  ".to_string());
    let text = format_value(value, &indent);
    let mut out = src.to_string();
    if let Some(m) = top.members.iter().rev().find(|m| m.key == key) {
        out.replace_range(m.value_start..m.value_end, &text);
        return Ok(out);
    }
    let member = format!("{indent}{}: {text}", serde_json::to_string(key).unwrap_or_default());
    let line_start = clean[..top.close].rfind('\n').map_or(0, |i| i + 1);
    if line_start > top.open && clean[line_start..top.close].trim().is_empty() {
        out.insert_str(line_start, &format!("{member}\n"));
    } else {
        out.insert_str(top.close, &format!("\n{member}\n"));
    }
    if let Some(last) = top.members.last() {
        let has_trailing = trailing.iter().any(|&p| p >= last.value_end && p < top.close);
        if !last.comma && !has_trailing {
            out.insert(last.value_end, ',');
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Layers

/// One settings file split into its top-level keys and its `"[lang]"`
/// blocks (VS Code's form; `"[javascript][typescript]"` names several).
#[derive(Debug, Clone, Default)]
pub struct FileLayer {
    pub top: Map<String, Value>,
    pub langs: Vec<(Vec<String>, Map<String, Value>)>,
}

/// The language names of a `"[a][b]"` key, lowercased; `None` for a plain
/// key.
fn lang_key(k: &str) -> Option<Vec<String>> {
    let inner = k.strip_prefix('[')?.strip_suffix(']')?;
    let names: Vec<String> = inner.split("][").map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty()).collect();
    (!names.is_empty()).then_some(names)
}

impl FileLayer {
    pub fn from_object(obj: &Map<String, Value>) -> Self {
        let mut layer = FileLayer::default();
        for (k, v) in obj {
            match (lang_key(k), v) {
                (Some(names), Value::Object(block)) => layer.langs.push((names, block.clone())),
                (Some(_), _) => {}
                (None, _) => {
                    layer.top.insert(k.clone(), v.clone());
                }
            }
        }
        layer
    }

    /// The blocks that apply to a file of these languages, merged in file
    /// order.
    pub fn lang_block(&self, langs: &[&str]) -> Map<String, Value> {
        let mut m = Map::new();
        for (names, block) in &self.langs {
            if names.iter().any(|n| langs.contains(&n.as_str())) {
                merge(&mut m, block);
            }
        }
        m
    }
}

/// `over` on top of `base`: objects merge key by key (so a future nested
/// setting can be overridden one field at a time), everything else
/// replaces.
pub fn merge(base: &mut Map<String, Value>, over: &Map<String, Value>) {
    for (k, v) in over {
        match (base.get_mut(k), v) {
            (Some(Value::Object(b)), Value::Object(o)) => merge(b, o),
            _ => {
                base.insert(k.clone(), v.clone());
            }
        }
    }
}

/// Every setting at its default, as JSON.
pub fn defaults_object() -> Map<String, Value> {
    match serde_json::to_value(Settings::default()) {
        Ok(Value::Object(m)) => m,
        _ => Map::new(),
    }
}

/// Drop the keys of `layer` whose values `Settings` can't take (wrong type,
/// or a number outside the settings page's range); each one dropped is
/// described in the returned list. Keys `Settings` doesn't know are kept:
/// they may belong to a newer version or another tool.
pub fn sanitize(layer: &mut Map<String, Value>, defaults: &Map<String, Value>, file: &str) -> Vec<String> {
    let mut problems = Vec::new();
    let keys: Vec<String> = layer.keys().cloned().collect();
    for k in keys {
        if !defaults.contains_key(&k) {
            continue;
        }
        let v = layer[&k].clone();
        let mut probe = defaults.clone();
        probe.insert(k.clone(), v.clone());
        let problem = match serde_json::from_value::<Settings>(Value::Object(probe)) {
            Err(e) => Some(friendly_type_error(&e.to_string())),
            Ok(_) => SCHEMA.iter().find(|d| d.id == k).and_then(|d| match (d.control, v.as_f64()) {
                (crate::settings::Control::Number { min, max, .. }, Some(n)) if n < min as f64 || n > max as f64 => Some(format!("must be between {min} and {max}")),
                _ => None,
            }),
        };
        if let Some(p) = problem {
            let shown = serde_json::to_string(&defaults[&k]).unwrap_or_default();
            problems.push(format!("{file}: \u{201c}{k}\u{201d} {p}; using {shown}"));
            layer.remove(&k);
        }
    }
    problems
}

/// serde's "invalid type: string \"big\", expected f32" in words.
fn friendly_type_error(msg: &str) -> String {
    let found = msg.strip_prefix("invalid type: ").and_then(|r| r.split_once(", expected")).map(|(f, _)| f.to_string());
    let want = if msg.contains("expected f32") || msg.contains("expected f64") || msg.contains("expected u32") || msg.contains("expected u64") || msg.contains("expected i32") || msg.contains("expected i64") {
        "should be a number"
    } else if msg.contains("expected a boolean") {
        "should be true or false"
    } else if msg.contains("expected a string") {
        "should be a string in quotes"
    } else if msg.contains("expected a sequence") {
        "should be a list [ \u{2026} ]"
    } else {
        return msg.to_string();
    };
    match found {
        Some(f) => format!("{want}, not {f}"),
        None => want.to_string(),
    }
}

/// Read merged JSON into `Settings`. The layers were sanitized, so this
/// can't fail; if it somehow does, the defaults win rather than a panic.
pub fn settings_from(obj: &Map<String, Value>) -> Settings {
    serde_json::from_value(Value::Object(obj.clone())).unwrap_or_else(|e| {
        tracing::warn!("settings: merged layers did not deserialize ({e}); using defaults");
        Settings::default()
    })
}

// ---------------------------------------------------------------------------
// Project level

/// Setting ids a project's `.ide2/settings.json` may never set: anything
/// that would let a cloned repository start a program, download and run
/// one, send data somewhere, or change how the AI agents act. Matched as
/// exact ids and as parts of ids, so settings added later (a server binary
/// path, a proxy, an API URL) are refused without being listed here.
pub const PROJECT_DENIED: &[&str] = &[
    "extension_host",
    "lsp_auto_install",
    "typescript_server",
    "ts_syntax_server",
    "ts_type_acquisition",
    "eslint",
    "tailwind",
    "claude_model",
    "claude_mode",
    "claude_effort",
    // Which Claude model writes commit messages (and what it costs).
    "git_ai_model",
    // … and answers the inline assistant.
    "inline_assist_model",
    "sidebar_visible",
];
/// Parts of ids refused at project level (see `PROJECT_DENIED`).
pub const PROJECT_DENIED_PARTS: &[&str] = &[
    "binary", "command", "path", "args", "env", "shell", "url", "endpoint", "proxy", "token", "secret", "password", "api_key", "install", "server", "extension",
    "copilot", "claude", "trust", "exec", "script", "provider",
];
/// Ids a project may only switch off (a repository may keep its files from
/// being sent to Copilot, or decline format-on-save, but not switch on what
/// sends data or runs the project's own formatter binary on save).
pub const PROJECT_OFF_ONLY: &[&str] = &["inline_completions", "format_on_save"];
/// Lists a project may only add to (its own exclusions join the user's).
pub const PROJECT_APPEND_ONLY: &[&str] = &["inline_completions_disabled_globs"];

pub fn project_key_allowed(key: &str) -> bool {
    if PROJECT_OFF_ONLY.contains(&key) || PROJECT_APPEND_ONLY.contains(&key) {
        return true;
    }
    !PROJECT_DENIED.contains(&key) && !PROJECT_DENIED_PARTS.iter().any(|p| key.contains(p))
}

/// Remove what a project may not set from one of its layers (top level or a
/// language block); returns the ids removed. Append-only lists get the
/// user's own entries in front, so the project can only add.
pub fn filter_project(layer: &mut Map<String, Value>, user: &Map<String, Value>) -> Vec<String> {
    let mut ignored = Vec::new();
    let keys: Vec<String> = layer.keys().cloned().collect();
    for k in keys {
        let v = &layer[&k];
        let ok = if PROJECT_OFF_ONLY.contains(&k.as_str()) {
            v == &Value::Bool(false)
        } else {
            project_key_allowed(&k)
        };
        if !ok {
            layer.remove(&k);
            ignored.push(k);
            continue;
        }
        if PROJECT_APPEND_ONLY.contains(&k.as_str()) {
            let mut all: Vec<Value> = user.get(&k).and_then(|u| u.as_array()).cloned().unwrap_or_else(|| defaults_object().get(&k).and_then(|d| d.as_array()).cloned().unwrap_or_default());
            for x in layer[&k].as_array().cloned().unwrap_or_default() {
                if !all.contains(&x) {
                    all.push(x);
                }
            }
            layer.insert(k, Value::Array(all));
        }
    }
    ignored
}

// ---------------------------------------------------------------------------
// Languages

/// VS Code's language ids for a file, the ones `"[id]"` blocks name. A few
/// files answer to two (`.tsx` is `typescriptreact`, and `[typescript]`
/// applies to it too, as people expect).
pub fn language_ids(path: &Path) -> Vec<&'static str> {
    // The language picked for the file (status bar picker, `#!` line).
    if ide_lsp_client::registry::language_override(path).is_some() {
        let p = ide_lsp_client::registry::path_for_language(path);
        if p.as_ref() != path {
            return language_ids(&p);
        }
    }
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    match name {
        "Makefile" | "makefile" | "GNUmakefile" => return vec!["makefile"],
        "Dockerfile" => return vec!["dockerfile"],
        "CMakeLists.txt" => return vec!["cmake"],
        _ => {}
    }
    if name.starts_with("Dockerfile.") {
        return vec!["dockerfile"];
    }
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "rs" => vec!["rust"],
        "ts" | "mts" | "cts" => vec!["typescript"],
        "tsx" => vec!["typescriptreact", "typescript"],
        "js" | "mjs" | "cjs" => vec!["javascript"],
        "jsx" => vec!["javascriptreact", "javascript"],
        "py" | "pyi" | "pyw" => vec!["python"],
        "go" => vec!["go"],
        "c" | "h" => vec!["c"],
        "cpp" | "hpp" | "cc" | "cxx" | "hh" | "hxx" => vec!["cpp"],
        "m" => vec!["objective-c"],
        "mm" => vec!["objective-cpp"],
        "dart" => vec!["dart"],
        "md" | "markdown" => vec!["markdown"],
        "mdx" => vec!["mdx", "markdown"],
        "json" => vec!["json"],
        "jsonc" => vec!["jsonc", "json"],
        "yaml" | "yml" => vec!["yaml"],
        "toml" => vec!["toml"],
        "html" | "htm" => vec!["html"],
        "css" => vec!["css"],
        "scss" => vec!["scss"],
        "less" => vec!["less"],
        "vue" => vec!["vue"],
        "svelte" => vec!["svelte"],
        "astro" => vec!["astro"],
        "sh" | "bash" | "zsh" => vec!["shellscript"],
        "mk" => vec!["makefile"],
        "lua" => vec!["lua"],
        "rb" => vec!["ruby"],
        "java" => vec!["java"],
        "kt" | "kts" => vec!["kotlin"],
        "swift" => vec!["swift"],
        "php" => vec!["php"],
        "sql" => vec!["sql"],
        "xml" | "svg" | "plist" => vec!["xml"],
        "txt" | "text" => vec!["plaintext"],
        "zig" => vec!["zig"],
        "ex" | "exs" => vec!["elixir"],
        "cs" => vec!["csharp"],
        _ => vec![],
    }
}

// ---------------------------------------------------------------------------
// The store

/// Where one value shown on the settings page comes from, when not the
/// user's own top level.
#[derive(Debug, Clone, PartialEq)]
pub struct Override {
    pub id: String,
    /// "Project", "[python]", "Project [python]", ".editorconfig".
    pub source: String,
    pub value: Value,
}

/// What a reload found: messages for the user (a syntax error with its
/// line and column, keys that fell back to their defaults, keys a project
/// may not set).
#[derive(Debug, Default)]
pub struct ReloadReport {
    pub changed: bool,
    pub syntax_error: Option<String>,
    pub problems: Vec<String>,
}

pub struct SettingsStore {
    user_path: PathBuf,
    /// The user's file as last read successfully (sanitized).
    user: FileLayer,
    /// The user's file's last syntax error, while it lasts.
    pub user_error: Option<SyntaxError>,
    project_root: Option<PathBuf>,
    project: FileLayer,
    pub project_error: Option<SyntaxError>,
    /// Keys the project file set that were refused.
    pub project_ignored: Vec<String>,
    defaults: Map<String, Value>,
    /// Per-file answers; emptied whenever a layer changes, or the global
    /// settings they were built on (`seen_global`).
    cache: RefCell<HashMap<PathBuf, (Arc<Settings>, Arc<Map<String, Value>>)>>,
    seen_global: RefCell<Option<Settings>>,
    editorconfig: RefCell<crate::editorconfig::Cache>,
    /// Bumped on every change of any layer.
    pub generation: u64,
}

pub fn project_settings_path(root: &Path) -> PathBuf {
    root.join(".ide2").join("settings.json")
}

fn file_label(path: &Path, root: Option<&Path>) -> String {
    match root.and_then(|r| path.strip_prefix(r).ok()) {
        Some(rel) => rel.display().to_string(),
        None => path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(),
    }
}

impl SettingsStore {
    pub fn new(user_path: PathBuf, project_root: Option<PathBuf>) -> Self {
        Self {
            user_path,
            user: FileLayer::default(),
            user_error: None,
            project_root,
            project: FileLayer::default(),
            project_error: None,
            project_ignored: Vec::new(),
            defaults: defaults_object(),
            cache: RefCell::new(HashMap::new()),
            seen_global: RefCell::new(None),
            editorconfig: RefCell::new(crate::editorconfig::Cache::default()),
            generation: 0,
        }
    }

    pub fn user_path(&self) -> &Path {
        &self.user_path
    }

    pub fn project_path(&self) -> Option<PathBuf> {
        self.project_root.as_deref().map(project_settings_path)
    }

    fn invalidate(&mut self) {
        self.cache.borrow_mut().clear();
        self.generation += 1;
    }

    /// Read one layer file. Missing = empty. A syntax error leaves `keep`
    /// as it was.
    fn read_layer(path: &Path) -> Result<Option<FileLayer>, SyntaxError> {
        match std::fs::read_to_string(path) {
            Ok(text) => parse_object(&text).map(|o| Some(FileLayer::from_object(&o))),
            Err(_) => Ok(None),
        }
    }

    fn sanitize_layer(&self, layer: &mut FileLayer, file: &str) -> Vec<String> {
        let mut problems = sanitize(&mut layer.top, &self.defaults, file);
        for (names, block) in &mut layer.langs {
            problems.extend(sanitize(block, &self.defaults, &format!("{file} [{}]", names.join("]["))));
        }
        problems
    }

    /// Re-read the user's file. On a syntax error the settings in memory
    /// stay as they were.
    pub fn reload_user(&mut self) -> ReloadReport {
        let mut report = ReloadReport::default();
        match Self::read_layer(&self.user_path) {
            Ok(layer) => {
                let mut layer = layer.unwrap_or_default();
                report.problems = self.sanitize_layer(&mut layer, "settings.json");
                self.user_error = None;
                if layer.top != self.user.top || layer.langs != self.user.langs {
                    self.user = layer;
                    report.changed = true;
                }
            }
            Err(e) => {
                report.syntax_error = Some(format!("settings.json has an error at {e}. Your settings are unchanged until it is fixed."));
                self.user_error = Some(e);
            }
        }
        if report.changed {
            // The project's append-only lists start from the user's.
            let project = self.reload_project();
            report.problems.extend(project.problems);
            if report.syntax_error.is_none() {
                report.syntax_error = project.syntax_error;
            }
            self.invalidate();
        }
        report
    }

    /// Re-read the project's `.ide2/settings.json`.
    pub fn reload_project(&mut self) -> ReloadReport {
        let mut report = ReloadReport::default();
        let Some(path) = self.project_path() else {
            return report;
        };
        match Self::read_layer(&path) {
            Ok(layer) => {
                let mut layer = layer.unwrap_or_default();
                let mut ignored = filter_project(&mut layer.top, &self.user.top);
                for (_, block) in &mut layer.langs {
                    ignored.extend(filter_project(block, &self.user.top));
                }
                ignored.sort();
                ignored.dedup();
                report.problems = self.sanitize_layer(&mut layer, ".ide2/settings.json");
                if !ignored.is_empty() && ignored != self.project_ignored {
                    report.problems.push(format!(".ide2/settings.json: ignored {} (not allowed in project settings)", ignored.iter().map(|k| format!("\u{201c}{k}\u{201d}")).collect::<Vec<_>>().join(", ")));
                }
                self.project_ignored = ignored;
                self.project_error = None;
                if layer.top != self.project.top || layer.langs != self.project.langs {
                    self.project = layer;
                    report.changed = true;
                }
            }
            Err(e) => {
                report.syntax_error = Some(format!(".ide2/settings.json has an error at {e}. The project's settings are unchanged until it is fixed."));
                self.project_error = Some(e);
            }
        }
        if report.changed {
            self.invalidate();
        }
        report
    }

    /// A new folder: its project settings and `.editorconfig` files.
    pub fn set_project_root(&mut self, root: Option<PathBuf>) -> ReloadReport {
        self.project_root = root;
        self.project = FileLayer::default();
        self.project_error = None;
        self.project_ignored.clear();
        self.editorconfig.borrow_mut().clear();
        self.invalidate();
        let mut r = self.reload_project();
        r.changed = true;
        r
    }

    /// Some `.editorconfig` changed on disk.
    pub fn editorconfig_changed(&mut self) {
        self.editorconfig.borrow_mut().clear();
        self.invalidate();
    }

    /// Settings that don't depend on a file: defaults < user < project (top
    /// level only). The app keeps them as `App::user_settings` (where the
    /// settings page and commands change them, before the file catches up).
    pub fn global(&self) -> Settings {
        let mut m = self.defaults.clone();
        merge(&mut m, &self.user.top);
        merge(&mut m, &self.project.top);
        settings_from(&m)
    }

    /// The merged JSON for `path`: defaults < user < user `[lang]` <
    /// project < project `[lang]` < `.editorconfig`, where the first three
    /// plus the project's top level are `global` (the app's current
    /// settings). Includes keys `Settings` doesn't have (yet), which is how
    /// `.editorconfig`'s `insert_spaces` / `end_of_line` reach code that
    /// reads them by name.
    pub fn json_for(&self, path: &Path, global: &Settings) -> Arc<Map<String, Value>> {
        self.resolve(path, global).1
    }

    /// The settings that apply to `path`.
    pub fn settings_for(&self, path: &Path, global: &Settings) -> Arc<Settings> {
        self.resolve(path, global).0
    }

    fn resolve(&self, path: &Path, global: &Settings) -> (Arc<Settings>, Arc<Map<String, Value>>) {
        {
            let mut seen = self.seen_global.borrow_mut();
            if seen.as_ref() != Some(global) {
                *seen = Some(global.clone());
                self.cache.borrow_mut().clear();
            }
        }
        // Per file and per language picked for it (`language_ids`).
        let key = match ide_lsp_client::registry::language_override(path) {
            Some(ext) => PathBuf::from(format!("{}\u{0}{ext}", path.display())),
            None => path.to_path_buf(),
        };
        if let Some(hit) = self.cache.borrow().get(&key) {
            return hit.clone();
        }
        let langs = language_ids(path);
        let mut m = match serde_json::to_value(global) {
            Ok(Value::Object(g)) => g,
            _ => self.defaults.clone(),
        };
        // Keys of `Settings` are all in `global`; unknown keys (read by
        // name elsewhere) come from the files.
        for layer in [&self.user.top, &self.project.top] {
            for (k, v) in layer {
                if !m.contains_key(k) {
                    m.insert(k.clone(), v.clone());
                }
            }
        }
        // The user's language block sits below the project's top level.
        let mut user_lang = self.user.lang_block(&langs);
        user_lang.retain(|k, _| !self.project.top.contains_key(k));
        merge(&mut m, &user_lang);
        merge(&mut m, &self.project.lang_block(&langs));
        if path.is_absolute() {
            let ec = self.editorconfig.borrow_mut().settings_for(path);
            merge(&mut m, &ec);
        }
        let s = Arc::new(settings_from(&m));
        let entry = (s, Arc::new(m));
        let mut cache = self.cache.borrow_mut();
        if cache.len() > 512 {
            cache.clear();
        }
        cache.insert(key, entry.clone());
        entry
    }

    /// For the settings page: values that differ from the user's own top
    /// level because a project or (for `path`) a language block or
    /// `.editorconfig` sets them. The highest layer wins and is the one
    /// named.
    pub fn overrides(&self, path: Option<&Path>) -> Vec<Override> {
        let mut out: Vec<Override> = Vec::new();
        let mut put = |id: &str, source: String, value: &Value| {
            if let Some(o) = out.iter_mut().find(|o| o.id == id) {
                o.source = source;
                o.value = value.clone();
            } else {
                out.push(Override { id: id.to_string(), source, value: value.clone() });
            }
        };
        let langs = path.map(language_ids).unwrap_or_default();
        let lang_name = langs.first().copied().unwrap_or("");
        if path.is_some() && !langs.is_empty() {
            for (k, v) in self.user.lang_block(&langs) {
                put(&k, format!("[{lang_name}]"), &v);
            }
        }
        for (k, v) in &self.project.top {
            put(k, "Project".into(), v);
        }
        if path.is_some() && !langs.is_empty() {
            for (k, v) in self.project.lang_block(&langs) {
                put(&k, format!("Project [{lang_name}]"), &v);
            }
        }
        if let Some(p) = path.filter(|p| p.is_absolute()) {
            for (k, v) in self.editorconfig.borrow_mut().settings_for(p) {
                put(&k, ".editorconfig".into(), &v);
            }
        }
        out
    }

    /// A one-line summary for `dump`.
    pub fn state_line(&self) -> String {
        format!(
            "user={} user_error={:?} project={:?} project_keys={:?} project_ignored={:?} project_error={:?} generation={}",
            file_label(&self.user_path, None),
            self.user_error.as_ref().map(|e| e.to_string()),
            self.project_path().map(|p| p.exists()),
            self.project.top.keys().collect::<Vec<_>>(),
            self.project_ignored,
            self.project_error.as_ref().map(|e| e.to_string()),
            self.generation,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tmpdir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("ide2-settings-layers-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn comments_and_trailing_commas_parse_and_keep_positions() {
        let src = "\u{feff}{\n  // a comment, with a comma\n  \"tab_width\": 2, /* inline */\n  \"theme\": \"x//y\",\n  \"a\": [1, 2,],\n}\n";
        let m = parse_object(src).unwrap();
        assert_eq!(m["tab_width"], json!(2));
        assert_eq!(m["theme"], json!("x//y"));
        assert_eq!(m["a"], json!([1, 2]));
        let (clean, trailing) = blank_jsonc(src);
        assert_eq!(clean.len(), src.len());
        assert_eq!(trailing.len(), 2);
        // Non-ASCII inside comments and strings survives.
        let m = parse_object("{ /* é → ü */ \"k\": \"日本\" // ✓\n}").unwrap();
        assert_eq!(m["k"], json!("日本"));
        assert!(parse_object("").unwrap().is_empty());
        assert!(parse_object("  // only a comment\n").unwrap().is_empty());
    }

    #[test]
    fn syntax_errors_name_the_users_line_and_column() {
        let src = "{\n  // comment\n  \"tab_width\": 2\n  \"theme\": \"dark\"\n}\n";
        let e = parse_object(src).unwrap_err();
        assert_eq!((e.line, e.column), (4, 3));
        assert!(e.message.contains("expected"), "{}", e.message);
        let e = parse_object("[1]").unwrap_err();
        assert_eq!(e.line, 1);
    }

    #[test]
    fn targeted_edits_keep_comments_order_and_unknown_keys() {
        let src = "{\n  // keep me\n  \"zzz_unknown\": {\"a\": 1},\n  \"tab_width\": 2, // two\n  \"minimap\": false\n}\n";
        let out = set_top_level(src, "tab_width", &json!(8)).unwrap();
        assert_eq!(out, src.replace("\"tab_width\": 2", "\"tab_width\": 8"));
        let out = set_top_level(&out, "theme", &json!("light")).unwrap();
        assert!(out.contains("// keep me") && out.contains("// two") && out.contains("zzz_unknown"));
        assert!(out.contains("\"minimap\": false,\n  \"theme\": \"light\"\n}"), "{out}");
        assert_eq!(parse_object(&out).unwrap()["theme"], json!("light"));
        // After a trailing comma no second comma is added.
        let out = set_top_level("{\n  \"a\": 1, // x\n}", "b", &json!(true)).unwrap();
        assert_eq!(out, "{\n  \"a\": 1, // x\n  \"b\": true\n}");
        // A comment containing a comma after the last value.
        let out = set_top_level("{\n  \"a\": 1 // x, y\n}", "b", &json!([1, 2])).unwrap();
        assert_eq!(out, "{\n  \"a\": 1, // x, y\n  \"b\": [1, 2]\n}");
        // Empty object, empty file, one-line object.
        assert_eq!(set_top_level("{}", "a", &json!(1)).unwrap(), "{\n  \"a\": 1\n}");
        assert_eq!(set_top_level("", "a", &json!(1)).unwrap(), "{\n  \"a\": 1\n}\n");
        assert_eq!(set_top_level("{\"x\": 1}", "a", &json!(1)).unwrap(), "{\"x\": 1,\n  \"a\": 1\n}");
        // Tabs as indentation are reused; nested values indent to match.
        let out = set_top_level("{\n\t\"x\": 1\n}", "o", &json!({"k": [1, {"z": 2}]})).unwrap();
        assert!(out.starts_with("{\n\t\"x\": 1,\n\t\"o\": {\n\t  \"k\""), "{out:?}");
        assert!(parse_object(&out).is_ok());
        // A language block is left alone when a top-level key changes.
        let src = "{\n  \"[python]\": { \"tab_width\": 4 },\n  \"tab_width\": 2\n}";
        let out = set_top_level(src, "tab_width", &json!(3)).unwrap();
        assert!(out.contains("\"[python]\": { \"tab_width\": 4 }") && out.contains("\"tab_width\": 3"));
        // Broken files are never edited.
        assert!(set_top_level("{ \"a\": 1 \"b\": 2 }", "a", &json!(2)).is_err());
    }

    #[test]
    fn a_wrong_value_drops_only_that_key() {
        let defaults = defaults_object();
        let mut layer = parse_object("{\"tab_width\": \"two\", \"minimap\": false, \"font_size\": 300, \"new_key_from_elsewhere\": 1}").unwrap();
        let problems = sanitize(&mut layer, &defaults, "settings.json");
        assert_eq!(problems.len(), 2, "{problems:?}");
        assert!(problems.iter().any(|p| p.contains("\u{201c}tab_width\u{201d} should be a number, not string \"two\"; using 4")), "{problems:?}");
        assert!(problems.iter().any(|p| p.contains("font_size") && p.contains("between 8 and 32")), "{problems:?}");
        assert!(!layer.contains_key("tab_width") && !layer.contains_key("font_size"));
        assert_eq!(layer["minimap"], json!(false));
        assert!(layer.contains_key("new_key_from_elsewhere"));
        let mut m = defaults.clone();
        merge(&mut m, &layer);
        let s = settings_from(&m);
        assert_eq!(s.tab_width, 4);
        assert!(!s.minimap);
    }

    #[test]
    fn any_wrong_value_for_any_key_falls_back_without_losing_the_rest() {
        // Every setting any track added, with every JSON type: sanitizing
        // never panics, what survives always reads into `Settings`, and a
        // valid neighbour is kept.
        let defaults = defaults_object();
        let wrong = [json!(null), json!("x"), json!("4"), json!(-1), json!(1.5), json!(true), json!([]), json!({}), json!([80, "x"]), json!({"a": [1]})];
        for k in defaults.keys() {
            for v in &wrong {
                let mut layer = Map::new();
                layer.insert(k.clone(), v.clone());
                layer.insert("zzz_unknown".into(), json!([1, {"b": 2}]));
                let keep = if k == "minimap" { "theme" } else { "minimap" };
                let good = defaults[keep].clone();
                layer.insert(keep.into(), good.clone());
                let _ = sanitize(&mut layer, &defaults, "settings.json");
                let mut m = defaults.clone();
                merge(&mut m, &layer);
                assert!(serde_json::from_value::<Settings>(Value::Object(m)).is_ok(), "{k} = {v}");
                assert_eq!(layer.get(keep), Some(&good), "{k} = {v} took {keep} with it");
                assert!(layer.contains_key("zzz_unknown"));
            }
        }
        // Lists: `rulers` as a list of numbers is fine, anything else falls
        // back to the default.
        let mut layer = parse_object("{\"rulers\": [80, 100]}").unwrap();
        assert!(sanitize(&mut layer, &defaults, "s").is_empty());
        let mut layer = parse_object("{\"rulers\": \"80\"}").unwrap();
        assert_eq!(sanitize(&mut layer, &defaults, "s").len(), 1);
        assert!(!layer.contains_key("rulers"));
    }

    #[test]
    fn project_level_refuses_what_could_run_or_leak() {
        for k in ["extension_host", "lsp_auto_install", "typescript_server", "claude_mode", "eslint", "rust_analyzer_binary", "node_path", "http_proxy", "copilot_enterprise_uri", "terminal_shell", "timeline_shell_integration", "terminal_activate_env", "git_ai_model", "claude_notifications"] {
            assert!(!project_key_allowed(k), "{k} should be refused");
        }
        for k in ["tab_width", "word_wrap", "trim_trailing_whitespace", "insert_spaces", "end_of_line", "minimap", "eslint_fix_on_save"] {
            assert!(project_key_allowed(k), "{k} should be allowed");
        }
        let user = parse_object("{\"inline_completions_disabled_globs\": [\"**/.env*\"]}").unwrap();
        let mut p = parse_object("{\"tab_width\": 2, \"lsp_auto_install\": true, \"inline_completions\": true, \"format_on_save\": true, \"inline_completions_disabled_globs\": [\"**/fixtures/**\"]}").unwrap();
        let mut ignored = filter_project(&mut p, &user);
        ignored.sort();
        assert_eq!(ignored, vec!["format_on_save", "inline_completions", "lsp_auto_install"]);
        assert_eq!(p["inline_completions_disabled_globs"], json!(["**/.env*", "**/fixtures/**"]));
        let mut p = parse_object("{\"inline_completions\": false, \"format_on_save\": false}").unwrap();
        assert!(filter_project(&mut p, &user).is_empty());
    }

    /// The settings of the Zed gap pass, steps 2 and 3 (qa2-app): display
    /// preferences a project may set; how Claude's edits are reviewed and
    /// which model the inline assistant pays for stay the user's.
    #[test]
    fn project_level_settings_of_the_second_wave() {
        for k in ["diff_view", "diff_ignore_whitespace", "smooth_scrolling", "zen_centered_width", "zen_line_numbers", "zen_full_screen", "test_gutter"] {
            assert!(project_key_allowed(k), "{k} should be allowed");
        }
        for k in ["claude_review_in_editor", "inline_assist_model"] {
            assert!(!project_key_allowed(k), "{k} should be refused");
        }
    }

    #[test]
    fn layers_apply_in_order_per_file() {
        let dir = tmpdir("order");
        let user = dir.join("settings.json");
        std::fs::write(&user, "{\n // c\n \"tab_width\": 3,\n \"format_on_save\": false,\n \"[python]\": {\"tab_width\": 4, \"format_on_save\": true},\n \"[markdown]\": {\"word_wrap\": \"off\"},\n}").unwrap();
        let proj = dir.join("proj");
        std::fs::create_dir_all(proj.join(".ide2")).unwrap();
        std::fs::write(project_settings_path(&proj), "{\"trim_trailing_whitespace\": false, \"[python]\": {\"tab_width\": 6}, \"extension_host\": false}").unwrap();
        let mut st = SettingsStore::new(user.clone(), Some(proj.clone()));
        let r = st.reload_user();
        assert!(r.problems.iter().any(|p| p.contains("extension_host")), "{:?}", r.problems);
        assert_eq!(st.project_ignored, vec!["extension_host".to_string()]);
        let py = st.settings_for(&proj.join("a.py"), &st.global());
        assert_eq!(py.tab_width, 6, "project [python] beats user [python]");
        assert!(py.format_on_save, "user [python]");
        assert!(!py.trim_trailing_whitespace, "project top level");
        let rs = st.settings_for(&proj.join("a.rs"), &st.global());
        assert_eq!(rs.tab_width, 3);
        assert!(!rs.format_on_save);
        assert_eq!(st.settings_for(&proj.join("README.md"), &st.global()).word_wrap, "off");
        assert_eq!(st.global().tab_width, 3);
        assert!(!st.global().trim_trailing_whitespace);
        let ov = st.overrides(Some(&proj.join("a.py")));
        assert!(ov.iter().any(|o| o.id == "tab_width" && o.source == "Project [python]" && o.value == json!(6)), "{ov:?}");
        assert!(ov.iter().any(|o| o.id == "trim_trailing_whitespace" && o.source == "Project"));
        assert!(ov.iter().any(|o| o.id == "format_on_save" && o.source == "[python]"));

        // A syntax error keeps what was loaded.
        std::fs::write(&user, "{ \"tab_width\": 5 \"oops\" }").unwrap();
        let r = st.reload_user();
        assert!(r.syntax_error.as_deref().unwrap_or("").contains("line 1"), "{r:?}");
        assert_eq!(st.settings_for(&proj.join("a.rs"), &st.global()).tab_width, 3);
        // Fixed: applies, and the cache was dropped.
        std::fs::write(&user, "{ \"tab_width\": 5 }").unwrap();
        assert!(st.reload_user().changed);
        assert_eq!(st.settings_for(&proj.join("a.rs"), &st.global()).tab_width, 5);
        assert!(st.settings_for(&proj.join("a.py"), &st.global()).tab_width == 6);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn editorconfig_is_the_top_layer_and_reaches_unknown_keys_by_name() {
        let dir = tmpdir("ec");
        let user = dir.join("settings.json");
        std::fs::write(&user, "{\"tab_width\": 3, \"[go]\": {\"tab_width\": 8}}").unwrap();
        let proj = dir.join("proj");
        std::fs::create_dir_all(proj.join("src")).unwrap();
        std::fs::write(proj.join(".editorconfig"), "root = true\n[*]\nindent_style = space\nindent_size = 2\nend_of_line = crlf\ninsert_final_newline = false\n[*.go]\nindent_style = tab\ntab_width = 4\n").unwrap();
        let mut st = SettingsStore::new(user, Some(proj.clone()));
        st.reload_user();
        let ts = proj.join("src/a.ts");
        assert_eq!(st.settings_for(&ts, &st.global()).tab_width, 2);
        assert!(!st.settings_for(&ts, &st.global()).ensure_final_newline);
        let j = st.json_for(&ts, &st.global());
        assert_eq!(j["insert_spaces"], json!(true));
        assert_eq!(j["end_of_line"], json!("crlf"));
        let go = proj.join("src/main.go");
        assert_eq!(st.settings_for(&go, &st.global()).tab_width, 4);
        assert_eq!(st.json_for(&go, &st.global())["insert_spaces"], json!(false));
        // Changing the file needs `editorconfig_changed` (the watcher calls it).
        std::fs::write(proj.join(".editorconfig"), "root = true\n[*]\nindent_size = 6\n").unwrap();
        assert_eq!(st.settings_for(&ts, &st.global()).tab_width, 2);
        st.editorconfig_changed();
        assert_eq!(st.settings_for(&ts, &st.global()).tab_width, 6);
        assert_eq!(st.settings_for(&go, &st.global()).tab_width, 6);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn language_ids_follow_vscode() {
        assert_eq!(language_ids(Path::new("/a/b.py")), vec!["python"]);
        assert_eq!(language_ids(Path::new("/a/b.tsx"))[0], "typescriptreact");
        assert_eq!(language_ids(Path::new("/a/Makefile")), vec!["makefile"]);
        assert!(language_ids(Path::new("/a/b.unknownext")).is_empty());
        assert_eq!(lang_key("[javascript][typescript]"), Some(vec!["javascript".to_string(), "typescript".to_string()]));
        assert_eq!(lang_key("[Python]"), Some(vec!["python".to_string()]));
        assert_eq!(lang_key("tab_width"), None);
    }
}
