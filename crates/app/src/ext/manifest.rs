//! An extension's `package.json`, reduced to what this editor can use.
//!
//! Extensions come in VS Code's package format (that is what the Open VSX
//! registry serves). The parts that are *data* — colour themes, file icon
//! themes, snippets, language definitions and TextMate grammars — are read
//! here and used natively. The part that is *code* (`main`, a script for
//! VS Code's Node.js extension host) runs in this editor's own extension
//! host; `Manifest::support` says how much of an extension works, so the UI
//! can be honest about what installing it will do.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde_json::Value;

/// A colour theme an extension ships.
#[derive(Clone, Debug, PartialEq)]
pub struct ThemeEntry {
    pub label: String,
    /// `vs` / `hc-light` are light bases; everything else is dark.
    pub light: bool,
    /// Path of the theme file, relative to the extension folder.
    pub path: String,
}

/// A file icon theme an extension ships.
#[derive(Clone, Debug, PartialEq)]
pub struct IconThemeEntry {
    pub id: String,
    pub label: String,
    pub path: String,
}

/// A snippet file and the languages it is for (empty = every language).
#[derive(Clone, Debug, PartialEq)]
pub struct SnippetEntry {
    pub languages: Vec<String>,
    pub path: String,
}

/// A language an extension declares: how to recognize its files.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LanguageEntry {
    pub id: String,
    /// Human name (first alias).
    pub name: String,
    /// Lower-case, with the leading dot (`.kt`).
    pub extensions: Vec<String>,
    pub filenames: Vec<String>,
    /// `language-configuration.json` (comments, brackets), if any.
    pub configuration: Option<String>,
}

/// A TextMate grammar an extension ships.
#[derive(Clone, Debug, PartialEq)]
pub struct GrammarEntry {
    /// Language id it highlights; `None` for a grammar only other grammars
    /// include (or inject).
    pub language: Option<String>,
    pub scope_name: String,
    pub path: String,
    /// Scopes of other grammars this one is injected into.
    pub inject_to: Vec<String>,
}

/// A command an extension contributes to the command palette.
#[derive(Clone, Debug, PartialEq)]
pub struct CommandEntry {
    pub id: String,
    pub title: String,
    pub category: Option<String>,
}

/// How much of an extension works here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Support {
    /// Everything it contributes works: data this editor uses natively,
    /// and code the extension host runs.
    Full,
    /// Part of it works; the rest needs something this editor lacks (side
    /// bar views, webviews, a debugger), or is code for the web only.
    Partial,
    /// Nothing in it can be used here.
    None,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Manifest {
    /// `publisher.name`, lower-cased: the extension's identity.
    pub id: String,
    pub publisher: String,
    pub name: String,
    pub display_name: String,
    pub description: String,
    pub version: String,
    pub categories: Vec<String>,
    /// Icon path relative to the extension folder.
    pub icon: Option<String>,
    pub license: Option<String>,
    pub repository: Option<String>,
    /// It has a `main` / `browser` entry point: code for VS Code's
    /// extension host.
    pub has_code: bool,
    /// Its Node.js entry point (`main`), relative to the extension folder:
    /// the code the extension host runs. `None` for data-only extensions
    /// and for ones written only for the web (`browser`).
    pub main: Option<String>,
    /// Commands for the palette (those it doesn't hide from it).
    pub commands: Vec<CommandEntry>,
    pub themes: Vec<ThemeEntry>,
    pub icon_themes: Vec<IconThemeEntry>,
    pub snippets: Vec<SnippetEntry>,
    pub languages: Vec<LanguageEntry>,
    pub grammars: Vec<GrammarEntry>,
    /// Other contribution points it declares (`commands`, `debuggers`…):
    /// features that need its code.
    pub code_features: Vec<String>,
    /// Other extensions bundled by reference (`extensionPack`).
    pub pack: Vec<String>,
}

/// Contribution points that are plain data but have no use here; they are
/// neither counted as supported nor reported as "needs code".
const IGNORED_POINTS: &[&str] = &["configurationDefaults", "jsonValidation", "productIconThemes", "semanticTokenScopes", "walkthroughs", "localizations", "colors", "icons"];

