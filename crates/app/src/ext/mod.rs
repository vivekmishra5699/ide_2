//! Extensions.
//!
//! Extensions are VS Code packages from the Open VSX marketplace (or a
//! `.vsix` file). Their declarative parts are used natively:
//!
//! * colour themes → the editor's `Theme` (`vstheme.rs`),
//! * snippets → completion items (`snippets.rs`),
//! * languages + TextMate grammars → syntax highlighting for file types the
//!   built-in tree-sitter grammars don't cover (`textmate.rs`),
//! * file icon themes → the explorer's and tabs' icons (`icontheme.rs`).
//!
//! Code in an extension (its `main` script) runs in the extension host: a
//! separate, small process on QuickJS with LLRT's Node modules (the
//! `ide-exthost` crate; the editor's side is `exthost.rs`). What the host
//! has no counterpart for yet (side bar views, webviews, debuggers) is
//! listed per extension instead of pretending.
//!
//! Installed extensions live in `<config>/extensions/vsx/<id>-<version>/`;
//! `<config>/extensions/state.json` records which are disabled and the
//! chosen icon theme. `Registry` is owned by the app; the theme table is
//! also published to a process-wide slot so `Theme::from_name` can resolve
//! an extension theme by its label.

pub mod icontheme;
pub mod manifest;
pub mod market;
pub mod snippets;
pub mod textmate;
pub mod vstheme;

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, RwLock};

use manifest::Manifest;
use snippets::Snippet;

use crate::theme::Theme;

/// One installed extension.
#[derive(Clone, Debug)]
pub struct Installed {
    pub manifest: Manifest,
    pub dir: PathBuf,
    pub enabled: bool,
}

/// A colour theme offered by an installed, enabled extension.
#[derive(Clone, Debug, PartialEq)]
pub struct ThemeRef {
    pub label: String,
    /// Display name of the extension it comes from.
    pub from: String,
    pub ext_id: String,
    pub light: bool,
    root: PathBuf,
    file: PathBuf,
}

#[derive(Default)]
struct ThemeTable {
    sources: Vec<ThemeRef>,
    /// Converted themes by label (filled on first use).
    cache: HashMap<String, Theme>,
}

fn theme_table() -> &'static RwLock<ThemeTable> {
    static TABLE: OnceLock<RwLock<ThemeTable>> = OnceLock::new();
    TABLE.get_or_init(Default::default)
}

/// The extension theme called `label`, converted (and cached). `None` when
/// no enabled extension has it, or its file can't be read.
pub fn theme_by_label(label: &str) -> Option<Theme> {
    let table = theme_table();
    if let Some(t) = table.read().ok()?.cache.get(label) {
        return Some(*t);
    }
    let src = table.read().ok()?.sources.iter().find(|s| s.label.eq_ignore_ascii_case(label)).cloned()?;
    match vstheme::load(&src.root, &src.file, src.light) {
        Ok(theme) => {
            if let Ok(mut t) = table.write() {
                t.cache.insert(label.to_string(), theme);
            }
            Some(theme)
        }
        Err(e) => {
            tracing::warn!("theme {label:?} from {}: {e}", src.ext_id);
            None
        }
    }
}

/// Where installed extensions are kept.
pub fn extensions_root() -> PathBuf {
    crate::settings::config_dir().join("extensions").join("vsx")
}

fn state_path() -> PathBuf {
    crate::settings::config_dir().join("extensions").join("state.json")
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
struct State {
    #[serde(default)]
    disabled: BTreeSet<String>,
    /// `<extension id>/<icon theme id>`; empty = the built-in icons.
    #[serde(default)]
    icon_theme: String,
}

/// The installed extensions and what they contribute.
pub struct Registry {
    root: PathBuf,
    state_file: PathBuf,
    pub installed: Vec<Installed>,
    state: State,
    /// Snippets by language id (`*` = every language), loaded on first use.
    snippet_cache: HashMap<String, Arc<Vec<Snippet>>>,
    /// The user has snippet files of their own (looked up once).
    own_snippets: Option<bool>,
}

/// The user's own snippet files, named as VS Code names them:
/// `<language>.json`, and `*.code-snippets` for every language.
pub fn user_snippets_dir() -> PathBuf {
    crate::settings::config_dir().join("snippets")
}

/// The user's snippet files for `lang` (`*`: those for every language).
fn user_snippet_files(lang: &str) -> Vec<PathBuf> {
    let Ok(dir) = std::fs::read_dir(user_snippets_dir()) else { return Vec::new() };
    let mut files: Vec<PathBuf> = dir
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("").to_lowercase();
            if lang == "*" { name.ends_with(".code-snippets") } else { name.strip_suffix(".json") == Some(lang) }
        })
        .collect();
    files.sort();
    files
}

