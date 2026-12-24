//! Runnables: the tests and entry points in a source file, found with
//! tree-sitter, and the command that runs (or debugs) one of them.
//!
//! * Detection (`detect`): JavaScript / TypeScript (`test` / `it` /
//!   `describe` / `suite` / `bench`, with `.each` / `.skip` / `.only`),
//!   Python (pytest functions and `Test*` classes, parametrised tests,
//!   unittest `TestCase` methods, `if __name__ == "__main__"`), Rust
//!   (`#[test]`, `#[tokio::test]` and other `…::test` attributes, `mod`
//!   blocks holding them, `fn main`), Go (`TestXxx`, `BenchmarkXxx`,
//!   `FuzzXxx`, `ExampleXxx`, `func main`), Dart / Flutter (`test`,
//!   `testWidgets`, `group`, `main`).
//! * The framework a file's tests run under (`framework_for`): from the
//!   file's imports, then the nearest `package.json` / lockfile / config
//!   files (vitest, jest, mocha, bun, `node:test`); pytest or unittest from
//!   the project's Python environment; cargo, go, dart / flutter.
//! * Commands (`command_for`): the shell line for one test, a file or a
//!   project, with the runner's machine-readable report written into a run
//!   folder (`test_report.rs` reads it), and optionally coverage.
//!
//! Pure logic: no `App`, no UI (`test_ui.rs` drives it, off the UI thread).

use std::path::{Path, PathBuf};

use tree_sitter::{Language, Node, Parser, Query, QueryCursor, StreamingIterator};

use crate::tools::shell_quote;

/// What a runnable is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RKind {
    Test,
    /// `describe`, a test class, `mod tests`, `group`: runs its tests.
    Suite,
    /// `fn main`, `if __name__ == "__main__"`: runs the program.
    Main,
    Bench,
}

/// One test, suite or entry point.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Runnable {
    /// 0-based line of its declaration.
    pub line: u32,
    /// 0-based last line (its body).
    pub end_line: u32,
    pub kind: RKind,
    /// As written (`adds two numbers`, `test_add`, `TestMath`).
    pub name: String,
    /// The suites around it, outermost first.
    pub parents: Vec<String>,
    /// A table-driven test (`test.each`, `@pytest.mark.parametrize`,
    /// a template-string name): one entry, several cases.
    pub param: bool,
    /// Marked skipped / todo in the source (`it.skip`, `#[ignore]`).
    pub skip: bool,
}

impl Runnable {
    /// Stable id within a file: the suite path and the name.
    pub fn id(&self) -> String {
        let mut s = String::new();
        for p in &self.parents {
            s.push_str(p);
            s.push_str(" › ");
        }
        s.push_str(&self.name);
        s
    }

    pub fn is_test_like(&self) -> bool {
        matches!(self.kind, RKind::Test | RKind::Suite | RKind::Bench)
    }
}

/// Source languages with runnables.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TLang {
    Js,
    Ts,
    Tsx,
    Python,
    Rust,
    Go,
    Dart,
}

pub fn lang_of(path: &Path) -> Option<TLang> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    Some(match ext.as_str() {
        "js" | "mjs" | "cjs" | "jsx" => TLang::Js,
        "ts" | "mts" | "cts" => TLang::Ts,
        "tsx" => TLang::Tsx,
        "py" => TLang::Python,
        "rs" => TLang::Rust,
        "go" => TLang::Go,
        "dart" => TLang::Dart,
        _ => return None,
    })
}

/// Whether a path looks like it holds tests, by name alone (the Test
/// Explorer's scan reads only these, plus Rust files that mention
/// `#[test]`).
pub fn is_test_file_name(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else { return false };
    let in_tests_dir = path.components().any(|c| matches!(c.as_os_str().to_str(), Some("tests" | "test" | "__tests__" | "spec")));
    match lang_of(path) {
        Some(TLang::Js | TLang::Ts | TLang::Tsx) => {
            let stem = name.split('.').collect::<Vec<_>>();
            stem.iter().any(|p| *p == "test" || *p == "spec") || path.components().any(|c| c.as_os_str() == "__tests__")
        }
        Some(TLang::Python) => name.starts_with("test_") || name.ends_with("_test.py") || name == "tests.py" || (in_tests_dir && name != "__init__.py" && name != "conftest.py"),
        Some(TLang::Go) => name.ends_with("_test.go"),
        Some(TLang::Dart) => name.ends_with("_test.dart"),
        Some(TLang::Rust) => in_tests_dir,
        None => false,
    }
}

fn language(l: TLang) -> Language {
    match l {
        TLang::Js => tree_sitter_javascript::LANGUAGE.into(),
        TLang::Ts => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
        TLang::Tsx => tree_sitter_typescript::LANGUAGE_TSX.into(),
        TLang::Python => tree_sitter_python::LANGUAGE.into(),
        TLang::Rust => tree_sitter_rust::LANGUAGE.into(),
        TLang::Go => tree_sitter_go::LANGUAGE.into(),
        TLang::Dart => tree_sitter_dart::LANGUAGE.into(),
    }
}

/// Calls that declare tests, in every JS dialect: `test('x', …)`,
/// `it.skip('x', …)`, `describe.each(table)('x %s', …)`.
const JS_QUERY: &str = r#"
(call_expression
  function: [
    (identifier) @fn
    (member_expression object: (identifier) @fn property: (property_identifier) @mod)
    (member_expression object: (member_expression object: (identifier) @fn property: (property_identifier) @mod))
    (call_expression function: (member_expression object: (identifier) @fn property: (property_identifier) @mod))
    (call_expression function: (member_expression object: (member_expression object: (identifier) @fn property: (property_identifier) @mod)))
  ]
  arguments: (arguments . [(string) (template_string)] @name)
  (#any-of? @fn "test" "it" "describe" "suite" "context" "specify" "bench" "xit" "xtest" "xdescribe" "fit" "fdescribe")) @call
"#;

const GO_QUERY: &str = r#"
(function_declaration name: (identifier) @name parameters: (parameter_list) @params) @def
"#;

/// Find the runnables in `text` (a file in language `lang`), in line order.
#[cfg(test)]
pub fn detect(lang: TLang, text: &str) -> Vec<Runnable> {
    detect_in(lang, text, None)
}

/// `detect`, reading `tree` when it is a parse of `text` with this
/// language's grammar (the editor's highlighter's, shared: no second parse
/// of a large file, no second ~50-bytes-per-byte tree).
pub fn detect_in(lang: TLang, text: &str, tree: Option<tree_sitter::Tree>) -> Vec<Runnable> {
    let tree = match tree.filter(|t| *t.language() == language(lang)) {
        Some(t) => t,
        None => {
            let mut parser = Parser::new();
            if parser.set_language(&language(lang)).is_err() {
                return Vec::new();
            }
            let Some(tree) = parser.parse(text, None) else { return Vec::new() };
            tree
        }
    };
    let root = tree.root_node();
    let mut out = match lang {
        TLang::Js | TLang::Ts | TLang::Tsx => detect_js(lang, root, text),
        TLang::Python => {
            let mut v = Vec::new();
            py_block(root, text, &mut Vec::new(), false, &mut v);
            v
        }
        TLang::Rust => {
            let mut v = Vec::new();
            rust_items(root, text, &mut Vec::new(), &mut v);
            v
        }
        TLang::Go => detect_go(root, text),
        TLang::Dart => detect_dart(text),
    };
    out.sort_by_key(|r| (r.line, r.end_line));
    out
}

fn node_text<'a>(n: Node, src: &'a str) -> &'a str {
    src.get(n.byte_range()).unwrap_or("")
}

