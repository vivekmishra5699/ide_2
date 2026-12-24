//! Source maps (revision 3) and page-URL → workspace-file mapping, for
//! pointing what a page in the browser panel did back at the source line
//! that did it. Pure functions; the fetching happens on a worker thread in
//! `live_values.rs`.
//!
//! * `find_map_url` — a script's `//# sourceMappingURL=` comment.
//! * `decode_data_url` — inline maps (`data:application/json;base64,…`).
//! * `SourceMap::parse` + `lookup` — VLQ mappings decoded once, then
//!   generated (line, column) → (source, line, column), all 0-based.
//!   Index maps (`sections`) are flattened.
//! * `source_to_path` — a map's `sources` entry (`file:///…`, an absolute
//!   path, `../src/App.tsx` relative to the map, `webpack:///./src/a.ts`)
//!   → a file on disk under one of the roots.
//! * `url_to_path` — a static server's URL → the file it serves.

use std::path::{Component, Path, PathBuf};

/// One mapping: from `gen_col` on its generated line to the original
/// position. `src == u32::MAX` marks a range with no original.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Segment {
    pub gen_col: u32,
    pub src: u32,
    pub line: u32,
    pub col: u32,
}

const UNMAPPED: u32 = u32::MAX;

pub struct SourceMap {
    /// `sources`, with `sourceRoot` applied.
    pub sources: Vec<String>,
    pub sources_content: Vec<Option<String>>,
    segs: Vec<Segment>,
    /// Segments of generated line `l` are `segs[line_starts[l]..line_starts[l + 1]]`.
    line_starts: Vec<u32>,
}

fn b64_digit(c: u8) -> Option<u8> {
    Some(match c {
        b'A'..=b'Z' => c - b'A',
        b'a'..=b'z' => c - b'a' + 26,
        b'0'..=b'9' => c - b'0' + 52,
        b'+' => 62,
        b'/' => 63,
        _ => return None,
    })
}

/// Decode a `mappings` string into segments, line by line (each line's
/// segments sorted by generated column) and the index where each line starts.
pub fn decode_mappings(m: &str) -> Result<(Vec<Segment>, Vec<u32>), String> {
    let mut segs: Vec<Segment> = Vec::with_capacity(m.len() / 4);
    let mut starts: Vec<u32> = vec![0];
    let (mut gen_col, mut src, mut line, mut col) = (0i64, 0i64, 0i64, 0i64);
    let mut fields = [0i64; 5];
    let mut n = 0usize;
    let (mut val, mut shift) = (0i64, 0u32);
    let mut line_begin = 0usize;
    let finish = |n: usize, fields: &[i64; 5], segs: &mut Vec<Segment>, gen_col: &mut i64, src: &mut i64, line: &mut i64, col: &mut i64| {
        if n == 0 {
            return;
        }
        *gen_col += fields[0];
        let gc = (*gen_col).max(0) as u32;
        if n >= 4 {
            *src += fields[1];
            *line += fields[2];
            *col += fields[3];
            if *src >= 0 && *line >= 0 && *col >= 0 {
                segs.push(Segment { gen_col: gc, src: *src as u32, line: *line as u32, col: *col as u32 });
            }
        } else {
            segs.push(Segment { gen_col: gc, src: UNMAPPED, line: 0, col: 0 });
        }
    };
    for &c in m.as_bytes() {
        match c {
            b',' | b';' => {
                if shift != 0 {
                    return Err("truncated VLQ value".into());
                }
                finish(n, &fields, &mut segs, &mut gen_col, &mut src, &mut line, &mut col);
                n = 0;
                if c == b';' {
                    segs[line_begin..].sort_by_key(|s| s.gen_col);
                    line_begin = segs.len();
                    starts.push(segs.len() as u32);
                    gen_col = 0;
                }
            }
            _ => {
                let d = b64_digit(c).ok_or_else(|| format!("bad character {:?} in mappings", c as char))? as i64;
                val |= (d & 31) << shift;
                if d & 32 != 0 {
                    shift += 5;
                    if shift > 60 {
                        return Err("VLQ value too long".into());
                    }
                } else {
                    let v = if val & 1 != 0 { -(val >> 1) } else { val >> 1 };
                    if n < 5 {
                        fields[n] = v;
                    }
                    n += 1;
                    val = 0;
                    shift = 0;
                }
            }
        }
    }
    if shift != 0 {
        return Err("truncated VLQ value".into());
    }
    finish(n, &fields, &mut segs, &mut gen_col, &mut src, &mut line, &mut col);
    segs[line_begin..].sort_by_key(|s| s.gen_col);
    starts.push(segs.len() as u32);
    Ok((segs, starts))
}