/// Friendly names for the contribution points that need an extension's code.
fn code_feature_name(point: &str) -> Option<&'static str> {
    Some(match point {
        "commands" | "menus" | "keybindings" | "submenus" => "Commands and menus",
        "configuration" => "Settings",
        "debuggers" | "breakpoints" => "Debugger",
        "views" | "viewsContainers" | "viewsWelcome" => "Side bar views",
        "taskDefinitions" | "problemMatchers" | "problemPatterns" => "Tasks",
        "customEditors" | "notebooks" | "notebookRenderer" => "Custom editors",
        "terminal" => "Terminal profiles",
        "authentication" => "Sign-in",
        "chatParticipants" | "languageModelTools" | "languageModels" | "mcpServerDefinitionProviders" => "AI features",
        "semanticTokenTypes" | "semanticTokenModifiers" => "Semantic highlighting",
        "codeActions" | "documentation" => "Code actions",
        "resourceLabelFormatters" | "typescriptServerPlugins" | "htmlLanguageParticipants" | "terminalQuickFixes" | "debugVisualizers" | "remoteHelp" | "speechProviders" => "Editor integrations",
        _ => return None,
    })
}

impl Manifest {
    /// Read `<dir>/package.json` (with its `package.nls.json` strings).
    pub fn load(dir: &Path) -> Result<Manifest, String> {
        let text = std::fs::read_to_string(dir.join("package.json")).map_err(|e| format!("package.json: {e}"))?;
        let nls = std::fs::read_to_string(dir.join("package.nls.json")).ok();
        Manifest::parse(&text, nls.as_deref())
    }

