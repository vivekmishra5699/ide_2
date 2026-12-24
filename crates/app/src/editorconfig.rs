//! `.editorconfig` (editorconfig.org): the properties that apply to a file,
//! as setting ids, for the top layer of `settings_layers`.
//!
//! Files are looked for in the file's folder and every folder above it,
//! stopping after one that says `root = true`; the nearest file wins per
//! property, and within a file the last matching section wins. Section
//! names are globs: `*`, `**`, `?`, `[abc]`, `[!abc]`, `{a,b}`, `{1..3}`; a
//! name without `/` matches the file name at any depth, one with `/` is
//! relative to the `.editorconfig`'s folder.
//!
//! Mapping (by setting id): `indent_style` → `insert_spaces`;
//! `indent_size` / `tab_width` → `tab_width`; `end_of_line` (`lf`, `crlf`)
//! → `end_of_line`; `trim_trailing_whitespace`; `insert_final_newline` →
//! `ensure_final_newline`; `charset` → `charset`; `max_line_length` →
//! `preferred_line_length`. `unset` removes a property set further up.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use globset::{GlobBuilder, GlobMatcher};
use serde_json::{Map, Value};

struct Section {
    matcher: Option<GlobMatcher>,
    props: Vec<(String, String)>,
}

pub struct EcFile {
    root: bool,
    sections: Vec<Section>,
}

/// `{3..5}` → `{3,4,5}` (globset has no numeric ranges).
fn expand_ranges(glob: &str) -> String {
    let re = regex::Regex::new(r"\{(-?\d+)\.\.(-?\d+)\}").unwrap();
    re.replace_all(glob, |c: &regex::Captures| {
        let (a, b): (i64, i64) = (c[1].parse().unwrap_or(0), c[2].parse().unwrap_or(0));
        let (lo, hi) = (a.min(b), a.max(b));
        if hi - lo > 2000 {
            return c[0].to_string();
        }
        format!("{{{}}}", (lo..=hi).map(|n| n.to_string()).collect::<Vec<_>>().join(","))
    })
    .into_owned()
}

fn section_matcher(name: &str) -> Option<GlobMatcher> {
    let name = expand_ranges(name.trim());
    // EditorConfig's `**` matches across folders anywhere (`lib/**.js`);
    // globset's only next to a `/`, so `**.js` is spelt `**/*.js`.
    let name = regex::Regex::new(r"(^|/)\*\*([^/])").unwrap().replace_all(&name, "$1**/*$2").into_owned();
    let pattern = if name.contains('/') {
        name.trim_start_matches('/').to_string()
    } else {
        format!("**/{name}")
    };
    GlobBuilder::new(&pattern).literal_separator(true).build().ok().map(|g| g.compile_matcher())
}

pub fn parse(text: &str) -> EcFile {
    let mut file = EcFile { root: false, sections: Vec::new() };
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            file.sections.push(Section { matcher: section_matcher(&line[1..line.len() - 1]), props: Vec::new() });
            continue;
        }
        let Some((k, v)) = line.split_once('=') else { continue };
        let key = k.trim().to_ascii_lowercase();
        let value = v.trim().to_string();
        match file.sections.last_mut() {
            Some(s) => s.props.push((key, value)),
            None if key == "root" => file.root = value.eq_ignore_ascii_case("true"),
            None => {}
        }
    }
    file
}

/// Parsed `.editorconfig` files by folder (`None`: the folder has none).
#[derive(Default)]
pub struct Cache {
    files: HashMap<PathBuf, Option<Arc<EcFile>>>,
}

impl Cache {
    pub fn clear(&mut self) {
        self.files.clear();
    }

    fn file_in(&mut self, dir: &Path) -> Option<Arc<EcFile>> {
        self.files
            .entry(dir.to_path_buf())
            .or_insert_with(|| std::fs::read_to_string(dir.join(".editorconfig")).ok().map(|t| Arc::new(parse(&t))))
            .clone()
    }

    /// The raw properties for `path` (lowercased keys; values of the known
    /// properties lowercased too).
    pub fn properties(&mut self, path: &Path) -> HashMap<String, String> {
        let mut chain: Vec<(PathBuf, Arc<EcFile>)> = Vec::new();
        let mut dir = path.parent();
        while let Some(d) = dir {
            if let Some(f) = self.file_in(d) {
                let root = f.root;
                chain.push((d.to_path_buf(), f));
                if root {
                    break;
                }
            }
            dir = d.parent();
        }
        let mut props: HashMap<String, String> = HashMap::new();
        // Outermost first, so nearer files override.
        for (dir, f) in chain.iter().rev() {
            let Ok(rel) = path.strip_prefix(dir) else { continue };
            for s in &f.sections {
                if !s.matcher.as_ref().is_some_and(|m| m.is_match(rel)) {
                    continue;
                }
                for (k, v) in &s.props {
                    let v = if KNOWN.contains(&k.as_str()) { v.to_ascii_lowercase() } else { v.clone() };
                    if v == "unset" {
                        props.remove(k);
                    } else {
                        props.insert(k.clone(), v);
                    }
                }
            }
        }
        props
    }

    /// The properties for `path` as settings JSON (see the module doc).
    pub fn settings_for(&mut self, path: &Path) -> Map<String, Value> {
        to_settings(&self.properties(path))
    }
}

const KNOWN: &[&str] = &["indent_style", "indent_size", "tab_width", "end_of_line", "charset", "trim_trailing_whitespace", "insert_final_newline", "max_line_length", "root"];

fn width(v: Option<&String>) -> Option<u32> {
    v.and_then(|s| s.parse::<u32>().ok()).filter(|n| (1..=32).contains(n))
}

