//! File icon themes from extensions (Material Icon Theme, vscode-icons…).
//!
//! A theme file names icons (`iconDefinitions`: id → SVG path) and maps file
//! names, extensions, language ids and folder names to those ids. `IconTheme`
//! answers "which picture for this file / folder"; the renderer rasterizes
//! the SVGs it is handed into an atlas.
//!
//! Only picture icons are supported. Definitions that are glyphs of an icon
//! font are skipped (and a theme made only of those is refused, rather than
//! showing blanks).

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::manifest::resolve_inside;

/// The associations one variant (dark, or the light overrides) defines.
#[derive(Default, Debug)]
struct Table {
    file: Option<String>,
    folder: Option<String>,
    folder_expanded: Option<String>,
    root_folder: Option<String>,
    root_folder_expanded: Option<String>,
    file_extensions: HashMap<String, String>,
    file_names: HashMap<String, String>,
    folder_names: HashMap<String, String>,
    folder_names_expanded: HashMap<String, String>,
    language_ids: HashMap<String, String>,
}

impl Table {
    fn parse(v: &Value) -> Table {
        let s = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
        // Keys are matched case-insensitively.
        let map = |k: &str| -> HashMap<String, String> {
            v.get(k).and_then(Value::as_object).map(|o| o.iter().filter_map(|(k, v)| Some((k.to_lowercase(), v.as_str()?.to_string()))).collect()).unwrap_or_default()
        };
        Table {
            file: s("file"),
            folder: s("folder"),
            folder_expanded: s("folderExpanded"),
            root_folder: s("rootFolder"),
            root_folder_expanded: s("rootFolderExpanded"),
            file_extensions: map("fileExtensions"),
            file_names: map("fileNames"),
            folder_names: map("folderNames"),
            folder_names_expanded: map("folderNamesExpanded"),
            language_ids: map("languageIds"),
        }
    }

    /// Icon id for a file, by this table alone.
    fn file_id(&self, name: &str, lang: Option<&str>) -> Option<&str> {
        let lower = name.to_lowercase();
        if let Some(id) = self.file_names.get(&lower) {
            return Some(id);
        }
        // Longest extension first: `d.ts` before `ts`.
        let mut rest = lower.as_str();
        while let Some(dot) = rest.find('.') {
            rest = &rest[dot + 1..];
            if let Some(id) = self.file_extensions.get(rest) {
                return Some(id);
            }
        }
        lang.and_then(|l| self.language_ids.get(l)).map(String::as_str)
    }

    fn folder_id(&self, name: &str, expanded: bool) -> Option<&str> {
        let lower = name.to_lowercase();
        let named = if expanded { self.folder_names_expanded.get(&lower).or_else(|| self.folder_names.get(&lower)) } else { self.folder_names.get(&lower) };
        named.map(String::as_str)
    }
}

#[derive(Debug)]
pub struct IconTheme {
    /// `<extension id>/<theme id>`: what the choice is stored as.
    pub key: String,
    /// Icon id → picture file.
    defs: HashMap<String, PathBuf>,
    base: Table,
    /// Overrides for light colour themes.
    light: Option<Table>,
}