/// The value of a string literal node (quotes removed, simple escapes
/// undone); `param` when it interpolates.
fn js_string(n: Node, src: &str) -> (String, bool) {
    let raw = node_text(n, src);
    let inner = if raw.len() >= 2 { &raw[1..raw.len() - 1] } else { raw };
    let param = n.kind() == "template_string" && inner.contains("${");
    (inner.replace("\\'", "'").replace("\\\"", "\"").replace("\\`", "`"), param)
}

fn detect_js(lang: TLang, root: Node, src: &str) -> Vec<Runnable> {
    let Ok(q) = Query::new(&language(lang), JS_QUERY) else { return Vec::new() };
    let names = q.capture_names();
    let idx = |n: &str| names.iter().position(|c| *c == n).map(|i| i as u32);
    let (c_fn, c_mod, c_name, c_call) = (idx("fn"), idx("mod"), idx("name"), idx("call"));
    let mut cursor = QueryCursor::new();
    // (call node id, start line, end line, kind, name, param, skip)
    let mut found: Vec<(usize, Node, RKind, String, bool, bool)> = Vec::new();
    let mut it = cursor.matches(&q, root, src.as_bytes());
    while let Some(m) = it.next() {
        let (mut f, mut md, mut name, mut call) = (None, None, None, None);
        for c in m.captures {
            let i = Some(c.index);
            if i == c_fn {
                f = Some(node_text(c.node, src));
            } else if i == c_mod {
                md = Some(node_text(c.node, src));
            } else if i == c_name {
                name = Some(c.node);
            } else if i == c_call {
                call = Some(c.node);
            }
        }
        let (Some(f), Some(name), Some(call)) = (f, name, call) else { continue };
        let kind = match f {
            "describe" | "suite" | "context" | "xdescribe" | "fdescribe" => RKind::Suite,
            "bench" => RKind::Bench,
            _ => RKind::Test,
        };
        // `test.each(table)` alone is not a declaration; its call is.
        if md == Some("each") && call.child_by_field_name("function").is_some_and(|n| n.kind() == "member_expression") {
            continue;
        }
        let (text, interp) = js_string(name, src);
        let param = interp || md == Some("each") || call.child_by_field_name("function").is_some_and(|n| n.kind() == "call_expression");
        let skip = matches!(md, Some("skip" | "todo")) || f.starts_with('x');
        if found.iter().any(|x| x.0 == call.id()) {
            continue;
        }
        found.push((call.id(), call, kind, text, param, skip));
    }
    let suites: Vec<(usize, String)> = found.iter().filter(|x| x.2 == RKind::Suite).map(|x| (x.0, x.3.clone())).collect();
    found
        .iter()
        .map(|(_, call, kind, name, param, skip)| {
            let mut parents = Vec::new();
            let mut p = call.parent();
            while let Some(n) = p {
                if let Some((_, s)) = suites.iter().find(|(id, _)| *id == n.id()) {
                    parents.push(s.clone());
                }
                p = n.parent();
            }
            parents.reverse();
            Runnable { line: call.start_position().row as u32, end_line: call.end_position().row as u32, kind: *kind, name: name.clone(), parents, param: *param, skip: *skip }
        })
        .collect()
}

/// Decorators of a `decorated_definition`, as source text.
fn py_decorators(def: Node, src: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut c = def.walk();
    for ch in def.children(&mut c) {
        if ch.kind() == "decorator" {
            out.push(node_text(ch, src).to_string());
        }
    }
    out
}

/// Walk a Python block: test functions, test classes, the main guard.
/// `in_class`: the block is a test class's body (its `test*` methods are
/// tests).
fn py_block(block: Node, src: &str, parents: &mut Vec<String>, in_class: bool, out: &mut Vec<Runnable>) {
    let mut c = block.walk();
    for ch in block.children(&mut c) {
        let (def, decos) = if ch.kind() == "decorated_definition" {
            match ch.child_by_field_name("definition") {
                Some(d) => (d, py_decorators(ch, src)),
                None => continue,
            }
        } else {
            (ch, Vec::new())
        };
        match def.kind() {
            "function_definition" => {
                let Some(n) = def.child_by_field_name("name") else { continue };
                let name = node_text(n, src);
                let top = parents.is_empty();
                if name.starts_with("test") && (top || in_class) {
                    let param = decos.iter().any(|d| d.contains("parametrize"));
                    let skip = decos.iter().any(|d| d.contains("skip"));
                    out.push(Runnable { line: def.start_position().row as u32, end_line: def.end_position().row as u32, kind: RKind::Test, name: name.to_string(), parents: parents.clone(), param, skip });
                }
            }
            "class_definition" => {
                let Some(n) = def.child_by_field_name("name") else { continue };
                let name = node_text(n, src).to_string();
                let supers = def.child_by_field_name("superclasses").map(|s| node_text(s, src)).unwrap_or("");
                let is_case = supers.contains("TestCase");
                let is_test = is_case || (name.starts_with("Test") && (parents.is_empty() || in_class));
                if !is_test {
                    continue;
                }
                let skip = decos.iter().any(|d| d.contains("skip"));
                out.push(Runnable { line: def.start_position().row as u32, end_line: def.end_position().row as u32, kind: RKind::Suite, name: name.clone(), parents: parents.clone(), param: false, skip });
                if let Some(body) = def.child_by_field_name("body") {
                    parents.push(name);
                    py_block(body, src, parents, true, out);
                    parents.pop();
                }
            }
            "if_statement" if parents.is_empty() => {
                let cond = def.child_by_field_name("condition").map(|c| node_text(c, src)).unwrap_or("");
                let squashed: String = cond.chars().filter(|c| !c.is_whitespace()).collect::<String>().replace('\'', "\"");
                if squashed == "__name__==\"__main__\"" || squashed == "\"__main__\"==__name__" {
                    out.push(Runnable { line: def.start_position().row as u32, end_line: def.end_position().row as u32, kind: RKind::Main, name: "__main__".into(), parents: Vec::new(), param: false, skip: false });
                }
            }
            _ => {}
        }
    }
}

/// Attributes right above an item (`#[test]`, `#[cfg(test)]`).
fn rust_attrs(item: Node, src: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut p = item.prev_sibling();
    while let Some(n) = p {
        match n.kind() {
            "attribute_item" => out.push(node_text(n, src).to_string()),
            "line_comment" | "block_comment" => {}
            _ => break,
        }
        p = n.prev_sibling();
    }
    out
}

pub(crate) fn rust_is_test_attr(a: &str) -> Option<RKind> {
    let inner = a.trim_start_matches("#[").trim_end_matches(']');
    let path = inner.split(['(', ' ']).next().unwrap_or("").trim();
    if path == "bench" {
        return Some(RKind::Bench);
    }
    (path == "test" || path.ends_with("::test") || path == "rstest" || path == "test_case" || path == "quickcheck" || path == "proptest").then_some(RKind::Test)
}

fn rust_items(block: Node, src: &str, parents: &mut Vec<String>, out: &mut Vec<Runnable>) {
    let mut c = block.walk();
    for item in block.children(&mut c) {
        match item.kind() {
            "function_item" => {
                let Some(n) = item.child_by_field_name("name") else { continue };
                let name = node_text(n, src);
                let attrs = rust_attrs(item, src);
                let kind = attrs.iter().find_map(|a| rust_is_test_attr(a));
                let start = item.start_position().row as u32;
                match kind {
                    Some(k) => {
                        let skip = attrs.iter().any(|a| a.starts_with("#[ignore"));
                        out.push(Runnable { line: start, end_line: item.end_position().row as u32, kind: k, name: name.to_string(), parents: parents.clone(), param: attrs.iter().any(|a| a.contains("case")), skip });
                    }
                    None if name == "main" && parents.is_empty() => {
                        out.push(Runnable { line: start, end_line: item.end_position().row as u32, kind: RKind::Main, name: "main".into(), parents: Vec::new(), param: false, skip: false });
                    }
                    None => {}
                }
            }
            "mod_item" => {
                let (Some(n), Some(body)) = (item.child_by_field_name("name"), item.child_by_field_name("body")) else { continue };
                let name = node_text(n, src).to_string();
                let before = out.len();
                parents.push(name.clone());
                rust_items(body, src, parents, out);
                parents.pop();
                if out[before..].iter().any(|r| r.is_test_like()) {
                    out.push(Runnable { line: item.start_position().row as u32, end_line: item.end_position().row as u32, kind: RKind::Suite, name, parents: parents.clone(), param: false, skip: false });
                }
            }
            _ => {}
        }
    }
}