/// Order two dotted version strings ("1.10.0" after "1.9.3").
pub fn version_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    let parts = |v: &str| -> Vec<u64> { v.split(|c: char| !c.is_ascii_digit()).filter(|p| !p.is_empty()).take(4).map(|p| p.parse().unwrap_or(0)).collect() };
    let (pa, pb) = (parts(a), parts(b));
    for i in 0..pa.len().max(pb.len()) {
        let (x, y) = (pa.get(i).copied().unwrap_or(0), pb.get(i).copied().unwrap_or(0));
        if x != y {
            return x.cmp(&y);
        }
    }
    std::cmp::Ordering::Equal
}

impl Registry {
    /// Read the installed extensions from the config folder.
    pub fn load() -> Registry {
        Self::load_from(extensions_root(), state_path())
    }

    pub fn load_from(root: PathBuf, state_file: PathBuf) -> Registry {
        let state: State = std::fs::read_to_string(&state_file).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        let mut reg = Registry { root, state_file, installed: Vec::new(), state, snippet_cache: HashMap::new(), own_snippets: None };
        reg.rescan();
        reg
    }

    /// Re-read the extensions folder.
    fn rescan(&mut self) {
        let mut found: Vec<Installed> = Vec::new();
        if let Ok(rd) = std::fs::read_dir(&self.root) {
            for e in rd.flatten() {
                let dir = e.path();
                let name = e.file_name().to_string_lossy().into_owned();
                // Half-finished installs are swept away.
                if name.starts_with(".installing-") {
                    let _ = std::fs::remove_dir_all(&dir);
                    continue;
                }
                if !dir.is_dir() || name.starts_with('.') {
                    continue;
                }
                match Manifest::load(&dir) {
                    Ok(manifest) => {
                        let enabled = !self.state.disabled.contains(&manifest.id);
                        found.push(Installed { manifest, dir, enabled });
                    }
                    Err(e) => tracing::warn!("extension {name}: {e}"),
                }
            }
        }
        // Two folders of one extension (an interrupted update): the newer
        // version wins, the older folder is removed.
        found.sort_by(|a, b| a.manifest.id.cmp(&b.manifest.id).then_with(|| version_cmp(&b.manifest.version, &a.manifest.version)));
        let mut kept: Vec<Installed> = Vec::new();
        for ext in found {
            if kept.last().is_some_and(|k| k.manifest.id == ext.manifest.id) {
                let _ = std::fs::remove_dir_all(&ext.dir);
            } else {
                kept.push(ext);
            }
        }
        kept.sort_by_key(|e| e.manifest.display_name.to_lowercase());
        self.installed = kept;
        self.republish();
    }

    fn save_state(&self) {
        if let Some(dir) = self.state_file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(text) = serde_json::to_string_pretty(&self.state) {
            if let Err(e) = std::fs::write(&self.state_file, text) {
                tracing::warn!("could not save extension state: {e}");
            }
        }
    }