/// What the theme file's icon definitions point at, for the installer:
/// paths relative to the extension folder.
pub fn referenced_files(theme_path: &str, theme_json: &str) -> Vec<String> {
    let Ok(v) = serde_json::from_str::<Value>(&crate::tasks::strip_jsonc(theme_json.trim_start_matches('\u{feff}'))) else { return Vec::new() };
    let dir = Path::new(theme_path).parent().unwrap_or(Path::new(""));
    // Virtual root, so `..` can be resolved (and can't climb out).
    let root = Path::new("/x");
    let mut out: Vec<String> = Vec::new();
    let mut add = |rel: &str| {
        if let Some(p) = resolve_inside(root, &root.join(dir), rel) {
            if let Ok(r) = p.strip_prefix(root) {
                out.push(r.to_string_lossy().replace('\\', "/"));
            }
        }
    };
    if let Some(defs) = v.get("iconDefinitions").and_then(Value::as_object) {
        for d in defs.values() {
            if let Some(p) = d.get("iconPath").and_then(Value::as_str) {
                add(p);
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

impl IconTheme {
    /// Load the theme file `file` of the extension in `root`.
    pub fn load(root: &Path, file: &Path, key: &str) -> Result<IconTheme, String> {
        let text = std::fs::read_to_string(file).map_err(|e| format!("Could not read the icon theme: {e}"))?;
        let v: Value = serde_json::from_str(&crate::tasks::strip_jsonc(text.trim_start_matches('\u{feff}'))).map_err(|e| format!("The icon theme is not valid JSON: {e}"))?;
        let dir = file.parent().unwrap_or(root);
        let mut defs: HashMap<String, PathBuf> = HashMap::new();
        let mut font_icons = 0usize;
        if let Some(obj) = v.get("iconDefinitions").and_then(Value::as_object) {
            for (id, d) in obj {
                match d.get("iconPath").and_then(Value::as_str) {
                    Some(p) => {
                        if let Some(path) = resolve_inside(root, dir, p) {
                            defs.insert(id.clone(), path);
                        }
                    }
                    None if d.get("fontCharacter").is_some() => font_icons += 1,
                    None => {}
                }
            }
        }
        if defs.is_empty() {
            return Err(if font_icons > 0 { "This icon theme is made of font glyphs, which ide_2 can't draw yet (only picture icons).".into() } else { "The icon theme defines no icons.".into() });
        }
        Ok(IconTheme {
            key: key.to_string(),
            defs,
            base: Table::parse(&v),
            light: v.get("light").filter(|l| l.is_object()).map(Table::parse),
        })
    }

    fn path_of(&self, id: Option<&str>) -> Option<&Path> {
        self.defs.get(id?).map(PathBuf::as_path)
    }

    /// The picture for a file called `name` whose language id is `lang`.
    /// `light`: the colour theme is a light one.
    pub fn file_icon(&self, name: &str, lang: Option<&str>, light: bool) -> Option<&Path> {
        let over = self.light.as_ref().filter(|_| light);
        over.and_then(|t| self.path_of(t.file_id(name, lang)))
            .or_else(|| self.path_of(self.base.file_id(name, lang)))
            .or_else(|| over.and_then(|t| self.path_of(t.file.as_deref())))
            .or_else(|| self.path_of(self.base.file.as_deref()))
    }

    /// The picture for a folder. `root`: it is the workspace folder.
    pub fn folder_icon(&self, name: &str, expanded: bool, root: bool, light: bool) -> Option<&Path> {
        let over = self.light.as_ref().filter(|_| light);
        let generic = |t: &Table| -> Option<&Path> {
            let closed = if root { t.root_folder.as_deref().or(t.folder.as_deref()) } else { t.folder.as_deref() };
            let open = if root { t.root_folder_expanded.as_deref().or(t.folder_expanded.as_deref()) } else { t.folder_expanded.as_deref() };
            if expanded { self.path_of(open).or_else(|| self.path_of(closed)) } else { self.path_of(closed) }
        };
        over.and_then(|t| self.path_of(t.folder_id(name, expanded)))
            .or_else(|| self.path_of(self.base.folder_id(name, expanded)))
            .or_else(|| over.and_then(generic))
            .or_else(|| generic(&self.base))
    }

    #[cfg(test)]
    pub fn icon_count(&self) -> usize {
        self.defs.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const THEME: &str = r#"{
        // a small theme in the shape of Material Icon Theme
        "iconDefinitions": {
            "file": { "iconPath": "./../icons/file.svg" },
            "folder": { "iconPath": "./../icons/folder.svg" },
            "folder-open": { "iconPath": "./../icons/folder-open.svg" },
            "folder-root": { "iconPath": "./../icons/folder-root.svg" },
            "folder-src": { "iconPath": "./../icons/folder-src.svg" },
            "folder-src-open": { "iconPath": "./../icons/folder-src-open.svg" },
            "rust": { "iconPath": "./../icons/rust.svg" },
            "typescript": { "iconPath": "./../icons/typescript.svg" },
            "typescript-def": { "iconPath": "./../icons/typescript-def.svg" },
            "nodejs": { "iconPath": "./../icons/nodejs.svg" },
            "python": { "iconPath": "./../icons/python.svg" },
            "file_light": { "iconPath": "./../icons/file_light.svg" },
            "glyph": { "fontCharacter": "\\E001" },
            "escape": { "iconPath": "../../../../etc/passwd" },
        },
        "file": "file", "folder": "folder", "folderExpanded": "folder-open", "rootFolder": "folder-root",
        "fileExtensions": { "rs": "rust", "ts": "typescript", "d.ts": "typescript-def" },
        "fileNames": { "package.json": "nodejs", "Cargo.toml": "rust" },
        "folderNames": { "src": "folder-src" },
        "folderNamesExpanded": { "src": "folder-src-open" },
        "languageIds": { "python": "python", "typescript": "typescript" },
        "light": { "file": "file_light", "fileExtensions": { "rs": "file_light" } },
        "hidesExplorerArrows": true,
    }"#;

    fn theme() -> (PathBuf, IconTheme) {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let root = std::env::temp_dir().join(format!("ide2-icontheme-{}-{}", std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
        std::fs::create_dir_all(root.join("dist")).unwrap();
        std::fs::write(root.join("dist/icons.json"), THEME).unwrap();
        let t = IconTheme::load(&root, &root.join("dist/icons.json"), "a.b/icons").unwrap();
        (root, t)
    }

    fn stem(p: Option<&Path>) -> Option<String> {
        p.and_then(|p| p.file_stem()).map(|s| s.to_string_lossy().into_owned())
    }

    #[test]
    fn files_resolve_by_name_then_longest_extension_then_language() {
        let (root, t) = theme();
        // 12 pictures: the font glyph and the escaping path are left out.
        assert_eq!(t.icon_count(), 12);
        let f = |name: &str, lang: Option<&str>| stem(t.file_icon(name, lang, false));
        assert_eq!(f("main.rs", None).as_deref(), Some("rust"));
        assert_eq!(f("Main.RS", None).as_deref(), Some("rust"));
        assert_eq!(f("index.d.ts", None).as_deref(), Some("typescript-def"));
        assert_eq!(f("index.ts", None).as_deref(), Some("typescript"));
        assert_eq!(f("package.json", None).as_deref(), Some("nodejs"));
        assert_eq!(f("cargo.toml", None).as_deref(), Some("rust"));
        // No extension rule: the language id decides, then the default.
        assert_eq!(f("script.pyw", Some("python")).as_deref(), Some("python"));
        assert_eq!(f("notes.txt", Some("plaintext")).as_deref(), Some("file"));
        assert_eq!(f("LICENSE", None).as_deref(), Some("file"));
        // Icons live inside the extension folder.
        assert!(t.file_icon("main.rs", None, false).unwrap().starts_with(&root));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn folders_have_named_open_and_root_variants() {
        let (root, t) = theme();
        let d = |name: &str, open: bool, is_root: bool| stem(t.folder_icon(name, open, is_root, false));
        assert_eq!(d("src", false, false).as_deref(), Some("folder-src"));
        assert_eq!(d("SRC", true, false).as_deref(), Some("folder-src-open"));
        assert_eq!(d("assets", false, false).as_deref(), Some("folder"));
        assert_eq!(d("assets", true, false).as_deref(), Some("folder-open"));
        assert_eq!(d("project", false, true).as_deref(), Some("folder-root"));
        // No open root icon defined: the plain open folder.
        assert_eq!(d("project", true, true).as_deref(), Some("folder-open"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn light_themes_use_their_overrides_first() {
        let (root, t) = theme();
        assert_eq!(stem(t.file_icon("main.rs", None, true)).as_deref(), Some("file_light"));
        assert_eq!(stem(t.file_icon("notes.txt", None, true)).as_deref(), Some("file_light"));
        // Not overridden for light: the normal association.
        assert_eq!(stem(t.file_icon("index.ts", None, true)).as_deref(), Some("typescript"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_installer_learns_where_the_pictures_are() {
        let files = referenced_files("dist/icons.json", THEME);
        assert!(files.contains(&"icons/rust.svg".to_string()), "{files:?}");
        assert!(files.iter().all(|f| f.starts_with("icons/")), "{files:?}");
        assert_eq!(files.len(), 12);
    }

    #[test]
    fn a_font_only_theme_is_refused_with_the_reason() {
        let root = std::env::temp_dir().join(format!("ide2-icontheme-font-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("t.json"), r#"{ "iconDefinitions": { "_a": { "fontCharacter": "\\E001" } }, "file": "_a" }"#).unwrap();
        let err = IconTheme::load(&root, &root.join("t.json"), "k").unwrap_err();
        assert!(err.contains("font glyphs"), "{err}");
        let _ = std::fs::remove_dir_all(&root);
    }
}