fn detect_go(root: Node, src: &str) -> Vec<Runnable> {
    let Ok(q) = Query::new(&language(TLang::Go), GO_QUERY) else { return Vec::new() };
    let names = q.capture_names();
    let (c_name, c_params, c_def) = (
        names.iter().position(|c| *c == "name").map(|i| i as u32),
        names.iter().position(|c| *c == "params").map(|i| i as u32),
        names.iter().position(|c| *c == "def").map(|i| i as u32),
    );
    let is_main_pkg = {
        let mut c = root.walk();
        let found = root.children(&mut c).find(|n| n.kind() == "package_clause").map(|n| node_text(n, src).split_whitespace().nth(1) == Some("main"));
        found.unwrap_or(false)
    };
    let mut out = Vec::new();
    let mut cursor = QueryCursor::new();
    let mut it = cursor.matches(&q, root, src.as_bytes());
    while let Some(m) = it.next() {
        let (mut name, mut params, mut def) = (None, None, None);
        for c in m.captures {
            let i = Some(c.index);
            if i == c_name {
                name = Some(node_text(c.node, src));
            } else if i == c_params {
                params = Some(node_text(c.node, src));
            } else if i == c_def {
                def = Some(c.node);
            }
        }
        let (Some(name), Some(params), Some(def)) = (name, params, def) else { continue };
        let upper_after = |p: &str| name.strip_prefix(p).is_some_and(|r| r.is_empty() || !r.starts_with(|c: char| c.is_lowercase()));
        let kind = if upper_after("Test") && params.contains("testing.T") {
            RKind::Test
        } else if upper_after("Benchmark") && params.contains("testing.B") {
            RKind::Bench
        } else if upper_after("Fuzz") && params.contains("testing.F") {
            RKind::Test
        } else if upper_after("Example") && params.trim() == "()" {
            RKind::Test
        } else if name == "main" && is_main_pkg {
            RKind::Main
        } else {
            continue;
        };
        out.push(Runnable { line: def.start_position().row as u32, end_line: def.end_position().row as u32, kind, name: name.to_string(), parents: Vec::new(), param: false, skip: false });
    }
    out
}

/// Dart: `test('…', …)`, `testWidgets('…', …)`, `group('…', …)` and
/// `main()`. The Dart grammar splits a call into an identifier and a
/// selector, so this reads the source by brackets instead: each call's
/// extent is its matching `)`, which gives the groups around a test.
fn detect_dart(src: &str) -> Vec<Runnable> {
    let re = regex::Regex::new(r#"(?m)^[ \t]*(test|testWidgets|group|testGoldens|blocTest)\s*(?:<[^>]*>)?\(\s*(r?)(['"])((?:\\.|[^\\])*?)['"]"#).unwrap();
    let main_re = regex::Regex::new(r"(?m)^(?:Future<void>|void|Future|)\s*main\s*\(").unwrap();
    let line_of = |b: usize| src[..b].bytes().filter(|&c| c == b'\n').count() as u32;
    let mut out = Vec::new();
    // (end byte, name) of open groups.
    let mut groups: Vec<(usize, String)> = Vec::new();
    for m in re.captures_iter(src) {
        let whole = m.get(0).unwrap();
        let start = whole.start() + (whole.as_str().len() - whole.as_str().trim_start().len());
        groups.retain(|(end, _)| *end > start);
        let open = src[start..].find('(').map(|i| start + i).unwrap_or(start);
        let end = matching_paren(src, open).unwrap_or(src.len());
        let f = m.get(1).unwrap().as_str();
        let name = m.get(4).unwrap().as_str().replace("\\'", "'").replace("\\\"", "\"");
        let param = name.contains('$');
        let kind = if f == "group" { RKind::Suite } else { RKind::Test };
        out.push(Runnable { line: line_of(start), end_line: line_of(end.min(src.len())), kind, name: name.clone(), parents: groups.iter().map(|g| g.1.clone()).collect(), param, skip: false });
        if kind == RKind::Suite {
            groups.push((end, name));
        }
    }
    if let Some(m) = main_re.find(src) {
        let line = line_of(m.start() + (m.as_str().len() - m.as_str().trim_start().len()));
        let has_tests = !out.is_empty();
        let open = src[m.start()..].find('(').map(|i| m.start() + i).unwrap_or(m.start());
        let end = src[open..].find('{').and_then(|i| matching_brace(src, open + i)).unwrap_or(src.len());
        out.push(Runnable { line, end_line: line_of(end.min(src.len())), kind: if has_tests { RKind::Suite } else { RKind::Main }, name: "main".into(), parents: Vec::new(), param: false, skip: false });
    }
    out
}

/// Byte offset of the `)` closing the `(` at `open` (strings skipped).
fn matching_paren(src: &str, open: usize) -> Option<usize> {
    matching(src, open, b'(', b')')
}

fn matching_brace(src: &str, open: usize) -> Option<usize> {
    matching(src, open, b'{', b'}')
}

fn matching(src: &str, open: usize, a: u8, b: u8) -> Option<usize> {
    let s = src.as_bytes();
    let mut depth = 0i32;
    let mut i = open;
    let mut quote: Option<u8> = None;
    while i < s.len() {
        let c = s[i];
        if let Some(q) = quote {
            if c == b'\\' {
                i += 2;
                continue;
            }
            if c == q {
                quote = None;
            }
        } else if c == b'\'' || c == b'"' {
            quote = Some(c);
        } else if c == a {
            depth += 1;
        } else if c == b {
            depth -= 1;
            if depth == 0 {
                return Some(i);
            }
        } else if c == b'/' && s.get(i + 1) == Some(&b'/') {
            while i < s.len() && s[i] != b'\n' {
                i += 1;
            }
        }
        i += 1;
    }
    None
}

/// The innermost runnable whose extent holds `line` (a test before its
/// suite), for "Run Test at Cursor".
pub fn at_line(rs: &[Runnable], line: u32) -> Option<&Runnable> {
    rs.iter()
        .filter(|r| r.line <= line && line <= r.end_line && r.kind != RKind::Main)
        .min_by_key(|r| (r.end_line - r.line, matches!(r.kind, RKind::Suite) as u8))
        .or_else(|| rs.iter().find(|r| r.kind == RKind::Main && r.line <= line && line <= r.end_line))
}

// ------------------------------------------------------------ frameworks

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Framework {
    NodeTest,
    Vitest,
    Jest,
    Mocha,
    Bun,
    Pytest,
    Unittest,
    Cargo,
    GoTest,
    DartTest,
    FlutterTest,
}

impl Framework {
    pub fn label(self) -> &'static str {
        match self {
            Framework::NodeTest => "node:test",
            Framework::Vitest => "vitest",
            Framework::Jest => "jest",
            Framework::Mocha => "mocha",
            Framework::Bun => "bun test",
            Framework::Pytest => "pytest",
            Framework::Unittest => "unittest",
            Framework::Cargo => "cargo test",
            Framework::GoTest => "go test",
            Framework::DartTest => "dart test",
            Framework::FlutterTest => "flutter test",
        }
    }

    pub fn coverage_supported(self) -> bool {
        !matches!(self, Framework::Cargo | Framework::Mocha | Framework::DartTest)
    }
}

