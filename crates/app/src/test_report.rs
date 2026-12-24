//! Reading test results back: each runner's machine output (JUnit XML
//! from `node --test` / vitest / bun / mocha / pytest, Jest's JSON, Dart's
//! JSON lines) or its plain output where it has nothing else (`cargo
//! test`, `go test -v`, `python -m unittest -v`) becomes a list of
//! `Outcome`s: which test, passed / failed / skipped, how long, the
//! failure's message and the line it happened on.
//!
//! Also a small XML reader (elements, attributes, text, entities, CDATA),
//! enough for JUnit and Cobertura files; `coverage.rs` uses it too.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum TState {
    Passed,
    Failed,
    Skipped,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Outcome {
    /// The file, when the report says.
    pub file: Option<PathBuf>,
    /// Suites / classes / modules around it, outermost first.
    pub suite: Vec<String>,
    pub name: String,
    pub state: TState,
    pub ms: Option<f64>,
    /// The failure's message, first lines (`AssertionError: 2 != 3`).
    pub message: Option<String>,
    /// Where it failed: file and 0-based line.
    pub at: Option<(PathBuf, u32)>,
    /// The whole failure text (stack, captured output).
    pub detail: String,
}

impl Outcome {
    fn new(name: impl Into<String>, state: TState) -> Self {
        Outcome { file: None, suite: Vec::new(), name: name.into(), state, ms: None, message: None, at: None, detail: String::new() }
    }
}

// ------------------------------------------------------------ XML

#[derive(Clone, Debug, Default)]
pub struct XNode {
    pub name: String,
    pub attrs: Vec<(String, String)>,
    pub children: Vec<XNode>,
    pub text: String,
}

impl XNode {
    pub fn attr(&self, k: &str) -> Option<&str> {
        self.attrs.iter().find(|(a, _)| a == k).map(|(_, v)| v.as_str())
    }

    pub fn kids<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a XNode> + 'a {
        self.children.iter().filter(move |c| c.name == name)
    }

    /// Every descendant named `name`, depth first.
    pub fn find_all<'a>(&'a self, name: &str, out: &mut Vec<&'a XNode>) {
        for c in &self.children {
            if c.name == name {
                out.push(c);
            }
            c.find_all(name, out);
        }
    }
}