    /// Parse a `package.json`. `nls` is the text of `package.nls.json`,
    /// which holds the strings `%placeholders%` stand for.
    pub fn parse(text: &str, nls: Option<&str>) -> Result<Manifest, String> {
        let v: Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).map_err(|e| format!("package.json is not valid JSON: {e}"))?;
        let strings: HashMap<String, String> = nls
            .and_then(|t| serde_json::from_str::<Value>(t.trim_start_matches('\u{feff}')).ok())
            .and_then(|n| n.as_object().cloned())
            .map(|o| {
                o.into_iter()
                    .filter_map(|(k, v)| {
                        // A value is a string, or `{ "message": "…" }`.
                        let s = v.as_str().map(str::to_string).or_else(|| v.get("message").and_then(Value::as_str).map(str::to_string))?;
                        Some((k, s))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let tr = |s: &str| -> String {
            match s.strip_prefix('%').and_then(|r| r.strip_suffix('%')) {
                Some(key) => strings.get(key).cloned().unwrap_or_else(|| s.to_string()),
                None => s.to_string(),
            }
        };
        let text_of = |v: &Value, key: &str| v.get(key).and_then(Value::as_str).map(|s| tr(s.trim()));
        let name = text_of(&v, "name").filter(|s| !s.is_empty()).ok_or("package.json has no name")?;
        let publisher = text_of(&v, "publisher").unwrap_or_default();
        let strings_of = |v: Option<&Value>| -> Vec<String> {
            match v {
                Some(Value::String(s)) => vec![s.clone()],
                Some(Value::Array(a)) => a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect(),
                _ => Vec::new(),
            }
        };
        let rel = |s: &str| s.trim_start_matches("./").replace('\\', "/");

        let mut m = Manifest {
            id: if publisher.is_empty() { name.to_lowercase() } else { format!("{}.{}", publisher.to_lowercase(), name.to_lowercase()) },
            display_name: text_of(&v, "displayName").filter(|s| !s.is_empty()).unwrap_or_else(|| name.clone()),
            description: text_of(&v, "description").unwrap_or_default(),
            version: text_of(&v, "version").unwrap_or_else(|| "0.0.0".into()),
            categories: strings_of(v.get("categories")),
            icon: text_of(&v, "icon").map(|s| rel(&s)).filter(|s| !s.is_empty()),
            license: text_of(&v, "license").filter(|s| !s.is_empty()),
            repository: match v.get("repository") {
                Some(Value::String(s)) => Some(s.clone()),
                Some(o) => o.get("url").and_then(Value::as_str).map(str::to_string),
                None => None,
            }
            .map(|u| u.trim_start_matches("git+").trim_end_matches(".git").to_string()),
            has_code: ["main", "browser"].iter().any(|k| v.get(*k).and_then(Value::as_str).is_some_and(|s| !s.is_empty())),
            main: v.get("main").and_then(Value::as_str).map(|s| rel(s.trim())).filter(|s| !s.is_empty()),
            pack: strings_of(v.get("extensionPack")),
            publisher,
            name,
            ..Default::default()
        };

        let empty = serde_json::Map::new();
        let contributes = v.get("contributes").and_then(Value::as_object).unwrap_or(&empty);
        let list = |key: &str| contributes.get(key).and_then(Value::as_array).cloned().unwrap_or_default();

        for t in list("themes") {
            let Some(path) = t.get("path").and_then(Value::as_str) else { continue };
            let label = text_of(&t, "label").or_else(|| text_of(&t, "id")).unwrap_or_else(|| m.display_name.clone());
            let base = t.get("uiTheme").and_then(Value::as_str).unwrap_or("vs-dark");
            m.themes.push(ThemeEntry { label, light: matches!(base, "vs" | "hc-light"), path: rel(path) });
        }
        for t in list("iconThemes") {
            let (Some(id), Some(path)) = (t.get("id").and_then(Value::as_str), t.get("path").and_then(Value::as_str)) else { continue };
            m.icon_themes.push(IconThemeEntry { id: id.to_string(), label: text_of(&t, "label").unwrap_or_else(|| id.to_string()), path: rel(path) });
        }
        for s in list("snippets") {
            let Some(path) = s.get("path").and_then(Value::as_str) else { continue };
            // `language` is one id; some packages list several, as an array
            // or comma-separated.
            let languages: Vec<String> = strings_of(s.get("language")).iter().flat_map(|l| l.split(',')).map(|l| l.trim().to_lowercase()).filter(|l| !l.is_empty()).collect();
            m.snippets.push(SnippetEntry { languages, path: rel(path) });
        }
        for l in list("languages") {
            let Some(id) = l.get("id").and_then(Value::as_str) else { continue };
            let aliases = strings_of(l.get("aliases"));
            let entry = LanguageEntry {
                id: id.to_string(),
                name: aliases.first().map(|a| tr(a)).unwrap_or_else(|| id.to_string()),
                extensions: strings_of(l.get("extensions")).iter().map(|e| e.to_lowercase()).filter(|e| e.starts_with('.') && e.len() > 1).collect(),
                filenames: strings_of(l.get("filenames")),
                configuration: l.get("configuration").and_then(Value::as_str).map(rel),
            };
            // The same language may be declared in pieces; merge them.
            match m.languages.iter_mut().find(|e| e.id == entry.id) {
                Some(e) => {
                    e.extensions.extend(entry.extensions);
                    e.filenames.extend(entry.filenames);
                    if e.configuration.is_none() {
                        e.configuration = entry.configuration;
                    }
                }
                None => m.languages.push(entry),
            }
        }
        for g in list("grammars") {
            let (Some(scope), Some(path)) = (g.get("scopeName").and_then(Value::as_str), g.get("path").and_then(Value::as_str)) else { continue };
            m.grammars.push(GrammarEntry {
                language: g.get("language").and_then(Value::as_str).map(str::to_string),
                scope_name: scope.to_string(),
                path: rel(path),
                inject_to: strings_of(g.get("injectTo")),
            });
        }
        // Commands, minus those the extension keeps out of the palette
        // (`menus.commandPalette` with `"when": "false"`).
        let hidden: Vec<String> = contributes
            .get("menus")
            .and_then(|m| m.get("commandPalette"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|e| e.get("when").and_then(Value::as_str).is_some_and(|w| w.trim() == "false"))
            .filter_map(|e| e.get("command").and_then(Value::as_str).map(str::to_string))
            .collect();
        for c in list("commands") {
            let Some(id) = c.get("command").and_then(Value::as_str) else { continue };
            if hidden.iter().any(|h| h == id) {
                continue;
            }
            // A title is a string, or `{ "value": "…", "original": "…" }`.
            let title = text_of(&c, "title").or_else(|| c.get("title").and_then(|t| t.get("value")).and_then(Value::as_str).map(tr)).unwrap_or_else(|| id.to_string());
            let category = text_of(&c, "category").or_else(|| c.get("category").and_then(|t| t.get("value")).and_then(Value::as_str).map(tr)).filter(|s| !s.is_empty());
            m.commands.push(CommandEntry { id: id.to_string(), title, category });
        }
        let known = ["themes", "iconThemes", "snippets", "languages", "grammars"];
        for point in contributes.keys() {
            if known.contains(&point.as_str()) || IGNORED_POINTS.contains(&point.as_str()) {
                continue;
            }
            let label = code_feature_name(point).unwrap_or("Other features").to_string();
            if !m.code_features.contains(&label) {
                m.code_features.push(label);
            }
        }
        m.code_features.sort();
        if m.has_code && m.code_features.is_empty() {
            m.code_features.push("Features implemented in code".into());
        }
        Ok(m)
    }

    /// Languages a grammar here actually highlights.
    pub fn grammar_languages(&self) -> Vec<&LanguageEntry> {
        self.languages.iter().filter(|l| self.grammars.iter().any(|g| g.language.as_deref() == Some(l.id.as_str()))).collect()
    }

    /// Whether it has parts this editor uses natively (no code involved).
    pub fn has_data_parts(&self) -> bool {
        !self.themes.is_empty() || !self.icon_themes.is_empty() || !self.snippets.is_empty() || !self.grammars.is_empty()
    }

    /// Whether anything in the extension is used by this editor: data it
    /// reads natively, or code its extension host runs.
    pub fn has_usable_parts(&self) -> bool {
        self.has_data_parts() || self.main.is_some()
    }

    /// Features it declares that the extension host has no counterpart for
    /// yet. Its code still runs; these parts of it do nothing.
    pub fn unavailable_features(&self) -> Vec<&str> {
        const MISSING: &[&str] = &["Side bar views", "Debugger", "Custom editors", "Sign-in", "AI features", "Tasks", "Terminal profiles"];
        self.code_features.iter().map(String::as_str).filter(|f| MISSING.contains(f)).collect()
    }

    pub fn support(&self) -> Support {
        if self.main.is_some() {
            return if self.unavailable_features().is_empty() { Support::Full } else { Support::Partial };
        }
        match (self.has_data_parts(), self.has_code || !self.code_features.is_empty()) {
            (true, false) => Support::Full,
            (true, true) => Support::Partial,
            (false, _) => Support::None,
        }
    }

    /// One short line for a list row: "2 colour themes · Snippets".
    pub fn provides_line(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        let n = |count: usize, one: &str, many: &str| if count == 1 { one.to_string() } else { format!("{count} {many}") };
        if !self.themes.is_empty() {
            parts.push(n(self.themes.len(), "Colour theme", "colour themes"));
        }
        if !self.icon_themes.is_empty() {
            parts.push(n(self.icon_themes.len(), "File icon theme", "file icon themes"));
        }
        let langs = self.grammar_languages();
        if !self.grammars.is_empty() {
            parts.push(match langs.as_slice() {
                [] => "Syntax grammar".to_string(),
                [one] => format!("{} syntax", one.name),
                many => format!("Syntax for {} languages", many.len()),
            });
        }
        if !self.snippets.is_empty() {
            parts.push("Snippets".to_string());
        }
        if self.main.is_some() {
            parts.push(match self.commands.len() {
                0 => "Extension code".to_string(),
                1 => "1 command".to_string(),
                n => format!("{n} commands"),
            });
        }
        parts.join(" · ")
    }

    /// Files (and folders, ending in `/`) the usable parts live in, relative
    /// to the extension folder: what an install needs to keep.
    pub fn needed_paths(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        let mut dir_of = |p: &str| {
            let dir = Path::new(p).parent().map(|d| d.to_string_lossy().replace('\\', "/")).unwrap_or_default();
            // A file at the root: keep just the file, not the whole package.
            out.push(if dir.is_empty() { p.to_string() } else { format!("{dir}/") });
        };
        self.themes.iter().for_each(|t| dir_of(&t.path));
        self.icon_themes.iter().for_each(|t| dir_of(&t.path));
        self.snippets.iter().for_each(|s| dir_of(&s.path));
        self.grammars.iter().for_each(|g| dir_of(&g.path));
        self.languages.iter().filter_map(|l| l.configuration.as_deref()).for_each(&mut dir_of);
        if let Some(icon) = &self.icon {
            out.push(icon.clone());
        }
        out.sort();
        out.dedup();
        out
    }
}

/// Resolve `rel` (as written in a manifest or theme file) against `base`,
/// refusing anything that would leave `root` (`../../etc`).
pub fn resolve_inside(root: &Path, base: &Path, rel: &str) -> Option<PathBuf> {
    let mut out = base.to_path_buf();
    for part in rel.replace('\\', "/").split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if !out.pop() {
                    return None;
                }
            }
            p => out.push(p),
        }
    }
    out.starts_with(root).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const THEME_PKG: &str = r#"{
        "name": "theme-dracula", "publisher": "Dracula-Theme", "displayName": "%displayName%",
        "description": "Official Dracula Theme", "version": "2.25.1", "icon": "./icon.png",
        "categories": ["Themes"], "license": "MIT",
        "repository": { "type": "git", "url": "git+https://github.com/dracula/visual-studio-code.git" },
        "contributes": { "themes": [
            { "label": "Dracula", "uiTheme": "vs-dark", "path": "./theme/dracula.json" },
            { "label": "Dracula Soft", "uiTheme": "vs-dark", "path": "./theme/dracula-soft.json" },
            { "label": "Alucard", "uiTheme": "vs", "path": "./theme/alucard.json" }
        ] }
    }"#;