fn read(p: &Path) -> String {
    std::fs::read_to_string(p).unwrap_or_default()
}

/// The JS test runner for `file` (whose text is `text`).
pub fn js_framework(root: &Path, file: &Path, text: &str) -> Framework {
    let imports = |m: &str| text.contains(&format!("'{m}'")) || text.contains(&format!("\"{m}\""));
    if imports("node:test") {
        return Framework::NodeTest;
    }
    if imports("bun:test") {
        return Framework::Bun;
    }
    if imports("vitest") {
        return Framework::Vitest;
    }
    if imports("@jest/globals") {
        return Framework::Jest;
    }
    if let Some(dir) = crate::tasks::find_up(root, Some(file), "package.json") {
        let pkg = read(&dir.join("package.json"));
        let v: serde_json::Value = serde_json::from_str(&pkg).unwrap_or_default();
        let has = |name: &str| ["dependencies", "devDependencies", "peerDependencies"].iter().any(|k| v.get(k).and_then(|d| d.get(name)).is_some());
        let script = v.get("scripts").and_then(|s| s.get("test")).and_then(|s| s.as_str()).unwrap_or("");
        let cfg = |stem: &str| ["js", "ts", "mjs", "cjs", "mts", "cts", "json"].iter().any(|e| dir.join(format!("{stem}.{e}")).exists());
        if has("vitest") || script.contains("vitest") || cfg("vitest.config") {
            return Framework::Vitest;
        }
        if has("jest") || script.contains("jest") || cfg("jest.config") {
            return Framework::Jest;
        }
        if has("mocha") || script.contains("mocha") || dir.join(".mocharc.json").exists() || dir.join(".mocharc.yml").exists() || dir.join(".mocharc.js").exists() {
            return Framework::Mocha;
        }
        if script.contains("bun test") || dir.join("bunfig.toml").exists() || (crate::tasks::package_manager(&dir) == "bun" && !script.contains("node --test")) {
            return Framework::Bun;
        }
    }
    Framework::NodeTest
}

/// pytest is available for the project (its environment has it, or the
/// project is configured for it).
pub fn has_pytest(root: &Path, file: &Path, text: &str) -> bool {
    if crate::tools::venv_bin(root, Some(file), "pytest").is_some() {
        return true;
    }
    if text.contains("import pytest") || text.contains("from pytest") {
        return true;
    }
    if crate::tasks::find_up(root, Some(file), "pytest.ini").is_some() || crate::tasks::find_up(root, Some(file), "conftest.py").is_some() {
        return true;
    }
    crate::tasks::find_up(root, Some(file), "pyproject.toml").is_some_and(|d| read(&d.join("pyproject.toml")).contains("[tool.pytest"))
}

/// The framework `r` (in `file`) runs under; `None` for an entry point.
pub fn framework_for(root: &Path, file: &Path, text: &str, lang: TLang, r: Option<&Runnable>, all: &[Runnable]) -> Framework {
    match lang {
        TLang::Js | TLang::Ts | TLang::Tsx => js_framework(root, file, text),
        TLang::Python => {
            if has_pytest(root, file, text) {
                return Framework::Pytest;
            }
            // A TestCase method (or class) without pytest: unittest.
            let class = match r {
                Some(r) if r.kind == RKind::Suite => Some(r.name.as_str()),
                Some(r) => r.parents.first().map(|s| s.as_str()),
                None => None,
            };
            let is_case = |c: &str| text.lines().any(|l| l.trim_start().starts_with(&format!("class {c}(")) && l.contains("TestCase"));
            match class {
                Some(c) if is_case(c) => Framework::Unittest,
                None if all.iter().any(|x| x.kind == RKind::Suite && is_case(&x.name)) => Framework::Unittest,
                _ if text.contains("unittest.TestCase") || text.contains("(TestCase)") => Framework::Unittest,
                _ => Framework::Pytest,
            }
        }
        TLang::Rust => Framework::Cargo,
        TLang::Go => Framework::GoTest,
        TLang::Dart => {
            if crate::tasks::find_up(root, Some(file), "pubspec.yaml").is_some_and(|d| crate::tasks::is_flutter(&d)) {
                Framework::FlutterTest
            } else {
                Framework::DartTest
            }
        }
    }
}

// ------------------------------------------------------------ commands

/// How a run's results are read back (`test_report.rs`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Report {
    Junit(PathBuf),
    /// bun's JUnit (no failure messages in it) and its output (tee'd), for
    /// the messages.
    BunJunit(PathBuf, PathBuf),
    JestJson(PathBuf),
    /// `cargo test` output (tee'd).
    CargoText(PathBuf),
    /// `go test -v` output (tee'd).
    GoText(PathBuf),
    /// `python -m unittest -v` output (tee'd).
    UnittestText(PathBuf),
    /// `dart test --file-reporter json:…`.
    DartJson(PathBuf),
}

/// Coverage files a run writes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CovFile {
    Lcov(PathBuf),
    /// coverage.py's `coverage json`.
    CoveragePyJson(PathBuf),
    /// `go test -coverprofile`.
    GoProfile(PathBuf),
}

/// What one test selection runs.
#[derive(Clone, Debug)]
pub struct Command {
    pub line: String,
    pub cwd: PathBuf,
    pub report: Report,
    pub coverage: Option<CovFile>,
}

/// A selection to run: a file, all of it or some of its runnables.
#[derive(Clone, Debug)]
pub struct Selection {
    pub file: PathBuf,
    /// Empty: the whole file.
    pub items: Vec<Runnable>,
}

/// A selection whose file is this name (in some folder) means "every test
/// the runner finds from there": no file arguments, no filters.
pub const PROJECT_FILE: &str = "*";

fn is_project(s: &Selection) -> bool {
    s.file.file_name().is_some_and(|n| n == PROJECT_FILE)
}

