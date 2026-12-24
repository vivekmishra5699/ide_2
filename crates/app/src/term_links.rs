//! Links in terminal output: what ⌘-hover underlines and ⌘-click opens.
//!
//! Pure text logic, no terminal or UI state: given one logical line (rows
//! joined where the terminal wrapped them) and a character index, find the
//! URL or file location under it. Paths are only links when they name a
//! file that exists — `resolve` checks that against the terminal's working
//! directory, then the workspace.

use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

use regex::Regex;

/// What a piece of terminal text points at, before it is resolved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Candidate {
    Url(String),
    /// A path as printed, with the 1-based line / column after it.
    Path { path: String, line: Option<u32>, col: Option<u32> },
}

/// A candidate and the characters of the line it covers (`start..end`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub start: usize,
    pub end: usize,
    pub what: Candidate,
}

/// Where a link goes once resolved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    Url(String),
    File { path: PathBuf, line: Option<u32>, col: Option<u32> },
}

fn url_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"(?:https?|file|ftp)://[^\s<>"'`]+"#).unwrap())
}

/// `File "x.py", line 3` (Python tracebacks).
fn python_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"File "(?P<path>[^"]+)", line (?P<line>\d+)"#).unwrap())
}

/// A path in quotes, which may hold spaces, with an optional
/// `:line[:col]` inside the quotes: `'my dir/file.py:3'`, `"a b.ts"`.
fn quoted_re() -> [&'static Regex; 2] {
    static S: OnceLock<Regex> = OnceLock::new();
    static D: OnceLock<Regex> = OnceLock::new();
    let s = S.get_or_init(|| Regex::new(r#"'(?P<path>[^'\n]*?[^\s'])(?::(?P<line>\d+)(?::(?P<col>\d+))?)?'"#).unwrap());
    let d = D.get_or_init(|| Regex::new(r#""(?P<path>[^"\n]*?[^\s"])(?::(?P<line>\d+)(?::(?P<col>\d+))?)?""#).unwrap());
    [s, d]
}

/// A path-like token with an optional `:line[:col]` or `(line,col)` after
/// it: `src/a.ts:12:5`, `./x.py:3`, `--> src/main.rs:5:9`, `a.ts(12,5)`.
fn path_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"(?P<path>[^\s:"'`()\[\]{}<>|,;]+)(?::(?P<line>\d+)(?::(?P<col>\d+))?|\((?P<line2>\d+)(?:,\s*(?P<col2>\d+))?\))?"#).unwrap()
    })
}

/// Byte offset → char index in `s`.
fn ci(s: &str, byte: usize) -> usize {
    s[..byte].chars().count()
}

/// Trailing characters that end a sentence rather than a URL.
fn trim_url(url: &str) -> &str {
    let mut u = url;
    loop {
        let Some(last) = u.chars().last() else { return u };
        let drop = match last {
            '.' | ',' | ';' | ':' | '!' | '?' | '\'' | '"' => true,
            // Keep a closing bracket that closes one inside the URL
            // (`https://en.wikipedia.org/wiki/Rust_(language)`).
            ')' => u.matches('(').count() < u.matches(')').count(),
            ']' => u.matches('[').count() < u.matches(']').count(),
            '}' => u.matches('{').count() < u.matches('}').count(),
            _ => false,
        };
        if !drop {
            return u;
        }
        u = &u[..u.len() - last.len_utf8()];
    }
}

/// Every URL and path-like candidate in `line`, in order. Paths are not
/// checked against the disk here.
pub fn candidates(line: &str) -> Vec<Found> {
    let mut out: Vec<Found> = Vec::new();
    let taken = |out: &Vec<Found>, s: usize, e: usize| out.iter().any(|f| s < f.end && f.start < e);
    for m in url_re().find_iter(line) {
        let u = trim_url(m.as_str());
        if u.len() <= "http://".len() {
            continue;
        }
        let (s, e) = (ci(line, m.start()), ci(line, m.start() + u.len()));
        out.push(Found { start: s, end: e, what: Candidate::Url(u.to_string()) });
    }
    for c in python_re().captures_iter(line) {
        let p = c.name("path").unwrap();
        let l = c.name("line").unwrap();
        let (s, e) = (ci(line, p.start()), ci(line, l.end()));
        if taken(&out, s, e) {
            continue;
        }
        out.push(Found { start: s, end: e, what: Candidate::Path { path: p.as_str().to_string(), line: l.as_str().parse().ok(), col: None } });
    }
    // Quoted, possibly with spaces (only those with a space: the plain
    // pattern below handles the rest, with its punctuation rules).
    for re in quoted_re() {
        for c in re.captures_iter(line) {
            let p = c.name("path").unwrap();
            if !p.as_str().contains(' ') {
                continue;
            }
            let all = c.get(0).unwrap();
            let line_no = c.name("line").and_then(|m| m.as_str().parse().ok());
            let col = c.name("col").and_then(|m| m.as_str().parse().ok());
            // Inside the quotes.
            let (s, e) = (ci(line, p.start()), ci(line, all.end() - 1));
            if taken(&out, s, e) {
                continue;
            }
            out.push(Found { start: s, end: e, what: Candidate::Path { path: p.as_str().to_string(), line: line_no, col } });
        }
    }
    for c in path_re().captures_iter(line) {
        let all = c.get(0).unwrap();
        let p = c.name("path").unwrap();
        let mut path = p.as_str();
        // A sentence's full stop is not part of the name.
        while path.len() > 1 && path.ends_with('.') && !path.ends_with("..") {
            path = &path[..path.len() - 1];
        }
        let line_no = c.name("line").or(c.name("line2")).and_then(|m| m.as_str().parse().ok());
        let col = c.name("col").or(c.name("col2")).and_then(|m| m.as_str().parse().ok());
        let end_b = if line_no.is_some() { all.end() } else { p.start() + path.len() };
        let (s, e) = (ci(line, p.start()), ci(line, end_b));
        // Nothing that cannot be a file name: pure numbers, `--flags`,
        // a lone `.` / `-`.
        if path.chars().all(|c| c.is_ascii_digit() || c == '.' || c == '-') || path.starts_with("--") || taken(&out, s, e) {
            continue;
        }
        out.push(Found { start: s, end: e, what: Candidate::Path { path: path.to_string(), line: line_no, col } });
    }
    out.sort_by_key(|f| f.start);
    out
}

/// The candidate covering character `idx` of `line`.
pub fn candidate_at(line: &str, idx: usize) -> Option<Found> {
    candidates(line).into_iter().find(|f| f.start <= idx && idx < f.end)
}

/// `a/./b/../c` → `a/c`, without touching the disk (so a path inside the
/// workspace keeps the spelling the explorer and open tabs use).
pub fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// The file `path` (as printed in a terminal whose working directory is
/// `cwd`) names, if one exists: absolute, `~/…`, relative to `cwd`, then
/// relative to `root`. `a/` and `b/` (git diff prefixes) are tried off too.
pub fn resolve_path(path: &str, cwd: &Path, root: &Path) -> Option<PathBuf> {
    let path = path.strip_prefix("file://").unwrap_or(path);
    let mut tries: Vec<PathBuf> = Vec::new();
    if let Some(rest) = path.strip_prefix("~/") {
        if let Some(h) = dirs::home_dir() {
            tries.push(h.join(rest));
        }
    } else if path.starts_with('/') {
        tries.push(PathBuf::from(path));
    } else {
        tries.push(cwd.join(path));
        tries.push(root.join(path));
        for pre in ["a/", "b/"] {
            if let Some(rest) = path.strip_prefix(pre) {
                tries.push(cwd.join(rest));
                tries.push(root.join(rest));
            }
        }
    }
    tries.into_iter().map(|p| normalize(&p)).find(|p| p.is_file())
}

/// Percent-decoding for `file://` URLs and OSC 7 paths.
pub fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Some(v) = std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A candidate → where it goes, or `None` for a path that names no file.
/// `file://` URLs become files.
pub fn resolve(c: &Candidate, cwd: &Path, root: &Path) -> Option<Target> {
    match c {
        Candidate::Url(u) => {
            if let Some(rest) = u.strip_prefix("file://") {
                // `file:///abs/path` or `file://host/abs/path`.
                let p = rest.find('/').map(|i| &rest[i..]).unwrap_or(rest);
                let p = percent_decode(p);
                return resolve_path(&p, cwd, root).map(|path| Target::File { path, line: None, col: None });
            }
            Some(Target::Url(u.clone()))
        }
        Candidate::Path { path, line, col } => resolve_path(path, cwd, root).map(|p| Target::File { path: p, line: *line, col: *col }),
    }
}

/// A URL on this machine (`localhost`, `127.0.0.1`, `0.0.0.0`, `[::1]`):
/// a dev server, opened in the browser panel by default.
pub fn is_local_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("http://").or_else(|| url.strip_prefix("https://")) else { return false };
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = host.rsplit_once('@').map(|(_, h)| h).unwrap_or(host);
    let host = if host.starts_with('[') { host.split(']').next().map(|h| &h[1..]).unwrap_or("") } else { host.split(':').next().unwrap_or("") };
    matches!(host, "localhost" | "127.0.0.1" | "0.0.0.0" | "::1") || host.ends_with(".localhost")
}

/// The working directory an OSC 7 report names (`file://host/path`).
pub fn osc7_path(payload: &str) -> Option<PathBuf> {
    let rest = payload.strip_prefix("file://")?;
    let p = &rest[rest.find('/')?..];
    let p = percent_decode(p);
    (!p.is_empty()).then(|| PathBuf::from(p))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path_of(f: &Found) -> (&str, Option<u32>, Option<u32>) {
        match &f.what {
            Candidate::Path { path, line, col } => (path.as_str(), *line, *col),
            Candidate::Url(u) => panic!("url {u}"),
        }
    }

    #[test]
    fn finds_urls_and_trims_punctuation() {
        let l = "Local:   http://localhost:5173/, see https://en.wikipedia.org/wiki/Rust_(language).";
        let c = candidates(l);
        let urls: Vec<&Candidate> = c.iter().map(|f| &f.what).filter(|w| matches!(w, Candidate::Url(_))).collect();
        assert_eq!(urls, vec![&Candidate::Url("http://localhost:5173/".into()), &Candidate::Url("https://en.wikipedia.org/wiki/Rust_(language)".into())]);
        let at = candidate_at(l, l.find("5173").unwrap()).unwrap();
        assert_eq!(at.what, Candidate::Url("http://localhost:5173/".into()));
        assert_eq!(&l[at.start..at.end], "http://localhost:5173/");
    }

    #[test]
    fn finds_locations_in_common_formats() {
        let cases = [
            ("src/a.ts:12:5 - error TS2322", "src/a.ts", Some(12), Some(5)),
            ("  ./x.py:3: warning", "./x.py", Some(3), None),
            ("   --> src/main.rs:5:9", "src/main.rs", Some(5), Some(9)),
            ("src/a.ts(12,5): error TS1005", "src/a.ts", Some(12), Some(5)),
            ("    at run (/Users/me/app.js:10:15)", "/Users/me/app.js", Some(10), Some(15)),
            ("see README.md.", "README.md", None, None),
        ];
        for (line, path, l, c) in cases {
            let idx = line.find(path.trim_start_matches("./")).unwrap();
            let f = candidate_at(line, idx).unwrap_or_else(|| panic!("nothing at {idx} in {line:?}"));
            assert_eq!(path_of(&f), (path, l, c), "{line:?}");
        }
    }

    #[test]
    fn python_traceback_lines() {
        let l = r#"  File "/tmp/proj/x.py", line 3, in <module>"#;
        let f = candidate_at(l, l.find("x.py").unwrap()).unwrap();
        assert_eq!(path_of(&f), ("/tmp/proj/x.py", Some(3), None));
        // The underline runs from the path to the line number.
        assert_eq!(&l[f.start..f.end], r#"/tmp/proj/x.py", line 3"#);
        let f = candidate_at(l, l.find("line 3").unwrap() + 5).unwrap();
        assert_eq!(path_of(&f).1, Some(3));
    }

    #[test]
    fn quoted_paths_with_spaces() {
        let l = "error in 'my dir/file.py:3' and \"other dir/a b.ts\"";
        let f = candidate_at(l, l.find("dir/file").unwrap()).unwrap();
        assert_eq!(path_of(&f), ("my dir/file.py", Some(3), None));
        assert_eq!(&l[f.start..f.end], "my dir/file.py:3");
        // Clicking on "my" (before the space) is the same link.
        assert_eq!(candidate_at(l, l.find("my").unwrap()).map(|f| path_of(&f).0.to_string()), Some("my dir/file.py".into()));
        let f = candidate_at(l, l.find("a b.ts").unwrap()).unwrap();
        assert_eq!(path_of(&f), ("other dir/a b.ts", None, None));
    }

    #[test]
    fn numbers_and_flags_are_not_paths() {
        assert!(candidate_at("exit 127", 6).is_none());
        assert!(candidate_at("ls --color", 5).is_none());
        assert!(candidate_at("3.14", 1).is_none());
    }

    #[test]
    fn resolves_only_existing_files() {
        let d = std::env::temp_dir().join(format!("ide2-links-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("src")).unwrap();
        std::fs::create_dir_all(d.join("sub")).unwrap();
        std::fs::write(d.join("src/a.ts"), "x").unwrap();
        std::fs::write(d.join("sub/x.py"), "x").unwrap();
        let cand = |p: &str| Candidate::Path { path: p.into(), line: Some(2), col: None };
        // Relative to the terminal's directory first, then the workspace.
        assert_eq!(resolve(&cand("./x.py"), &d.join("sub"), &d), Some(Target::File { path: d.join("sub/x.py"), line: Some(2), col: None }));
        assert_eq!(resolve(&cand("src/a.ts"), &d.join("sub"), &d), Some(Target::File { path: d.join("src/a.ts"), line: Some(2), col: None }));
        assert_eq!(resolve(&cand("../src/a.ts"), &d.join("sub"), &d), Some(Target::File { path: d.join("src/a.ts"), line: Some(2), col: None }));
        assert_eq!(resolve(&cand("b/src/a.ts"), &d, &d).is_some(), true);
        assert_eq!(resolve(&cand("nope.ts"), &d, &d), None);
        assert_eq!(resolve(&cand("src"), &d, &d), None, "a directory is not a file link");
        let url = format!("file://{}", d.join("src/a.ts").display());
        assert!(matches!(resolve(&Candidate::Url(url), &d, &d), Some(Target::File { .. })));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn local_urls() {
        for u in ["http://localhost:3000", "http://127.0.0.1:8000/x", "http://0.0.0.0:5173", "http://[::1]:8080/", "https://app.localhost/"] {
            assert!(is_local_url(u), "{u}");
        }
        for u in ["https://example.com", "http://localhost.example.com", "ftp://localhost"] {
            assert!(!is_local_url(u), "{u}");
        }
    }

    #[test]
    fn osc7_and_percent_decoding() {
        assert_eq!(osc7_path("file://mac.local/Users/me/My%20Proj"), Some(PathBuf::from("/Users/me/My Proj")));
        assert_eq!(osc7_path("file:///tmp"), Some(PathBuf::from("/tmp")));
        assert_eq!(osc7_path("nonsense"), None);
        assert_eq!(normalize(Path::new("/a/./b/../c")), PathBuf::from("/a/c"));
    }
}