    #[test]
    fn a_theme_package_is_fully_supported() {
        let m = Manifest::parse(THEME_PKG, Some(r#"{ "displayName": "Dracula Official" }"#)).unwrap();
        assert_eq!(m.id, "dracula-theme.theme-dracula");
        assert_eq!(m.display_name, "Dracula Official");
        assert_eq!(m.themes.len(), 3);
        assert_eq!(m.themes[0], ThemeEntry { label: "Dracula".into(), light: false, path: "theme/dracula.json".into() });
        assert!(m.themes[2].light);
        assert_eq!(m.icon.as_deref(), Some("icon.png"));
        assert_eq!(m.repository.as_deref(), Some("https://github.com/dracula/visual-studio-code"));
        assert_eq!(m.support(), Support::Full);
        assert_eq!(m.provides_line(), "3 colour themes");
        assert_eq!(m.needed_paths(), vec!["icon.png".to_string(), "theme/".to_string()]);
    }

    #[test]
    fn a_language_package_with_code_is_partly_supported() {
        let m = Manifest::parse(
            r#"{ "name": "kotlin", "publisher": "fwcd", "version": "0.2.36", "main": "./dist/extension.js",
                "contributes": {
                    "languages": [{ "id": "kotlin", "aliases": ["Kotlin"], "extensions": [".kt", ".KTS"], "configuration": "./language-configuration.json" }],
                    "grammars": [
                        { "language": "kotlin", "scopeName": "source.kotlin", "path": "./syntaxes/kotlin.tmLanguage.json" },
                        { "scopeName": "markdown.kotlin.codeblock", "path": "./syntaxes/codeblock.json", "injectTo": ["text.html.markdown"] }
                    ],
                    "snippets": [{ "language": "kotlin", "path": "./snippets/kotlin.json" }],
                    "commands": [{ "command": "kotlin.restart", "title": "Restart" }],
                    "debuggers": [{ "type": "kotlin" }],
                    "configuration": {}
                } }"#,
            None,
        )
        .unwrap();
        assert_eq!(m.support(), Support::Partial);
        assert!(m.has_code);
        assert_eq!(m.languages[0].extensions, vec![".kt", ".kts"]);
        assert_eq!(m.grammars.len(), 2);
        assert_eq!(m.grammars[1].inject_to, vec!["text.html.markdown"]);
        assert_eq!(m.provides_line(), "Kotlin syntax · Snippets · 1 command");
        // Its code runs in the extension host; the debugger part has no
        // counterpart there.
        assert_eq!(m.main.as_deref(), Some("dist/extension.js"));
        assert_eq!(m.commands, vec![CommandEntry { id: "kotlin.restart".into(), title: "Restart".into(), category: None }]);
        assert_eq!(m.unavailable_features(), vec!["Debugger"]);
        assert_eq!(m.code_features, vec!["Commands and menus", "Debugger", "Settings"]);
        assert!(m.needed_paths().contains(&"syntaxes/".to_string()));
        assert!(m.needed_paths().contains(&"language-configuration.json".to_string()));
    }

    #[test]
    fn a_package_of_code_runs_in_the_extension_host() {
        // Commands and settings only: everything it does works.
        let m = Manifest::parse(
            r#"{ "name": "case", "publisher": "x", "version": "1.0.0", "main": "./out/main.js", "contributes": {
                "commands": [
                    { "command": "case.upper", "title": "%upper%", "category": "Case" },
                    { "command": "case.internal", "title": "Internal" },
                    { "command": "case.lower", "title": { "value": "Lower", "original": "Lower" } }
                ],
                "menus": { "commandPalette": [{ "command": "case.internal", "when": "false" }] },
                "configuration": {} } }"#,
            Some(r#"{ "upper": "Upper Case" }"#),
        )
        .unwrap();
        assert_eq!(m.support(), Support::Full);
        assert!(m.has_usable_parts() && !m.has_data_parts());
        assert_eq!(m.provides_line(), "2 commands");
        // Titles are translated; a command hidden from the palette is left out.
        assert_eq!(m.commands.iter().map(|c| (c.id.as_str(), c.title.as_str(), c.category.as_deref())).collect::<Vec<_>>(), vec![("case.upper", "Upper Case", Some("Case")), ("case.lower", "Lower", None)]);

        // Side bar views have no counterpart yet: partly supported.
        let m = Manifest::parse(r#"{ "name": "gitlens", "publisher": "eamodio", "version": "1.0.0", "main": "./dist/gitlens.js", "contributes": { "commands": [], "views": {} } }"#, None).unwrap();
        assert_eq!(m.support(), Support::Partial);
        assert_eq!(m.provides_line(), "Extension code");
        assert_eq!(m.code_features, vec!["Commands and menus", "Side bar views"]);
        assert_eq!(m.unavailable_features(), vec!["Side bar views"]);

        // Code for the web version of VS Code only: nothing to run.
        let m = Manifest::parse(r#"{ "name": "webonly", "publisher": "x", "version": "1.0.0", "browser": "./dist/web.js", "contributes": { "commands": [] } }"#, None).unwrap();
        assert_eq!(m.support(), Support::None);
        assert!(m.has_code && m.main.is_none() && !m.has_usable_parts());
    }

    #[test]
    fn snippet_languages_may_be_a_list() {
        let m = Manifest::parse(
            r#"{ "name": "s", "publisher": "p", "version": "1.0.0", "contributes": { "snippets": [
                { "language": "javascript,typescript", "path": "a.json" },
                { "language": ["JavaScriptReact"], "path": "b.json" },
                { "path": "global.code-snippets" } ] } }"#,
            None,
        )
        .unwrap();
        assert_eq!(m.snippets[0].languages, vec!["javascript", "typescript"]);
        assert_eq!(m.snippets[1].languages, vec!["javascriptreact"]);
        assert!(m.snippets[2].languages.is_empty());
        assert_eq!(m.support(), Support::Full);
    }

    #[test]
    fn paths_cannot_escape_the_extension_folder() {
        let root = Path::new("/ext/a");
        assert_eq!(resolve_inside(root, root, "./themes/x.json"), Some(PathBuf::from("/ext/a/themes/x.json")));
        assert_eq!(resolve_inside(root, &root.join("themes"), "../base.json"), Some(PathBuf::from("/ext/a/base.json")));
        assert_eq!(resolve_inside(root, root, "../../etc/passwd"), None);
    }

    #[test]
    fn broken_manifests_are_errors_not_panics() {
        assert!(Manifest::parse("{", None).is_err());
        assert!(Manifest::parse("{}", None).is_err());
    }
}