/// JS regular expression (also Rust's / Go's) matching `s` literally.
pub fn regex_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 4);
    for c in s.chars() {
        if "\\^$.|?*+()[]{}/".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// A name with `%s` / `$name` / `${…}` placeholders as a pattern (each
/// placeholder matches anything).
fn param_pattern(name: &str) -> String {
    let re = regex::Regex::new(r"%[sdifjoOp#%]|\$\{[^}]*\}|\$[A-Za-z_][A-Za-z0-9_.]*").unwrap();
    let mut out = String::new();
    let mut last = 0;
    for m in re.find_iter(name) {
        out.push_str(&regex_escape(&name[last..m.start()]));
        out.push_str(".*");
        last = m.end();
    }
    out.push_str(&regex_escape(&name[last..]));
    out
}

/// The full name a JS runner matches `-t` against: suites and name joined
/// by spaces, as a pattern.
fn js_full_pattern(r: &Runnable) -> String {
    let mut parts: Vec<String> = r.parents.iter().map(|p| param_pattern(p)).collect();
    parts.push(if r.param { param_pattern(&r.name) } else { regex_escape(&r.name) });
    let body = parts.join(" ");
    match r.kind {
        // A suite: everything under it.
        RKind::Suite => format!("^{body}( |$)"),
        _ => format!("^{body}$"),
    }
}

fn rel(cwd: &Path, p: &Path) -> String {
    let s = p.strip_prefix(cwd).map(|r| r.to_string_lossy().to_string()).unwrap_or_else(|_| p.to_string_lossy().to_string());
    shell_quote(&s)
}

/// The project's JS tool `bin` run through its package manager.
fn js_bin(dir: &Path, bin: &str) -> String {
    if dir.join("node_modules/.bin").join(bin).exists() {
        return format!("./node_modules/.bin/{bin}");
    }
    match crate::tasks::package_manager(dir) {
        "pnpm" => format!("pnpm exec {bin}"),
        "yarn" => format!("yarn {bin}"),
        "bun" => format!("bunx {bin}"),
        _ => format!("npx {bin}"),
    }
}

/// Module path of a Rust file within its crate (`src/a/b.rs` → `a::b`),
/// and the cargo target flag it belongs to.
fn rust_target(crate_dir: &Path, file: &Path) -> (Vec<String>, String) {
    let rel = file.strip_prefix(crate_dir).unwrap_or(file);
    let parts: Vec<String> = rel.components().map(|c| c.as_os_str().to_string_lossy().to_string()).collect();
    match parts.first().map(String::as_str) {
        Some("tests") if parts.len() == 2 => (Vec::new(), format!("--test {}", parts[1].trim_end_matches(".rs"))),
        Some("benches") if parts.len() == 2 => (Vec::new(), format!("--bench {}", parts[1].trim_end_matches(".rs"))),
        Some("examples") if parts.len() == 2 => (Vec::new(), format!("--example {}", parts[1].trim_end_matches(".rs"))),
        Some("src") => {
            let inner = &parts[1..];
            if inner.len() >= 2 && inner[0] == "bin" {
                return (Vec::new(), format!("--bin {}", inner[1].trim_end_matches(".rs")));
            }
            if inner == ["main.rs"] {
                let name = crate::debug_ui::cargo_bin_name(crate_dir).unwrap_or_default();
                return (Vec::new(), if name.is_empty() { "--bins".into() } else { format!("--bin {name}") });
            }
            let mut m: Vec<String> = inner.iter().map(|s| s.trim_end_matches(".rs").to_string()).collect();
            if m.last().is_some_and(|l| l == "mod" || l == "lib") {
                m.pop();
            }
            let flag = if crate_dir.join("src/lib.rs").exists() { "--lib".to_string() } else { "--bins".to_string() };
            (m, flag)
        }
        _ => (Vec::new(), String::new()),
    }
}

/// `[package] name` of a Cargo.toml.
pub fn cargo_package(dir: &Path) -> Option<String> {
    let text = read(&dir.join("Cargo.toml"));
    let mut in_pkg = false;
    for l in text.lines() {
        let t = l.trim();
        if t.starts_with('[') {
            in_pkg = t == "[package]";
            continue;
        }
        if in_pkg {
            if let Some(v) = t.strip_prefix("name").map(str::trim_start).and_then(|r| r.strip_prefix('=')) {
                return Some(v.trim().trim_matches('"').to_string());
            }
        }
    }
    None
}

/// The test path cargo filters on (`tests::adds`).
pub fn rust_test_path(crate_dir: &Path, file: &Path, r: &Runnable) -> String {
    let (mut m, _) = rust_target(crate_dir, file);
    m.extend(r.parents.iter().cloned());
    m.push(r.name.clone());
    m.join("::")
}

/// The Python module of `file` as seen from `cwd` (`tests/test_a.py` →
/// `tests.test_a`).
fn py_module(cwd: &Path, file: &Path) -> String {
    let rel = file.strip_prefix(cwd).unwrap_or(file);
    let s = rel.with_extension("").to_string_lossy().replace('/', ".");
    s.trim_start_matches('.').to_string()
}

/// Where Python tests run from: the project folder (pyproject /
/// setup.cfg / pytest.ini), else the workspace.
pub fn py_cwd(root: &Path, file: &Path) -> PathBuf {
    ["pyproject.toml", "pytest.ini", "setup.cfg", "setup.py", "tox.ini"].iter().find_map(|m| crate::tasks::find_up(root, Some(file), m)).unwrap_or_else(|| root.to_path_buf())
}

/// The command that runs `sels` (all under framework `fw`), writing its
/// report into `dir` (`n`: this command's number in the run). `coverage`:
/// with coverage where the runner supports it.
pub fn command_for(root: &Path, fw: Framework, sels: &[Selection], dir: &Path, n: usize, coverage: bool) -> Result<Command, String> {
    let first = sels.first().ok_or("nothing to run")?;
    let file0 = &first.file;
    let q = |p: &Path| shell_quote(&p.to_string_lossy());
    match fw {
        Framework::NodeTest => {
            let cwd = crate::tasks::find_up(root, Some(file0), "package.json").unwrap_or_else(|| root.to_path_buf());
            let junit = dir.join(format!("junit-{n}.xml"));
            let mut line = String::from("node --test");
            let mut cov = None;
            if coverage {
                let lcov = dir.join(format!("lcov-{n}.info"));
                line.push_str(&format!(" --experimental-test-coverage --test-reporter=lcov --test-reporter-destination={}", q(&lcov)));
                cov = Some(CovFile::Lcov(lcov));
            }
            line.push_str(&format!(" --test-reporter=spec --test-reporter-destination=stdout --test-reporter=junit --test-reporter-destination={}", q(&junit)));
            for s in sels {
                for r in &s.items {
                    line.push_str(&format!(" --test-name-pattern={}", shell_quote(&js_full_pattern(r))));
                }
            }
            for s in sels.iter().filter(|s| !is_project(s)) {
                line.push(' ');
                line.push_str(&rel(&cwd, &s.file));
            }
            Ok(Command { line, cwd, report: Report::Junit(junit), coverage: cov })
        }
        Framework::Vitest | Framework::Jest | Framework::Mocha | Framework::Bun => {
            let cwd = crate::tasks::find_up(root, Some(file0), "package.json").unwrap_or_else(|| root.to_path_buf());
            let pats: Vec<String> = sels.iter().flat_map(|s| s.items.iter().map(js_full_pattern)).collect();
            let pat = match pats.len() {
                0 => None,
                1 => Some(pats[0].clone()),
                _ => Some(pats.iter().map(|p| format!("(?:{p})")).collect::<Vec<_>>().join("|")),
            };
            let files: Vec<String> = sels.iter().filter(|s| !is_project(s)).map(|s| rel(&cwd, &s.file)).collect();
            let files = files.join(" ");
            let mut cov = None;
            let (line, report) = match fw {
                Framework::Vitest => {
                    let junit = dir.join(format!("junit-{n}.xml"));
                    let mut l = format!("{} run {files}", js_bin(&cwd, "vitest")).trim_end().to_string();
                    if let Some(p) = &pat {
                        l.push_str(&format!(" -t {}", shell_quote(p)));
                    }
                    l.push_str(&format!(" --reporter=default --reporter=junit --outputFile.junit={}", q(&junit)));
                    if coverage {
                        let cdir = dir.join(format!("coverage-{n}"));
                        l.push_str(&format!(" --coverage.enabled=true --coverage.reporter=lcov --coverage.reportsDirectory={}", q(&cdir)));
                        cov = Some(CovFile::Lcov(cdir.join("lcov.info")));
                    }
                    (l, Report::Junit(junit))
                }
                Framework::Jest => {
                    let json = dir.join(format!("jest-{n}.json"));
                    let mut l = format!("{} {files}", js_bin(&cwd, "jest")).trim_end().to_string();
                    if let Some(p) = &pat {
                        l.push_str(&format!(" -t {}", shell_quote(p)));
                    }
                    l.push_str(&format!(" --json --testLocationInResults --outputFile={}", q(&json)));
                    if coverage {
                        let cdir = dir.join(format!("coverage-{n}"));
                        l.push_str(&format!(" --coverage --coverageReporters=lcov --coverageDirectory={}", q(&cdir)));
                        cov = Some(CovFile::Lcov(cdir.join("lcov.info")));
                    }
                    (l, Report::JestJson(json))
                }
                Framework::Mocha => {
                    let junit = dir.join(format!("junit-{n}.xml"));
                    let mut l = format!("{} {files}", js_bin(&cwd, "mocha")).trim_end().to_string();
                    if let Some(p) = &pat {
                        l.push_str(&format!(" -g {}", shell_quote(p)));
                    }
                    l.push_str(&format!(" --reporter xunit --reporter-option output={}", q(&junit)));
                    (l, Report::Junit(junit))
                }
                _ => {
                    let junit = dir.join(format!("junit-{n}.xml"));
                    let out = dir.join(format!("bun-{n}.txt"));
                    let mut l = format!("bun test {files}").trim_end().to_string();
                    if let Some(p) = &pat {
                        l.push_str(&format!(" -t {}", shell_quote(p)));
                    }
                    l.push_str(&format!(" --reporter=junit --reporter-outfile={}", q(&junit)));
                    if coverage {
                        let cdir = dir.join(format!("coverage-{n}"));
                        l.push_str(&format!(" --coverage --coverage-reporter=lcov --coverage-dir={}", q(&cdir)));
                        cov = Some(CovFile::Lcov(cdir.join("lcov.info")));
                    }
                    l.push_str(&format!(" 2>&1 | tee {}", q(&out)));
                    (l, Report::BunJunit(junit, out))
                }
            };
            Ok(Command { line, cwd, report, coverage: cov })
        }
        Framework::Pytest => {
            let cwd = py_cwd(root, file0);
            let py = shell_quote(&crate::tools::project_python(root, Some(file0)).to_string_lossy());
            let junit = dir.join(format!("junit-{n}.xml"));
            let mut ids: Vec<String> = Vec::new();
            for s in sels.iter().filter(|s| !is_project(s)) {
                let f = s.file.strip_prefix(&cwd).unwrap_or(&s.file).to_string_lossy().to_string();
                if s.items.is_empty() {
                    ids.push(shell_quote(&f));
                }
                for r in &s.items {
                    let mut id = f.clone();
                    for p in &r.parents {
                        id.push_str("::");
                        id.push_str(p);
                    }
                    if r.kind != RKind::Main {
                        id.push_str("::");
                        id.push_str(&r.name);
                    }
                    ids.push(shell_quote(&id));
                }
            }
            let args = format!("{}--junitxml={} -o junit_family=xunit1", ids.iter().map(|i| format!("{i} ")).collect::<String>(), q(&junit));
            let (line, cov) = if coverage {
                let data = dir.join(format!("coverage-{n}.data"));
                let json = dir.join(format!("coverage-{n}.json"));
                (
                    format!("{py} -m coverage run --data-file={} -m pytest {args}; {py} -m coverage json -q --data-file={} -o {}", q(&data), q(&data), q(&json)),
                    Some(CovFile::CoveragePyJson(json)),
                )
            } else {
                (format!("{py} -m pytest {args}"), None)
            };
            Ok(Command { line, cwd, report: Report::Junit(junit), coverage: cov })
        }
        Framework::Unittest => {
            let cwd = py_cwd(root, file0);
            let py = shell_quote(&crate::tools::project_python(root, Some(file0)).to_string_lossy());
            let out = dir.join(format!("unittest-{n}.txt"));
            let mut ids: Vec<String> = Vec::new();
            for s in sels.iter().filter(|s| !is_project(s)) {
                let m = py_module(&cwd, &s.file);
                if s.items.is_empty() {
                    ids.push(m.clone());
                }
                for r in &s.items {
                    let mut id = m.clone();
                    for p in &r.parents {
                        id.push('.');
                        id.push_str(p);
                    }
                    if r.kind != RKind::Main {
                        id.push('.');
                        id.push_str(&r.name);
                    }
                    ids.push(id);
                }
            }
            let mut ids: Vec<String> = ids.iter().map(|i| shell_quote(i)).collect();
            if ids.is_empty() {
                ids.push("discover".into());
            }
            let (line, cov) = if coverage {
                let data = dir.join(format!("coverage-{n}.data"));
                let json = dir.join(format!("coverage-{n}.json"));
                (
                    format!("{py} -m coverage run --data-file={} -m unittest {} -v 2>&1 | tee {}; {py} -m coverage json -q --data-file={} -o {}", q(&data), ids.join(" "), q(&out), q(&data), q(&json)),
                    Some(CovFile::CoveragePyJson(json)),
                )
            } else {
                (format!("{py} -m unittest {} -v 2>&1 | tee {}", ids.join(" "), q(&out)), None)
            };
            Ok(Command { line, cwd, report: Report::UnittestText(out), coverage: cov })
        }
        Framework::Cargo => {
            let crate_dir = crate::tasks::find_up(root, Some(file0), "Cargo.toml").ok_or("no Cargo.toml above this file")?;
            let pkg = cargo_package(&crate_dir);
            let cwd = crate_dir.clone();
            let out = dir.join(format!("cargo-{n}.txt"));
            let project = sels.iter().any(is_project);
            let (_, target) = if project { (Vec::new(), String::new()) } else { rust_target(&crate_dir, file0) };
            let mut line = String::from("cargo test");
            if let Some(p) = &pkg {
                line.push_str(&format!(" -p {}", shell_quote(p)));
            }
            if !target.is_empty() {
                line.push(' ');
                line.push_str(&target);
            }
            let items: Vec<&Runnable> = sels.iter().flat_map(|s| s.items.iter()).collect();
            let exact = items.iter().all(|r| r.kind != RKind::Suite) && !items.is_empty();
            let mut filters: Vec<String> = Vec::new();
            for s in sels.iter().filter(|s| !is_project(s)) {
                if s.items.is_empty() {
                    let (m, _) = rust_target(&crate_dir, &s.file);
                    if !m.is_empty() {
                        filters.push(format!("{}::", m.join("::")));
                    }
                }
                for r in &s.items {
                    filters.push(rust_test_path(&crate_dir, &s.file, r));
                }
            }
            if !filters.is_empty() || exact {
                line.push_str(" --");
                for f in &filters {
                    line.push(' ');
                    line.push_str(&shell_quote(f));
                }
                if exact {
                    line.push_str(" --exact");
                }
            }
            line.push_str(&format!(" 2>&1 | tee {}", q(&out)));
            Ok(Command { line, cwd, report: Report::CargoText(out), coverage: None })
        }
        Framework::GoTest => {
            let module = crate::tasks::find_up(root, Some(file0), "go.mod").ok_or("no go.mod above this file")?;
            let pkg_dir = file0.parent().unwrap_or(&module).to_path_buf();
            let rel_pkg = pkg_dir.strip_prefix(&module).map(|r| r.to_string_lossy().to_string()).unwrap_or_default();
            let pkg = if sels.iter().any(is_project) { "./...".to_string() } else if rel_pkg.is_empty() { "./".to_string() } else { format!("./{rel_pkg}") };
            let out = dir.join(format!("go-{n}.txt"));
            let tests: Vec<&Runnable> = sels.iter().flat_map(|s| s.items.iter()).filter(|r| r.kind != RKind::Bench).collect();
            let benches: Vec<&Runnable> = sels.iter().flat_map(|s| s.items.iter()).filter(|r| r.kind == RKind::Bench).collect();
            let mut line = String::from("go test -v");
            if !tests.is_empty() {
                let alt = tests.iter().map(|r| regex_escape(&r.name)).collect::<Vec<_>>().join("|");
                line.push_str(&format!(" -run {}", shell_quote(&format!("^({alt})$"))));
            } else if !benches.is_empty() {
                line.push_str(" -run '^$'");
            }
            if !benches.is_empty() {
                let alt = benches.iter().map(|r| regex_escape(&r.name)).collect::<Vec<_>>().join("|");
                line.push_str(&format!(" -bench {}", shell_quote(&format!("^({alt})$"))));
            }
            let mut cov = None;
            if coverage {
                let prof = dir.join(format!("cover-{n}.out"));
                line.push_str(&format!(" -coverprofile={}", q(&prof)));
                cov = Some(CovFile::GoProfile(prof));
            }
            line.push_str(&format!(" {} 2>&1 | tee {}", shell_quote(&pkg), q(&out)));
            Ok(Command { line, cwd: module, report: Report::GoText(out), coverage: cov })
        }
        Framework::DartTest | Framework::FlutterTest => {
            let cwd = crate::tasks::find_up(root, Some(file0), "pubspec.yaml").unwrap_or_else(|| root.to_path_buf());
            let tool = if fw == Framework::FlutterTest { "flutter" } else { "dart" };
            let json = dir.join(format!("dart-{n}.json"));
            let mut line = format!("{tool} test");
            for s in sels.iter().filter(|s| !is_project(s)) {
                line.push(' ');
                line.push_str(&rel(&cwd, &s.file));
            }
            for s in sels {
                for r in s.items.iter().filter(|r| r.name != "main") {
                    let mut full = r.parents.clone();
                    full.push(r.name.clone());
                    let full = full.join(" ");
                    if r.param {
                        line.push_str(&format!(" --name {}", shell_quote(&format!("^{}", param_pattern(&full)))));
                    } else {
                        line.push_str(&format!(" --plain-name {}", shell_quote(&full)));
                    }
                }
            }
            line.push_str(&format!(" --file-reporter json:{}", q(&json)));
            let mut cov = None;
            if coverage && fw == Framework::FlutterTest {
                let lcov = dir.join(format!("lcov-{n}.info"));
                line.push_str(&format!(" --coverage --coverage-path={}", q(&lcov)));
                cov = Some(CovFile::Lcov(lcov));
            }
            Ok(Command { line, cwd, report: Report::DartJson(json), coverage: cov })
        }
    }
}

/// A debug configuration (launch.json shape) for one test, for the
/// Python and Node adapters; Go is shaped too (only ever dry-run here);
/// `None`: the framework has no debug route.
pub fn debug_config(root: &Path, fw: Framework, file: &Path, r: Option<&Runnable>) -> Option<serde_json::Value> {
    use serde_json::json;
    let name = r.map(|r| r.name.clone()).unwrap_or_else(|| file.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default());
    match fw {
        Framework::Pytest | Framework::Unittest => {
            let cwd = py_cwd(root, file);
            let sel = Selection { file: file.to_path_buf(), items: r.into_iter().cloned().collect() };
            let args: Vec<String> = if fw == Framework::Pytest {
                let f = file.strip_prefix(&cwd).unwrap_or(file).to_string_lossy().to_string();
                let mut id = f;
                if let Some(r) = r {
                    for p in &r.parents {
                        id = format!("{id}::{p}");
                    }
                    id = format!("{id}::{}", r.name);
                }
                vec![id, "-q".into(), "-p".into(), "no:cacheprovider".into()]
            } else {
                let m = py_module(&cwd, &sel.file);
                let mut id = m;
                if let Some(r) = r {
                    for p in &r.parents {
                        id = format!("{id}.{p}");
                    }
                    id = format!("{id}.{}", r.name);
                }
                vec!["-v".into(), id]
            };
            Some(json!({
                "name": format!("Debug test: {name}"),
                "type": "python",
                "request": "launch",
                "module": if fw == Framework::Pytest { "pytest" } else { "unittest" },
                "args": args,
                "cwd": cwd.to_string_lossy(),
                "justMyCode": true,
                "console": "integratedTerminal",
            }))
        }
        Framework::NodeTest => {
            let cwd = crate::tasks::find_up(root, Some(file), "package.json").unwrap_or_else(|| root.to_path_buf());
            // Run in-process (no `--test`: it forks a child per file).
            let mut rt: Vec<String> = Vec::new();
            if let Some(r) = r {
                rt.push(format!("--test-name-pattern={}", js_full_pattern(r)));
            }
            Some(json!({
                "name": format!("Debug test: {name}"),
                "type": "node",
                "request": "launch",
                "program": file.to_string_lossy(),
                "runtimeArgs": rt,
                "cwd": cwd.to_string_lossy(),
            }))
        }
        Framework::Vitest | Framework::Jest => {
            let cwd = crate::tasks::find_up(root, Some(file), "package.json").unwrap_or_else(|| root.to_path_buf());
            let (prog, mut args) = if fw == Framework::Vitest {
                (cwd.join("node_modules/vitest/vitest.mjs"), vec!["run".to_string(), file.to_string_lossy().to_string(), "--no-file-parallelism".into()])
            } else {
                (cwd.join("node_modules/jest/bin/jest.js"), vec![file.to_string_lossy().to_string(), "--runInBand".into()])
            };
            if let Some(r) = r {
                args.push("-t".into());
                args.push(js_full_pattern(r));
            }
            Some(json!({
                "name": format!("Debug test: {name}"),
                "type": "node",
                "request": "launch",
                "program": prog.to_string_lossy(),
                "args": args,
                "cwd": cwd.to_string_lossy(),
            }))
        }
        Framework::GoTest => {
            let pkg_dir = file.parent()?;
            let mut args: Vec<String> = Vec::new();
            if let Some(r) = r {
                args.push("-test.run".into());
                args.push(format!("^{}$", regex_escape(&r.name)));
            }
            Some(json!({
                "name": format!("Debug test: {name}"),
                "type": "go",
                "request": "launch",
                "mode": "test",
                "program": pkg_dir.to_string_lossy(),
                "args": args,
            }))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(rs: &[Runnable]) -> Vec<String> {
        rs.iter().map(|r| format!("{}:{:?}:{}", r.line + 1, r.kind, r.id())).collect()
    }

    #[test]
    fn js_tests_suites_each_and_skip() {
        let src = r#"import { describe, it, test } from 'vitest';
describe('math', () => {
  it('adds', () => {});
  it.skip('later', () => {});
  describe("nested", () => {
    test(`deep ${x}`, () => {});
  });
  test.each([[1, 2]])('sum %i', (a) => {});
});
test('top', async () => {});
foo('not a test', () => {});
"#;
        let rs = detect(TLang::Ts, src);
        assert_eq!(names(&rs), vec!["2:Suite:math", "3:Test:math › adds", "4:Test:math › later", "5:Suite:math › nested", "6:Test:math › nested › deep ${x}", "8:Test:math › sum %i", "10:Test:top"]);
        assert!(rs[2].skip && rs[4].param && rs[5].param && !rs[1].param);
        let tsx = detect(TLang::Tsx, "it('renders', () => { render(<App />); });\n");
        assert_eq!(names(&tsx), vec!["1:Test:renders"]);
    }

    #[test]
    fn python_pytest_unittest_and_main() {
        let src = "import pytest, unittest\n\ndef test_a():\n    assert 1\n\n@pytest.mark.parametrize('x', [1, 2])\ndef test_p(x):\n    pass\n\ndef helper():\n    pass\n\nclass TestGroup:\n    def test_m(self):\n        pass\n    def other(self):\n        pass\n\nclass Case(unittest.TestCase):\n    def test_u(self):\n        pass\n\nif __name__ == '__main__':\n    unittest.main()\n";
        let rs = detect(TLang::Python, src);
        assert_eq!(names(&rs), vec!["3:Test:test_a", "7:Test:test_p", "13:Suite:TestGroup", "14:Test:TestGroup › test_m", "19:Suite:Case", "20:Test:Case › test_u", "23:Main:__main__"]);
        assert!(rs[1].param);
    }

    #[test]
    fn rust_tests_mods_and_main() {
        let src = "fn main() {}\n\n#[cfg(test)]\nmod tests {\n    use super::*;\n    #[test]\n    fn adds() {}\n    #[tokio::test]\n    async fn waits() {}\n    #[test]\n    #[ignore]\n    fn slow() {}\n    fn helper() {}\n}\n";
        let rs = detect(TLang::Rust, src);
        assert_eq!(names(&rs), vec!["1:Main:main", "4:Suite:tests", "7:Test:tests › adds", "9:Test:tests › waits", "12:Test:tests › slow"]);
        assert!(rs[4].skip);
    }

    #[test]
    fn go_tests_benches_and_main() {
        let src = "package main\n\nimport \"testing\"\n\nfunc TestAdd(t *testing.T) {}\nfunc Testhelper(t *testing.T) {}\nfunc BenchmarkAdd(b *testing.B) {}\nfunc ExampleAdd() {}\nfunc main() {}\n";
        let rs = detect(TLang::Go, src);
        assert_eq!(names(&rs), vec!["5:Test:TestAdd", "7:Bench:BenchmarkAdd", "8:Test:ExampleAdd", "9:Main:main"]);
    }

    #[test]
    fn dart_groups_and_tests() {
        let src = "import 'package:test/test.dart';\n\nvoid main() {\n  group('calc', () {\n    test('adds', () {\n      expect(1 + 1, 2);\n    });\n    testWidgets('shows (it)', (t) async {});\n  });\n  test(\"top\", () {});\n}\n";
        let rs = detect(TLang::Dart, src);
        assert_eq!(names(&rs), vec!["3:Suite:main", "4:Suite:calc", "5:Test:calc › adds", "8:Test:calc › shows (it)", "10:Test:top"]);
        assert_eq!(at_line(&rs, 5).map(|r| r.name.as_str()), Some("adds"));
        assert_eq!(at_line(&rs, 8).map(|r| r.name.as_str()), Some("calc"));
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("ide2-runnables-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn r(name: &str, parents: &[&str], kind: RKind) -> Runnable {
        Runnable { line: 0, end_line: 1, kind, name: name.into(), parents: parents.iter().map(|s| s.to_string()).collect(), param: false, skip: false }
    }

    #[test]
    fn commands_per_framework() {
        let d = tmp("cmd");
        let run = d.join("run");
        std::fs::write(d.join("package.json"), r#"{"devDependencies":{"vitest":"1"}}"#).unwrap();
        std::fs::write(d.join("pnpm-lock.yaml"), "").unwrap();
        let f = d.join("src/a.test.ts");
        let one = |fw, items: Vec<Runnable>| command_for(&d, fw, &[Selection { file: f.clone(), items }], &run, 0, false).unwrap().line;
        let vt = one(js_framework(&d, &f, ""), vec![r("adds 1+1", &["math"], RKind::Test)]);
        assert!(vt.starts_with("pnpm exec vitest run src/a.test.ts -t '^math adds 1\\+1$' --reporter=default --reporter=junit"), "{vt}");
        let nt = one(Framework::NodeTest, vec![r("adds", &["math"], RKind::Test)]);
        assert!(nt.starts_with("node --test --test-reporter=spec") && nt.contains("--test-name-pattern='^math adds$' src/a.test.ts"), "{nt}");
        let suite = one(Framework::Jest, vec![r("math", &[], RKind::Suite)]);
        assert!(suite.contains("-t '^math( |$)'"), "{suite}");
        // pytest node ids, unittest dotted ids, from the project folder.
        std::fs::write(d.join("pyproject.toml"), "").unwrap();
        let pf = d.join("tests/test_m.py");
        let py = command_for(&d, Framework::Pytest, &[Selection { file: pf.clone(), items: vec![r("test_b", &["TestK"], RKind::Test)] }], &run, 1, false).unwrap();
        assert!(py.line.contains("-m pytest tests/test_m.py::TestK::test_b --junitxml="), "{}", py.line);
        let ut = command_for(&d, Framework::Unittest, &[Selection { file: pf.clone(), items: vec![r("test_b", &["TestK"], RKind::Test)] }], &run, 2, false).unwrap();
        assert!(ut.line.contains("-m unittest tests.test_m.TestK.test_b -v 2>&1 | tee "), "{}", ut.line);
        // A project-wide run: no file arguments.
        let all = command_for(&d, Framework::NodeTest, &[Selection { file: d.join(PROJECT_FILE), items: vec![] }], &run, 7, false).unwrap();
        assert!(all.line.ends_with(".xml"), "{}", all.line);
        // cargo: package, target, module path, --exact.
        std::fs::write(d.join("Cargo.toml"), "[package]\nname = \"calc\"\n").unwrap();
        std::fs::create_dir_all(d.join("src")).unwrap();
        std::fs::write(d.join("src/lib.rs"), "").unwrap();
        let rf = d.join("src/ops/add.rs");
        let c = command_for(&d, Framework::Cargo, &[Selection { file: rf.clone(), items: vec![r("adds", &["tests"], RKind::Test)] }], &run, 3, false).unwrap();
        assert!(c.line.starts_with("cargo test -p calc --lib -- ops::add::tests::adds --exact 2>&1 | tee "), "{}", c.line);
        let it = command_for(&d, Framework::Cargo, &[Selection { file: d.join("tests/api.rs"), items: vec![r("works", &[], RKind::Test)] }], &run, 4, false).unwrap();
        assert!(it.line.starts_with("cargo test -p calc --test api -- works --exact"), "{}", it.line);
        // go: package and anchored -run.
        std::fs::write(d.join("go.mod"), "module x\n").unwrap();
        let g = command_for(&d, Framework::GoTest, &[Selection { file: d.join("pkg/m_test.go"), items: vec![r("TestAdd", &[], RKind::Test)] }], &run, 5, true).unwrap();
        assert!(g.line.starts_with("go test -v -run '^(TestAdd)$' -coverprofile=") && g.line.contains(" ./pkg 2>&1 | tee "), "{}", g.line);
        let gall = command_for(&d, Framework::GoTest, &[Selection { file: d.join(PROJECT_FILE), items: vec![] }], &run, 8, false).unwrap();
        assert!(gall.line.starts_with("go test -v ./... 2>&1"), "{}", gall.line);
        // dart: plain name with groups.
        let dt = command_for(&d, Framework::DartTest, &[Selection { file: d.join("test/c_test.dart"), items: vec![r("adds", &["calc"], RKind::Test)] }], &run, 6, false).unwrap();
        assert!(dt.line.starts_with("dart test test/c_test.dart --plain-name 'calc adds' --file-reporter json:"), "{}", dt.line);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn framework_detection() {
        let d = tmp("fw");
        let f = d.join("a.test.js");
        assert_eq!(js_framework(&d, &f, "const t = require('node:test')"), Framework::NodeTest);
        assert_eq!(js_framework(&d, &f, "it('x')"), Framework::NodeTest);
        std::fs::write(d.join("package.json"), r#"{"scripts":{"test":"jest"}}"#).unwrap();
        assert_eq!(js_framework(&d, &f, "it('x')"), Framework::Jest);
        assert_eq!(js_framework(&d, &f, "import {test} from 'bun:test'"), Framework::Bun);
        std::fs::write(d.join("package.json"), r#"{"devDependencies":{"mocha":"10"}}"#).unwrap();
        assert_eq!(js_framework(&d, &f, ""), Framework::Mocha);
        let _ = std::fs::remove_dir_all(&d);
        assert_eq!(param_pattern("adds %i + %i"), "adds .* \\+ .*");
        assert!(is_test_file_name(Path::new("/p/src/a.spec.tsx")) && is_test_file_name(Path::new("/p/test_x.py")) && !is_test_file_name(Path::new("/p/src/a.ts")));
    }
}