    /// Push what the enabled extensions contribute to the shared tables.
    fn republish(&mut self) {
        self.snippet_cache.clear();
        let sources = self.themes();
        if let Ok(mut t) = theme_table().write() {
            t.sources = sources;
            t.cache.clear();
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn get(&self, id: &str) -> Option<&Installed> {
        self.installed.iter().find(|e| e.manifest.id == id)
    }

    fn enabled(&self) -> impl Iterator<Item = &Installed> {
        self.installed.iter().filter(|e| e.enabled)
    }

    /// An install finished: `dir` is the new extension folder. Older
    /// versions of the same extension are removed. Returns its id.
    pub fn installed_at(&mut self, dir: &Path) -> Result<String, String> {
        let manifest = Manifest::load(dir)?;
        let id = manifest.id.clone();
        for old in self.installed.iter().filter(|e| e.manifest.id == id && e.dir != dir) {
            let _ = std::fs::remove_dir_all(&old.dir);
        }
        // A fresh install of something that was disabled is wanted again.
        if self.state.disabled.remove(&id) {
            self.save_state();
        }
        self.rescan();
        Ok(id)
    }

    /// Remove an extension from disk.
    pub fn uninstall(&mut self, id: &str) -> Result<(), String> {
        let Some(ext) = self.get(id) else { return Ok(()) };
        // Only ever delete inside the extensions folder.
        if !ext.dir.starts_with(&self.root) || ext.dir == self.root {
            return Err("Refusing to remove a folder outside the extensions directory.".into());
        }
        std::fs::remove_dir_all(&ext.dir).map_err(|e| format!("Could not remove the extension: {e}"))?;
        self.state.disabled.remove(id);
        if self.state.icon_theme.starts_with(&format!("{id}/")) {
            self.state.icon_theme.clear();
        }
        self.save_state();
        self.rescan();
        Ok(())
    }

    pub fn set_enabled(&mut self, id: &str, enabled: bool) {
        if enabled {
            self.state.disabled.remove(id);
        } else {
            self.state.disabled.insert(id.to_string());
        }
        self.save_state();
        if let Some(e) = self.installed.iter_mut().find(|e| e.manifest.id == id) {
            e.enabled = enabled;
        }
        self.republish();
    }

    /// Colour themes of the enabled extensions. A label two extensions share
    /// is qualified with the extension's name so each stays selectable.
    pub fn themes(&self) -> Vec<ThemeRef> {
        let mut out: Vec<ThemeRef> = Vec::new();
        for ext in self.enabled() {
            for t in &ext.manifest.themes {
                let Some(file) = manifest::resolve_inside(&ext.dir, &ext.dir, &t.path) else { continue };
                let builtin = crate::settings::THEMES.iter().any(|(id, name)| id.eq_ignore_ascii_case(&t.label) || name.eq_ignore_ascii_case(&t.label));
                let taken = builtin || out.iter().any(|o| o.label.eq_ignore_ascii_case(&t.label));
                let label = if taken { format!("{} ({})", t.label, ext.manifest.display_name) } else { t.label.clone() };
                out.push(ThemeRef { label, from: ext.manifest.display_name.clone(), ext_id: ext.manifest.id.clone(), light: t.light, root: ext.dir.clone(), file });
            }
        }
        out
    }

    /// The language id an enabled extension gives `path`, if any declares
    /// its file name or extension.
    pub fn language_for(&self, path: &Path) -> Option<&manifest::LanguageEntry> {
        let name = path.file_name()?.to_str()?;
        let lower = name.to_lowercase();
        let mut best: Option<(usize, &manifest::LanguageEntry)> = None;
        for ext in self.enabled() {
            for lang in &ext.manifest.languages {
                if lang.filenames.iter().any(|f| f == name) {
                    return Some(lang);
                }
                // The longest matching extension wins (`.d.ts` over `.ts`).
                if let Some(n) = lang.extensions.iter().filter(|e| lower.ends_with(e.as_str()) && lower.len() > e.len()).map(String::len).max() {
                    if best.is_none_or(|(b, _)| n > b) {
                        best = Some((n, lang));
                    }
                }
            }
        }
        best.map(|b| b.1)
    }

    /// The user's snippet files changed: read them again when next needed.
    pub fn forget_snippets(&mut self) {
        self.snippet_cache.clear();
        self.own_snippets = None;
    }

    /// Whether any snippet can exist at all (asked while typing).
    pub fn may_have_snippets(&mut self) -> bool {
        !self.installed.is_empty() || *self.own_snippets.get_or_insert_with(|| std::fs::read_dir(user_snippets_dir()).is_ok_and(|mut d| d.next().is_some()))
    }

    /// Snippets that apply to a file whose language ids are `langs` (the
    /// editor's own id and an extension's, when they differ).
    pub fn snippets_for(&mut self, langs: &[&str]) -> Vec<Arc<Vec<Snippet>>> {
        let mut out = Vec::new();
        let mut wanted: Vec<String> = langs.iter().map(|l| l.to_lowercase()).collect();
        wanted.dedup();
        for lang in wanted.iter().map(String::as_str).chain(std::iter::once("*")) {
            if !self.snippet_cache.contains_key(lang) {
                let mut list: Vec<Snippet> = Vec::new();
                for ext in self.installed.iter().filter(|e| e.enabled) {
                    for entry in &ext.manifest.snippets {
                        let applies = if lang == "*" { entry.languages.is_empty() } else { entry.languages.iter().any(|l| l == lang) };
                        if !applies {
                            continue;
                        }
                        let Some(file) = manifest::resolve_inside(&ext.dir, &ext.dir, &entry.path) else { continue };
                        match snippets::load(&file) {
                            Ok(found) => list.extend(found),
                            Err(e) => tracing::warn!("snippets {}: {e}", file.display()),
                        }
                    }
                }
                for file in user_snippet_files(lang) {
                    match snippets::load(&file) {
                        Ok(found) => list.extend(found),
                        Err(e) => tracing::warn!("snippets {}: {e}", file.display()),
                    }
                }
                self.snippet_cache.insert(lang.to_string(), Arc::new(list));
            }
            if let Some(list) = self.snippet_cache.get(lang).filter(|l| !l.is_empty()) {
                out.push(list.clone());
            }
        }
        // Global snippet files limit individual snippets by `scope`.
        out
    }

    /// Languages and grammars of the enabled extensions, for the TextMate
    /// highlighter.
    pub fn grammar_setup(&self) -> (Vec<textmate::LanguageMatch>, Vec<textmate::GrammarSource>) {
        let mut langs = Vec::new();
        let mut sources: Vec<textmate::GrammarSource> = Vec::new();
        for ext in self.enabled() {
            for g in &ext.manifest.grammars {
                let Some(path) = manifest::resolve_inside(&ext.dir, &ext.dir, &g.path) else { continue };
                // The first extension to provide a scope keeps it.
                if sources.iter().any(|s| s.scope == g.scope_name) {
                    continue;
                }
                sources.push(textmate::GrammarSource { scope: g.scope_name.clone(), path, inject_to: g.inject_to.clone() });
                let Some(lang) = g.language.as_deref().and_then(|id| ext.manifest.languages.iter().find(|l| l.id == id)) else { continue };
                if lang.extensions.is_empty() && lang.filenames.is_empty() {
                    continue;
                }
                // Several grammars for one language: the last one listed is
                // the one VS Code uses (PHP lists its HTML-with-PHP grammar
                // after the plain PHP one).
                langs.retain(|l: &textmate::LanguageMatch| !(l.name == lang.name && l.extensions == lang.extensions));
                langs.push(textmate::LanguageMatch { name: lang.name.clone(), extensions: lang.extensions.clone(), filenames: lang.filenames.clone(), scope: g.scope_name.clone() });
            }
        }
        (langs, sources)
    }

    /// Comment markers an extension's `language-configuration.json` gives
    /// the language of `path`: `(line comment, (block open, block close))`.
    pub fn comment_tokens(&self, path: &Path) -> Option<(Option<String>, Option<(String, String)>)> {
        let lang = self.language_for(path)?;
        let ext = self.enabled().find(|e| e.manifest.languages.iter().any(|l| l.id == lang.id && l.configuration.is_some()))?;
        let rel = ext.manifest.languages.iter().find(|l| l.id == lang.id)?.configuration.as_deref()?;
        let file = manifest::resolve_inside(&ext.dir, &ext.dir, rel)?;
        let text = std::fs::read_to_string(file).ok()?;
        let v: serde_json::Value = serde_json::from_str(&crate::tasks::strip_jsonc(text.trim_start_matches('\u{feff}'))).ok()?;
        let c = v.get("comments")?;
        let line = c.get("lineComment").and_then(|l| l.as_str().map(str::to_string).or_else(|| l.get("comment").and_then(serde_json::Value::as_str).map(str::to_string)));
        let block = c.get("blockComment").and_then(serde_json::Value::as_array).and_then(|a| Some((a.first()?.as_str()?.to_string(), a.get(1)?.as_str()?.to_string())));
        Some((line, block))
    }

    /// Key (`<extension id>/<theme id>`) of the chosen file icon theme;
    /// empty for the built-in icons.
    pub fn icon_theme(&self) -> &str {
        &self.state.icon_theme
    }

    pub fn set_icon_theme(&mut self, key: &str) {
        self.state.icon_theme = key.to_string();
        self.save_state();
    }

    /// File icon themes of the enabled extensions: `(key, label, from)`.
    pub fn icon_themes(&self) -> Vec<(String, String, String)> {
        self.enabled().flat_map(|e| e.manifest.icon_themes.iter().map(move |t| (format!("{}/{}", e.manifest.id, t.id), t.label.clone(), e.manifest.display_name.clone()))).collect()
    }

    /// Load the chosen file icon theme. `None` when the built-in icons are
    /// in use (or the chosen theme's extension is gone or disabled).
    pub fn load_icon_theme(&self) -> Option<Result<icontheme::IconTheme, String>> {
        let key = self.state.icon_theme.as_str();
        let (ext_id, theme_id) = key.split_once('/')?;
        let ext = self.enabled().find(|e| e.manifest.id == ext_id)?;
        let t = ext.manifest.icon_themes.iter().find(|t| t.id == theme_id)?;
        let file = manifest::resolve_inside(&ext.dir, &ext.dir, &t.path)?;
        Some(icontheme::IconTheme::load(&ext.dir, &file, key))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Registries publish to one process-wide theme table; tests that make
    /// one take turns.
    pub(crate) static TABLE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn scratch(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("ide2-ext-reg-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("vsx")).unwrap();
        d
    }

    fn write_ext(root: &Path, folder: &str, pkg: &str, files: &[(&str, &str)]) -> PathBuf {
        let dir = root.join(folder);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("package.json"), pkg).unwrap();
        for (p, text) in files {
            let f = dir.join(p);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, text).unwrap();
        }
        dir
    }

    const THEME: &str = r##"{ "colors": { "editor.background": "#101010", "editor.foreground": "#e0e0e0" }, "tokenColors": [{ "scope": "comment", "settings": { "foreground": "#777777" } }] }"##;

    #[test]
    fn versions_compare_numerically() {
        use std::cmp::Ordering::*;
        assert_eq!(version_cmp("1.10.0", "1.9.3"), Greater);
        assert_eq!(version_cmp("2.0", "2.0.0"), Equal);
        assert_eq!(version_cmp("0.9.9", "1.0.0"), Less);
    }

    #[test]
    fn registry_tracks_install_disable_and_uninstall() {
        let _turn = TABLE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let base = scratch("life");
        let root = base.join("vsx");
        let state = base.join("state.json");
        let pkg = |ver: &str| format!(r#"{{ "name": "night", "publisher": "acme", "displayName": "Night", "version": "{ver}", "contributes": {{ "themes": [{{ "label": "Night Owlish", "uiTheme": "vs-dark", "path": "./t.json" }}], "snippets": [{{ "language": "rust", "path": "./s.json" }}, {{ "path": "./g.code-snippets" }}] }} }}"#);
        let snip = r#"{ "Main": { "prefix": "fmain", "body": "fn main() {\n\t$0\n}" } }"#;
        let global = r#"{ "Todo": { "prefix": "todo", "body": "TODO: $1" } }"#;
        write_ext(&root, "acme.night-1.0.0", &pkg("1.0.0"), &[("t.json", THEME), ("s.json", snip), ("g.code-snippets", global)]);
        write_ext(&root, ".installing-zzz", "{}", &[]);
        let mut reg = Registry::load_from(root.clone(), state.clone());
        assert_eq!(reg.installed.len(), 1);
        assert!(!root.join(".installing-zzz").exists());
        assert!(reg.get("acme.night").is_some_and(|e| e.enabled));

        // Its theme resolves by label, through the shared table.
        assert_eq!(reg.themes().len(), 1);
        let theme = theme_by_label("Night Owlish").expect("theme");
        assert!(!theme.is_light);
        assert!((theme.bg_editor[0] - 16.0 / 255.0).abs() < 1e-4);

        // Snippets: by language, plus the global file.
        let rust: Vec<String> = reg.snippets_for(&["rust"]).iter().flat_map(|l| l.iter().map(|s| s.prefix.clone())).collect();
        assert_eq!(rust, vec!["fmain", "todo"]);
        let py: Vec<String> = reg.snippets_for(&["python"]).iter().flat_map(|l| l.iter().map(|s| s.prefix.clone())).collect();
        assert_eq!(py, vec!["todo"]);

        // An update arrives in its own folder; the old one goes.
        let new_dir = write_ext(&root, "acme.night-1.1.0", &pkg("1.1.0"), &[("t.json", THEME), ("s.json", snip), ("g.code-snippets", global)]);
        assert_eq!(reg.installed_at(&new_dir).unwrap(), "acme.night");
        assert_eq!(reg.installed.len(), 1);
        assert_eq!(reg.get("acme.night").unwrap().manifest.version, "1.1.0");
        assert!(!root.join("acme.night-1.0.0").exists());

        // Disabled: still installed, contributes nothing; survives a reload.
        reg.set_enabled("acme.night", false);
        assert!(reg.themes().is_empty());
        assert!(theme_by_label("Night Owlish").is_none());
        assert!(reg.snippets_for(&["rust"]).is_empty());
        let reloaded = Registry::load_from(root.clone(), state.clone());
        assert!(!reloaded.get("acme.night").unwrap().enabled);
        reg.set_enabled("acme.night", true);
        assert_eq!(reg.themes().len(), 1);

        reg.uninstall("acme.night").unwrap();
        assert!(reg.installed.is_empty());
        assert!(!root.join("acme.night-1.1.0").exists());
        assert!(theme_by_label("Night Owlish").is_none());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn languages_match_by_longest_extension_or_exact_name() {
        let _turn = TABLE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let base = scratch("lang");
        let root = base.join("vsx");
        write_ext(
            &root,
            "a.langs-1.0.0",
            r#"{ "name": "langs", "publisher": "a", "version": "1.0.0", "contributes": {
                "languages": [
                    { "id": "kotlin", "aliases": ["Kotlin"], "extensions": [".kt", ".kts"] },
                    { "id": "blade", "extensions": [".blade.php"] },
                    { "id": "php", "extensions": [".php"] },
                    { "id": "dockerfile", "filenames": ["Dockerfile"], "extensions": [".dockerfile"] }
                ],
                "grammars": [{ "language": "kotlin", "scopeName": "source.kotlin", "path": "./k.json" }] } }"#,
            &[("k.json", "{}")],
        );
        let reg = Registry::load_from(root, base.join("state.json"));
        let id = |p: &str| reg.language_for(Path::new(p)).map(|l| l.id.as_str());
        assert_eq!(id("src/Main.KT"), Some("kotlin"));
        assert_eq!(id("views/home.blade.php"), Some("blade"));
        assert_eq!(id("index.php"), Some("php"));
        assert_eq!(id("Dockerfile"), Some("dockerfile"));
        assert_eq!(id("notes.txt"), None);
        assert_eq!(id(".kt"), None);
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Against the real marketplace (network): `cargo test -p ide-app --bins
    /// -- --ignored live_marketplace --nocapture`.
    #[test]
    #[ignore]
    fn live_marketplace() {
        let _turn = TABLE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let base = scratch("live");
        let root = base.join("vsx");
        let (found, total) = market::search("", market::Category::Themes, 0, 5).expect("search");
        println!("most downloaded themes ({total} in all):");
        for l in &found {
            println!("  {} — {} ({} downloads)", l.id(), l.display_name, market::short_count(l.downloads));
        }
        assert!(!found.is_empty() && total > 100);
        let hex = |c: [f32; 4]| format!("#{:02x}{:02x}{:02x}", (c[0] * 255.0).round() as u8, (c[1] * 255.0).round() as u8, (c[2] * 255.0).round() as u8);
        let mut reg = Registry::load_from(root.clone(), base.join("state.json"));
        for (ns, name) in [("dracula-theme", "theme-dracula"), ("zhuangtongfa", "material-theme"), ("GitHub", "github-vscode-theme"), ("Catppuccin", "catppuccin-vsc"), ("enkia", "tokyo-night"), ("sdras", "night-owl"), ("monokai", "theme-monokai-pro-vscode")] {
            let d = match market::details(ns, name) {
                Ok(d) => d,
                Err(e) => {
                    println!("{ns}.{name}: {e}");
                    continue;
                }
            };
            let dir = match market::download_and_install(&d.listing, &root) {
                Ok(dir) => dir,
                Err(e) => {
                    println!("{ns}.{name}: install failed: {e}");
                    continue;
                }
            };
            let id = reg.installed_at(&dir).expect("register");
            let m = reg.get(&id).unwrap().manifest.clone();
            let size: u64 = walk(&dir);
            println!("{id} {} — {} — {} KB on disk — {:?}", m.version, m.provides_line(), size / 1024, m.support());
            for t in reg.themes().iter().filter(|t| t.ext_id == id).take(3) {
                match theme_by_label(&t.label) {
                    Some(th) => {
                        let k = |n: &str| hex(th.syntax[crate::syntax::HIGHLIGHT_NAMES.iter().position(|x| *x == n).unwrap()]);
                        println!(
                            "    {:<28} bg {} fg {} side {} accent {} border {} sel-contrast {:.1} | kw {} fn {} str {} type {} cmt {} num {} var {} prop {}",
                            t.label,
                            hex(th.bg_editor),
                            hex(th.fg_text),
                            hex(th.bg_sidebar),
                            hex(th.accent),
                            hex(th.border),
                            vstheme::contrast(th.fg_text, th.bg_editor),
                            k("keyword"),
                            k("function"),
                            k("string"),
                            k("type"),
                            k("comment"),
                            k("number"),
                            k("variable"),
                            k("property")
                        );
                        assert!(vstheme::contrast(th.fg_text, th.bg_editor) > 3.0, "{} unreadable", t.label);
                    }
                    None => println!("    {} FAILED to convert", t.label),
                }
            }
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Real language extensions through the grammar engine (network):
    /// `cargo test -p ide-app --bins -- --ignored live_grammars --nocapture`.
    #[test]
    #[ignore]
    fn live_grammars() {
        use crate::syntax::HIGHLIGHT_NAMES;
        let _turn = TABLE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let base = scratch("livegram");
        let root = base.join("vsx");
        let mut reg = Registry::load_from(root.clone(), base.join("state.json"));
        for (ns, name) in [("vscode", "java"), ("vscode", "php"), ("mathiasfrohlich", "Kotlin"), ("vscode", "sql"), ("vscode", "swift"), ("vscode", "csharp"), ("vscode", "ruby"), ("vscode", "lua"), ("vscode", "docker"), ("vscode", "ini")] {
            match market::details(ns, name).and_then(|d| market::download_and_install(&d.listing, &root)) {
                Ok(dir) => {
                    let id = reg.installed_at(&dir).expect("register");
                    let m = &reg.get(&id).unwrap().manifest;
                    println!("{id} {}: {} [{:?}]", m.version, m.provides_line(), m.support());
                }
                Err(e) => println!("{ns}.{name}: {e}"),
            }
        }
        let (langs, sources) = reg.grammar_setup();
        println!("{} languages, {} grammars", langs.len(), sources.len());
        let mut h = textmate::Highlighter::new(langs, sources);
        let samples: &[(&str, &str)] = &[
            ("Main.java", "package app;\n\nimport java.util.List;\n\n/** Doc */\npublic class Main {\n    private static final int MAX = 10;\n    public static void main(String[] args) {\n        String s = \"hi \\n\"; // note\n        System.out.println(s + MAX);\n    }\n}"),
            ("App.kt", "package app\n\nimport kotlin.math.max\n\n// comment\ndata class User(val name: String, val age: Int = 3)\n\nfun main() {\n    val u = User(\"a ${1 + 2}\", 42)\n    println(u.name)\n}"),
            ("index.php", "<?php\nnamespace App;\n\n// note\nfunction add(int $a, int $b): int {\n    return $a + $b;\n}\n$x = \"v: {$a}\";\necho add(1, 2);\n?>\n<p>html</p>"),
            ("q.sql", "-- top\nSELECT id, name FROM users WHERE age > 21 AND name = 'bob';"),
            ("a.swift", "import Foundation\n\nstruct Point { var x: Int = 0 }\nfunc add(_ a: Int, b: Int) -> Int { return a + b } // c\nlet s = \"hi \\(add(1, b: 2))\""),
            ("A.cs", "using System;\nnamespace N {\n  public class A {\n    public static void Main(string[] args) { var x = 5; Console.WriteLine($\"{x}\"); /* c */ }\n  }\n}"),
            ("a.rb", "# c\nclass Dog < Animal\n  def bark(times = 2)\n    puts \"woof #{times}\" if times > 0\n  end\nend"),
            ("a.lua", "-- c\nlocal function add(a, b)\n  return a + b\nend\nprint(add(1, 2), \"s\")"),
            ("Dockerfile", "# c\nFROM node:20 AS build\nRUN npm ci && npm run build\nCOPY . /app"),
            ("a.ini", "; c\n[section]\nkey = value\nn = 12"),
        ];
        for (file, src) in samples {
            let Some(scope) = h.scope_for(Path::new(file)).map(str::to_string) else {
                println!("{file}: NO GRAMMAR");
                continue;
            };
            let lines: Vec<&str> = src.split('\n').collect();
            let (spans, done) = h.highlight(file, &scope, 1, lines.len(), |i| lines.get(i).map(|l| l.to_string()), 0..lines.len(), std::time::Duration::from_secs(10));
            assert!(done);
            println!("--- {file} ({scope})");
            let mut seen: std::collections::BTreeSet<&str> = Default::default();
            for (l, sp) in lines.iter().zip(&spans) {
                let chars: Vec<char> = l.chars().collect();
                let shown: Vec<String> = sp.iter().map(|s| format!("{}:{}", chars[s.start as usize..s.end as usize].iter().collect::<String>().trim(), HIGHLIGHT_NAMES[s.kind as usize])).collect();
                seen.extend(sp.iter().map(|s| HIGHLIGHT_NAMES[s.kind as usize]));
                println!("    {}", shown.join(" | "));
            }
            assert!(seen.contains("comment") && (seen.contains("keyword") || seen.contains("string") || seen.contains("property")), "{file}: only {seen:?}");
        }
        // Speed: a long Java file, cold then after a one-line edit.
        let scope = h.scope_for(Path::new("Big.java")).unwrap().to_string();
        let unit = samples[0].1;
        let mut big: Vec<String> = (0..600).flat_map(|_| unit.split('\n').map(str::to_string)).collect();
        let t = std::time::Instant::now();
        let (_, done) = h.highlight("big", &scope, 1, big.len(), |i| big.get(i).cloned(), 0..big.len(), std::time::Duration::from_secs(30));
        let cold = t.elapsed();
        assert!(done);
        big[3000] = "    int edited = 1; // changed".into();
        let t = std::time::Instant::now();
        let (_, done) = h.highlight("big", &scope, 2, big.len(), |i| big.get(i).cloned(), 0..big.len(), std::time::Duration::from_secs(30));
        assert!(done);
        println!("speed: {} lines cold {:.0} ms ({:.0} lines/ms), after an edit {:.1} ms", big.len(), cold.as_secs_f64() * 1e3, big.len() as f64 / (cold.as_secs_f64() * 1e3), t.elapsed().as_secs_f64() * 1e3);
        let _ = std::fs::remove_dir_all(&base);
    }

    fn walk(dir: &Path) -> u64 {
        std::fs::read_dir(dir).map(|rd| rd.flatten().map(|e| if e.path().is_dir() { walk(&e.path()) } else { e.metadata().map(|m| m.len()).unwrap_or(0) }).sum()).unwrap_or(0)
    }
}