pub fn unescape(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        let Some(j) = tail.find(';').filter(|&j| j < 12) else {
            out.push('&');
            rest = &tail[1..];
            continue;
        };
        let ent = &tail[1..j];
        let ch = match ent {
            "lt" => Some('<'),
            "gt" => Some('>'),
            "amp" => Some('&'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            e if e.starts_with("#x") => u32::from_str_radix(&e[2..], 16).ok().and_then(char::from_u32),
            e if e.starts_with('#') => e[1..].parse::<u32>().ok().and_then(char::from_u32),
            _ => None,
        };
        match ch {
            Some(c) => {
                out.push(c);
                rest = &tail[j + 1..];
            }
            None => {
                out.push('&');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Parse an XML document into its root element (lenient: unknown
/// constructs are skipped, unclosed elements closed at the end).
pub fn parse_xml(src: &str) -> Option<XNode> {
    let mut stack: Vec<XNode> = vec![XNode { name: "#doc".into(), ..Default::default() }];
    let b = src.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'<' {
            if src[i..].starts_with("<!--") {
                i = src[i..].find("-->").map(|j| i + j + 3).unwrap_or(b.len());
                continue;
            }
            if src[i..].starts_with("<![CDATA[") {
                let end = src[i..].find("]]>").map(|j| i + j).unwrap_or(b.len());
                if let Some(top) = stack.last_mut() {
                    top.text.push_str(&src[i + 9..end]);
                }
                i = (end + 3).min(b.len());
                continue;
            }
            if src[i..].starts_with("<?") || src[i..].starts_with("<!") {
                i = src[i..].find('>').map(|j| i + j + 1).unwrap_or(b.len());
                continue;
            }
            // A tag: find its end, outside quoted attribute values.
            let mut j = i + 1;
            let mut q: Option<u8> = None;
            while j < b.len() {
                match q {
                    Some(c) if b[j] == c => q = None,
                    Some(_) => {}
                    None if b[j] == b'"' || b[j] == b'\'' => q = Some(b[j]),
                    None if b[j] == b'>' => break,
                    None => {}
                }
                j += 1;
            }
            let tag = &src[i + 1..j.min(b.len())];
            i = j + 1;
            if let Some(name) = tag.strip_prefix('/') {
                let name = name.trim();
                // Close up to the matching element.
                if let Some(pos) = stack.iter().rposition(|n| n.name == name) {
                    while stack.len() > pos.max(1) {
                        let n = stack.pop().unwrap();
                        stack.last_mut().unwrap().children.push(n);
                    }
                }
                continue;
            }
            let self_close = tag.ends_with('/');
            let tag = tag.trim_end_matches('/');
            let name_end = tag.find(|c: char| c.is_whitespace()).unwrap_or(tag.len());
            let mut node = XNode { name: tag[..name_end].to_string(), ..Default::default() };
            let mut rest = &tag[name_end..];
            loop {
                rest = rest.trim_start();
                let Some(eq) = rest.find('=') else { break };
                let key = rest[..eq].trim().to_string();
                let after = rest[eq + 1..].trim_start();
                let Some(quote) = after.chars().next().filter(|c| *c == '"' || *c == '\'') else { break };
                let Some(end) = after[1..].find(quote) else { break };
                node.attrs.push((key, unescape(&after[1..1 + end])));
                rest = &after[end + 2..];
            }
            if self_close {
                stack.last_mut().unwrap().children.push(node);
            } else {
                stack.push(node);
            }
        } else {
            let end = src[i..].find('<').map(|j| i + j).unwrap_or(b.len());
            if let Some(top) = stack.last_mut() {
                top.text.push_str(&unescape(&src[i..end]));
            }
            i = end;
        }
    }
    while stack.len() > 1 {
        let n = stack.pop().unwrap();
        stack.last_mut().unwrap().children.push(n);
    }
    stack.pop().and_then(|d| d.children.into_iter().next())
}

// ------------------------------------------------------------ helpers

/// The first `path:line` in `text` that names a file under `root`
/// (skipping `node_modules`, `node:` internals, site-packages): a stack
/// frame, pytest's `file.py:12:`, cargo's `src/lib.rs:10:9`.
pub fn first_location(text: &str, root: &Path, prefer: Option<&Path>) -> Option<(PathBuf, u32)> {
    let re = regex::Regex::new(r#"(?:file://)?((?:/|\.{0,2}/)?[\w@.+\-/ ]*?[\w\-]+\.(?:m?[jt]sx?|cjs|cts|py|rs|go|dart)):(\d+)(?::\d+)?"#).unwrap();
    let mut first: Option<(PathBuf, u32)> = None;
    for c in re.captures_iter(text) {
        let p = c.get(1).unwrap().as_str().trim();
        if p.contains("node_modules") || p.contains("site-packages") || p.starts_with("node:") || p.contains("/rustc/") || p.contains("/.cargo/") {
            continue;
        }
        let line: u32 = c.get(2).unwrap().as_str().parse().unwrap_or(1);
        let path = if Path::new(p).is_absolute() { PathBuf::from(p) } else { root.join(p.trim_start_matches("./")) };
        if !path.starts_with(root) && !path.exists() {
            continue;
        }
        let hit = (path.clone(), line.saturating_sub(1));
        if let Some(pf) = prefer {
            if same_file(&path, pf) {
                return Some(hit);
            }
        }
        if first.is_none() {
            first = Some(hit);
        }
    }
    first
}

pub fn same_file(a: &Path, b: &Path) -> bool {
    a == b || a.ends_with(b) || b.ends_with(a) || (std::fs::canonicalize(a).ok().is_some_and(|x| std::fs::canonicalize(b).ok().is_some_and(|y| x == y)))
}

/// A short message out of a failure's text: its first non-empty lines,
/// without stack frames.
fn short_message(text: &str) -> Option<String> {
    let mut out: Vec<&str> = Vec::new();
    for l in text.lines() {
        let t = l.trim();
        if t.is_empty() {
            if !out.is_empty() && out.len() >= 2 {
                break;
            }
            continue;
        }
        if t.starts_with("at ") || t.starts_with("❯ ") || t.starts_with("Error [ERR_TEST_FAILURE]") || t == "{" {
            if out.is_empty() {
                continue;
            }
            break;
        }
        out.push(t);
        if out.len() >= 3 {
            break;
        }
    }
    (!out.is_empty()).then(|| out.join(" · "))
}

// ------------------------------------------------------------ JUnit

/// JUnit XML (`node --test`, vitest, bun, mocha's xunit, pytest).
pub fn parse_junit(xml: &str, root: &Path) -> Vec<Outcome> {
    let Some(doc) = parse_xml(xml) else { return Vec::new() };
    let mut out = Vec::new();
    junit_walk(&doc, &mut Vec::new(), root, &mut out, None);
    out
}

fn junit_walk(n: &XNode, suites: &mut Vec<String>, root: &Path, out: &mut Vec<Outcome>, file: Option<PathBuf>) {
    for c in &n.children {
        match c.name.as_str() {
            "testsuite" => {
                let name = c.attr("name").unwrap_or("").to_string();
                // A file-level suite (bun's `a.test.ts`, vitest's
                // `src/a.test.ts`, pytest's `pytest`) is not a describe block.
                let file_level = c.attr("file").is_some_and(|f| f == name) || name == "pytest" || name.is_empty() || name.ends_with(".py") || looks_like_file(&name);
                let f = c.attr("file").map(|f| abs(root, f)).or_else(|| (file_level && looks_like_file(&name)).then(|| abs(root, &name))).or_else(|| file.clone());
                if !file_level {
                    suites.push(name);
                }
                junit_walk(c, suites, root, out, f);
                if !file_level {
                    suites.pop();
                }
            }
            "testsuites" => junit_walk(c, suites, root, out, file.clone()),
            "testcase" => {
                let name = c.attr("name").unwrap_or("").to_string();
                let failure = c.kids("failure").next().or_else(|| c.kids("error").next());
                let skipped = c.kids("skipped").next().is_some();
                let state = if failure.is_some() { TState::Failed } else if skipped { TState::Skipped } else { TState::Passed };
                let mut o = Outcome::new(name, state);
                o.file = c.attr("file").map(|f| abs(root, f)).or_else(|| file.clone());
                o.suite = suites.clone();
                // pytest: `classname="pkg.test_mod.TestK"` — the class is a
                // suite (a module path is not).
                if let Some(cls) = c.attr("classname") {
                    if suites.is_empty() && cls.contains('.') {
                        if let Some(last) = cls.rsplit('.').next().filter(|l| l.starts_with(|ch: char| ch.is_uppercase())) {
                            o.suite = vec![last.to_string()];
                        }
                    }
                }
                o.ms = c.attr("time").and_then(|t| t.parse::<f64>().ok()).map(|s| s * 1000.0);
                if let Some(f) = failure {
                    let body = f.text.trim().to_string();
                    let msg = f.attr("message").map(str::to_string).filter(|m| !m.trim().is_empty());
                    o.message = msg.map(|m| m.lines().map(str::trim).filter(|l| !l.is_empty()).take(3).collect::<Vec<_>>().join(" · ")).or_else(|| short_message(&body));
                    o.at = first_location(&body, root, o.file.as_deref());
                    o.detail = body;
                }
                let mut sys = String::new();
                for k in c.kids("system-out").chain(c.kids("system-err")) {
                    sys.push_str(k.text.trim());
                }
                if !sys.is_empty() {
                    if !o.detail.is_empty() {
                        o.detail.push_str("\n\n");
                    }
                    o.detail.push_str(&sys);
                }
                out.push(o);
            }
            _ => {}
        }
    }
}

fn looks_like_file(s: &str) -> bool {
    [".js", ".ts", ".mjs", ".cjs", ".tsx", ".jsx", ".mts", ".cts"].iter().any(|e| s.ends_with(e))
}

fn abs(root: &Path, f: &str) -> PathBuf {
    let p = Path::new(f);
    if p.is_absolute() { p.to_path_buf() } else { root.join(p) }
}

// ------------------------------------------------------------ Jest

pub fn parse_jest(json: &str, root: &Path) -> Vec<Outcome> {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(json) else { return Vec::new() };
    let mut out = Vec::new();
    for tr in v.get("testResults").and_then(|t| t.as_array()).into_iter().flatten() {
        let file = tr.get("name").and_then(|n| n.as_str()).map(|n| abs(root, n));
        for a in tr.get("assertionResults").and_then(|t| t.as_array()).into_iter().flatten() {
            let status = a.get("status").and_then(|s| s.as_str()).unwrap_or("");
            let state = match status {
                "passed" => TState::Passed,
                "failed" => TState::Failed,
                _ => TState::Skipped,
            };
            let mut o = Outcome::new(a.get("title").and_then(|t| t.as_str()).unwrap_or(""), state);
            o.file = file.clone();
            o.suite = a.get("ancestorTitles").and_then(|t| t.as_array()).map(|v| v.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default();
            o.ms = a.get("duration").and_then(|d| d.as_f64());
            let msgs: Vec<String> = a.get("failureMessages").and_then(|m| m.as_array()).map(|v| v.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default();
            if !msgs.is_empty() {
                let body = strip_ansi(&msgs.join("\n"));
                o.message = short_message(&body);
                o.at = first_location(&body, root, file.as_deref());
                o.detail = body;
            }
            out.push(o);
        }
    }
    out
}

pub fn strip_ansi(s: &str) -> String {
    let re = regex::Regex::new(r"\x1b\[[0-9;?]*[A-Za-z]").unwrap();
    re.replace_all(s, "").into_owned()
}

// ------------------------------------------------------------ cargo

/// `cargo test` output: `test a::b ... ok`, the `---- a::b stdout ----`
/// sections with the panic's place and message.
pub fn parse_cargo(text: &str, crate_dir: &Path) -> Vec<Outcome> {
    let text = strip_ansi(text);
    let line_re = regex::Regex::new(r"^test (\S+) \.\.\. (ok|FAILED|ignored|bench:.*)").unwrap();
    let mut out: Vec<Outcome> = Vec::new();
    for l in text.lines() {
        if let Some(c) = line_re.captures(l) {
            let path = c.get(1).unwrap().as_str();
            let state = match c.get(2).unwrap().as_str() {
                "ok" => TState::Passed,
                "FAILED" => TState::Failed,
                s if s.starts_with("bench") => TState::Passed,
                _ => TState::Skipped,
            };
            let mut parts: Vec<String> = path.split("::").map(str::to_string).collect();
            let name = parts.pop().unwrap_or_default();
            let mut o = Outcome::new(name, state);
            o.suite = parts;
            o.detail = path.to_string();
            out.push(o);
        }
    }
    // Failure sections.
    let sec_re = regex::Regex::new(r"(?m)^---- (\S+) stdout ----$").unwrap();
    let heads: Vec<(usize, usize, String)> = sec_re.captures_iter(&text).map(|c| (c.get(0).unwrap().start(), c.get(0).unwrap().end(), c.get(1).unwrap().as_str().to_string())).collect();
    let panic_re = regex::Regex::new(r"panicked at ([^\s:]+):(\d+):\d+:?").unwrap();
    for (k, (_, end, path)) in heads.iter().enumerate() {
        let stop = heads.get(k + 1).map(|h| h.0).unwrap_or_else(|| text[*end..].find("\nfailures:\n").map(|i| end + i).unwrap_or(text.len()));
        let body = text[*end..stop].trim().to_string();
        let Some(o) = out.iter_mut().find(|o| o.detail == *path) else { continue };
        if let Some(c) = panic_re.captures(&body) {
            let f = c.get(1).unwrap().as_str();
            let line: u32 = c.get(2).unwrap().as_str().parse().unwrap_or(1);
            o.at = Some((crate_dir.join(f), line.saturating_sub(1)));
            let after = &body[c.get(0).unwrap().end()..];
            let msg: Vec<&str> = after.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with("note:") && !l.starts_with("stack backtrace")).take(3).collect();
            o.message = (!msg.is_empty()).then(|| msg.join(" · "));
        } else {
            o.message = short_message(&body);
        }
        o.detail = body;
    }
    for o in out.iter_mut().filter(|o| o.state != TState::Failed) {
        o.detail.clear();
    }
    out
}

// ------------------------------------------------------------ go

/// `go test -v` output: `--- PASS: TestX (0.00s)` and the `file.go:12:`
/// lines logged under a test.
pub fn parse_go(text: &str, pkg_dir: &Path) -> Vec<Outcome> {
    let text = strip_ansi(text);
    let res_re = regex::Regex::new(r"^\s*--- (PASS|FAIL|SKIP): (\S+) \(([\d.]+)s\)").unwrap();
    let run_re = regex::Regex::new(r"^=== (?:RUN|CONT|PAUSE)\s+(\S+)").unwrap();
    let log_re = regex::Regex::new(r"^\s+([\w\-.]+\.go):(\d+): (.*)$").unwrap();
    let mut out: Vec<Outcome> = Vec::new();
    let mut logs: HashMap<String, Vec<(String, u32, String)>> = HashMap::new();
    let mut current = String::new();
    for l in text.lines() {
        if let Some(c) = run_re.captures(l) {
            current = c.get(1).unwrap().as_str().to_string();
            continue;
        }
        if let Some(c) = log_re.captures(l) {
            logs.entry(current.clone()).or_default().push((c[1].to_string(), c[2].parse().unwrap_or(1), c[3].to_string()));
            continue;
        }
        if let Some(c) = res_re.captures(l) {
            let name = c[2].to_string();
            // Subtests (`TestX/case`) count towards their test.
            if name.contains('/') {
                continue;
            }
            let state = match &c[1] {
                "PASS" => TState::Passed,
                "FAIL" => TState::Failed,
                _ => TState::Skipped,
            };
            let mut o = Outcome::new(name.clone(), state);
            o.ms = c[3].parse::<f64>().ok().map(|s| s * 1000.0);
            let mine: Vec<(String, u32, String)> = logs.iter().filter(|(k, _)| *k == &name || k.starts_with(&format!("{name}/"))).flat_map(|(_, v)| v.clone()).collect();
            if state == TState::Failed {
                if let Some((f, line, msg)) = mine.first() {
                    o.at = Some((pkg_dir.join(f), line.saturating_sub(1)));
                    o.message = Some(msg.clone());
                }
            }
            o.detail = mine.iter().map(|(f, l, m)| format!("{f}:{l}: {m}")).collect::<Vec<_>>().join("\n");
            out.push(o);
        }
    }
    out
}

// ------------------------------------------------------------ unittest

/// `python -m unittest -v` output.
pub fn parse_unittest(text: &str, root: &Path) -> Vec<Outcome> {
    let text = strip_ansi(text);
    let line_re = regex::Regex::new(r"^(\w+) \(([\w.]+)\)(?:\n.*?)? \.\.\. (ok|FAIL|ERROR|skipped.*|expected failure|unexpected success)$").unwrap();
    let mut out: Vec<Outcome> = Vec::new();
    for l in text.lines() {
        let Some(c) = line_re.captures(l) else { continue };
        let name = c[1].to_string();
        let full = c[2].to_string();
        let state = match &c[3] {
            "ok" | "expected failure" => TState::Passed,
            "FAIL" | "ERROR" | "unexpected success" => TState::Failed,
            _ => TState::Skipped,
        };
        let mut o = Outcome::new(name, state);
        // `mod.Class.test` (3.11+) or `mod.Class`.
        let parts: Vec<&str> = full.split('.').collect();
        let class = if parts.last() == Some(&o.name.as_str()) && parts.len() >= 2 { parts[parts.len() - 2] } else { parts.last().copied().unwrap_or("") };
        o.suite = vec![class.to_string()];
        o.detail = full;
        out.push(o);
    }
    // Failure blocks.
    let head_re = regex::Regex::new(r"(?m)^(?:FAIL|ERROR): (\w+) \(([\w.]+)\)").unwrap();
    let heads: Vec<(usize, usize, String, String)> = head_re.captures_iter(&text).map(|c| (c.get(0).unwrap().start(), c.get(0).unwrap().end(), c[1].to_string(), c[2].to_string())).collect();
    let file_re = regex::Regex::new(r#"File "([^"]+)", line (\d+)"#).unwrap();
    for (k, (_, end, name, full)) in heads.iter().enumerate() {
        let stop = heads.get(k + 1).map(|h| h.0).unwrap_or_else(|| text[*end..].find("\n----------------------------------------------------------------------\nRan ").map(|i| end + i).unwrap_or(text.len()));
        let body = text[*end..stop].trim_matches(|c: char| c == '-' || c.is_whitespace()).to_string();
        let Some(o) = out.iter_mut().find(|o| o.name == *name && o.detail == *full) else { continue };
        // The last frame in the user's code is where it failed.
        let frames: Vec<(PathBuf, u32)> = file_re
            .captures_iter(&body)
            .filter(|c| !c[1].contains("site-packages") && !c[1].contains("/lib/python"))
            .map(|c| (abs(root, &c[1]), c[2].parse::<u32>().unwrap_or(1).saturating_sub(1)))
            .collect();
        o.at = frames.last().cloned();
        o.message = body.lines().rev().map(str::trim).find(|l| !l.is_empty() && !l.starts_with('~') && !l.starts_with('^')).map(str::to_string);
        o.detail = body;
    }
    for o in out.iter_mut().filter(|o| o.state != TState::Failed) {
        o.detail.clear();
    }
    out
}

// ------------------------------------------------------------ dart

/// `dart test --file-reporter json:…` / `flutter test`: one JSON event per
/// line (`testStart`, `error`, `testDone`, `group`).
pub fn parse_dart(text: &str, root: &Path) -> Vec<Outcome> {
    let mut groups: HashMap<i64, String> = HashMap::new();
    let mut tests: HashMap<i64, (String, Vec<i64>, Option<String>, Option<u32>)> = HashMap::new();
    let mut errors: HashMap<i64, String> = HashMap::new();
    let mut out: Vec<Outcome> = Vec::new();
    for l in text.lines() {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(l) else { continue };
        match v.get("type").and_then(|t| t.as_str()) {
            Some("group") => {
                let g = &v["group"];
                if let (Some(id), Some(name)) = (g["id"].as_i64(), g["name"].as_str()) {
                    groups.insert(id, name.to_string());
                }
            }
            Some("testStart") => {
                let t = &v["test"];
                let Some(id) = t["id"].as_i64() else { continue };
                let gids: Vec<i64> = t["groupIDs"].as_array().map(|a| a.iter().filter_map(|x| x.as_i64()).collect()).unwrap_or_default();
                let url = t["root_url"].as_str().or_else(|| t["url"].as_str()).map(|u| u.trim_start_matches("file://").to_string());
                let line = t["root_line"].as_u64().or_else(|| t["line"].as_u64()).map(|l| l as u32);
                tests.insert(id, (t["name"].as_str().unwrap_or("").to_string(), gids, url, line));
            }
            Some("error") => {
                if let Some(id) = v["testID"].as_i64() {
                    let e = errors.entry(id).or_default();
                    e.push_str(v["error"].as_str().unwrap_or(""));
                    e.push('\n');
                    e.push_str(v["stackTrace"].as_str().unwrap_or(""));
                }
            }
            Some("testDone") => {
                let Some(id) = v["testID"].as_i64() else { continue };
                if v["hidden"].as_bool() == Some(true) {
                    continue;
                }
                let Some((full, gids, url, _line)) = tests.get(&id) else { continue };
                let state = if v["skipped"].as_bool() == Some(true) {
                    TState::Skipped
                } else if v["result"].as_str() == Some("success") {
                    TState::Passed
                } else {
                    TState::Failed
                };
                // Dart's name is the full one ("calc adds"); the groups'
                // names are prefixes of it.
                let suite: Vec<String> = gids.iter().filter_map(|g| groups.get(g)).filter(|n| !n.is_empty()).cloned().collect();
                let mut name = full.clone();
                if let Some(last) = suite.last() {
                    name = full.strip_prefix(last.as_str()).map(|s| s.trim_start().to_string()).unwrap_or(name);
                }
                // Group names are cumulative too ("calc", "calc inner").
                let mut short: Vec<String> = Vec::new();
                let mut prev = String::new();
                for g in &suite {
                    short.push(g.strip_prefix(prev.as_str()).map(|s| s.trim_start().to_string()).unwrap_or_else(|| g.clone()));
                    prev = g.clone();
                }
                let mut o = Outcome::new(name, state);
                o.suite = short;
                o.file = url.as_ref().map(PathBuf::from);
                if let Some(e) = errors.get(&id) {
                    o.message = short_message(e);
                    o.at = first_location(e, root, o.file.as_deref());
                    o.detail = e.clone();
                }
                out.push(o);
            }
            _ => {}
        }
    }
    out
}

/// bun's output: each `(fail) suite > name [1.2ms]` line follows the
/// failure's `error: …` block. Returns (full name, message, location).
pub fn parse_bun_text(text: &str, root: &Path) -> Vec<(String, String, Option<(PathBuf, u32)>)> {
    let text = strip_ansi(text);
    let fail_re = regex::Regex::new(r"^\(fail\) (.+?)(?: \[[\d.]+m?s\])?$").unwrap();
    let mut out = Vec::new();
    let mut block: Vec<&str> = Vec::new();
    for l in text.lines() {
        if let Some(c) = fail_re.captures(l) {
            let body = block.join("\n");
            let msg: Vec<&str> = block
                .iter()
                .skip_while(|x| !x.trim_start().starts_with("error"))
                .map(|x| x.trim())
                .take_while(|x| !x.starts_with("at "))
                .filter(|x| !x.is_empty())
                .take(3)
                .collect();
            out.push((c[1].to_string(), msg.join(" · "), first_location(&body, root, None)));
            block.clear();
        } else if l.starts_with("(pass)") || l.starts_with("(skip)") || l.starts_with("(todo)") {
            block.clear();
        } else {
            block.push(l);
        }
    }
    out
}

/// Read a report file.
pub fn read_report(report: &crate::runnables::Report, root: &Path, cwd: &Path) -> Result<Vec<Outcome>, String> {
    use crate::runnables::Report as R;
    if let R::BunJunit(j, t) = report {
        let xml = std::fs::read_to_string(j).map_err(|e| format!("{}: {e}", j.display()))?;
        let mut out = parse_junit(&xml, cwd);
        let text = std::fs::read_to_string(t).unwrap_or_default();
        let fails = parse_bun_text(&text, cwd);
        for o in out.iter_mut().filter(|o| o.state == TState::Failed && o.message.is_none()) {
            let mut full = o.suite.clone();
            full.push(o.name.clone());
            let full = full.join(" > ");
            if let Some((_, m, at)) = fails.iter().find(|(n, _, _)| *n == full) {
                o.message = (!m.is_empty()).then(|| m.clone());
                o.at = at.clone();
            }
        }
        return Ok(out);
    }
    let path = match report {
        R::Junit(p) | R::JestJson(p) | R::CargoText(p) | R::GoText(p) | R::UnittestText(p) | R::DartJson(p) | R::BunJunit(p, _) => p,
    };
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(match report {
        R::Junit(_) | R::BunJunit(..) => parse_junit(&text, cwd),
        R::JestJson(_) => parse_jest(&text, cwd),
        R::CargoText(_) => parse_cargo(&text, cwd),
        R::GoText(_) => parse_go(&text, cwd),
        R::UnittestText(_) => parse_unittest(&text, cwd),
        R::DartJson(_) => parse_dart(&text, root),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xml_reader() {
        let x = parse_xml("<?xml version=\"1.0\"?><a k=\"1 &amp; 2\"><!-- c --><b/><c>t &lt;x&gt;<![CDATA[<raw>]]></c></a>").unwrap();
        assert_eq!(x.name, "a");
        assert_eq!(x.attr("k"), Some("1 & 2"));
        assert_eq!(x.children.len(), 2);
        assert_eq!(x.children[1].text, "t <x><raw>");
    }

    const NODE_JUNIT: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<testsuites>
	<testsuite name="math" time="0.001400" tests="3" failures="1" skipped="0">
		<testcase name="adds" time="0.000318" classname="test" file="/p/math.test.js"/>
		<testcase name="fails here" time="0.000486" classname="test" file="/p/math.test.js" failure="one plus one&#10;&#10;2 !== 3&#10;">
			<failure type="testCodeFailure" message="one plus one&#10;&#10;2 !== 3">
Error [ERR_TEST_FAILURE]: one plus one

2 !== 3

    at async Promise.all (index 0) {
  cause: AssertionError [ERR_ASSERTION]: one plus one
      at TestContext.&lt;anonymous> (/p/math.test.js:5:35)
      at Test.runInAsyncScope (node:async_hooks:226:14)
}
			</failure>
		</testcase>
		<testsuite name="nested" time="0.000096" tests="1">
			<testcase name="deep" time="0.000052" classname="test" file="/p/math.test.js"/>
		</testsuite>
	</testsuite>
	<testcase name="top level" time="0.000035" classname="test" file="/p/math.test.js"/>
	<testcase name="skipped one" time="0.000030" classname="test" file="/p/math.test.js">
		<skipped type="skipped" message="true"/>
	</testcase>
</testsuites>"#;

    #[test]
    fn node_junit() {
        let o = parse_junit(NODE_JUNIT, Path::new("/p"));
        let s: Vec<String> = o.iter().map(|o| format!("{}|{}|{:?}", o.suite.join(">"), o.name, o.state)).collect();
        assert_eq!(s, vec!["math|adds|Passed", "math|fails here|Failed", "math>nested|deep|Passed", "|top level|Passed", "|skipped one|Skipped"]);
        assert_eq!(o[1].message.as_deref(), Some("one plus one · 2 !== 3"));
        assert_eq!(o[1].at, Some((PathBuf::from("/p/math.test.js"), 4)));
        assert!((o[0].ms.unwrap() - 0.318).abs() < 1e-6);
    }

    #[test]
    fn pytest_junit_xunit1() {
        let xml = r#"<?xml version="1.0" encoding="utf-8"?><testsuites name="pytest tests"><testsuite name="pytest" errors="0" failures="2" skipped="1" tests="5"><testcase classname="test_p.TestK" name="test_ok" file="test_p.py" line="2" time="0.000" /><testcase classname="test_p.TestK" name="test_bad" file="test_p.py" line="4" time="0.001"><failure message="AssertionError: x is wrong&#10;assert 2 == 3">self = &lt;test_p.TestK object&gt;

&gt;       assert x == 3, "x is wrong"
E       AssertionError: x is wrong

test_p.py:7: AssertionError</failure></testcase><testcase classname="test_p" name="test_par[2]" file="test_p.py" line="7" time="0.000"><failure message="assert 2 == 1">test_p.py:10: AssertionError</failure></testcase><testcase classname="test_p" name="test_s" file="test_p.py" line="10" time="0.000"><skipped type="pytest.skip" message="later">x</skipped></testcase></testsuite></testsuites>"#;
        let o = parse_junit(xml, Path::new("/proj"));
        let s: Vec<String> = o.iter().map(|o| format!("{}|{}|{:?}", o.suite.join(">"), o.name, o.state)).collect();
        assert_eq!(s, vec!["TestK|test_ok|Passed", "TestK|test_bad|Failed", "|test_par[2]|Failed", "|test_s|Skipped"]);
        assert_eq!(o[1].file.as_deref(), Some(Path::new("/proj/test_p.py")));
        assert_eq!(o[1].message.as_deref(), Some("AssertionError: x is wrong · assert 2 == 3"));
        assert_eq!(o[1].at, Some((PathBuf::from("/proj/test_p.py"), 6)));
    }

    #[test]
    fn bun_and_vitest_junit() {
        let bun = r#"<testsuites name="bun test"><testsuite name="a.test.ts" file="a.test.ts" tests="2"><testsuite name="grp" file="a.test.ts" line="2"><testcase name="ok one" classname="grp" time="0.00094" file="a.test.ts" line="3" /><testcase name="bad one" classname="grp" time="0.003825" file="a.test.ts" line="4"><failure type="AssertionError" /></testcase></testsuite></testsuite></testsuites>"#;
        let o = parse_junit(bun, Path::new("/b"));
        assert_eq!(o.iter().map(|o| format!("{}|{}|{:?}", o.suite.join(">"), o.name, o.state)).collect::<Vec<_>>(), vec!["grp|ok one|Passed", "grp|bad one|Failed"]);
        assert_eq!(o[0].file.as_deref(), Some(Path::new("/b/a.test.ts")));
        // vitest: one suite per file, classname = file, name "suite > test".
        let vt = r#"<testsuites name="vitest tests" tests="2" failures="1"><testsuite name="src/a.test.ts" tests="2"><testcase classname="src/a.test.ts" name="math &gt; adds" time="0.002"></testcase><testcase classname="src/a.test.ts" name="math &gt; breaks" time="0.004"><failure message="expected 2 to be 3 // Object.is equality" type="AssertionError">AssertionError: expected 2 to be 3
 ❯ src/a.test.ts:9:22</failure></testcase></testsuite></testsuites>"#;
        let o = parse_junit(vt, Path::new("/v"));
        assert_eq!(o[1].name, "math > breaks");
        assert_eq!(o[1].state, TState::Failed);
        assert_eq!(o[1].message.as_deref(), Some("expected 2 to be 3 // Object.is equality"));
    }

    #[test]
    fn bun_text_messages() {
        let t = "bun test v1.3.12 (700fc117)\n\na.test.ts:\n(pass) grp > ok one [0.94ms]\n1 | import { test, expect, describe } from \"bun:test\";\n4 |   test(\"bad one\", () => { expect(1).toBe(2); });\n                                        ^\nerror: expect(received).toBe(expected)\n\nExpected: 2\nReceived: 1\n\n      at <anonymous> (/b/a.test.ts:4:37)\n(fail) grp > bad one [3.82ms]\n\n 1 pass\n 1 fail\n";
        let f = parse_bun_text(t, Path::new("/b"));
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].0, "grp > bad one");
        assert_eq!(f[0].1, "error: expect(received).toBe(expected) · Expected: 2 · Received: 1");
        assert_eq!(f[0].2, Some((PathBuf::from("/b/a.test.ts"), 3)));
    }

    #[test]
    fn jest_json() {
        let j = r#"{"numFailedTests":1,"testResults":[{"name":"/j/sum.test.js","assertionResults":[
          {"ancestorTitles":["sum"],"title":"adds","status":"passed","duration":3,"failureMessages":[]},
          {"ancestorTitles":["sum"],"title":"breaks","status":"failed","duration":5,"failureMessages":["Error: \u001b[2mexpect(\u001b[22mreceived).toBe(expected)\n\nExpected: 3\nReceived: 2\n    at Object.toBe (/j/sum.test.js:7:17)\n    at Promise.then.completed (/j/node_modules/jest-circus/build/utils.js:298:28)"]},
          {"ancestorTitles":[],"title":"later","status":"pending","failureMessages":[]}]}]}"#;
        let o = parse_jest(j, Path::new("/j"));
        assert_eq!(o.iter().map(|o| format!("{}|{}|{:?}", o.suite.join(">"), o.name, o.state)).collect::<Vec<_>>(), vec!["sum|adds|Passed", "sum|breaks|Failed", "|later|Skipped"]);
        assert_eq!(o[1].at, Some((PathBuf::from("/j/sum.test.js"), 6)));
        assert_eq!(o[1].message.as_deref(), Some("Error: expect(received).toBe(expected) · Expected: 3 · Received: 2"));
    }

    #[test]
    fn cargo_text() {
        let t = "     Running unittests src/lib.rs (target/debug/deps/calc-0022785d6f5f994f)\n\nrunning 3 tests\ntest tests::slow ... ignored\ntest tests::adds ... ok\ntest tests::fails ... FAILED\n\nfailures:\n\n---- tests::fails stdout ----\n\nthread 'tests::fails' (1635270) panicked at src/lib.rs:10:9:\nassertion `left == right` failed: math is broken\n  left: 2\n right: 3\nnote: run with `RUST_BACKTRACE=1` environment variable to display a backtrace\n\n\nfailures:\n    tests::fails\n\ntest result: FAILED. 1 passed; 1 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.00s\n";
        let o = parse_cargo(t, Path::new("/c"));
        assert_eq!(o.iter().map(|o| format!("{}|{}|{:?}", o.suite.join("::"), o.name, o.state)).collect::<Vec<_>>(), vec!["tests|slow|Skipped", "tests|adds|Passed", "tests|fails|Failed"]);
        assert_eq!(o[2].at, Some((PathBuf::from("/c/src/lib.rs"), 9)));
        assert_eq!(o[2].message.as_deref(), Some("assertion `left == right` failed: math is broken · left: 2 · right: 3"));
    }

    #[test]
    fn go_text() {
        let t = "=== RUN   TestOk\n--- PASS: TestOk (0.00s)\n=== RUN   TestBad\n    m_test.go:7: expected 3, got 2\n--- FAIL: TestBad (0.01s)\n=== RUN   TestSkip\n    m_test.go:9: later\n--- SKIP: TestSkip (0.00s)\nFAIL\nFAIL\texample.com/gop\t0.353s\n";
        let o = parse_go(t, Path::new("/g"));
        assert_eq!(o.iter().map(|o| format!("{}|{:?}", o.name, o.state)).collect::<Vec<_>>(), vec!["TestOk|Passed", "TestBad|Failed", "TestSkip|Skipped"]);
        assert_eq!(o[1].at, Some((PathBuf::from("/g/m_test.go"), 6)));
        assert_eq!(o[1].message.as_deref(), Some("expected 3, got 2"));
        assert_eq!(o[1].ms, Some(10.0));
    }

    #[test]
    fn unittest_text() {
        let t = "test_add (t.TestMath.test_add) ... ok\ntest_bad (t.TestMath.test_bad) ... FAIL\ntest_skip (t.TestMath.test_skip) ... skipped 'later'\n\n======================================================================\nFAIL: test_bad (t.TestMath.test_bad)\n----------------------------------------------------------------------\nTraceback (most recent call last):\n  File \"/u/t.py\", line 6, in test_bad\n    self.assertEqual(1 + 1, 3, \"nope\")\n    ~~~~~~~~~~~~~~~~^^^^^^^^^^^^^^^^^^\nAssertionError: 2 != 3 : nope\n\n----------------------------------------------------------------------\nRan 3 tests in 0.000s\n\nFAILED (failures=1, skipped=1)\n";
        let o = parse_unittest(t, Path::new("/u"));
        assert_eq!(o.iter().map(|o| format!("{}|{}|{:?}", o.suite.join(">"), o.name, o.state)).collect::<Vec<_>>(), vec!["TestMath|test_add|Passed", "TestMath|test_bad|Failed", "TestMath|test_skip|Skipped"]);
        assert_eq!(o[1].at, Some((PathBuf::from("/u/t.py"), 5)));
        assert_eq!(o[1].message.as_deref(), Some("AssertionError: 2 != 3 : nope"));
    }

    #[test]
    fn dart_json() {
        let t = r#"{"protocolVersion":"0.1.1","runnerVersion":"1.25.0","pid":1,"type":"start","time":0}
{"suite":{"id":0,"platform":"vm","path":"test/c_test.dart"},"type":"suite","time":0}
{"group":{"id":2,"suiteID":0,"parentID":null,"name":"","metadata":{},"testCount":2},"type":"group","time":5}
{"group":{"id":3,"suiteID":0,"parentID":2,"name":"calc","metadata":{},"testCount":2},"type":"group","time":5}
{"test":{"id":4,"name":"calc adds","suiteID":0,"groupIDs":[2,3],"line":5,"column":5,"url":"file:///d/test/c_test.dart"},"type":"testStart","time":6}
{"testID":4,"result":"success","skipped":false,"hidden":false,"type":"testDone","time":9}
{"test":{"id":5,"name":"calc breaks","suiteID":0,"groupIDs":[2,3],"line":8,"column":5,"url":"file:///d/test/c_test.dart"},"type":"testStart","time":9}
{"testID":5,"error":"Expected: <3>\n  Actual: <2>\n","stackTrace":"package:matcher expect\ntest/c_test.dart 9:7  main.<fn>.<fn>\n","isFailure":true,"type":"error","time":12}
{"testID":5,"result":"failure","skipped":false,"hidden":false,"type":"testDone","time":12}"#;
        let o = parse_dart(t, Path::new("/d"));
        assert_eq!(o.iter().map(|o| format!("{}|{}|{:?}", o.suite.join(">"), o.name, o.state)).collect::<Vec<_>>(), vec!["calc|adds|Passed", "calc|breaks|Failed"]);
        assert_eq!(o[1].message.as_deref(), Some("Expected: <3> · Actual: <2>"));
    }
}