pub fn to_settings(p: &HashMap<String, String>) -> Map<String, Value> {
    let mut m = Map::new();
    let style = p.get("indent_style").map(String::as_str);
    match style {
        Some("tab") => {
            m.insert("insert_spaces".into(), Value::Bool(false));
        }
        Some("space") => {
            m.insert("insert_spaces".into(), Value::Bool(true));
        }
        _ => {}
    }
    // One width setting: spaces typed for an indent, and how wide a tab is
    // drawn. Space-indented files take `indent_size`; tab-indented ones
    // `tab_width`; each falls back to the other (as the spec defaults them
    // to each other).
    let size = width(p.get("indent_size"));
    let tab = width(p.get("tab_width"));
    let w = if style == Some("tab") { tab.or(size) } else { size.or(tab) };
    if let Some(w) = w {
        m.insert("tab_width".into(), Value::from(w));
    }
    if let Some(eol @ ("lf" | "crlf")) = p.get("end_of_line").map(String::as_str) {
        m.insert("end_of_line".into(), Value::from(eol));
    }
    for (ec, id) in [("trim_trailing_whitespace", "trim_trailing_whitespace"), ("insert_final_newline", "ensure_final_newline")] {
        match p.get(ec).map(String::as_str) {
            Some("true") => {
                m.insert(id.into(), Value::Bool(true));
            }
            Some("false") => {
                m.insert(id.into(), Value::Bool(false));
            }
            _ => {}
        }
    }
    if let Some(cs @ ("latin1" | "utf-8" | "utf-8-bom" | "utf-16be" | "utf-16le")) = p.get("charset").map(String::as_str) {
        m.insert("charset".into(), Value::from(cs));
    }
    if let Some(n) = p.get("max_line_length").and_then(|s| s.parse::<u32>().ok()) {
        m.insert("preferred_line_length".into(), Value::from(n));
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tree(name: &str, files: &[(&str, &str)]) -> PathBuf {
        let d = std::env::temp_dir().join(format!("ide2-editorconfig-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        for (p, text) in files {
            let f = d.join(p);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, text).unwrap();
        }
        d
    }

    #[test]
    fn nearest_file_wins_per_key_and_root_stops_the_walk() {
        let d = tree(
            "chain",
            &[
                // Above the root: must be ignored.
                (".editorconfig", "[*]\nindent_size = 7\ncharset = latin1\n"),
                ("proj/.editorconfig", "root = true\n\n[*]\nindent_style = space\nindent_size = 4\nend_of_line = LF\ninsert_final_newline = true\ntrim_trailing_whitespace = true\n\n[*.{js,py}]\nindent_size = 2\n\n[Makefile]\nindent_style = tab\n\n[lib/**.js]\nmax_line_length = 100\n"),
                ("proj/sub/.editorconfig", "[*.py]\nindent_size = 3\ntrim_trailing_whitespace = unset\n"),
            ],
        );
        let mut c = Cache::default();
        let p = c.properties(&d.join("proj/sub/a.py"));
        assert_eq!(p.get("indent_size").map(String::as_str), Some("3"), "nearest wins");
        assert_eq!(p.get("end_of_line").map(String::as_str), Some("lf"), "values lowercased; inherited from the root file");
        assert!(!p.contains_key("trim_trailing_whitespace"), "unset removes");
        assert!(!p.contains_key("charset"), "root = true stops the walk");
        let s = c.settings_for(&d.join("proj/sub/a.py"));
        assert_eq!(s["tab_width"], json!(3));
        assert_eq!(s["insert_spaces"], json!(true));
        assert_eq!(s["end_of_line"], json!("lf"));
        assert_eq!(s["ensure_final_newline"], json!(true));
        assert!(!s.contains_key("trim_trailing_whitespace"));
        assert_eq!(c.settings_for(&d.join("proj/x/b.js"))["tab_width"], json!(2), "{{a,b}} and any depth");
        assert_eq!(c.settings_for(&d.join("proj/b.rs"))["tab_width"], json!(4));
        let mk = c.settings_for(&d.join("proj/Makefile"));
        assert_eq!(mk["insert_spaces"], json!(false));
        assert_eq!(mk["tab_width"], json!(4), "falls back to indent_size");
        assert_eq!(c.settings_for(&d.join("proj/lib/deep/x.js"))["preferred_line_length"], json!(100), "** crosses folders");
        assert!(!c.settings_for(&d.join("proj/other/lib/x.js")).contains_key("preferred_line_length"), "a glob with / is anchored");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn globs_and_widths() {
        let f = parse("[*.{c,h}]\nindent_style=tab\ntab_width=8\nindent_size=2\n[file{1..3}.txt]\ncharset=utf-8\n[[!a]*.md]\nmax_line_length=80\n");
        assert!(!f.root);
        let m = |i: usize, p: &str| f.sections[i].matcher.as_ref().unwrap().is_match(p);
        assert!(m(0, "src/x.c") && m(0, "y.h") && !m(0, "x.cpp"));
        assert!(m(1, "file2.txt") && !m(1, "file4.txt"));
        assert!(m(2, "b.md") && !m(2, "a.md"));
        let mut props = HashMap::new();
        for (k, v) in &f.sections[0].props {
            props.insert(k.clone(), v.clone());
        }
        let s = to_settings(&props);
        assert_eq!(s["tab_width"], json!(8), "tab-indented files use tab_width");
        assert_eq!(s["insert_spaces"], json!(false));
        props.insert("indent_style".into(), "space".into());
        assert_eq!(to_settings(&props)["tab_width"], json!(2), "space-indented files use indent_size");
        props.insert("end_of_line".into(), "cr".into());
        assert!(!to_settings(&props).contains_key("end_of_line"), "cr is not supported");
    }
}
