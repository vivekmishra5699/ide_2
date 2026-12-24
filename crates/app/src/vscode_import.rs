//! Moving in from VS Code (or an editor built on it: Insiders, VSCodium,
//! Cursor, Windsurf): find its profile, read it, and work out what each part
//! becomes here.
//!
//! VS Code's files are only ever read. `scan` returns a `Plan` the import
//! sheet shows before anything is written; the pure `settings_text` and
//! `merge_snippets` then produce the new text of this editor's own files.
//! Settings are translated key by key (`map_setting`); one that has no
//! counterpart here is listed as such, not dropped silently. Settings that
//! belong to an extension (`cSpell.words`) go along with that extension.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

use crate::ext::manifest::Manifest;
use crate::ext_compat::{self, Verdict};
use crate::settings_layers::{parse_object, set_top_level, SyntaxError};

/// One editor profile that can be imported.
#[derive(Clone, Debug, PartialEq)]
pub struct Source {
    /// "VS Code", "Cursor", "VS Code (Python profile)".
    pub name: String,
    /// The folder with `settings.json`, `keybindings.json`, `snippets/`.
    pub user_dir: PathBuf,
    /// Where its extensions are installed.
    pub extensions_dir: PathBuf,
    /// Its list of installed extensions.
    pub extensions_index: PathBuf,
}

/// `(name, folder under the application-data dir, folder under home)`.
const EDITORS: &[(&str, &str, &str)] = &[
    ("VS Code", "Code", ".vscode"),
    ("VS Code Insiders", "Code - Insiders", ".vscode-insiders"),
    ("Cursor", "Cursor", ".cursor"),
    ("Windsurf", "Windsurf", ".windsurf"),
    ("VSCodium", "VSCodium", ".vscode-oss"),
];

/// The home folder to look in. A test run never looks at the real one: it
/// sees `IDE2_VSCODE_HOME`, or nothing.
fn home() -> Option<PathBuf> {
    if crate::background_launch() {
        return std::env::var_os("IDE2_VSCODE_HOME").filter(|v| !v.is_empty()).map(PathBuf::from);
    }
    dirs::home_dir()
}

/// Every profile found on this machine.
pub fn sources() -> Vec<Source> {
    home().map(|h| sources_in(&h)).unwrap_or_default()
}

pub fn sources_in(home: &Path) -> Vec<Source> {
    let data = if cfg!(target_os = "macos") { home.join("Library/Application Support") } else { home.join(".config") };
    let mut out = Vec::new();
    for (name, app, dot) in EDITORS {
        let user_dir = data.join(app).join("User");
        let extensions_dir = home.join(dot).join("extensions");
        // An editor that was only ever installed leaves an empty folder.
        if !user_dir.is_dir() || !(user_dir.join("settings.json").is_file() || user_dir.join("keybindings.json").is_file() || extensions_dir.is_dir()) {
            continue;
        }
        out.push(Source { name: name.to_string(), extensions_index: extensions_dir.join("extensions.json"), user_dir: user_dir.clone(), extensions_dir: extensions_dir.clone() });
        // Named profiles, each with its own settings and extension list.
        for (profile, dir) in profiles(&user_dir) {
            out.push(Source { name: format!("{name} ({profile} profile)"), extensions_index: dir.join("extensions.json"), user_dir: dir, extensions_dir: extensions_dir.clone() });
        }
    }
    out
}