impl SourceMap {
    pub fn parse(json: &str) -> Result<SourceMap, String> {
        let v: serde_json::Value = serde_json::from_str(json).map_err(|e| format!("source map is not JSON: {e}"))?;
        Self::from_value(&v)
    }

    fn from_value(v: &serde_json::Value) -> Result<SourceMap, String> {
        if let Some(sections) = v.get("sections").and_then(|s| s.as_array()) {
            return Self::from_sections(sections);
        }
        let root = v.get("sourceRoot").and_then(|r| r.as_str()).unwrap_or("");
        let sources: Vec<String> = v
            .get("sources")
            .and_then(|s| s.as_array())
            .map(|a| a.iter().map(|s| join_root(root, s.as_str().unwrap_or(""))).collect())
            .unwrap_or_default();
        let content: Vec<Option<String>> = v.get("sourcesContent").and_then(|s| s.as_array()).map(|a| a.iter().map(|c| c.as_str().map(str::to_string)).collect()).unwrap_or_default();
        let mut sources_content = content;
        sources_content.resize(sources.len(), None);
        let (segs, line_starts) = decode_mappings(v.get("mappings").and_then(|m| m.as_str()).unwrap_or(""))?;
        Ok(SourceMap { sources, sources_content, segs, line_starts })
    }

    /// An index map: each section's map placed at its offset.
    fn from_sections(sections: &[serde_json::Value]) -> Result<SourceMap, String> {
        let mut sources = Vec::new();
        let mut sources_content = Vec::new();
        let mut placed: Vec<(u32, Segment)> = Vec::new();
        for s in sections {
            let off_line = s.pointer("/offset/line").and_then(|x| x.as_u64()).unwrap_or(0) as u32;
            let off_col = s.pointer("/offset/column").and_then(|x| x.as_u64()).unwrap_or(0) as u32;
            let Some(map) = s.get("map") else { continue };
            let sub = Self::from_value(map)?;
            let base = sources.len() as u32;
            for l in 0..sub.line_starts.len().saturating_sub(1) {
                let (a, b) = (sub.line_starts[l] as usize, sub.line_starts[l + 1] as usize);
                for seg in &sub.segs[a..b] {
                    let gen_col = if l == 0 { seg.gen_col + off_col } else { seg.gen_col };
                    let src = if seg.src == UNMAPPED { UNMAPPED } else { seg.src + base };
                    placed.push((off_line + l as u32, Segment { gen_col, src, ..*seg }));
                }
            }
            sources.extend(sub.sources);
            sources_content.extend(sub.sources_content);
        }
        placed.sort_by_key(|(l, s)| (*l, s.gen_col));
        let lines = placed.last().map(|(l, _)| *l as usize + 1).unwrap_or(0);
        let mut line_starts = Vec::with_capacity(lines + 1);
        let mut segs = Vec::with_capacity(placed.len());
        let mut i = 0;
        for l in 0..lines {
            line_starts.push(segs.len() as u32);
            while i < placed.len() && placed[i].0 as usize == l {
                segs.push(placed[i].1);
                i += 1;
            }
        }
        line_starts.push(segs.len() as u32);
        Ok(SourceMap { sources, sources_content, segs, line_starts })
    }

