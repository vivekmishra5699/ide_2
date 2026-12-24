//! Line coverage: read from `lcov.info` (node's and vitest's / jest's /
//! bun's lcov reporters, flutter), coverage.py's `coverage json`,
//! Cobertura XML (coverage.py's `coverage xml`, many CI tools) and Go's
//! `-coverprofile`, into hits per line per file. `test_ui.rs` shows it on
//! the profiler's gutter layer and in the Test Explorer.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct FileCov {
    /// 0-based line → hit count (0: uncovered). Only instrumented lines.
    pub lines: BTreeMap<u32, u64>,
}

impl FileCov {
    pub fn covered(&self) -> usize {
        self.lines.values().filter(|h| **h > 0).count()
    }

    pub fn total(&self) -> usize {
        self.lines.len()
    }

    pub fn percent(&self) -> f64 {
        if self.lines.is_empty() { 0.0 } else { self.covered() as f64 * 100.0 / self.total() as f64 }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Coverage {
    pub files: HashMap<PathBuf, FileCov>,
    /// Where it came from (`lcov.info`, `run`).
    pub source: String,
}

impl Coverage {
    pub fn merge(&mut self, other: Coverage) {
        for (p, fc) in other.files {
            let e = self.files.entry(p).or_default();
            for (l, h) in fc.lines {
                let x = e.lines.entry(l).or_insert(0);
                *x = (*x).max(h);
            }
        }
    }

    /// Covered and instrumented lines over every file.
    pub fn totals(&self) -> (usize, usize) {
        self.files.values().fold((0, 0), |(c, t), f| (c + f.covered(), t + f.total()))
    }

    pub fn percent(&self) -> f64 {
        let (c, t) = self.totals();
        if t == 0 { 0.0 } else { c as f64 * 100.0 / t as f64 }
    }

    /// The entry for `path` (exact, else by canonical path, else a report
    /// path that is a suffix of it).
    pub fn file(&self, path: &Path) -> Option<&FileCov> {
        if let Some(f) = self.files.get(path) {
            return Some(f);
        }
        let canon = std::fs::canonicalize(path).ok();
        self.files.iter().find(|(p, _)| canon.as_ref().is_some_and(|c| std::fs::canonicalize(p).ok().as_ref() == Some(c)) || (p.is_relative() && path.ends_with(p))).map(|(_, f)| f)
    }
}

fn abs(root: &Path, f: &str) -> PathBuf {
    let p = Path::new(f.trim());
    if p.is_absolute() { p.to_path_buf() } else { root.join(p) }
}

/// `lcov.info`: `SF:` file, `DA:line,hits`, `end_of_record`.
pub fn parse_lcov(text: &str, root: &Path) -> Coverage {
    let mut cov = Coverage { source: "lcov".into(), ..Default::default() };
    let mut cur: Option<PathBuf> = None;
    for l in text.lines() {
        let l = l.trim();
        if let Some(f) = l.strip_prefix("SF:") {
            let p = abs(root, f);
            cov.files.entry(p.clone()).or_default();
            cur = Some(p);
        } else if let Some(da) = l.strip_prefix("DA:") {
            let mut it = da.split(',');
            let (Some(line), Some(hits)) = (it.next().and_then(|x| x.parse::<u32>().ok()), it.next().and_then(|x| x.trim().parse::<f64>().ok())) else { continue };
            if let Some(p) = cur.as_ref() {
                let e = cov.files.entry(p.clone()).or_default().lines.entry(line.saturating_sub(1)).or_insert(0);
                *e = (*e).max(hits.max(0.0) as u64);
            }
        } else if l == "end_of_record" {
            cur = None;
        }
    }
    cov
}

/// coverage.py's JSON: `files.<path>.executed_lines` / `missing_lines`.
pub fn parse_coverage_py(text: &str, root: &Path) -> Coverage {
    let mut cov = Coverage { source: "coverage.py".into(), ..Default::default() };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(text) else { return cov };
    for (f, d) in v.get("files").and_then(|f| f.as_object()).into_iter().flatten() {
        let mut fc = FileCov::default();
        for l in d.get("executed_lines").and_then(|x| x.as_array()).into_iter().flatten().filter_map(|x| x.as_u64()) {
            fc.lines.insert((l as u32).saturating_sub(1), 1);
        }
        for l in d.get("missing_lines").and_then(|x| x.as_array()).into_iter().flatten().filter_map(|x| x.as_u64()) {
            fc.lines.entry((l as u32).saturating_sub(1)).or_insert(0);
        }
        cov.files.insert(abs(root, f), fc);
    }
    cov
}

/// Cobertura XML: `<class filename=…><lines><line number= hits=/>`, with
/// `<sources><source>` as the base folder.
pub fn parse_cobertura(text: &str, root: &Path) -> Coverage {
    let mut cov = Coverage { source: "cobertura".into(), ..Default::default() };
    let Some(doc) = crate::test_report::parse_xml(text) else { return cov };
    let mut sources = Vec::new();
    doc.find_all("source", &mut sources);
    let base = sources.first().map(|s| abs(root, s.text.trim())).unwrap_or_else(|| root.to_path_buf());
    let mut classes = Vec::new();
    doc.find_all("class", &mut classes);
    for c in classes {
        let Some(f) = c.attr("filename") else { continue };
        let p = if Path::new(f).is_absolute() { PathBuf::from(f) } else if base.join(f).exists() || !root.join(f).exists() { base.join(f) } else { root.join(f) };
        let fc = cov.files.entry(p).or_default();
        let mut lines = Vec::new();
        c.find_all("line", &mut lines);
        for l in lines {
            let (Some(n), Some(h)) = (l.attr("number").and_then(|x| x.parse::<u32>().ok()), l.attr("hits").and_then(|x| x.parse::<f64>().ok())) else { continue };
            let e = fc.lines.entry(n.saturating_sub(1)).or_insert(0);
            *e = (*e).max(h as u64);
        }
    }
    cov
}

/// Go's cover profile: `mode: set` then `importpath/file.go:L.C,L.C stmts count`.
/// Import paths are mapped back through the module path in `go.mod`.
pub fn parse_go_profile(text: &str, module_dir: &Path) -> Coverage {
    let mut cov = Coverage { source: "go cover".into(), ..Default::default() };
    let module = std::fs::read_to_string(module_dir.join("go.mod")).ok().and_then(|t| t.lines().find_map(|l| l.trim().strip_prefix("module ").map(|m| m.trim().to_string()))).unwrap_or_default();
    for l in text.lines().skip_while(|l| l.starts_with("mode:")) {
        let Some((loc, rest)) = l.rsplit_once(' ').and_then(|(a, count)| a.rsplit_once(' ').map(|(loc, _)| (loc, count))) else { continue };
        let count: u64 = rest.trim().parse().unwrap_or(0);
        let Some((file, range)) = loc.rsplit_once(':') else { continue };
        let rel = if !module.is_empty() { file.strip_prefix(&module).map(|r| r.trim_start_matches('/')).unwrap_or(file) } else { file };
        let path = module_dir.join(rel);
        let Some((a, b)) = range.split_once(',') else { continue };
        let (Some(l0), Some(l1)) = (a.split('.').next().and_then(|x| x.parse::<u32>().ok()), b.split('.').next().and_then(|x| x.parse::<u32>().ok())) else { continue };
        let fc = cov.files.entry(path).or_default();
        for line in l0..=l1 {
            let e = fc.lines.entry(line.saturating_sub(1)).or_insert(0);
            *e = (*e).max(count);
        }
    }
    cov
}

/// Any supported file, by its name and content.
pub fn load_file(path: &Path, root: &Path) -> Result<Coverage, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let t = text.trim_start();
    let mut cov = if t.starts_with('<') {
        parse_cobertura(&text, root)
    } else if t.starts_with('{') {
        parse_coverage_py(&text, root)
    } else if t.starts_with("mode:") {
        parse_go_profile(&text, root)
    } else {
        parse_lcov(&text, root)
    };
    if cov.files.is_empty() {
        return Err(format!("{name}: no coverage found (lcov.info, coverage.json, Cobertura XML or a Go cover profile)"));
    }
    cov.source = name.to_string();
    Ok(cov)
}

/// Read the coverage file a run wrote.
pub fn load_run(f: &crate::runnables::CovFile, cwd: &Path) -> Result<Coverage, String> {
    use crate::runnables::CovFile as C;
    match f {
        C::Lcov(p) => std::fs::read_to_string(p).map(|t| parse_lcov(&t, cwd)).map_err(|e| format!("{}: {e}", p.display())),
        C::CoveragePyJson(p) => std::fs::read_to_string(p).map(|t| parse_coverage_py(&t, cwd)).map_err(|e| format!("{}: {e}", p.display())),
        C::GoProfile(p) => std::fs::read_to_string(p).map(|t| parse_go_profile(&t, cwd)).map_err(|e| format!("{}: {e}", p.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lcov() {
        let t = "TN:\nSF:/p/src/a.js\nFN:1,f\nDA:1,1\nDA:2,0\nDA:3,4\nLF:3\nLH:2\nend_of_record\nSF:lib/b.js\nDA:5,0\nend_of_record\n";
        let c = parse_lcov(t, Path::new("/p"));
        let a = &c.files[Path::new("/p/src/a.js")];
        assert_eq!(a.lines.iter().map(|(l, h)| (*l, *h)).collect::<Vec<_>>(), vec![(0, 1), (1, 0), (2, 4)]);
        assert_eq!(a.covered(), 2);
        assert!(c.files.contains_key(Path::new("/p/lib/b.js")));
        assert_eq!(c.totals(), (2, 4));
    }

    #[test]
    fn coverage_py_json() {
        let t = r#"{"meta":{"version":"7.6"},"files":{"calc.py":{"executed_lines":[1,2,4],"missing_lines":[5],"excluded_lines":[]}},"totals":{}}"#;
        let c = parse_coverage_py(t, Path::new("/r"));
        let f = &c.files[Path::new("/r/calc.py")];
        assert_eq!(f.lines.len(), 4);
        assert_eq!(f.lines[&4], 0);
        assert!((f.percent() - 75.0).abs() < 1e-9);
    }

    #[test]
    fn cobertura() {
        let t = r#"<?xml version="1.0" ?><coverage line-rate="0.5"><sources><source>/r/src</source></sources><packages><package name="."><classes><class name="calc.py" filename="calc.py" line-rate="0.5"><lines><line number="1" hits="1"/><line number="3" hits="0"/></lines></class></classes></package></packages></coverage>"#;
        let c = parse_cobertura(t, Path::new("/r"));
        let f = &c.files[Path::new("/r/src/calc.py")];
        assert_eq!(f.lines.iter().map(|(l, h)| (*l, *h)).collect::<Vec<_>>(), vec![(0, 1), (2, 0)]);
    }

    #[test]
    fn go_profile() {
        let d = std::env::temp_dir().join(format!("ide2-cov-go-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("go.mod"), "module example.com/gop\n\ngo 1.22\n").unwrap();
        let t = "mode: set\nexample.com/gop/calc.go:3.24,5.2 1 1\nexample.com/gop/calc.go:7.20,9.2 1 0\n";
        let c = parse_go_profile(t, &d);
        let f = &c.files[&d.join("calc.go")];
        assert_eq!(f.lines.iter().map(|(l, h)| (*l, *h)).collect::<Vec<_>>(), vec![(2, 1), (3, 1), (4, 1), (6, 0), (7, 0), (8, 0)]);
        let _ = std::fs::remove_dir_all(&d);
    }
}