/// The named profiles of the editor whose default profile is `user_dir`.
fn profiles(user_dir: &Path) -> Vec<(String, PathBuf)> {
    let Some(v) = std::fs::read_to_string(user_dir.join("globalStorage/storage.json")).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) else { return Vec::new() };
    let Some(list) = v.get("userDataProfiles").and_then(Value::as_array) else { return Vec::new() };
    list.iter()
        .filter_map(|p| {
            let name = p.get("name")?.as_str()?.to_string();
            let location = p.get("location")?.as_str()?;
            // A folder name, never a path leading elsewhere.
            if location.is_empty() || location.contains(['/', '\\']) || location == ".." {
                return None;
            }
            let dir = user_dir.join("profiles").join(location);
            (dir.join("settings.json").is_file() || dir.join("extensions.json").is_file()).then_some((name, dir))
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Settings

/// One setting as it will be written here.
#[derive(Clone, Debug, PartialEq)]
pub struct MappedSetting {
    /// The VS Code setting it comes from.
    pub from: String,
    /// Our setting, and the languages it is limited to (`[python]`).
    pub id: String,
    pub lang: Option<String>,
    pub value: Value,
}

/// What becomes of one VS Code setting.
#[derive(Clone, Debug, PartialEq)]
pub enum Mapped {
    To(Vec<(&'static str, Value)>),
    /// Read together with another setting, or imported some other way.
    Elsewhere,
    /// No counterpart here.
    No,
}

fn to(id: &'static str, v: impl Into<Value>) -> Mapped {
    Mapped::To(vec![(id, v.into())])
}

fn as_bool(id: &'static str, v: &Value) -> Mapped {
    match v {
        Value::Bool(b) => to(id, *b),
        // Settings that used to be a switch and became a word.
        Value::String(s) => to(id, s != "off"),
        _ => Mapped::No,
    }
}

/// `v` as a whole or fractional number, written without `.0`.
fn number(n: f64) -> Value {
    if n.fract() == 0.0 { json!(n as i64) } else { json!(n) }
}

/// Families of a CSS-like font list, first choice first.
pub fn font_families(list: &str) -> Vec<String> {
    list.split(',').map(|f| f.trim().trim_matches(['\'', '"']).trim().to_string()).filter(|f| !f.is_empty() && !matches!(f.as_str(), "monospace" | "sans-serif" | "serif" | "ui-monospace")).collect()
}

/// What `all[key] = v` becomes here. `font`: whether a font is installed.
pub fn map_setting(key: &str, v: &Value, all: &Map<String, Value>, font: &dyn Fn(&str) -> bool) -> Mapped {
    let s = v.as_str();
    match key {
        "editor.fontSize" => match v.as_f64() {
            Some(n) => {
                let size = n.clamp(8.0, 32.0);
                let mut out = vec![("font_size", number(size))];
                // VS Code's automatic line height grows with the font; ours
                // is a setting of its own.
                if all.get("editor.lineHeight").and_then(Value::as_f64).unwrap_or(0.0) == 0.0 {
                    out.push(("line_height", number((size * 1.5).round().clamp(12.0, 48.0))));
                }
                Mapped::To(out)
            }
            None => Mapped::No,
        },
        // 0: automatic; below 8: a multiple of the font size; else pixels.
        "editor.lineHeight" => match v.as_f64() {
            Some(n) if n == 0.0 => Mapped::Elsewhere,
            Some(n) => {
                let size = all.get("editor.fontSize").and_then(Value::as_f64).unwrap_or(12.0);
                to("line_height", number(if n < 8.0 { n * size } else { n }.round().clamp(12.0, 48.0)))
            }
            None => Mapped::No,
        },
        "editor.fontFamily" => match s.map(font_families).unwrap_or_default().into_iter().find(|f| font(f)) {
            Some(f) => to("editor_font_family", f),
            None => Mapped::No,
        },
        "editor.tabSize" => v.as_f64().map_or(Mapped::No, |n| to("tab_width", number(n.round().clamp(1.0, 8.0)))),
        "editor.insertSpaces" => as_bool("insert_spaces", v),
        "editor.detectIndentation" => as_bool("detect_indentation", v),
        "files.eol" => match s {
            Some("\n") => to("end_of_line", "lf"),
            Some("\r\n") => to("end_of_line", "crlf"),
            Some("auto") => to("end_of_line", "auto"),
            _ => Mapped::No,
        },
        "editor.renderWhitespace" => match s {
            Some(w @ ("none" | "selection" | "trailing" | "all")) => to("render_whitespace", w),
            _ => Mapped::No,
        },
        "editor.rulers" => match v.as_array() {
            Some(a) => {
                let cols: Vec<u64> = a.iter().filter_map(|r| r.as_u64().or_else(|| r.get("column").and_then(Value::as_u64))).filter(|c| *c > 0).collect();
                to("rulers", json!(cols))
            }
            None => Mapped::No,
        },
        "editor.wordWrap" => match s {
            Some("off") => to("word_wrap", "off"),
            Some("on" | "bounded" | "wordWrapColumn") => to("word_wrap", "on"),
            _ => Mapped::No,
        },
        "editor.lineNumbers" => match s {
            Some("relative") => to("relative_line_numbers", true),
            Some("on") => to("relative_line_numbers", false),
            _ => Mapped::No,
        },
        "editor.minimap.enabled" => as_bool("minimap", v),
        "editor.cursorStyle" => match s {
            Some("line" | "line-thin") => to("cursor_style", "bar"),
            Some("block" | "block-outline") => to("cursor_style", "block"),
            Some("underline" | "underline-thin") => to("cursor_style", "underline"),
            _ => Mapped::No,
        },
        "editor.cursorBlinking" => s.map_or(Mapped::No, |b| to("cursor_blink", b != "solid")),
        "editor.stickyScroll.enabled" => as_bool("sticky_scroll", v),
        "editor.smoothScrolling" => as_bool("smooth_scrolling", v),
        "editor.inlayHints.enabled" => match (v, s) {
            (Value::Bool(b), _) => to("inlay_hints", *b),
            (_, Some(w)) => to("inlay_hints", matches!(w, "on" | "onUnlessPressed")),
            _ => Mapped::No,
        },
        "editor.formatOnSave" => as_bool("format_on_save", v),
        "editor.selectionHighlight" => as_bool("selection_highlight", v),
        "editor.occurrencesHighlight" => as_bool("document_highlights", v),
        "editor.lightbulb.enabled" => as_bool("lightbulb", v),
        "editor.wordBasedSuggestions" => match v {
            Value::Bool(false) => to("word_completions", "off"),
            Value::Bool(true) => to("word_completions", "fallback"),
            Value::String(w) => to("word_completions", if w == "off" { "off" } else { "fallback" }),
            _ => Mapped::No,
        },
        "editor.inlineSuggest.enabled" => as_bool("inline_completions", v),
        "editor.codeActionsOnSave" => {
            let on = |v: &Value| matches!(v, Value::Bool(true)) || matches!(v.as_str(), Some("explicit" | "always"));
            match v.get("source.fixAll.eslint").or_else(|| v.get("source.fixAll")) {
                Some(f) => to("eslint_fix_on_save", on(f)),
                None => Mapped::No,
            }
        }
        "html.autoClosingTags" | "javascript.autoClosingTags" | "typescript.autoClosingTags" => as_bool("auto_close_tags", v),
        "files.trimTrailingWhitespace" => as_bool("trim_trailing_whitespace", v),
        "files.insertFinalNewline" => as_bool("ensure_final_newline", v),
        "files.autoSave" => match s {
            Some("off") => to("autosave_delay_ms", 0),
            // Leaving the file or the window saves in VS Code; here a short
            // pause does.
            Some("onFocusChange" | "onWindowChange") => to("autosave_delay_ms", 1000),
            Some("afterDelay") => to("autosave_delay_ms", all.get("files.autoSaveDelay").and_then(Value::as_u64).unwrap_or(1000).clamp(200, 60_000)),
            _ => Mapped::No,
        },
        "files.autoSaveDelay" => Mapped::Elsewhere,
        "files.hotExit" => as_bool("hot_exit", v),
        "workbench.editor.enablePreview" => as_bool("preview_tabs", v),
        "workbench.colorTheme" | "workbench.iconTheme" => Mapped::Elsewhere,
        "explorer.compactFolders" => as_bool("explorer_compact_folders", v),
        "explorer.autoReveal" => as_bool("explorer_auto_reveal", v),
        "search.smartCase" => as_bool("search_smart_case", v),
        "git.autofetch" => match v {
            Value::Bool(false) => to("git_auto_fetch_minutes", 0),
            Value::Bool(true) | Value::String(_) => {
                let minutes = all.get("git.autofetchPeriod").and_then(Value::as_f64).unwrap_or(180.0) / 60.0;
                // The choices the settings page offers.
                to("git_auto_fetch_minutes", if minutes < 6.5 { 3 } else if minutes < 20.0 { 10 } else { 30 })
            }
            _ => Mapped::No,
        },
        "git.autofetchPeriod" => Mapped::Elsewhere,
        "git.blame.editorDecoration.enabled" | "gitlens.currentLine.enabled" => as_bool("inline_blame", v),
        "diffEditor.renderSideBySide" => v.as_bool().map_or(Mapped::No, |b| to("diff_view", if b { "side_by_side" } else { "unified" })),
        "diffEditor.ignoreTrimWhitespace" => as_bool("diff_ignore_whitespace", v),
        "terminal.integrated.macOptionIsMeta" => as_bool("terminal_option_as_meta", v),
        "terminal.integrated.defaultProfile.osx" if cfg!(target_os = "macos") => shell_for(s),
        "terminal.integrated.defaultProfile.linux" if cfg!(target_os = "linux") => shell_for(s),
        "zenMode.fullScreen" => as_bool("zen_full_screen", v),
        "zenMode.centerLayout" => match v.as_bool() {
            Some(false) => to("zen_centered_width", 0),
            Some(true) => Mapped::Elsewhere,
            None => Mapped::No,
        },
        "zenMode.hideLineNumbers" => v.as_bool().map_or(Mapped::No, |b| to("zen_line_numbers", !b)),
        "python.analysis.diagnosticMode" => match s {
            Some("workspace") => to("python_diagnostics", "workspace"),
            Some("openFilesOnly") => to("python_diagnostics", "open"),
            _ => Mapped::No,
        },
        "eslint.enable" => as_bool("eslint", v),
        "errorLens.enabled" => v.as_bool().map_or(Mapped::No, |b| to("inline_diagnostics", if b { "all" } else { "off" })),
        _ => Mapped::No,
    }
}

fn shell_for(name: Option<&str>) -> Mapped {
    let candidates: &[&str] = match name {
        Some("zsh") => &["/bin/zsh", "/usr/bin/zsh"],
        Some("bash") => &["/bin/bash", "/usr/bin/bash"],
        Some("fish") => &["/opt/homebrew/bin/fish", "/usr/local/bin/fish", "/usr/bin/fish"],
        _ => &[],
    };
    candidates.iter().find(|p| Path::new(p).is_file()).map_or(Mapped::No, |p| to("terminal_shell", *p))
}

/// Settings about VS Code itself (its window, updates, telemetry, trust):
/// nothing is lost by leaving them behind.
fn about_vscode_itself(key: &str) -> bool {
    ["telemetry.", "update.", "extensions.", "security.", "window.", "workbench.", "settingsSync.", "remote.", "chat.", "github.copilot.", "http.", "accessibility."].iter().any(|p| key.starts_with(p))
}

/// Our own settings page's name for `id`.
pub fn setting_title(id: &str) -> &str {
    crate::settings::SCHEMA.iter().find(|d| d.id == id).map(|d| d.title).unwrap_or(id)
}

/// "a, b, c and 4 more".
pub fn some_of(list: &[String], n: usize) -> String {
    if list.len() <= n {
        return list.join(", ");
    }
    format!("{} and {} more", list[..n].join(", "), list.len() - n)
}

/// A setting value for a line of text.
pub fn show_value(v: &Value) -> String {
    match v {
        Value::Bool(true) => "on".into(),
        Value::Bool(false) => "off".into(),
        Value::String(s) => s.clone(),
        Value::Array(a) => a.iter().map(show_value).collect::<Vec<_>>().join(", "),
        other => other.to_string(),
    }
}

// ---------------------------------------------------------------------------
// Themes

#[derive(Clone, Debug, PartialEq)]
pub enum ThemePlan {
    /// One of our own themes: `(id, exactly the same theme)`.
    BuiltIn { id: &'static str, exact: bool },
    /// From this extension, by the name its theme goes by here.
    Extension { ext: String, label: String },
}

/// VS Code's own themes. Their counterparts here: `Dark Modern` exists;
/// the others get the closest one.
fn builtin_theme(name: &str) -> Option<ThemePlan> {
    let n = name.trim().to_lowercase();
    let n = n.strip_prefix("default ").unwrap_or(&n);
    let (id, exact) = match n {
        "dark modern" => ("dark-modern", true),
        "dark+" | "visual studio dark" | "dark (visual studio)" | "monokai" | "monokai dimmed" | "kimbie dark" | "solarized dark" | "tomorrow night blue" | "red" => ("dark-modern", false),
        "abyss" | "high contrast" | "dark high contrast" => ("midnight", false),
        "light modern" | "light+" | "visual studio light" | "light (visual studio)" | "quiet light" | "solarized light" | "high contrast light" | "light high contrast" => ("light", false),
        _ => return None,
    };
    Some(ThemePlan::BuiltIn { id, exact })
}

// ---------------------------------------------------------------------------
// The whole profile

/// One installed extension.
#[derive(Clone, Debug, PartialEq)]
pub struct FoundExtension {
    /// `publisher.name` as VS Code wrote it (Open VSX ignores case).
    pub id: String,
    pub title: String,
    pub manifest: Option<Manifest>,
    pub verdict: Option<Verdict>,
    /// Names of the settings it declares.
    settings: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SnippetFile {
    pub path: PathBuf,
    /// `python.json`, `team.code-snippets`.
    pub name: String,
    pub count: usize,
}

/// What an import would do.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Plan {
    pub settings: Vec<MappedSetting>,
    /// Settings with no counterpart here (VS Code's own housekeeping is
    /// counted in `housekeeping` instead).
    pub unmapped: Vec<String>,
    pub housekeeping: usize,
    /// Settings of installed extensions: `(extension id, key, value)`.
    pub ext_settings: Vec<(String, String, Value)>,
    pub theme: Option<(String, ThemePlan)>,
    /// `(name, extension id, theme id)`.
    pub icon_theme: Option<(String, String, String)>,
    /// A theme name nothing here or among the extensions answers to.
    pub theme_unknown: Option<String>,
    pub keybindings: usize,
    pub snippets: Vec<SnippetFile>,
    pub extensions: Vec<FoundExtension>,
    /// A file that could not be read ("settings.json: line 3…").
    pub problems: Vec<String>,
}

impl Plan {
    pub fn is_empty(&self) -> bool {
        self.settings.is_empty() && self.theme.is_none() && self.icon_theme.is_none() && self.keybindings == 0 && self.snippets.is_empty() && self.extensions.is_empty()
    }

    pub fn snippet_count(&self) -> usize {
        self.snippets.iter().map(|s| s.count).sum()
    }
}

/// Read a profile. `font`: whether a font family is installed.
pub fn scan(src: &Source, font: &dyn Fn(&str) -> bool) -> Plan {
    let mut plan = Plan { extensions: extensions(src), snippets: snippet_files(&src.user_dir.join("snippets")), ..Default::default() };
    if let Ok(text) = std::fs::read_to_string(src.user_dir.join("keybindings.json")) {
        match crate::keymap_file::parse(&text) {
            Ok(list) => plan.keybindings = list.iter().filter(|e| e.command.is_some()).count(),
            Err(e) => plan.problems.push(format!("keybindings.json has an error at {e}")),
        }
    }
    let settings = match std::fs::read_to_string(src.user_dir.join("settings.json")) {
        Ok(text) => match parse_object(&text) {
            Ok(o) => o,
            Err(e) => {
                plan.problems.push(format!("settings.json has an error at {e}"));
                Map::new()
            }
        },
        Err(_) => Map::new(),
    };
    plan_settings(&mut plan, &settings, font);
    plan
}

/// Fill `plan` from the profile's settings (its extensions are known).
fn plan_settings(plan: &mut Plan, settings: &Map<String, Value>, font: &dyn Fn(&str) -> bool) {
    let owner = |key: &str, exts: &[FoundExtension]| exts.iter().find(|e| e.settings.iter().any(|s| s == key)).map(|e| e.id.clone());
    for (key, v) in settings {
        // `[python]` blocks: the same translation, limited to the language.
        if key.starts_with('[') && key.ends_with(']') {
            let Some(block) = v.as_object() else { continue };
            for (k, v) in block {
                match map_setting(k, v, block, font) {
                    Mapped::To(list) => {
                        for (id, value) in list {
                            plan.settings.push(MappedSetting { from: k.clone(), id: id.into(), lang: Some(key.clone()), value });
                        }
                    }
                    Mapped::Elsewhere => {}
                    Mapped::No => plan.unmapped.push(format!("{key} {k}")),
                }
            }
            continue;
        }
        let ours = map_setting(key, v, settings, font);
        let ext = owner(key, &plan.extensions);
        if let Some(id) = &ext {
            plan.ext_settings.push((id.clone(), key.clone(), v.clone()));
        }
        match ours {
            Mapped::To(list) => {
                for (id, value) in list {
                    plan.settings.push(MappedSetting { from: key.clone(), id: id.into(), lang: None, value });
                }
            }
            Mapped::Elsewhere => {}
            Mapped::No if ext.is_some() => {}
            Mapped::No if about_vscode_itself(key) => plan.housekeeping += 1,
            Mapped::No => plan.unmapped.push(key.clone()),
        }
    }
    // Two VS Code settings can lead to one of ours: the last one counts.
    let mut seen = HashSet::new();
    let mut kept: Vec<MappedSetting> = plan.settings.drain(..).rev().filter(|m| seen.insert((m.lang.clone(), m.id.clone()))).collect();
    kept.reverse();
    plan.settings = kept;
    // Extensions whose job is a switch here: having them installed means
    // wanting it on.
    let has = |id: &str| plan.extensions.iter().any(|e| e.id.eq_ignore_ascii_case(id));
    let mut from_ext: Vec<(&str, &str, Value)> = Vec::new();
    if has("vscodevim.vim") || has("asvetliakov.vscode-neovim") {
        from_ext.push(("Vim extension", "vim_mode", json!(true)));
    }
    if has("usernamehw.errorlens") {
        from_ext.push(("Error Lens extension", "inline_diagnostics", json!("all")));
    }
    if has("eamodio.gitlens") {
        from_ext.push(("GitLens extension", "inline_blame", json!(true)));
    }
    for (from, id, value) in from_ext {
        if !plan.settings.iter().any(|m| m.lang.is_none() && m.id == id) {
            plan.settings.push(MappedSetting { from: from.into(), id: id.into(), lang: None, value });
        }
    }
    // The colour theme: an installed extension's, or one of VS Code's own.
    if let Some(name) = settings.get("workbench.colorTheme").and_then(Value::as_str) {
        let from_ext = plan.extensions.iter().find_map(|e| {
            let m = e.manifest.as_ref()?;
            let t = m.themes.iter().find(|t| t.label.eq_ignore_ascii_case(name))?;
            Some(ThemePlan::Extension { ext: e.id.clone(), label: t.label.clone() })
        });
        match from_ext.or_else(|| builtin_theme(name)) {
            Some(t) => plan.theme = Some((name.to_string(), t)),
            None => plan.theme_unknown = Some(name.to_string()),
        }
    }
    if let Some(name) = settings.get("workbench.iconTheme").and_then(Value::as_str) {
        plan.icon_theme = plan.extensions.iter().find_map(|e| {
            let t = e.manifest.as_ref()?.icon_themes.iter().find(|t| t.id == name)?;
            Some((t.label.clone(), e.id.clone(), t.id.clone()))
        });
    }
}

/// The profile's extensions, from its index, else from the folder itself.
fn extensions(src: &Source) -> Vec<FoundExtension> {
    let mut dirs: BTreeMap<String, (String, PathBuf)> = BTreeMap::new();
    let index = std::fs::read_to_string(&src.extensions_index).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok());
    if let Some(list) = index.as_ref().and_then(Value::as_array) {
        for e in list {
            let Some(id) = e.pointer("/identifier/id").and_then(Value::as_str) else { continue };
            // Its folder: inside the extensions folder, or nowhere.
            let rel = e.get("relativeLocation").and_then(Value::as_str).filter(|r| !r.contains(['/', '\\']) && *r != "..");
            let Some(dir) = rel.map(|r| src.extensions_dir.join(r)) else { continue };
            dirs.insert(id.to_lowercase(), (id.to_string(), dir));
        }
    } else if let Ok(rd) = std::fs::read_dir(&src.extensions_dir) {
        for e in rd.flatten() {
            if let Ok(m) = Manifest::load(&e.path()) {
                dirs.insert(m.id.clone(), (format!("{}.{}", m.publisher, m.name), e.path()));
            }
        }
    }
    let mut out: Vec<FoundExtension> = dirs
        .into_iter()
        .map(|(key, (id, dir))| {
            let text = std::fs::read_to_string(dir.join("package.json")).unwrap_or_default();
            let manifest = Manifest::load(&dir).ok();
            let title = manifest.as_ref().map(|m| m.display_name.clone()).filter(|t| !t.is_empty() && !t.starts_with('%')).unwrap_or_else(|| id.clone());
            FoundExtension { title, verdict: ext_compat::assess(&key, manifest.as_ref()), settings: declared_settings(&text), manifest, id }
        })
        .collect();
    out.sort_by_key(|e| e.title.to_lowercase());
    out
}

/// Names of the settings a `package.json` declares.
fn declared_settings(package: &str) -> Vec<String> {
    let Ok(v) = serde_json::from_str::<Value>(package.trim_start_matches('\u{feff}')) else { return Vec::new() };
    let keys = |c: &Value| -> Vec<String> { c.get("properties").and_then(Value::as_object).map(|p| p.keys().cloned().collect()).unwrap_or_default() };
    match v.pointer("/contributes/configuration") {
        Some(Value::Array(a)) => a.iter().flat_map(keys).collect(),
        Some(c) => keys(c),
        None => Vec::new(),
    }
}

/// The snippet files in `dir` that hold something.
fn snippet_files(dir: &Path) -> Vec<SnippetFile> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut out: Vec<SnippetFile> = rd
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            if !name.ends_with(".json") && !name.ends_with(".code-snippets") {
                return None;
            }
            let text = std::fs::read_to_string(e.path()).ok()?;
            let count = parse_object(&text).ok()?.values().filter(|v| v.get("body").is_some()).count();
            (count > 0).then_some(SnippetFile { path: e.path(), name, count })
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

// ---------------------------------------------------------------------------
// Writing (pure: text in, text out)

/// `existing` (our `settings.json`) with the imported settings in it.
/// Comments and everything else in the file stay as they are.
pub fn settings_text(existing: &str, settings: &[MappedSetting], ext: &[(String, Value)]) -> Result<String, SyntaxError> {
    let mut text = existing.to_string();
    let mut blocks: BTreeMap<&str, Vec<&MappedSetting>> = BTreeMap::new();
    for m in settings {
        match &m.lang {
            None => text = set_top_level(&text, &m.id, &m.value)?,
            Some(l) => blocks.entry(l).or_default().push(m),
        }
    }
    for (lang, list) in blocks {
        // A block that is there already keeps its other settings.
        let mut block = parse_object(&text)?.get(lang).and_then(Value::as_object).cloned().unwrap_or_default();
        for m in list {
            block.insert(m.id.clone(), m.value.clone());
        }
        text = set_top_level(&text, lang, &Value::Object(block))?;
    }
    for (key, value) in ext {
        text = set_top_level(&text, key, value)?;
    }
    Ok(text)
}

/// Snippets of `incoming` added to `existing` (`None`: no such file yet).
/// A snippet whose name is taken stays as it is here. Returns the new text
/// and how many were added.
pub fn merge_snippets(existing: Option<&str>, incoming: &str) -> Result<(String, usize), SyntaxError> {
    let new = parse_object(incoming)?;
    let Some(mut text) = existing.map(str::to_string) else {
        return Ok((incoming.to_string(), new.values().filter(|v| v.get("body").is_some()).count()));
    };
    let have = parse_object(&text)?;
    let mut added = 0;
    for (name, def) in new {
        if have.contains_key(&name) {
            continue;
        }
        text = set_top_level(&text, &name, &def)?;
        added += 1;
    }
    Ok((text, added))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obj(v: Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    fn plan_of(settings: Value) -> Plan {
        let mut p = Plan::default();
        plan_settings(&mut p, &obj(settings), &|f| f == "Menlo" || f == "Fira Code");
        p
    }

    fn got(p: &Plan, id: &str) -> Option<Value> {
        p.settings.iter().find(|m| m.id == id && m.lang.is_none()).map(|m| m.value.clone())
    }

    #[test]
    fn common_settings_translate() {
        let p = plan_of(json!({
            "editor.fontSize": 13, "editor.fontFamily": "'Missing Mono', \"Fira Code\", monospace", "editor.tabSize": 2,
            "editor.wordWrap": "on", "editor.minimap.enabled": false, "files.autoSave": "afterDelay", "files.autoSaveDelay": 500,
            "editor.lineNumbers": "relative", "editor.formatOnSave": true, "files.eol": "\r\n", "editor.rulers": [80, {"column": 120, "color": "#f00"}],
            "editor.codeActionsOnSave": {"source.fixAll.eslint": "explicit"}, "git.autofetch": true
        }));
        assert_eq!(got(&p, "font_size"), Some(json!(13)));
        assert_eq!(got(&p, "line_height"), Some(json!(20)), "automatic line height follows the font");
        assert_eq!(got(&p, "editor_font_family"), Some(json!("Fira Code")), "the first one installed");
        assert_eq!(got(&p, "tab_width"), Some(json!(2)));
        assert_eq!(got(&p, "word_wrap"), Some(json!("on")));
        assert_eq!(got(&p, "minimap"), Some(json!(false)));
        assert_eq!(got(&p, "autosave_delay_ms"), Some(json!(500)));
        assert_eq!(got(&p, "relative_line_numbers"), Some(json!(true)));
        assert_eq!(got(&p, "end_of_line"), Some(json!("crlf")));
        assert_eq!(got(&p, "rulers"), Some(json!([80, 120])));
        assert_eq!(got(&p, "eslint_fix_on_save"), Some(json!(true)));
        assert_eq!(got(&p, "git_auto_fetch_minutes"), Some(json!(3)));
        assert!(p.unmapped.is_empty(), "{:?}", p.unmapped);
    }

    #[test]
    fn line_height_in_pixels_or_as_a_multiple() {
        assert_eq!(got(&plan_of(json!({"editor.fontSize": 14, "editor.lineHeight": 1.6})), "line_height"), Some(json!(22)));
        assert_eq!(got(&plan_of(json!({"editor.lineHeight": 24})), "line_height"), Some(json!(24)));
    }

    #[test]
    fn what_has_no_counterpart_is_listed_not_lost() {
        let p = plan_of(json!({"editor.fontFamily": "Nowhere Mono", "editor.linkedEditing": true, "window.zoomLevel": 1, "telemetry.telemetryLevel": "off"}));
        assert_eq!(p.unmapped, vec!["editor.fontFamily", "editor.linkedEditing"]);
        assert_eq!(p.housekeeping, 2);
        assert!(p.settings.is_empty());
    }

    /// Every value this module can produce is one our settings accept.
    #[test]
    fn mapped_values_are_valid_settings() {
        let all: Value = serde_json::from_str(r#"{
            "editor.fontSize": 40, "editor.lineHeight": 1.2, "editor.fontFamily": "Menlo", "editor.tabSize": 16, "editor.insertSpaces": false,
            "editor.detectIndentation": false, "files.eol": "auto", "editor.renderWhitespace": "all", "editor.rulers": [], "editor.wordWrap": "bounded",
            "editor.lineNumbers": "on", "editor.minimap.enabled": true, "editor.cursorStyle": "block-outline", "editor.cursorBlinking": "smooth",
            "editor.stickyScroll.enabled": false, "editor.smoothScrolling": true, "editor.inlayHints.enabled": "offUnlessPressed", "editor.formatOnSave": true,
            "editor.selectionHighlight": false, "editor.occurrencesHighlight": "off", "editor.lightbulb.enabled": "onCode", "editor.wordBasedSuggestions": "matchingDocuments",
            "editor.inlineSuggest.enabled": false, "editor.codeActionsOnSave": {"source.fixAll": true}, "html.autoClosingTags": false, "files.trimTrailingWhitespace": true,
            "files.insertFinalNewline": true, "files.autoSave": "onFocusChange", "files.hotExit": "off", "workbench.editor.enablePreview": false,
            "explorer.compactFolders": false, "explorer.autoReveal": "focusNoScroll", "search.smartCase": true, "git.autofetch": "all", "git.autofetchPeriod": 1200,
            "git.blame.editorDecoration.enabled": true, "diffEditor.renderSideBySide": false, "diffEditor.ignoreTrimWhitespace": true,
            "terminal.integrated.macOptionIsMeta": true, "terminal.integrated.defaultProfile.osx": "zsh", "zenMode.fullScreen": false, "zenMode.centerLayout": false,
            "zenMode.hideLineNumbers": true, "python.analysis.diagnosticMode": "workspace", "eslint.enable": false, "errorLens.enabled": true
        }"#).unwrap();
        let p = plan_of(all);
        assert!(p.unmapped.is_empty(), "{:?}", p.unmapped);
        let defaults = crate::settings_layers::defaults_object();
        let mut layer: Map<String, Value> = p.settings.iter().map(|m| (m.id.clone(), m.value.clone())).collect();
        for m in &p.settings {
            assert!(defaults.contains_key(&m.id), "no such setting: {}", m.id);
            // A choice must be one the settings page knows.
            if let Some(crate::settings::Control::Choice(opts)) = crate::settings::SCHEMA.iter().find(|d| d.id == m.id).map(|d| d.control) {
                if !matches!(m.id.as_str(), "rulers" | "terminal_shell") {
                    let shown = m.value.as_str().map(str::to_string).unwrap_or_else(|| m.value.to_string());
                    assert!(opts.iter().any(|(v, _)| *v == shown), "{} = {shown}", m.id);
                }
            }
        }
        assert_eq!(crate::settings_layers::sanitize(&mut layer, &defaults, "x"), Vec::<String>::new());
    }

    #[test]
    fn language_blocks_and_their_other_settings() {
        let p = plan_of(json!({"[python]": {"editor.tabSize": 4, "editor.defaultFormatter": "ms-python.black-formatter"}, "[go][rust]": {"editor.formatOnSave": true}}));
        assert_eq!(p.settings.iter().filter(|m| m.lang.is_some()).count(), 2);
        assert_eq!(p.unmapped, vec!["[python] editor.defaultFormatter"]);
        let before = "{\n  // mine\n  \"font_size\": 15,\n  \"[python]\": { \"word_wrap\": \"on\" },\n}\n";
        let after = settings_text(before, &p.settings, &[]).unwrap();
        assert!(after.contains("// mine"), "comments stay: {after}");
        let o = parse_object(&after).unwrap();
        assert_eq!(o["font_size"], json!(15));
        assert_eq!(o["[python]"], json!({"word_wrap": "on", "tab_width": 4}));
        assert_eq!(o["[go][rust]"], json!({"format_on_save": true}));
    }

    #[test]
    fn a_broken_settings_file_here_is_never_written_over() {
        assert!(settings_text("{ \"font_size\": ", &[MappedSetting { from: "x".into(), id: "tab_width".into(), lang: None, value: json!(2) }], &[]).is_err());
        assert!(settings_text("", &[MappedSetting { from: "x".into(), id: "tab_width".into(), lang: None, value: json!(2) }], &[("cSpell.words".into(), json!(["ide"]))]).unwrap().contains("cSpell.words"));
    }

    #[test]
    fn snippets_merge_by_name() {
        let ours = "{\n  // keep\n  \"Log\": { \"prefix\": \"log\", \"body\": \"mine\" }\n}\n";
        let theirs = "{ \"Log\": { \"prefix\": \"log\", \"body\": \"theirs\" }, /* c */ \"For\": { \"prefix\": \"for\", \"body\": [\"for\", \"$0\"] }, }";
        let (text, added) = merge_snippets(Some(ours), theirs).unwrap();
        assert_eq!(added, 1);
        let o = parse_object(&text).unwrap();
        assert_eq!(o["Log"]["body"], json!("mine"));
        assert_eq!(o["For"]["body"], json!(["for", "$0"]));
        assert!(text.contains("// keep"));
        assert_eq!(merge_snippets(None, theirs).unwrap(), (theirs.to_string(), 2), "a new file is copied as it is");
    }

    #[test]
    fn a_profile_on_disk() {
        let home = std::env::temp_dir().join(format!("ide2-vsc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let data = if cfg!(target_os = "macos") { home.join("Library/Application Support") } else { home.join(".config") };
        let user = data.join("Code/User");
        let ext = home.join(".vscode/extensions");
        let put = |p: PathBuf, t: &str| {
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, t).unwrap();
        };
        put(user.join("settings.json"), "{ // c\n \"workbench.colorTheme\": \"One Dark Pro\", \"workbench.iconTheme\": \"mat\", \"cSpell.words\": [\"ide\"], \"editor.tabSize\": 2, }");
        put(user.join("keybindings.json"), "[{ \"key\": \"cmd+k\", \"command\": \"x\" }]");
        put(user.join("snippets/python.json"), "{ \"A\": { \"prefix\": \"a\", \"body\": \"b\" } }");
        put(user.join("snippets/empty.json"), "{ // nothing\n }");
        put(user.join("globalStorage/storage.json"), "{\"userDataProfiles\":[{\"location\":\"-1a\",\"name\":\"Work\"},{\"location\":\"../../etc\",\"name\":\"Bad\"}]}");
        put(user.join("profiles/-1a/settings.json"), "{}");
        put(ext.join("odp-1/package.json"), r#"{"name":"material-theme","publisher":"zhuangtongfa","displayName":"One Dark Pro","version":"1.0.0","engines":{"vscode":"*"},"contributes":{"themes":[{"label":"One Dark Pro","uiTheme":"vs-dark","path":"./t.json"}]}}"#);
        put(ext.join("mat-1/package.json"), r#"{"name":"mat","publisher":"PK","displayName":"Mat Icons","version":"1.0.0","engines":{"vscode":"*"},"contributes":{"iconThemes":[{"id":"mat","label":"Mat","path":"./i.json"}]}}"#);
        put(ext.join("spell-1/package.json"), r#"{"name":"code-spell-checker","publisher":"streetsidesoftware","displayName":"Code Spell Checker","version":"1.0.0","engines":{"vscode":"*"},"main":"./x.js","contributes":{"configuration":[{"properties":{"cSpell.words":{}}}]}}"#);
        put(ext.join("old-0/package.json"), r#"{"name":"old","publisher":"gone","version":"0.1.0","engines":{"vscode":"*"}}"#);
        put(
            ext.join("extensions.json"),
            r#"[{"identifier":{"id":"zhuangtongfa.material-theme"},"relativeLocation":"odp-1"},{"identifier":{"id":"PK.mat"},"relativeLocation":"mat-1"},{"identifier":{"id":"streetsidesoftware.code-spell-checker"},"relativeLocation":"spell-1"},{"identifier":{"id":"evil.x"},"relativeLocation":"../../../etc"}]"#,
        );
        let found = sources_in(&home);
        assert_eq!(found.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), vec!["VS Code", "VS Code (Work profile)"]);
        let p = scan(&found[0], &|_| false);
        assert_eq!(p.extensions.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(), vec!["streetsidesoftware.code-spell-checker", "PK.mat", "zhuangtongfa.material-theme"], "from the index: no leftovers, nothing outside the folder");
        assert_eq!(p.theme, Some(("One Dark Pro".into(), ThemePlan::Extension { ext: "zhuangtongfa.material-theme".into(), label: "One Dark Pro".into() })));
        assert_eq!(p.icon_theme, Some(("Mat".into(), "PK.mat".into(), "mat".into())));
        assert_eq!(p.keybindings, 1);
        assert_eq!(p.snippets.iter().map(|s| (s.name.as_str(), s.count)).collect::<Vec<_>>(), vec![("python.json", 1)]);
        assert_eq!(p.ext_settings, vec![("streetsidesoftware.code-spell-checker".into(), "cSpell.words".into(), json!(["ide"]))]);
        assert!(p.unmapped.is_empty(), "{:?}", p.unmapped);
        assert!(sources_in(&home.join("nobody")).is_empty());
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn themes_of_vs_code_itself_and_unknown_ones() {
        assert_eq!(plan_of(json!({"workbench.colorTheme": "Default Dark Modern"})).theme, Some(("Default Dark Modern".into(), ThemePlan::BuiltIn { id: "dark-modern", exact: true })));
        assert!(matches!(plan_of(json!({"workbench.colorTheme": "Quiet Light"})).theme, Some((_, ThemePlan::BuiltIn { id: "light", exact: false }))));
        let p = plan_of(json!({"workbench.colorTheme": "My Own"}));
        assert_eq!((p.theme, p.theme_unknown), (None, Some("My Own".into())));
        for id in ["dark-modern", "midnight", "light"] {
            assert!(crate::settings::THEMES.iter().any(|(t, _)| *t == id));
        }
    }

    #[test]
    fn extensions_that_are_a_switch_here() {
        let mut p = Plan::default();
        p.extensions = vec![FoundExtension { id: "vscodevim.vim".into(), title: "Vim".into(), manifest: None, verdict: None, settings: vec![] }];
        plan_settings(&mut p, &Map::new(), &|_| false);
        assert_eq!(got(&p, "vim_mode"), Some(json!(true)));
    }
}