    /// The original `(source index, line, column)` of generated position
    /// (`line`, `col`), all 0-based: the last mapping at or before the
    /// column (the line's first one when the column is before them all).
    pub fn lookup(&self, line: u32, col: u32) -> Option<(u32, u32, u32)> {
        let l = line as usize;
        if l + 1 >= self.line_starts.len() {
            return None;
        }
        let segs = &self.segs[self.line_starts[l] as usize..self.line_starts[l + 1] as usize];
        if segs.is_empty() {
            return None;
        }
        let i = segs.partition_point(|s| s.gen_col <= col);
        let s = segs[i.saturating_sub(1)];
        (s.src != UNMAPPED && (s.src as usize) < self.sources.len()).then_some((s.src, s.line, s.col))
    }

    pub fn segment_count(&self) -> usize {
        self.segs.len()
    }

    /// The mappings on generated line `line` (0-based), by column.
    pub fn line_segments(&self, line: u32) -> &[Segment] {
        let l = line as usize;
        if l + 1 >= self.line_starts.len() {
            return &[];
        }
        &self.segs[self.line_starts[l] as usize..self.line_starts[l + 1] as usize]
    }

    /// The original `(source, line)` most of generated line `line` comes
    /// from: its first mapped segment (a profiler that only reports lines).
    pub fn line_origin(&self, line: u32) -> Option<(u32, u32)> {
        self.line_segments(line).iter().find(|s| s.src != UNMAPPED && (s.src as usize) < self.sources.len()).map(|s| (s.src, s.line))
    }
}

fn join_root(root: &str, source: &str) -> String {
    if root.is_empty() || source.contains("://") || source.starts_with('/') {
        return source.to_string();
    }
    if root.ends_with('/') {
        format!("{root}{source}")
    } else {
        format!("{root}/{source}")
    }
}

/// The `sourceMappingURL` of a script (or stylesheet), from its last
/// `//# sourceMappingURL=` (or `//@`, `/*#`) comment.
pub fn find_map_url(text: &str) -> Option<String> {
    let mut end = text.len();
    while let Some(i) = text[..end].rfind("sourceMappingURL=") {
        let before = text[..i].trim_end_matches([' ', '\t']);
        let ok = before.ends_with("//#") || before.ends_with("//@") || before.ends_with("/*#") || before.ends_with("/*@");
        if ok {
            let rest = &text[i + "sourceMappingURL=".len()..];
            let url: String = rest.chars().take_while(|c| !c.is_whitespace()).collect();
            let url = url.trim_end_matches("*/").to_string();
            return (!url.is_empty()).then_some(url);
        }
        end = i;
    }
    None
}

/// The contents of a `data:` URL (`;base64` or percent-encoded).
pub fn decode_data_url(url: &str) -> Option<String> {
    use base64::Engine;
    let rest = url.strip_prefix("data:")?;
    let (meta, data) = rest.split_once(',')?;
    if meta.split(';').any(|p| p.eq_ignore_ascii_case("base64")) {
        let bytes = base64::engine::general_purpose::STANDARD.decode(data.trim()).ok()?;
        Some(String::from_utf8_lossy(&bytes).into_owned())
    } else {
        Some(percent_decode(data))
    }
}

/// `rel` resolved against `base` (both URLs).
pub fn join_url(base: &str, rel: &str) -> Option<String> {
    let b = reqwest::Url::parse(base).ok()?;
    b.join(rel).ok().map(|u| u.to_string())
}

pub fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            let hex = |c: u8| (c as char).to_digit(16);
            if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `p` with `.` and `..` resolved lexically.
pub fn normalize_path(p: &Path) -> PathBuf {
    normalize(p)
}

fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// The path part of an http(s) / file URL, percent-decoded.
fn url_path(url: &str) -> Option<String> {
    let u = reqwest::Url::parse(url).ok()?;
    Some(percent_decode(u.path()))
}

/// `rel` (a `/`-separated relative path) under one of `roots`, or — when it
/// has directories — under a root after dropping its leading ones (a
/// bundler's paths are often relative to a directory above the workspace).
fn find_under(rel: &str, roots: &[PathBuf]) -> Option<PathBuf> {
    let parts: Vec<&str> = rel.split('/').filter(|p| !p.is_empty() && *p != ".").collect();
    if parts.is_empty() || parts.iter().any(|p| *p == "..") {
        return None;
    }
    for skip in 0..parts.len() {
        // Keep at least a directory and the file name when trimming.
        if skip > 0 && parts.len() - skip < 2 {
            break;
        }
        let tail = parts[skip..].join("/");
        for root in roots {
            let p = normalize(&root.join(&tail));
            if p.starts_with(root) && p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

/// The file on disk a source map's `sources` entry names, if it is under one
/// of `roots` (or is an absolute path that exists). `map_url` is where the
/// map was loaded from (relative entries are relative to it).
pub fn source_to_path(source: &str, map_url: &str, roots: &[PathBuf]) -> Option<PathBuf> {
    let s = source.trim();
    if s.is_empty() {
        return None;
    }
    if let Some(rest) = s.strip_prefix("file://") {
        let p = PathBuf::from(percent_decode(rest.trim_start_matches("localhost")));
        return p.is_file().then(|| normalize(&p));
    }
    if s.starts_with('/') {
        let p = normalize(Path::new(s));
        if p.is_file() {
            return Some(p);
        }
    }
    // Relative to the map (Vite: `App.tsx` beside `/src/App.tsx`).
    if !s.contains("://") && (map_url.starts_with("http://") || map_url.starts_with("https://")) {
        if let Some(path) = join_url(map_url, s).and_then(|u| url_path(&u)) {
            if let Some(p) = find_under(path.trim_start_matches('/'), roots) {
                return Some(p);
            }
        }
    }
    // Bundler schemes: `webpack:///./src/a.ts`, `webpack://app/./src/a.ts`,
    // `vite:///src/a.ts`; a bare relative path.
    let rel = match s.split_once("://") {
        Some((_, rest)) => {
            let rest = rest.trim_start_matches('/');
            // `webpack://name/./src` — drop the namespace before `./`.
            match rest.find("./") {
                Some(i) if !rest[..i].contains('/') || rest[..i].ends_with('/') => rest[i..].to_string(),
                _ => rest.to_string(),
            }
        }
        None => s.to_string(),
    };
    let rel = rel.split(['?', '#']).next().unwrap_or("").trim_start_matches("./").trim_start_matches('/').to_string();
    find_under(&rel, roots)
}

/// The file a static server serves at `url` (`/` → `index.html`,
/// `/about` → `about.html`), if it is under one of `roots`.
pub fn url_to_path(url: &str, roots: &[PathBuf]) -> Option<PathBuf> {
    if let Some(rest) = url.strip_prefix("file://") {
        let p = PathBuf::from(percent_decode(rest.split(['?', '#']).next().unwrap_or("")));
        return p.is_file().then_some(p);
    }
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return None;
    }
    let path = url_path(url)?;
    let mut rel = path.trim_start_matches('/').to_string();
    if rel.is_empty() || rel.ends_with('/') {
        rel.push_str("index.html");
    }
    for root in roots {
        let p = normalize(&root.join(&rel));
        if !p.starts_with(root) {
            continue;
        }
        if p.is_file() {
            return Some(p);
        }
        if p.extension().is_none() && p.with_extension("html").is_file() {
            return Some(p.with_extension("html"));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// VLQ-encode one value (for building test mappings).
    fn vlq(v: i64) -> String {
        const C: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut x = if v < 0 { ((-v) << 1) | 1 } else { v << 1 };
        let mut out = String::new();
        loop {
            let mut d = x & 31;
            x >>= 5;
            if x > 0 {
                d |= 32;
            }
            out.push(C[d as usize] as char);
            if x == 0 {
                break;
            }
        }
        out
    }

    #[test]
    fn vlq_values_round_trip() {
        for v in [0, 1, -1, 15, 16, -16, 31, 32, 1000, -12345, 1 << 30] {
            let s = format!("{}{}{}{}", vlq(v), vlq(0), vlq(0), vlq(0));
            let (segs, _) = decode_mappings(&s).unwrap();
            assert_eq!(segs[0].gen_col as i64, v.max(0), "{v} → {s}");
        }
        assert_eq!(vlq(-1), "D");
        assert_eq!(vlq(16), "gB");
        assert!(decode_mappings("g").is_err());
        assert!(decode_mappings("A!").is_err());
    }

    #[test]
    fn mappings_are_relative_and_reset_per_line() {
        // Line 0: (0 → src0 0:0), (1 → src0 0:1). Line 1 empty. Line 2:
        // (4 → src1 3:3) and an unmapped segment.
        let m = "AAAA,CAAC;;ICGE,A";
        let (segs, starts) = decode_mappings(m).unwrap();
        assert_eq!(starts, vec![0, 2, 2, 4]);
        assert_eq!(segs[0], Segment { gen_col: 0, src: 0, line: 0, col: 0 });
        assert_eq!(segs[1], Segment { gen_col: 1, src: 0, line: 0, col: 1 });
        // Line 2: (4 → src1 3:3), then an unmapped range from column 4.
        assert_eq!(segs[2..].iter().filter(|s| s.src == 1 && s.line == 3 && s.col == 3).count(), 1);
        assert_eq!(segs[2..].iter().filter(|s| s.src == UNMAPPED && s.gen_col == 4).count(), 1);
    }

    #[test]
    fn lookup_finds_the_mapping_at_or_before_the_column() {
        let json = r#"{"version":3,"sources":["a.ts","b.ts"],"sourcesContent":["x",null],"mappings":"AAAA,KAAK,KCAE;AACA"}"#;
        let sm = SourceMap::parse(json).unwrap();
        assert_eq!(sm.sources, vec!["a.ts", "b.ts"]);
        assert_eq!(sm.sources_content, vec![Some("x".to_string()), None]);
        assert_eq!(sm.lookup(0, 0), Some((0, 0, 0)));
        assert_eq!(sm.lookup(0, 4), Some((0, 0, 0)));
        assert_eq!(sm.lookup(0, 5), Some((0, 0, 5)));
        assert_eq!(sm.lookup(0, 12), Some((1, 0, 7)));
        assert_eq!(sm.lookup(1, 0), Some((1, 1, 7)));
        assert_eq!(sm.lookup(5, 0), None);
    }

    #[test]
    fn source_root_and_sections() {
        let sm = SourceMap::parse(r#"{"version":3,"sourceRoot":"/app/","sources":["x.js"],"mappings":"AAAA"}"#).unwrap();
        assert_eq!(sm.sources, vec!["/app/x.js"]);
        let idx = r#"{"version":3,"sections":[
            {"offset":{"line":0,"column":0},"map":{"version":3,"sources":["a.js"],"mappings":"AAAA"}},
            {"offset":{"line":2,"column":10},"map":{"version":3,"sources":["b.js"],"mappings":"AACA;AACA"}}]}"#;
        let sm = SourceMap::parse(idx).unwrap();
        assert_eq!(sm.sources, vec!["a.js", "b.js"]);
        assert_eq!(sm.lookup(0, 3), Some((0, 0, 0)));
        assert_eq!(sm.lookup(2, 12), Some((1, 1, 0)));
        assert_eq!(sm.lookup(3, 0), Some((1, 2, 0)));
    }

    #[test]
    fn map_url_comments_and_data_urls() {
        assert_eq!(find_map_url("x()\n//# sourceMappingURL=app.js.map\n").as_deref(), Some("app.js.map"));
        assert_eq!(find_map_url("a\n//@ sourceMappingURL=/m.map").as_deref(), Some("/m.map"));
        assert_eq!(find_map_url("body{}\n/*# sourceMappingURL=s.css.map */").as_deref(), Some("s.css.map"));
        // A string that merely contains the words doesn't count.
        assert_eq!(find_map_url("const s = 'sourceMappingURL=nope';"), None);
        assert_eq!(decode_data_url("data:application/json;charset=utf-8;base64,eyJhIjoxfQ==").as_deref(), Some("{\"a\":1}"));
        assert_eq!(decode_data_url("data:application/json,%7B%7D").as_deref(), Some("{}"));
        assert_eq!(join_url("http://h:1/src/App.tsx?t=1", "App.tsx.map").as_deref(), Some("http://h:1/src/App.tsx.map"));
        assert_eq!(join_url("http://h:1/_bun/client/x.js", "/_bun/client/x.js.map").as_deref(), Some("http://h:1/_bun/client/x.js.map"));
    }

    #[test]
    fn sources_and_urls_map_to_workspace_files() {
        let root = std::env::temp_dir().join(format!("ide2-srcmap-test-{}", std::process::id()));
        std::fs::create_dir_all(root.join("src/components")).unwrap();
        std::fs::write(root.join("src/App.tsx"), "x").unwrap();
        std::fs::write(root.join("src/components/Card.tsx"), "x").unwrap();
        std::fs::write(root.join("index.html"), "x").unwrap();
        std::fs::write(root.join("about.html"), "x").unwrap();
        let root = std::fs::canonicalize(&root).unwrap();
        let roots = vec![root.clone()];
        let app = root.join("src/App.tsx");
        // Vite: relative to the module's URL.
        assert_eq!(source_to_path("App.tsx", "http://localhost:5173/src/App.tsx?t=12", &roots), Some(app.clone()));
        // Bun: an absolute file URL.
        assert_eq!(source_to_path(&format!("file://{}", app.display()), "http://localhost:3000/_bun/client/x.js.map", &roots), Some(app.clone()));
        // An absolute path.
        assert_eq!(source_to_path(&app.to_string_lossy(), "http://x/m.map", &roots), Some(app.clone()));
        // Relative to a map in a build directory.
        assert_eq!(source_to_path("../src/components/Card.tsx", "http://localhost:3000/dist/app.js.map", &roots), Some(root.join("src/components/Card.tsx")));
        // webpack-style.
        assert_eq!(source_to_path("webpack:///./src/App.tsx", "http://x/main.js.map", &roots), Some(app.clone()));
        assert_eq!(source_to_path("webpack://my-app/./src/components/Card.tsx", "http://x/main.js.map", &roots), Some(root.join("src/components/Card.tsx")));
        // Paths relative to a directory above the workspace.
        assert_eq!(source_to_path("proj/src/App.tsx", "file:///nowhere/x.map", &roots), Some(app.clone()));
        // Missing files and other schemes don't map.
        assert_eq!(source_to_path("bun://Bun/Bun HMR Runtime", "http://x/m.map", &roots), None);
        assert_eq!(source_to_path("src/Missing.tsx", "http://x/m.map", &roots), None);
        // A static server's URLs.
        assert_eq!(url_to_path("http://127.0.0.1:5500/", &roots), Some(root.join("index.html")));
        assert_eq!(url_to_path("http://127.0.0.1:5500/src/App.tsx?x=1#y", &roots), Some(app.clone()));
        assert_eq!(url_to_path("http://127.0.0.1:5500/about", &roots), Some(root.join("about.html")));
        assert_eq!(url_to_path("http://127.0.0.1:5500/../etc/passwd", &roots), None);
        assert_eq!(url_to_path(&format!("file://{}", root.join("index.html").display()), &roots), Some(root.join("index.html")));
        let _ = std::fs::remove_dir_all(&root);
    }
}
