//! A document's symbols: one model fed by tree-sitter (every built-in
//! grammar, no server needed) or by a language server's `documentSymbol`,
//! and the merge of the two.
//!
//! The tree-sitter outline is computed on a worker thread (`Worker`), which
//! keeps each document's last tree and re-parses incrementally; the walk
//! that collects symbols also collects the fold ranges (`Outline::folds`).
//! Nothing here runs per frame: callers look symbols up by line with binary
//! searches over the flat, pre-ordered list.

use std::collections::HashMap;
use std::sync::mpsc;

use ide_buffer::rope as rp;
use ide_buffer::ropey::Rope;
use serde_json::Value;
use tree_sitter::{Node, Parser, Point, Tree};

use crate::syntax::Lang;

/// LSP `SymbolKind` numbers used here.
pub mod kind {
    pub const FILE: u32 = 1;
    pub const MODULE: u32 = 2;
    pub const NAMESPACE: u32 = 3;
    pub const CLASS: u32 = 5;
    pub const METHOD: u32 = 6;
    pub const PROPERTY: u32 = 7;
    pub const FIELD: u32 = 8;
    pub const CONSTRUCTOR: u32 = 9;
    pub const ENUM: u32 = 10;
    pub const INTERFACE: u32 = 11;
    pub const FUNCTION: u32 = 12;
    pub const VARIABLE: u32 = 13;
    pub const CONSTANT: u32 = 14;
    pub const STRING: u32 = 15;
    pub const NUMBER: u32 = 16;
    pub const BOOLEAN: u32 = 17;
    pub const ARRAY: u32 = 18;
    pub const OBJECT: u32 = 19;
    pub const KEY: u32 = 20;
    pub const NULL: u32 = 21;
    pub const ENUM_MEMBER: u32 = 22;
    pub const STRUCT: u32 = 23;
    pub const TYPE_PARAMETER: u32 = 26;
}

/// Most symbols one document gets (a huge JSON file).
const MAX_SYMBOLS: usize = 20_000;

/// One symbol. Lines and columns are 0-based; columns count chars.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Symbol {
    pub name: String,
    /// One line: the signature after the name, a type, a value.
    pub detail: String,
    /// LSP `SymbolKind` (see `kind`).
    pub kind: u32,
    /// The whole definition, `(line, col)` to `(line, col)`.
    pub start: (u32, u32),
    pub end: (u32, u32),
    /// Where its name is.
    pub sel: (u32, u32),
    pub depth: u16,
    pub parent: Option<u32>,
    /// One past the index of its last descendant (the list is pre-order).
    pub next: u32,
    /// A test (`#[test]`, `test_…`, `it("…")`, `func TestX`).
    pub test: bool,
}

impl Symbol {
    pub fn contains_line(&self, line: u32) -> bool {
        self.start.0 <= line && line <= self.end.0
    }

    pub fn is_callable(&self) -> bool {
        matches!(self.kind, kind::FUNCTION | kind::METHOD | kind::CONSTRUCTOR)
    }
}

/// Where an outline came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    TreeSitter,
    /// The server's answer for this very version.
    Server,
    /// Tree-sitter's ranges with the server's names and kinds (its answer
    /// is for an older version).
    Merged,
}

impl Source {
    pub fn label(self) -> &'static str {
        match self {
            Source::TreeSitter => "tree-sitter",
            Source::Server => "server",
            Source::Merged => "merged",
        }
    }
}

/// The symbols of one document version.
#[derive(Debug, Clone)]
pub struct Outline {
    pub uri: String,
    /// Buffer version the symbols (and folds) are for.
    pub version: u64,
    pub source: Source,
    /// Pre-order: a symbol's descendants follow it, up to `next`.
    pub symbols: Vec<Symbol>,
    /// Fold ranges `(header line, last hidden line)`, sorted by header,
    /// one per header (tree-sitter; the server's own when it has them).
    pub folds: Vec<(u32, u32)>,
    /// How long the worker took (parse and walk), µs.
    pub took_us: u64,
}

impl Outline {
    pub fn empty(uri: &str, version: u64) -> Self {
        Outline { uri: uri.to_string(), version, source: Source::TreeSitter, symbols: Vec::new(), folds: Vec::new(), took_us: 0 }
    }

    /// Indices of the top-level symbols.
    pub fn roots(&self) -> Vec<usize> {
        self.children_of(None)
    }

    /// Indices of the direct children of `parent` (`None`: the top level).
    pub fn children_of(&self, parent: Option<usize>) -> Vec<usize> {
        let (mut i, end) = match parent {
            Some(p) => (p + 1, self.symbols.get(p).map_or(p + 1, |s| s.next as usize)),
            None => (0, self.symbols.len()),
        };
        let mut out = Vec::new();
        while i < end {
            out.push(i);
            i = (self.symbols[i].next as usize).max(i + 1);
        }
        out
    }

    /// The symbols containing `line`, outermost first: the last symbol
    /// starting at or before the line, then up through its parents
    /// (siblings never overlap, so the innermost one is among those).
    pub fn path_at(&self, line: u32) -> Vec<usize> {
        let i = self.symbols.partition_point(|s| s.start.0 <= line);
        if i == 0 {
            return Vec::new();
        }
        let mut found = None;
        let mut j = Some(i - 1);
        while let Some(x) = j {
            if self.symbols[x].contains_line(line) {
                found = Some(x);
                break;
            }
            j = self.symbols[x].parent.map(|p| p as usize);
        }
        if found.is_none() {
            // One-liners ending on the line another one starts on.
            found = (i.saturating_sub(64)..i).rev().find(|&x| self.symbols[x].contains_line(line));
        }
        let mut out = Vec::new();
        let mut at = found;
        while let Some(x) = at {
            out.push(x);
            at = self.symbols[x].parent.map(|p| p as usize);
        }
        out.reverse();
        out
    }

    /// The innermost symbol containing `line`.
    pub fn innermost_at(&self, line: u32) -> Option<usize> {
        self.path_at(line).last().copied()
    }

    /// The first symbol starting after `line` (next) or the last starting
    /// before it (previous), at any depth.
    pub fn neighbour(&self, line: u32, forward: bool) -> Option<usize> {
        // Start lines are non-decreasing in pre-order.
        if forward {
            let i = self.symbols.partition_point(|s| s.sel.0 <= line);
            (i < self.symbols.len()).then_some(i)
        } else {
            let i = self.symbols.partition_point(|s| s.sel.0 < line);
            i.checked_sub(1)
        }
    }

    /// Names from the top level down to `i`.
    pub fn name_path(&self, i: usize) -> Vec<&str> {
        let mut out = Vec::new();
        let mut at = Some(i);
        while let Some(j) = at {
            let Some(s) = self.symbols.get(j) else { break };
            out.push(s.name.as_str());
            at = s.parent.map(|p| p as usize);
        }
        out.reverse();
        out
    }

    /// Siblings of `i` (itself included), in order.
    pub fn siblings(&self, i: usize) -> Vec<usize> {
        let parent = self.symbols.get(i).and_then(|s| s.parent).map(|p| p as usize);
        self.children_of(parent)
    }

    /// Compact one-line view for `dump`: `fn main@1 {…}`, at most `max`
    /// symbols.
    pub fn describe(&self, max: usize) -> String {
        let mut out = String::new();
        let mut depth_stack: Vec<u32> = Vec::new();
        for (i, s) in self.symbols.iter().enumerate().take(max) {
            while let Some(&end) = depth_stack.last() {
                if i as u32 >= end {
                    depth_stack.pop();
                    out.push('}');
                } else {
                    break;
                }
            }
            if !out.is_empty() && !out.ends_with('{') {
                out.push_str(", ");
            }
            out.push_str(&format!("{} {}@{}{}", kind_abbrev(s.kind), s.name, s.sel.0 + 1, if s.test { "!" } else { "" }));
            if s.next as usize > i + 1 {
                out.push('{');
                depth_stack.push(s.next);
            }
        }
        for _ in depth_stack {
            out.push('}');
        }
        if self.symbols.len() > max {
            out.push_str(&format!(" …+{}", self.symbols.len() - max));
        }
        out
    }
}

/// Short kind tag for `dump` and `@` filters.
pub fn kind_abbrev(k: u32) -> &'static str {
    match k {
        kind::FILE => "file",
        kind::MODULE | 4 => "mod",
        kind::NAMESPACE => "ns",
        kind::CLASS => "class",
        kind::METHOD => "method",
        kind::PROPERTY => "prop",
        kind::FIELD => "field",
        kind::CONSTRUCTOR => "ctor",
        kind::ENUM => "enum",
        kind::INTERFACE => "interface",
        kind::FUNCTION => "fn",
        kind::VARIABLE => "var",
        kind::CONSTANT => "const",
        kind::STRING => "heading",
        kind::NUMBER | kind::BOOLEAN | kind::NULL => "value",
        kind::ARRAY => "array",
        kind::OBJECT => "object",
        kind::KEY => "key",
        kind::ENUM_MEMBER => "member",
        kind::STRUCT => "struct",
        24 => "event",
        25 => "operator",
        kind::TYPE_PARAMETER => "type",
        _ => "symbol",
    }
}

/// Plural group label (`:` grouping in Go to Symbol), VS Code's words.
pub fn kind_group_label(k: u32) -> &'static str {
    match k {
        kind::FILE => "files",
        kind::MODULE | 4 => "modules",
        kind::NAMESPACE => "namespaces",
        kind::CLASS => "classes",
        kind::METHOD => "methods",
        kind::PROPERTY => "properties",
        kind::FIELD => "fields",
        kind::CONSTRUCTOR => "constructors",
        kind::ENUM => "enumerations",
        kind::INTERFACE => "interfaces",
        kind::FUNCTION => "functions",
        kind::VARIABLE => "variables",
        kind::CONSTANT => "constants",
        kind::STRING => "headings",
        kind::NUMBER | kind::BOOLEAN | kind::NULL => "values",
        kind::ARRAY => "arrays",
        kind::OBJECT => "objects",
        kind::KEY => "keys",
        kind::ENUM_MEMBER => "enumeration members",
        kind::STRUCT => "structs",
        kind::TYPE_PARAMETER => "types",
        _ => "symbols",
    }
}

/// Kinds an `@word` filter in Go to Symbol stands for.
pub fn kinds_for_filter(word: &str) -> Option<&'static [u32]> {
    Some(match word.to_ascii_lowercase().as_str() {
        "fn" | "fun" | "func" | "function" | "functions" | "def" => &[kind::FUNCTION, kind::METHOD, kind::CONSTRUCTOR],
        "method" | "methods" => &[kind::METHOD, kind::CONSTRUCTOR],
        "class" | "classes" => &[kind::CLASS],
        "struct" | "structs" => &[kind::STRUCT],
        "enum" | "enums" => &[kind::ENUM, kind::ENUM_MEMBER],
        "interface" | "interfaces" | "trait" | "traits" => &[kind::INTERFACE],
        "type" | "types" => &[kind::TYPE_PARAMETER, kind::CLASS, kind::STRUCT, kind::ENUM, kind::INTERFACE],
        "const" | "constant" | "constants" => &[kind::CONSTANT],
        "var" | "variable" | "variables" | "let" => &[kind::VARIABLE, kind::CONSTANT],
        "mod" | "module" | "modules" | "namespace" | "impl" => &[kind::MODULE, kind::NAMESPACE, 4, kind::OBJECT],
        "field" | "fields" | "prop" | "property" | "properties" => &[kind::FIELD, kind::PROPERTY],
        "heading" | "headings" | "h" => &[kind::STRING],
        "key" | "keys" => &[kind::KEY, kind::OBJECT, kind::ARRAY, kind::MODULE],
        _ => return None,
    })
}

/// Group order for `:` grouping (VS Code: by kind, classes first).
pub fn kind_group_rank(k: u32) -> u32 {
    match k {
        kind::MODULE | 4 | kind::NAMESPACE => 0,
        kind::CLASS | kind::STRUCT | kind::INTERFACE | kind::ENUM | kind::OBJECT => 1,
        kind::TYPE_PARAMETER => 2,
        kind::CONSTRUCTOR | kind::METHOD => 3,
        kind::FUNCTION => 4,
        kind::FIELD | kind::PROPERTY | kind::ENUM_MEMBER => 5,
        kind::CONSTANT => 6,
        kind::VARIABLE => 7,
        _ => 8,
    }
}

// ------------------------------------------------------------------ server

/// The server's `documentSymbol` answer as symbols. LSP columns are
/// UTF-16; `line_text` gives a line's text to convert them (`None`: keep).
pub fn from_lsp(v: &Value, line_text: &dyn Fn(u32) -> Option<String>) -> Vec<Symbol> {
    let Some(arr) = v.as_array() else { return Vec::new() };
    let pos = |p: Option<&Value>| -> (u32, u32) {
        let line = p.and_then(|p| p.get("line")).and_then(Value::as_u64).unwrap_or(0) as u32;
        let ch = p.and_then(|p| p.get("character")).and_then(Value::as_u64).unwrap_or(0) as u32;
        (line, utf16_to_char(line_text(line).as_deref(), ch))
    };
    // Flat `SymbolInformation[]`: nest by containment afterwards.
    let flat = arr.first().is_some_and(|x| x.get("location").is_some());
    fn walk(items: &[Value], depth: u16, pos: &dyn Fn(Option<&Value>) -> (u32, u32), out: &mut Vec<Symbol>) {
        for item in items {
            if out.len() >= MAX_SYMBOLS {
                return;
            }
            let name = item.get("name").and_then(Value::as_str).unwrap_or("").lines().next().unwrap_or("").to_string();
            if name.is_empty() {
                continue;
            }
            let range = item.get("range").or_else(|| item.get("location").and_then(|l| l.get("range")));
            let sel = item.get("selectionRange").or(range);
            let idx = out.len();
            out.push(Symbol {
                name,
                detail: item.get("detail").and_then(Value::as_str).unwrap_or("").lines().next().unwrap_or("").to_string(),
                kind: item.get("kind").and_then(Value::as_u64).unwrap_or(13) as u32,
                start: pos(range.and_then(|r| r.get("start"))),
                end: pos(range.and_then(|r| r.get("end"))),
                sel: pos(sel.and_then(|r| r.get("start"))),
                depth,
                parent: None,
                next: 0,
                test: false,
            });
            if let Some(ch) = item.get("children").and_then(Value::as_array) {
                walk(ch, depth + 1, pos, out);
            }
            let next = out.len() as u32;
            out[idx].next = next;
        }
    }
    let mut out = Vec::new();
    walk(arr, 0, &pos, &mut out);
    // Document order, nested by range: some servers list children out of
    // order, and the flat shape has no nesting at all.
    let _ = flat;
    out.sort_by_key(|s| (s.start, std::cmp::Reverse(s.end)));
    nest(&mut out);
    for s in &mut out {
        if let Some(n) = placeholder_name(&s.name, line_text(s.start.0).as_deref().unwrap_or("")) {
            s.name = n;
        }
    }
    out
}

/// A server's placeholder for a symbol without a name (TypeScript's
/// `<unknown>` for `module.exports = {…}`, `<function>`, `<class>`): what
/// the line assigns or exports instead (`module.exports`, `exports.run`,
/// `default`), else "(anonymous)". `None` for a real name.
fn placeholder_name(name: &str, line: &str) -> Option<String> {
    if !matches!(name, "<unknown>" | "<function>" | "<class>" | "<anonymous>") {
        return None;
    }
    let t = line.trim_start();
    if t.starts_with("export default") {
        return Some("default".into());
    }
    let t = t.strip_prefix("export ").unwrap_or(t);
    if let Some((lhs, _)) = t.split_once('=').filter(|(l, r)| !l.is_empty() && !r.starts_with(['=', '>'])) {
        let lhs = lhs.trim().trim_start_matches("const ").trim_start_matches("let ").trim_start_matches("var ").trim();
        if !lhs.is_empty() && lhs.chars().all(|c| c.is_alphanumeric() || matches!(c, '_' | '$' | '.')) {
            return Some(lhs.to_string());
        }
    }
    Some("(anonymous)".into())
}

/// Depth, parent and `next` from range containment (a flat list sorted by
/// start).
fn nest(syms: &mut [Symbol]) {
    let mut stack: Vec<usize> = Vec::new();
    let n = syms.len();
    for i in 0..n {
        while let Some(&top) = stack.last() {
            let t = &syms[top];
            if t.start <= syms[i].start && syms[i].end <= t.end && i != top {
                break;
            }
            syms[top].next = i as u32;
            stack.pop();
        }
        syms[i].parent = stack.last().map(|&p| p as u32);
        syms[i].depth = stack.len() as u16;
        stack.push(i);
    }
    for top in stack {
        syms[top].next = n as u32;
    }
}

fn utf16_to_char(line: Option<&str>, col16: u32) -> u32 {
    let Some(line) = line else { return col16 };
    if line.is_ascii() {
        return col16;
    }
    let mut u = 0u32;
    for (ci, ch) in line.chars().enumerate() {
        if u >= col16 {
            return ci as u32;
        }
        u += ch.len_utf16() as u32;
    }
    line.chars().count() as u32
}

/// Tree-sitter's outline with what a server said about an older version:
/// the server's kinds and details (and its spelling of names) where a
/// symbol's name path matches, tree-sitter's current ranges everywhere.
pub fn merge(ts: &Outline, server: &[Symbol]) -> Outline {
    let key = |syms: &[Symbol], i: usize| -> String {
        let mut parts = Vec::new();
        let mut at = Some(i);
        while let Some(j) = at {
            parts.push(norm_name(&syms[j].name));
            at = syms[j].parent.map(|p| p as usize);
        }
        parts.reverse();
        parts.join("\u{1}")
    };
    let mut by_path: HashMap<String, usize> = HashMap::new();
    for i in 0..server.len() {
        by_path.entry(key(server, i)).or_insert(i);
    }
    let mut out = ts.clone();
    out.source = Source::Merged;
    for i in 0..out.symbols.len() {
        if let Some(&j) = by_path.get(&key(&ts.symbols, i)) {
            let s = &server[j];
            let t = &mut out.symbols[i];
            t.kind = s.kind;
            t.name = s.name.clone();
            if !s.detail.is_empty() {
                t.detail = s.detail.clone();
            }
        }
    }
    out
}

/// A name as both sources spell it: `impl Foo` / `Foo`, `(*T).M` / `M`.
fn norm_name(n: &str) -> String {
    let n = n.trim();
    let n = n.rsplit_once(").").map(|(_, m)| m).unwrap_or(n);
    let n = n.strip_prefix("impl ").unwrap_or(n);
    n.split(['(', '<']).next().unwrap_or(n).trim().to_string()
}

/// The server's answer for the current version, completed by tree-sitter:
/// test marks by line, and the fold ranges.
pub fn server_with_ts(uri: &str, version: u64, mut server: Vec<Symbol>, ts: Option<&Outline>) -> Outline {
    if let Some(ts) = ts {
        let tests: std::collections::HashSet<u32> = ts.symbols.iter().filter(|s| s.test).map(|s| s.sel.0).collect();
        for s in server.iter_mut() {
            if tests.contains(&s.sel.0) {
                s.test = true;
            }
        }
    }
    Outline { uri: uri.to_string(), version, source: Source::Server, symbols: server, folds: ts.map(|t| t.folds.clone()).unwrap_or_default(), took_us: 0 }
}

// ------------------------------------------------------------ tree-sitter

/// A parse request for the worker.
pub struct Job {
    pub uri: String,
    pub lang: Lang,
    pub version: u64,
    pub text: Rope,
    /// File name, for test conventions (`_test.go`, `test_x.py`).
    pub file_name: String,
    /// The highlighter's tree of `text` when it has one: taken instead of
    /// parsing again (its nodes are shared, not copied).
    pub tree: Option<Tree>,
}

enum Msg {
    Parse(Job),
    Forget(String),
}

/// Parses documents off the UI thread; each result goes to `deliver`.
pub struct Worker {
    tx: mpsc::Sender<Msg>,
}

/// Documents whose trees the worker keeps for incremental re-parses.
const KEEP_TREES: usize = 4;

impl Worker {
    pub fn spawn(deliver: Box<dyn Fn(Outline) + Send>) -> Option<Self> {
        let (tx, rx) = mpsc::channel::<Msg>();
        std::thread::Builder::new()
            .name("ide2-outline".into())
            .stack_size(8 << 20)
            .spawn(move || {
                let mut cache = TreeCache::default();
                while let Ok(first) = rx.recv() {
                    // Coalesce: only the newest request per document counts.
                    let mut batch = vec![first];
                    while let Ok(m) = rx.try_recv() {
                        batch.push(m);
                    }
                    let mut latest: Vec<Job> = Vec::new();
                    for m in batch {
                        match m {
                            Msg::Forget(uri) => {
                                cache.docs.retain(|d| d.uri != uri);
                                latest.retain(|j| j.uri != uri);
                            }
                            Msg::Parse(j) => {
                                latest.retain(|x| x.uri != j.uri);
                                latest.push(j);
                            }
                        }
                    }
                    for job in latest {
                        let o = cache.outline(job);
                        deliver(o);
                    }
                }
            })
            .ok()?;
        Some(Worker { tx })
    }

    pub fn request(&self, job: Job) {
        let _ = self.tx.send(Msg::Parse(job));
    }

    /// Drop a closed document's tree.
    pub fn forget(&self, uri: &str) {
        let _ = self.tx.send(Msg::Forget(uri.to_string()));
    }
}

struct CachedDoc {
    uri: String,
    lang: Lang,
    text: Rope,
    tree: Tree,
}

#[derive(Default)]
struct TreeCache {
    /// Most recently used last.
    docs: Vec<CachedDoc>,
    parser: Option<Parser>,
}

impl TreeCache {
    fn outline(&mut self, job: Job) -> Outline {
        let t0 = std::time::Instant::now();
        let parser = self.parser.get_or_insert_with(Parser::new);
        let old = self.docs.iter().position(|d| d.uri == job.uri && d.lang == job.lang).map(|i| self.docs.remove(i));
        let tree = match job.tree {
            Some(t) => Some(t),
            None => parse(parser, job.lang, &job.text, old),
        };
        let mut out = Outline::empty(&job.uri, job.version);
        if let Some(tree) = tree {
            extract(job.lang, &tree, &job.text, &job.file_name, &mut out);
            self.docs.push(CachedDoc { uri: job.uri, lang: job.lang, text: job.text, tree });
            if self.docs.len() > KEEP_TREES {
                self.docs.remove(0);
            }
        }
        out.took_us = t0.elapsed().as_micros() as u64;
        out
    }
}

/// Parse `text`, re-using the document's previous tree when there is one.
fn parse(parser: &mut Parser, lang: Lang, text: &Rope, old: Option<CachedDoc>) -> Option<Tree> {
    if text.len_bytes() > (4 << 20) {
        return None;
    }
    parser.set_language(&crate::syntax::language(lang)).ok()?;
    let _ = parser.set_included_ranges(&[]);
    let old_tree = old.and_then(|mut d| {
        let mut odd = false;
        match crate::syntax::edit_between(&d.text, text, &mut odd) {
            Some(e) if !odd => {
                d.tree.edit(&e);
                Some(d.tree)
            }
            Some(_) => None,
            None => Some(d.tree),
        }
    });
    parser.parse_with_options(&mut |at: usize, _: Point| rp::bytes_at(text, at), old_tree.as_ref(), None)
}

/// Outline of a standalone text (tests, one-off callers).
#[allow(dead_code)]
pub fn outline_of(lang: Lang, text: &str, file_name: &str) -> Outline {
    let rope = Rope::from_str(text);
    let mut parser = Parser::new();
    let mut out = Outline::empty("", 0);
    if let Some(tree) = parse(&mut parser, lang, &rope, None) {
        extract(lang, &tree, &rope, file_name, &mut out);
    }
    out
}

/// Fill `out` with the symbols and fold ranges of `tree`.
fn extract(lang: Lang, tree: &Tree, src: &Rope, file_name: &str, out: &mut Outline) {
    let mut cx = Cx { lang, src, syms: Vec::new(), folds: Vec::new(), file_name };
    let root = tree.root_node();
    cx.visit(root, None, 0, Ctx::default(), 0);
    let walked = cx.syms.len();
    // Embedded code: `<script>` / `<style>` blocks, Astro frontmatter.
    if matches!(lang, Lang::Html | Lang::Vue | Lang::Svelte | Lang::Astro) {
        cx.embedded(root);
    }
    let Cx { mut syms, mut folds, .. } = cx;
    if syms.len() > walked {
        // Appended out of order: place them by range.
        syms.sort_by_key(|s| (s.start, std::cmp::Reverse(s.end)));
        nest(&mut syms);
    } else {
        finish(&mut syms);
    }
    folds.sort_unstable();
    folds.dedup_by(|b, a| {
        // One range per header line: the largest.
        if a.0 == b.0 {
            a.1 = a.1.max(b.1);
            true
        } else {
            false
        }
    });
    out.symbols = syms;
    out.folds = folds;
}

/// `next` of each symbol of a walk (pre-order, depths set).
fn finish(syms: &mut [Symbol]) {
    // `next` from depths.
    let n = syms.len();
    let mut stack: Vec<usize> = Vec::new();
    for i in 0..n {
        while let Some(&top) = stack.last() {
            if syms[top].depth >= syms[i].depth {
                syms[top].next = i as u32;
                stack.pop();
            } else {
                break;
            }
        }
        stack.push(i);
    }
    for top in stack {
        syms[top].next = n as u32;
    }
}

/// What the walk knows about where it is.
#[derive(Clone, Copy, Default)]
struct Ctx {
    /// Inside a function body: only nested functions / classes count.
    in_fn: bool,
    /// Kind of the enclosing symbol (methods vs functions).
    parent_kind: u32,
    /// Collect symbols here (off inside a non-container definition, where
    /// only folds are gathered).
    no_syms: bool,
    /// Inside a test class (`class TestX`, unittest / pytest).
    test_class: bool,
    /// Levels of one-line nodes still to look into (inside a one-line
    /// container: `enum E { A, B }`).
    oneline: u8,
}

struct Def<'t> {
    kind: u32,
    name: String,
    /// Where the name is (else the node's start).
    name_node: Option<Node<'t>>,
    detail: String,
    /// Look for children inside.
    container: bool,
    /// Its body is a function body.
    func: bool,
    test: bool,
}

impl<'t> Def<'t> {
    fn new(kind: u32, name: String, name_node: Option<Node<'t>>) -> Self {
        Def { kind, name, name_node, detail: String::new(), container: false, func: false, test: false }
    }
    fn container(mut self) -> Self {
        self.container = true;
        self
    }
    fn func(mut self) -> Self {
        self.container = true;
        self.func = true;
        self
    }
    fn detail(mut self, d: String) -> Self {
        self.detail = d;
        self
    }
}

struct Cx<'a> {
    lang: Lang,
    src: &'a Rope,
    syms: Vec<Symbol>,
    folds: Vec<(u32, u32)>,
    file_name: &'a str,
}

/// Nodes that are not multi-line but may hold definitions.
fn is_wrapper(lang: Lang, k: &str) -> bool {
    match lang {
        Lang::Js | Lang::Ts | Lang::Tsx => matches!(k, "export_statement" | "lexical_declaration" | "variable_declaration" | "expression_statement" | "ambient_declaration"),
        Lang::Python => matches!(k, "decorated_definition" | "expression_statement"),
        Lang::Go => matches!(k, "const_declaration" | "var_declaration" | "type_declaration" | "const_spec_list" | "var_spec_list"),
        Lang::C | Lang::Cpp => matches!(k, "template_declaration" | "declaration" | "field_declaration" | "type_definition"),
        Lang::Bash => matches!(k, "declaration_command"),
        Lang::Toml => matches!(k, "table" | "table_array_element"),
        Lang::Dart => matches!(k, "member_declaration"),
        _ => false,
    }
}

impl<'a> Cx<'a> {
    fn text(&self, n: Node) -> String {
        let r = n.byte_range();
        rp::byte_string(self.src, r.start..r.end.min(r.start + 400))
    }

    fn one_line(&self, n: Node) -> String {
        collapse(&self.text(n), 120)
    }

    fn field_text(&self, n: Node, f: &str) -> Option<String> {
        n.child_by_field_name(f).map(|c| self.one_line(c))
    }

    /// Text between two byte offsets, on one line (a signature).
    fn span_text(&self, from: usize, to: usize) -> String {
        if to <= from {
            return String::new();
        }
        collapse(&rp::byte_string(self.src, from..to.min(from + 400)), 100)
    }

    fn pos(&self, byte: usize) -> (u32, u32) {
        let b = byte.min(self.src.len_bytes());
        let line = self.src.byte_to_line(b);
        let col = self.src.byte_to_char(b) - self.src.line_to_char(line);
        (line as u32, col as u32)
    }

    fn line_of(&self, byte: usize) -> u32 {
        self.src.byte_to_line(byte.min(self.src.len_bytes())) as u32
    }

    /// A fold for a node spanning several lines: its first line stays
    /// shown, so does a last line that only closes it (`}`, `]`, `)`,
    /// `end`, `</tag>`).
    fn fold(&mut self, n: Node) {
        // Bodies that begin at their first line of content (Python blocks,
        // YAML mappings, Markdown lists and paragraphs) are folded by the
        // node that owns their header line, not from their own first line.
        let body = match self.lang {
            Lang::Python => n.kind() == "block",
            Lang::Yaml => matches!(n.kind(), "block_node" | "block_mapping" | "block_sequence" | "flow_node"),
            Lang::Markdown => matches!(n.kind(), "list" | "paragraph" | "block_quote"),
            _ => false,
        };
        if body {
            return;
        }
        let s = self.line_of(n.start_byte());
        let e = self.line_of(n.end_byte().saturating_sub(1).max(n.start_byte()));
        if e <= s {
            return;
        }
        let last_line_start = self.src.line_to_byte(e as usize);
        let head = rp::byte_string(self.src, last_line_start..(last_line_start + 24).min(self.src.len_bytes()));
        let t = head.trim_start();
        let closes = t.starts_with(['}', ']', ')']) || t.starts_with("</") || t.starts_with("end") || t.starts_with("fi") && self.lang == Lang::Bash || t.starts_with("done") || t.starts_with("esac");
        let last = if closes && self.lang != Lang::Markdown { e - 1 } else { e };
        if last > s {
            self.folds.push((s, last));
        }
    }

    fn push(&mut self, n: Node, def: &Def, parent: Option<u32>, depth: u16) -> u32 {
        let idx = self.syms.len() as u32;
        let sel = def.name_node.map(|x| self.pos(x.start_byte())).unwrap_or_else(|| self.pos(n.start_byte()));
        self.syms.push(Symbol {
            name: def.name.clone(),
            detail: def.detail.clone(),
            kind: def.kind,
            start: self.pos(n.start_byte()),
            end: self.pos(n.end_byte()),
            sel,
            depth,
            parent,
            next: idx + 1,
            test: def.test,
        });
        idx
    }

    fn visit(&mut self, node: Node, parent: Option<u32>, depth: u16, ctx: Ctx, level: u32) {
        if level > 160 {
            return;
        }
        let mut cursor = node.walk();
        if !cursor.goto_first_child() {
            return;
        }
        loop {
            let child = cursor.node();
            if child.is_named() {
                let multi = child.end_position().row > child.start_position().row;
                if multi {
                    self.fold(child);
                }
                let def = if ctx.no_syms || self.syms.len() >= MAX_SYMBOLS { None } else { self.classify(child, ctx) };
                match def {
                    Some(def) => {
                        let idx = self.push(child, &def, parent, depth);
                        if def.container || multi {
                            // `class TestX`, or any `unittest.TestCase`
                            // subclass (its superclasses are the detail).
                            let test_class = def.kind == kind::CLASS && (def.name.starts_with("Test") || def.detail.contains("TestCase"));
                            // One-line members of a type or a data block
                            // (`enum E { A, B }`, `branches: [main]`); not
                            // every one-line statement of a function.
                            let oneline = if def.func { 0 } else { 3 };
                            let inner = Ctx { in_fn: ctx.in_fn || def.func, parent_kind: def.kind, no_syms: !def.container, test_class, oneline };
                            self.visit(child, Some(idx), depth + 1, inner, level + 1);
                        }
                    }
                    None => {
                        if multi || (!ctx.no_syms && is_wrapper(self.lang, child.kind())) {
                            self.visit(child, parent, depth, ctx, level + 1);
                        } else if ctx.oneline > 0 && !ctx.no_syms {
                            self.visit(child, parent, depth, Ctx { oneline: ctx.oneline - 1, ..ctx }, level + 1);
                        }
                    }
                }
            }
            if !cursor.goto_next_sibling() {
                break;
            }
        }
    }

    /// Whether `n` is a definition worth listing, and what it is.
    fn classify<'t>(&self, n: Node<'t>, ctx: Ctx) -> Option<Def<'t>> {
        let k = n.kind();
        let name_of = |f: &str| n.child_by_field_name(f);
        match self.lang {
            Lang::Rust => self.rust(n, k, ctx),
            Lang::Js | Lang::Ts | Lang::Tsx => self.js(n, k, ctx),
            Lang::Python => self.python(n, k, ctx),
            Lang::Go => self.go(n, k, ctx),
            Lang::C | Lang::Cpp => self.c(n, k, ctx),
            Lang::Dart => self.dart(n, k, ctx),
            Lang::Css | Lang::Scss | Lang::Less => self.css(n, k, ctx),
            Lang::Json => self.json(n, k),
            Lang::Yaml => self.yaml(n, k),
            Lang::Toml => self.toml(n, k),
            Lang::Markdown => {
                if k != "section" {
                    return None;
                }
                let h = n.named_child(0).filter(|h| h.kind().ends_with("heading"))?;
                let text = self.one_line(h);
                let name = text.trim_start_matches('#').trim().trim_end_matches('#').trim().to_string();
                let name = if h.kind() == "setext_heading" { name.lines().next().unwrap_or("").to_string() } else { name };
                if name.is_empty() {
                    return None;
                }
                let level = text.chars().take_while(|c| *c == '#').count();
                Some(Def::new(kind::STRING, name, Some(h)).detail(if level > 0 { "#".repeat(level) } else { String::new() }).container())
            }
            Lang::Bash => match k {
                "function_definition" => {
                    let nn = name_of("name");
                    Some(Def::new(kind::FUNCTION, self.field_text(n, "name")?, nn).func())
                }
                "variable_assignment" if !ctx.in_fn => {
                    let name = self.field_text(n, "name")?;
                    let kd = if is_upper_const(&name) { kind::CONSTANT } else { kind::VARIABLE };
                    let v = self.field_text(n, "value").unwrap_or_default();
                    Some(Def::new(kd, name, name_of("name")).detail(trunc(&v, 40)))
                }
                _ => None,
            },
            Lang::Html | Lang::Vue | Lang::Svelte | Lang::Astro => self.markup(n, k),
            Lang::MarkdownInline => None,
        }
    }

    fn rust<'t>(&self, n: Node<'t>, k: &str, ctx: Ctx) -> Option<Def<'t>> {
        let nn = n.child_by_field_name("name");
        let name = || self.field_text(n, "name");
        if ctx.in_fn && !matches!(k, "function_item" | "struct_item" | "enum_item" | "impl_item" | "trait_item" | "mod_item") {
            return None;
        }
        Some(match k {
            "function_item" | "function_signature_item" => {
                let in_type = matches!(ctx.parent_kind, kind::OBJECT | kind::INTERFACE);
                let body = n.child_by_field_name("body").map(|b| b.start_byte()).unwrap_or(n.end_byte());
                let after = nn.map(|x| x.end_byte()).unwrap_or(n.start_byte());
                let mut d = Def::new(if in_type { kind::METHOD } else { kind::FUNCTION }, name()?, nn).detail(self.span_text(after, body).trim_end_matches(';').trim().to_string());
                // The rule the run marks use (`runnables.rs`): also
                // `#[tokio::test(flavor = …)]`, `#[test_case(…)]`.
                d.test = self.rust_attrs_any(n, |a| crate::runnables::rust_is_test_attr(a).is_some());
                if k == "function_item" {
                    d = d.func();
                }
                d
            }
            "struct_item" | "union_item" => Def::new(kind::STRUCT, name()?, nn).detail(self.field_text(n, "type_parameters").unwrap_or_default()).container(),
            "enum_item" => Def::new(kind::ENUM, name()?, nn).container(),
            "enum_variant" => Def::new(kind::ENUM_MEMBER, name()?, nn),
            "field_declaration" if matches!(ctx.parent_kind, kind::STRUCT) => {
                Def::new(kind::FIELD, name()?, nn).detail(self.field_text(n, "type").unwrap_or_default())
            }
            "trait_item" => Def::new(kind::INTERFACE, name()?, nn).container(),
            "impl_item" => {
                let ty = self.field_text(n, "type")?;
                let label = match self.field_text(n, "trait") {
                    Some(t) => format!("impl {t} for {ty}"),
                    None => format!("impl {ty}"),
                };
                Def::new(kind::OBJECT, label, n.child_by_field_name("type")).container()
            }
            "mod_item" => Def::new(kind::MODULE, name()?, nn).container(),
            "const_item" | "static_item" => Def::new(kind::CONSTANT, name()?, nn).detail(self.field_text(n, "type").unwrap_or_default()),
            "type_item" => Def::new(kind::TYPE_PARAMETER, name()?, nn).detail(self.field_text(n, "type").map(|t| format!("= {t}")).unwrap_or_default()),
            "associated_type" => Def::new(kind::TYPE_PARAMETER, name()?, nn),
            "macro_definition" => Def::new(kind::FUNCTION, name()?, nn).detail("macro_rules!".into()),
            _ => return None,
        })
    }

    /// Whether one of the attributes before an item (`#[…]`, as written)
    /// passes `f`.
    fn rust_attrs_any(&self, n: Node, f: impl Fn(&str) -> bool) -> bool {
        let mut p = n.prev_named_sibling();
        let mut seen = 0;
        while let Some(x) = p {
            match x.kind() {
                "attribute_item" if f(self.text(x).as_str()) => return true,
                "attribute_item" | "line_comment" | "block_comment" => {}
                _ => break,
            }
            seen += 1;
            if seen > 12 {
                break;
            }
            p = x.prev_named_sibling();
        }
        false
    }

    fn js<'t>(&self, n: Node<'t>, k: &str, ctx: Ctx) -> Option<Def<'t>> {
        let nn = n.child_by_field_name("name");
        let name = || self.field_text(n, "name");
        let sig = |n: Node| -> String {
            let p = n.child_by_field_name("parameters").map(|p| self.one_line(p)).unwrap_or_default();
            let r = n.child_by_field_name("return_type").map(|r| self.one_line(r)).unwrap_or_default();
            collapse(&format!("{p}{r}"), 100)
        };
        Some(match k {
            "function_declaration" | "generator_function_declaration" | "function_signature" => Def::new(kind::FUNCTION, name()?, nn).detail(sig(n)).func(),
            "class_declaration" | "abstract_class_declaration" => {
                let heritage = {
                    let mut c = n.walk();
                    let h = n.named_children(&mut c).find(|x| x.kind() == "class_heritage").map(|h| self.one_line(h));
                    h
                };
                Def::new(kind::CLASS, name()?, nn).detail(heritage.unwrap_or_default()).container()
            }
            "method_definition" | "method_signature" | "abstract_method_signature" => {
                let nm = name()?;
                let kd = if nm == "constructor" { kind::CONSTRUCTOR } else { kind::METHOD };
                let d = Def::new(kd, nm, nn).detail(sig(n));
                if k == "method_definition" { d.func() } else { d }
            }
            "public_field_definition" | "field_definition" | "property_signature" if !ctx.in_fn => {
                let nnode = n.child_by_field_name("name").or_else(|| n.child_by_field_name("property"));
                let nm = nnode.map(|x| self.one_line(x))?;
                let value = n.child_by_field_name("value");
                let is_fn = value.is_some_and(|v| matches!(v.kind(), "arrow_function" | "function_expression" | "function"));
                let ty = n.child_by_field_name("type").map(|t| self.one_line(t)).unwrap_or_default();
                if is_fn {
                    Def::new(kind::METHOD, nm, nnode).detail(value.map(sig).unwrap_or_default()).func()
                } else {
                    Def::new(kind::PROPERTY, nm, nnode).detail(ty)
                }
            }
            "interface_declaration" => Def::new(kind::INTERFACE, name()?, nn).container(),
            "type_alias_declaration" if !ctx.in_fn => Def::new(kind::TYPE_PARAMETER, name()?, nn),
            "enum_declaration" => Def::new(kind::ENUM, name()?, nn).container(),
            "enum_assignment" => Def::new(kind::ENUM_MEMBER, name()?, nn),
            "property_identifier" if ctx.parent_kind == kind::ENUM => Def::new(kind::ENUM_MEMBER, self.one_line(n), Some(n)),
            "internal_module" | "module" => Def::new(kind::NAMESPACE, name()?.trim_matches(['"', '\'']).to_string(), nn).container(),
            "variable_declarator" => {
                let value = n.child_by_field_name("value");
                let nm = name()?;
                match value.map(|v| v.kind()) {
                    Some("arrow_function" | "function_expression" | "function" | "generator_function") => Def::new(kind::FUNCTION, nm, nn).detail(value.map(sig).unwrap_or_default()).func(),
                    Some("class") => Def::new(kind::CLASS, nm, nn).container(),
                    _ if ctx.in_fn => return None,
                    _ => {
                        let is_const = n.parent().and_then(|p| p.child(0)).is_some_and(|t| t.kind() == "const");
                        let ty = n.child_by_field_name("type").map(|t| self.one_line(t)).unwrap_or_default();
                        Def::new(if is_const { kind::CONSTANT } else { kind::VARIABLE }, nm, nn).detail(ty)
                    }
                }
            }
            "call_expression" => {
                // describe / it / test (also `.only`, `.skip`, `.each(…)`).
                let f = n.child_by_field_name("function")?;
                let callee = match f.kind() {
                    "identifier" => self.text(f),
                    "member_expression" => f.child_by_field_name("object").map(|o| self.text(o)).unwrap_or_default(),
                    "call_expression" => f.child_by_field_name("function").and_then(|g| if g.kind() == "member_expression" { g.child_by_field_name("object") } else { Some(g) }).map(|o| self.text(o)).unwrap_or_default(),
                    _ => return None,
                };
                if !matches!(callee.as_str(), "describe" | "it" | "test" | "suite" | "context" | "bench" | "fdescribe" | "fit" | "xit" | "xdescribe" | "specify" | "xtest") {
                    return None;
                }
                let args = n.child_by_field_name("arguments")?;
                let first = args.named_child(0)?;
                if !matches!(first.kind(), "string" | "template_string") {
                    return None;
                }
                let title = self.one_line(first);
                let title = title.trim_matches(['"', '\'', '`']).to_string();
                let mut d = Def::new(kind::FUNCTION, format!("{callee} {title}"), Some(first)).func();
                d.test = !matches!(callee.as_str(), "describe" | "suite" | "context" | "fdescribe" | "xdescribe");
                d.detail = callee;
                d
            }
            _ => return None,
        })
    }

    fn python<'t>(&self, n: Node<'t>, k: &str, ctx: Ctx) -> Option<Def<'t>> {
        let nn = n.child_by_field_name("name");
        Some(match k {
            "function_definition" => {
                let nm = self.field_text(n, "name")?;
                let in_class = ctx.parent_kind == kind::CLASS;
                let p = n.child_by_field_name("parameters").map(|p| self.one_line(p)).unwrap_or_default();
                let r = n.child_by_field_name("return_type").map(|r| format!(" -> {}", self.one_line(r))).unwrap_or_default();
                let kd = if in_class { if nm == "__init__" { kind::CONSTRUCTOR } else { kind::METHOD } } else { kind::FUNCTION };
                let mut d = Def::new(kd, nm.clone(), nn).detail(collapse(&format!("{p}{r}"), 100)).func();
                let test_file = self.file_name.starts_with("test_") || self.file_name.ends_with("_test.py") || self.file_name == "tests.py";
                d.test = nm.starts_with("test") && !ctx.in_fn && if in_class { ctx.test_class } else { test_file };
                d
            }
            "class_definition" => Def::new(kind::CLASS, self.field_text(n, "name")?, nn).detail(self.field_text(n, "superclasses").unwrap_or_default()).container(),
            "expression_statement" if !ctx.in_fn => {
                let a = n.named_child(0).filter(|a| a.kind() == "assignment")?;
                let left = a.child_by_field_name("left").filter(|l| l.kind() == "identifier")?;
                let nm = self.one_line(left);
                let ty = a.child_by_field_name("type").map(|t| self.one_line(t)).unwrap_or_default();
                let kd = if is_upper_const(&nm) { kind::CONSTANT } else if ctx.parent_kind == kind::CLASS { kind::PROPERTY } else { kind::VARIABLE };
                Def::new(kd, nm, Some(left)).detail(ty)
            }
            _ => return None,
        })
    }

    fn go<'t>(&self, n: Node<'t>, k: &str, ctx: Ctx) -> Option<Def<'t>> {
        let nn = n.child_by_field_name("name");
        let sig = |n: Node| -> String {
            let p = n.child_by_field_name("parameters").map(|p| self.one_line(p)).unwrap_or_default();
            let r = n.child_by_field_name("result").map(|r| format!(" {}", self.one_line(r))).unwrap_or_default();
            collapse(&format!("{p}{r}"), 100)
        };
        if ctx.in_fn && !matches!(k, "function_declaration" | "method_declaration") {
            return None;
        }
        Some(match k {
            "function_declaration" => {
                let nm = self.field_text(n, "name")?;
                let mut d = Def::new(kind::FUNCTION, nm.clone(), nn).detail(sig(n)).func();
                let params = n.child_by_field_name("parameters").map(|p| self.text(p)).unwrap_or_default();
                // The signature too, as the run marks check it (`go test`
                // refuses `func TestX()`).
                let sig_ok = |p: &str| match p {
                    "Test" => params.contains("testing.T"),
                    "Benchmark" => params.contains("testing.B"),
                    "Fuzz" => params.contains("testing.F"),
                    _ => params.trim() == "()",
                };
                d.test = self.file_name.ends_with("_test.go") && ["Test", "Benchmark", "Fuzz", "Example"].iter().any(|p| nm.strip_prefix(p).is_some_and(|r| r.is_empty() || r.starts_with(|c: char| c.is_uppercase() || c == '_')) && sig_ok(p));
                d
            }
            "method_declaration" => {
                let recv = n.child_by_field_name("receiver").map(|r| self.one_line(r)).unwrap_or_default();
                Def::new(kind::METHOD, self.field_text(n, "name")?, nn).detail(collapse(&format!("{recv} {}", sig(n)), 100)).func()
            }
            "type_spec" | "type_alias" => {
                let ty = n.child_by_field_name("type");
                let kd = match ty.map(|t| t.kind()) {
                    Some("struct_type") => kind::STRUCT,
                    Some("interface_type") => kind::INTERFACE,
                    _ => kind::TYPE_PARAMETER,
                };
                let d = Def::new(kd, self.field_text(n, "name")?, nn);
                if matches!(kd, kind::STRUCT | kind::INTERFACE) { d.container() } else { d.detail(ty.map(|t| self.one_line(t)).unwrap_or_default()) }
            }
            "field_declaration" if ctx.parent_kind == kind::STRUCT => {
                let nm = self.field_text(n, "name").or_else(|| self.field_text(n, "type"))?;
                Def::new(kind::FIELD, nm, nn).detail(self.field_text(n, "type").unwrap_or_default())
            }
            "method_elem" | "method_spec" if ctx.parent_kind == kind::INTERFACE => Def::new(kind::METHOD, self.field_text(n, "name")?, nn).detail(sig(n)),
            "const_spec" => Def::new(kind::CONSTANT, self.field_text(n, "name")?, nn).detail(self.field_text(n, "type").unwrap_or_default()),
            "var_spec" => Def::new(kind::VARIABLE, self.field_text(n, "name")?, nn).detail(self.field_text(n, "type").unwrap_or_default()),
            _ => return None,
        })
    }

    /// The identifier inside a C declarator (`*name`, `name(…)`, `A::b`).
    fn c_declarator_name<'t>(&self, mut d: Node<'t>) -> Option<Node<'t>> {
        for _ in 0..8 {
            if matches!(d.kind(), "identifier" | "field_identifier" | "qualified_identifier" | "destructor_name" | "operator_name" | "type_identifier") {
                return Some(d);
            }
            d = d.child_by_field_name("declarator")?;
        }
        None
    }

    fn c_function_declarator<'t>(&self, mut d: Node<'t>) -> Option<Node<'t>> {
        for _ in 0..8 {
            if d.kind() == "function_declarator" {
                return Some(d);
            }
            d = d.child_by_field_name("declarator")?;
        }
        None
    }

    fn c<'t>(&self, n: Node<'t>, k: &str, ctx: Ctx) -> Option<Def<'t>> {
        if ctx.in_fn {
            return None;
        }
        let in_type = matches!(ctx.parent_kind, kind::CLASS | kind::STRUCT);
        Some(match k {
            "function_definition" => {
                let decl = n.child_by_field_name("declarator")?;
                let nm = self.c_declarator_name(decl)?;
                let params = self.c_function_declarator(decl).and_then(|f| f.child_by_field_name("parameters")).map(|p| self.one_line(p)).unwrap_or_default();
                let ret = n.child_by_field_name("type").map(|t| self.one_line(t)).unwrap_or_default();
                let name = self.one_line(nm);
                let kd = if in_type || name.contains("::") { kind::METHOD } else { kind::FUNCTION };
                Def::new(kd, name, Some(nm)).detail(collapse(&format!("{params} → {ret}"), 100)).func()
            }
            "declaration" | "field_declaration" => {
                let decl = n.child_by_field_name("declarator")?;
                if let Some(f) = self.c_function_declarator(decl) {
                    let nm = self.c_declarator_name(f)?;
                    let params = f.child_by_field_name("parameters").map(|p| self.one_line(p)).unwrap_or_default();
                    Def::new(if in_type { kind::METHOD } else { kind::FUNCTION }, self.one_line(nm), Some(nm)).detail(params)
                } else if k == "field_declaration" && in_type {
                    let nm = self.c_declarator_name(decl)?;
                    Def::new(kind::FIELD, self.one_line(nm), Some(nm)).detail(self.field_text(n, "type").unwrap_or_default())
                } else {
                    return None;
                }
            }
            "struct_specifier" | "class_specifier" | "union_specifier" | "enum_specifier" => {
                n.child_by_field_name("body")?;
                let nm = n.child_by_field_name("name");
                let name = match nm {
                    Some(x) => self.one_line(x),
                    // `typedef struct { … } Name;`
                    None => n.parent().filter(|p| p.kind() == "type_definition").and_then(|p| p.child_by_field_name("declarator")).map(|d| self.one_line(d)).unwrap_or_else(|| "(anonymous)".into()),
                };
                let kd = match k {
                    "class_specifier" => kind::CLASS,
                    "enum_specifier" => kind::ENUM,
                    _ => kind::STRUCT,
                };
                Def::new(kd, name, nm).container()
            }
            "enumerator" => Def::new(kind::ENUM_MEMBER, self.field_text(n, "name")?, n.child_by_field_name("name")),
            "namespace_definition" => Def::new(kind::NAMESPACE, self.field_text(n, "name").unwrap_or_else(|| "(anonymous)".into()), n.child_by_field_name("name")).container(),
            "type_definition" => {
                let ty = n.child_by_field_name("type");
                // A struct with a body is listed by its specifier.
                if ty.is_some_and(|t| t.child_by_field_name("body").is_some()) {
                    return None;
                }
                let d = n.child_by_field_name("declarator")?;
                Def::new(kind::TYPE_PARAMETER, self.one_line(d), Some(d)).detail(ty.map(|t| self.one_line(t)).unwrap_or_default())
            }
            "preproc_def" => Def::new(kind::CONSTANT, self.field_text(n, "name")?, n.child_by_field_name("name")).detail(self.field_text(n, "value").map(|v| trunc(&v, 40)).unwrap_or_default()),
            "preproc_function_def" => Def::new(kind::FUNCTION, self.field_text(n, "name")?, n.child_by_field_name("name")).detail(self.field_text(n, "parameters").unwrap_or_default()),
            _ => return None,
        })
    }

    fn dart<'t>(&self, n: Node<'t>, k: &str, ctx: Ctx) -> Option<Def<'t>> {
        if ctx.in_fn && !matches!(k, "class_definition" | "class_declaration" | "function_declaration" | "function_signature") {
            return None;
        }
        let ident = |x: Node<'t>| -> Option<Node<'t>> {
            x.child_by_field_name("name").or_else(|| {
                let mut c = x.walk();
                let found = x.named_children(&mut c).find(|y| y.kind() == "identifier");
                found
            })
        };
        Some(match k {
            "function_declaration" | "method_declaration" => {
                let mut sig = n.child_by_field_name("signature")?;
                if sig.kind() == "method_signature" {
                    sig = sig.named_child(0)?;
                }
                let mut d = self.dart(sig, "signature", Ctx { parent_kind: if k == "method_declaration" { kind::CLASS } else { ctx.parent_kind }, ..ctx })?;
                d.container = true;
                d.func = true;
                d
            }
            "declaration" if ctx.parent_kind == kind::CLASS => {
                let mut c = n.walk();
                let list = n.named_children(&mut c).find(|x| matches!(x.kind(), "initialized_identifier_list" | "identifier_list"))?;
                let first = list.named_child(0)?;
                let nm = first.child_by_field_name("name").unwrap_or(first);
                let ty = n.named_child(0).filter(|t| t.kind() == "type").map(|t| self.one_line(t)).unwrap_or_default();
                Def::new(kind::PROPERTY, self.one_line(nm), Some(nm)).detail(ty)
            }
            "class_definition" | "class_declaration" => {
                let nm = ident(n)?;
                Def::new(kind::CLASS, self.one_line(nm), Some(nm)).container()
            }
            "mixin_declaration" | "extension_declaration" => {
                let nm = ident(n)?;
                Def::new(kind::CLASS, self.one_line(nm), Some(nm)).container()
            }
            "enum_declaration" => {
                let nm = ident(n)?;
                Def::new(kind::ENUM, self.one_line(nm), Some(nm)).container()
            }
            "enum_constant" => {
                let nm = ident(n)?;
                Def::new(kind::ENUM_MEMBER, self.one_line(nm), Some(nm))
            }
            "signature" | "function_signature" | "getter_signature" | "setter_signature" | "constructor_signature" | "factory_constructor_signature" => {
                // Listed by the declaration around it (`k == "signature"`
                // when it asks), or alone in older trees.
                if k != "signature" && n.parent().is_some_and(|p| matches!(p.kind(), "function_declaration" | "method_signature" | "method_declaration")) {
                    return None;
                }
                let k = n.kind();
                let nm = ident(n)?;
                let in_class = ctx.parent_kind == kind::CLASS || n.parent().is_some_and(|p| p.kind() == "method_signature");
                let kd = if k.contains("constructor") { kind::CONSTRUCTOR } else if in_class { kind::METHOD } else { kind::FUNCTION };
                let params = n.child_by_field_name("parameters").or_else(|| {
                    let mut c = n.walk();
                    let found = n.named_children(&mut c).find(|y| y.kind() == "formal_parameter_list");
                    found
                });
                let mut name = self.one_line(nm);
                if k == "getter_signature" {
                    name = format!("get {name}");
                } else if k == "setter_signature" {
                    name = format!("set {name}");
                }
                Def::new(kd, name, Some(nm)).detail(params.map(|p| self.one_line(p)).unwrap_or_default())
            }
            _ => return None,
        })
    }

    fn css<'t>(&self, n: Node<'t>, k: &str, ctx: Ctx) -> Option<Def<'t>> {
        let _ = ctx;
        Some(match k {
            "rule_set" => {
                let sel = n.child_by_field_name("selectors").or_else(|| n.named_child(0))?;
                Def::new(kind::CLASS, self.one_line(sel), Some(sel)).container()
            }
            "media_statement" | "supports_statement" | "at_rule" | "keyframes_statement" | "document_statement" | "container_statement" | "layer_statement" => {
                // `@media (…)`: the header up to the block.
                let block = {
                    let mut c = n.walk();
                    let b = n.named_children(&mut c).find(|x| matches!(x.kind(), "block" | "keyframe_block_list"));
                    b
                };
                let head = self.span_text(n.start_byte(), block.map(|b| b.start_byte()).unwrap_or(n.end_byte()));
                if head.is_empty() {
                    return None;
                }
                let d = Def::new(kind::MODULE, head, None);
                if block.is_some() { d.container() } else { d }
            }
            "keyframe_block" => {
                let sel = n.named_child(0)?;
                Def::new(kind::CLASS, self.one_line(sel), Some(sel))
            }
            "mixin_statement" | "function_statement" => {
                let nm = n.child_by_field_name("name")?;
                Def::new(kind::FUNCTION, format!("@{} {}", if k == "mixin_statement" { "mixin" } else { "function" }, self.one_line(nm)), Some(nm)).container()
            }
            "declaration" => {
                // SCSS `$var: …` / Less `@var: …` at the top level only.
                let p = n.named_child(0)?;
                let t = self.one_line(p);
                if !(t.starts_with('$') || t.starts_with('@') || t.starts_with("--")) || n.parent().is_some_and(|x| x.kind() == "block") {
                    return None;
                }
                let v = self.span_text(p.end_byte(), n.end_byte());
                Def::new(kind::VARIABLE, t, Some(p)).detail(trunc(v.trim_start_matches(':').trim().trim_end_matches(';'), 40))
            }
            _ => return None,
        })
    }

    fn json<'t>(&self, n: Node<'t>, k: &str) -> Option<Def<'t>> {
        let (key, value) = match k {
            "pair" => (n.child_by_field_name("key")?, n.child_by_field_name("value")?),
            _ => {
                // An object or array inside an array: its index.
                if !matches!(k, "object" | "array") || n.parent().is_none_or(|p| p.kind() != "array") {
                    return None;
                }
                let p = n.parent()?;
                let mut c = p.walk();
                let idx = p.named_children(&mut c).position(|x| x.id() == n.id())?;
                let d = Def::new(if k == "object" { kind::OBJECT } else { kind::ARRAY }, idx.to_string(), None);
                return Some(d.container());
            }
        };
        let name = self.one_line(key).trim_matches('"').to_string();
        let (kd, container, detail) = match value.kind() {
            "object" => (kind::MODULE, true, String::new()),
            "array" => (kind::ARRAY, true, String::new()),
            "string" => (kind::STRING, false, trunc(&self.one_line(value), 40)),
            "number" => (kind::NUMBER, false, self.one_line(value)),
            "true" | "false" => (kind::BOOLEAN, false, self.one_line(value)),
            "null" => (kind::NULL, false, "null".into()),
            _ => (kind::KEY, false, String::new()),
        };
        let d = Def::new(kd, name, Some(key)).detail(detail);
        Some(if container { d.container() } else { d })
    }

    fn yaml<'t>(&self, n: Node<'t>, k: &str) -> Option<Def<'t>> {
        match k {
            "block_mapping_pair" | "flow_pair" => {
                let key = n.child_by_field_name("key")?;
                let value = n.child_by_field_name("value");
                let inner = value.and_then(|v| if v.kind() == "block_node" || v.kind() == "flow_node" { v.named_child(0) } else { Some(v) });
                let (kd, container, detail) = match inner.map(|v| v.kind()) {
                    Some("block_mapping" | "flow_mapping") => (kind::MODULE, true, String::new()),
                    Some("block_sequence" | "flow_sequence") => (kind::ARRAY, true, String::new()),
                    Some(_) => (kind::KEY, false, value.map(|v| trunc(&self.one_line(v), 40)).unwrap_or_default()),
                    None => (kind::KEY, false, String::new()),
                };
                let d = Def::new(kd, self.one_line(key), Some(key)).detail(detail);
                Some(if container { d.container() } else { d })
            }
            "block_sequence_item" => {
                // `- name: Build` → "Build"; a scalar item is not listed.
                let map = n.named_child(0).filter(|b| b.kind() == "block_node").and_then(|b| b.named_child(0)).filter(|m| m.kind() == "block_mapping")?;
                let first = map.named_child(0)?;
                let label = match (first.child_by_field_name("key"), first.child_by_field_name("value")) {
                    (Some(_), Some(v)) if !v.kind().starts_with("block") || v.named_child(0).is_some_and(|x| !x.kind().starts_with("block_")) => trunc(&self.one_line(v), 48),
                    (Some(k), _) => self.one_line(k),
                    _ => return None,
                };
                Some(Def::new(kind::OBJECT, format!("- {label}"), None).container())
            }
            _ => None,
        }
    }

    fn toml<'t>(&self, n: Node<'t>, k: &str) -> Option<Def<'t>> {
        match k {
            "table" | "table_array_element" => {
                let key = n.named_child(0)?;
                let d = Def::new(if k == "table" { kind::MODULE } else { kind::ARRAY }, self.one_line(key), Some(key));
                Some(d.container())
            }
            "pair" => {
                let key = n.named_child(0)?;
                let value = n.named_child(1);
                let kd = match value.map(|v| v.kind()) {
                    Some("inline_table") => kind::OBJECT,
                    Some("array") => kind::ARRAY,
                    Some("string") => kind::STRING,
                    Some("integer" | "float") => kind::NUMBER,
                    Some("boolean") => kind::BOOLEAN,
                    _ => kind::KEY,
                };
                Some(Def::new(kd, self.one_line(key), Some(key)).detail(value.map(|v| trunc(&self.one_line(v), 40)).unwrap_or_default()))
            }
            _ => None,
        }
    }

    fn markup<'t>(&self, n: Node<'t>, k: &str) -> Option<Def<'t>> {
        if !matches!(k, "element" | "script_element" | "style_element" | "template_element") {
            return None;
        }
        let tag = n.named_child(0).filter(|t| matches!(t.kind(), "start_tag" | "self_closing_tag"))?;
        let name_node = tag.named_child(0)?;
        let mut name = self.one_line(name_node);
        let mut c = tag.walk();
        for a in tag.named_children(&mut c).filter(|a| a.kind() == "attribute") {
            let an = a.named_child(0).map(|x| self.one_line(x)).unwrap_or_default();
            let av = a.named_child(1).map(|x| self.one_line(x).trim_matches(['"', '\'']).to_string()).unwrap_or_default();
            if an == "id" && !av.is_empty() {
                name.push('#');
                name.push_str(&av);
            } else if an == "class" {
                if let Some(first) = av.split_whitespace().next() {
                    name.push('.');
                    name.push_str(first);
                }
            }
        }
        Some(Def::new(kind::FIELD, name, Some(name_node)).container())
    }

    /// Symbols of `<script>` / `<style>` blocks (and Astro frontmatter),
    /// parsed in their own language over just their range.
    fn embedded(&mut self, root: Node) {
        let mut blocks: Vec<(Lang, usize, usize, Option<u32>)> = Vec::new();
        if self.lang == Lang::Astro {
            let text = self.src.to_string();
            if let Some((s, e)) = crate::syntax::astro_frontmatter(&text) {
                blocks.push((Lang::Ts, s, e, None));
            }
        }
        let mut stack = vec![root];
        while let Some(n) = stack.pop() {
            let mut c = n.walk();
            for ch in n.named_children(&mut c) {
                match ch.kind() {
                    "script_element" | "style_element" => {
                        let tag = ch.named_child(0).map(|t| self.text(t)).unwrap_or_default();
                        let lang_attr = tag.find("lang=").map(|i| tag[i + 5..].trim_start_matches(['"', '\'']).chars().take_while(|c| c.is_alphanumeric()).collect::<String>());
                        let lang = if ch.kind() == "script_element" {
                            match lang_attr.as_deref() {
                                Some("ts" | "typescript") => Lang::Ts,
                                Some("tsx") => Lang::Tsx,
                                _ => if self.lang == Lang::Html { Lang::Js } else { Lang::Ts },
                            }
                        } else {
                            match lang_attr.as_deref() {
                                Some("scss" | "sass") => Lang::Scss,
                                Some("less") => Lang::Less,
                                _ => Lang::Css,
                            }
                        };
                        let raw = {
                            let mut c2 = ch.walk();
                            let r = ch.named_children(&mut c2).find(|x| x.kind() == "raw_text");
                            r
                        };
                        if let Some(raw) = raw {
                            let start = ch.start_byte();
                            let parent = self.syms.iter().position(|s| s.start == self.pos(start)).map(|i| i as u32);
                            blocks.push((lang, raw.start_byte(), raw.end_byte(), parent));
                        }
                    }
                    _ if ch.child_count() > 0 => stack.push(ch),
                    _ => {}
                }
            }
        }
        for (lang, s, e, parent) in blocks.into_iter().take(16) {
            if e <= s || e - s > 512 * 1024 {
                continue;
            }
            let mut p = Parser::new();
            if p.set_language(&crate::syntax::language(lang)).is_err() {
                continue;
            }
            let pt = |b: usize| {
                let line = self.src.byte_to_line(b);
                Point { row: line, column: b - self.src.line_to_byte(line) }
            };
            let range = tree_sitter::Range { start_byte: s, end_byte: e, start_point: pt(s), end_point: pt(e) };
            if p.set_included_ranges(&[range]).is_err() {
                continue;
            }
            let src = self.src;
            let Some(tree) = p.parse_with_options(&mut |at: usize, _: Point| rp::bytes_at(src, at), None, None) else { continue };
            let depth = parent.and_then(|i| self.syms.get(i as usize)).map_or(0, |s| s.depth + 1);
            let mut sub = Cx { lang, src: self.src, syms: Vec::new(), folds: Vec::new(), file_name: self.file_name };
            sub.visit(tree.root_node(), None, 0, Ctx::default(), 0);
            let base = self.syms.len() as u32;
            for mut s in sub.syms {
                s.depth += depth;
                s.parent = s.parent.map(|p| p + base).or(parent);
                self.syms.push(s);
            }
            self.folds.extend(sub.folds);
        }
    }
}

fn is_upper_const(name: &str) -> bool {
    name.chars().any(|c| c.is_ascii_uppercase()) && name.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

/// Whitespace runs as one space, cut to `max` chars with `…`.
fn collapse(s: &str, max: usize) -> String {
    let mut out = String::with_capacity(s.len().min(max + 4));
    let mut space = false;
    for c in s.chars() {
        if c.is_whitespace() {
            space = !out.is_empty();
            continue;
        }
        if space {
            out.push(' ');
            space = false;
        }
        out.push(c);
    }
    trunc(&out, max)
}

fn trunc(s: &str, max: usize) -> String {
    if s.chars().count() > max {
        format!("{}…", s.chars().take(max.saturating_sub(1)).collect::<String>())
    } else {
        s.to_string()
    }
}

// --------------------------------------------------------------- folds

/// Nesting level (1 = outermost) of each fold range in `ranges` (sorted by
/// header).
pub fn fold_levels(ranges: &[(u32, u32)]) -> Vec<u32> {
    let mut out = Vec::with_capacity(ranges.len());
    let mut stack: Vec<u32> = Vec::new();
    for &(h, e) in ranges {
        while let Some(&end) = stack.last() {
            if h > end {
                stack.pop();
            } else {
                break;
            }
        }
        out.push(stack.len() as u32 + 1);
        stack.push(e);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_placeholders_get_the_name_the_line_gives() {
        assert_eq!(placeholder_name("<unknown>", "module.exports = {").as_deref(), Some("module.exports"));
        assert_eq!(placeholder_name("<function>", "exports.run = function () {").as_deref(), Some("exports.run"));
        assert_eq!(placeholder_name("<unknown>", "export default {").as_deref(), Some("default"));
        assert_eq!(placeholder_name("<class>", "  (class {})").as_deref(), Some("(anonymous)"));
        assert_eq!(placeholder_name("<unknown>", "if (a == b) {").as_deref(), Some("(anonymous)"));
        assert_eq!(placeholder_name("run", "module.exports = {"), None);
    }

    fn names(o: &Outline) -> String {
        o.describe(200)
    }

    /// The outline's `test` flags and the run marks (`runnables.rs`) name
    /// the same tests (the marks also have suites and entry points).
    #[test]
    fn tests_agree_with_run_marks() {
        let cases: &[(&str, &str)] = &[
            ("test_more.py", "import unittest\n\nclass CalcTests(unittest.TestCase):\n    def test_x(self):\n        pass\n    def helper(self):\n        pass\n\nclass TestPlain:\n    def test_y(self):\n        pass\n\n@pytest.mark.parametrize('a', [1])\ndef test_p(a):\n    pass\n\nasync def test_async():\n    pass\n"),
            ("lib.rs", "#[cfg(test)]\nmod tests {\n    #[tokio::test(flavor = \"multi_thread\")]\n    async fn a() {}\n    #[test_case(1)]\n    fn b(x: u8) {}\n    #[quickcheck]\n    fn c() {}\n    #[test]\n    #[ignore]\n    fn d() {}\n    #[rstest]\n    fn e() {}\n    #[bench]\n    fn f(b: &mut Bencher) {}\n    fn helper() {}\n}\n"),
            ("a.test.js", "describe('s', () => {\n  specify('sp', () => {});\n  xtest('xt', () => {});\n  test.only('on', () => {});\n  it.skip('sk', () => {});\n  test.each([1])('ea %i', () => {});\n  fit('fi', () => {});\n});\n"),
            ("x_test.go", "package x\n\nimport \"testing\"\n\nfunc TestHelper() {}\nfunc TestA(t *testing.T) {}\nfunc Testable(t *testing.T) {}\nfunc ExampleA() {}\nfunc FuzzA(f *testing.F) {}\nfunc Test_b(t *testing.T) {}\nfunc BenchmarkA(b *testing.B) {}\n"),
        ];
        for (name, text) in cases {
            let p = std::path::PathBuf::from("/p").join(name);
            let o = outline_of(Lang::from_path(&p).unwrap(), text, name);
            let ours: Vec<u32> = o.symbols.iter().filter(|s| s.test).map(|s| s.start.0).collect();
            let marks: Vec<u32> = crate::runnables::detect(crate::runnables::lang_of(&p).unwrap(), text)
                .iter()
                .filter(|r| matches!(r.kind, crate::runnables::RKind::Test | crate::runnables::RKind::Bench))
                .map(|r| r.line)
                .collect();
            assert_eq!(ours, marks, "{name}: {}", names(&o));
        }
    }

    #[test]
    fn rust_outline_nests_and_marks_tests() {
        let src = "use std::fmt;\n\nconst MAX: usize = 3;\n\npub struct Point {\n    x: i32,\n    y: i32,\n}\n\nimpl Point {\n    pub fn new(x: i32) -> Self {\n        Point { x, y: 0 }\n    }\n}\n\nenum E { A, B }\n\ntrait T {\n    fn t(&self);\n}\n\nfn main() {\n    fn inner() {}\n    let x = 1;\n}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn works() {}\n}\n";
        let o = outline_of(Lang::Rust, src, "main.rs");
        assert_eq!(
            names(&o),
            "const MAX@3, struct Point@5{field x@6, field y@7}, object impl Point@10{method new@11}, enum E@16{member A@16, member B@16}, interface T@18{method t@19}, fn main@22{fn inner@23}, mod tests@28{fn works@30!}"
        );
        // Detail: the signature after the name.
        let new = o.symbols.iter().find(|s| s.name == "new").unwrap();
        assert_eq!(new.detail, "(x: i32) -> Self");
        // Folds: bodies, with the closing brace left shown.
        assert!(o.folds.contains(&(4, 6)), "{:?}", o.folds);
        assert!(o.folds.contains(&(9, 12)), "{:?}", o.folds);
        // Path at a line inside `new`.
        let path: Vec<&str> = o.path_at(11).iter().map(|&i| o.symbols[i].name.as_str()).collect();
        assert_eq!(path, ["impl Point", "new"]);
        assert_eq!(o.siblings(o.innermost_at(11).unwrap()).len(), 1);
        // Next / previous symbol from line 12 (0-based 11).
        assert_eq!(o.symbols[o.neighbour(11, true).unwrap()].name, "E");
        assert_eq!(o.symbols[o.neighbour(10, false).unwrap()].name, "impl Point");
    }

    #[test]
    fn typescript_outline() {
        let src = "import x from 'y';\nexport const LIMIT = 3;\nlet count = 0;\nexport interface Shape {\n  area(): number;\n  name: string;\n}\ntype Id = string;\nexport class Square implements Shape {\n  name = 'sq';\n  constructor(private s: number) {}\n  area(): number {\n    const inner = 2;\n    return this.s * this.s;\n  }\n  static make = (n: number) => new Square(n);\n}\nexport function total(xs: Shape[]): number {\n  const helper = (a: number) => a;\n  return 0;\n}\nenum Color { Red, Green = 2 }\nnamespace NS {\n  export function f() {}\n}\n";
        let o = outline_of(Lang::Ts, src, "a.ts");
        assert_eq!(
            names(&o),
            "const LIMIT@2, var count@3, interface Shape@4{method area@5, prop name@6}, type Id@8, class Square@9{prop name@10, ctor constructor@11, method area@12, method make@16}, fn total@18{fn helper@19}, enum Color@22{member Red@22, member Green@22}, ns NS@23{fn f@24}"
        );
        assert_eq!(o.symbols.iter().find(|s| s.name == "total").unwrap().detail, "(xs: Shape[]): number");
    }

    #[test]
    fn javascript_tests_and_tsx() {
        let src = "describe('math', () => {\n  it('adds', () => {\n    expect(1 + 1).toBe(2);\n  });\n  test.each([1])('each %i', (n) => {\n  });\n});\nfunction App() {\n  return <div>hi</div>;\n}\n";
        let o = outline_of(Lang::Tsx, src, "a.test.tsx");
        assert_eq!(names(&o), "fn describe math@1{fn it adds@2!, fn test each %i@5!}, fn App@8");
    }

    #[test]
    fn python_outline() {
        let src = "import os\nMAX = 3\nname = 'x'\n\nclass Dog(Animal):\n    legs = 4\n    def __init__(self, n):\n        self.n = n\n    @property\n    def bark(self) -> str:\n        def inner():\n            pass\n        return 'w'\n\ndef test_dog():\n    x = 1\n    assert x\n";
        let o = outline_of(Lang::Python, src, "test_dog.py");
        assert_eq!(names(&o), "const MAX@2, var name@3, class Dog@5{prop legs@6, ctor __init__@7, method bark@10{fn inner@11}}, fn test_dog@15!");
        assert_eq!(o.symbols.iter().find(|s| s.name == "bark").unwrap().detail, "(self) -> str");
        // The class body folds to its end (no closing line in Python); a
        // method's header folds its own body, not the rest of the class.
        assert!(o.folds.contains(&(4, 12)), "{:?}", o.folds);
        assert!(o.folds.contains(&(6, 7)), "{:?}", o.folds);
    }

    #[test]
    fn go_outline() {
        let src = "package main\n\nconst Max = 3\n\ntype Shape interface {\n\tArea() float64\n}\n\ntype Sq struct {\n\tS float64\n}\n\nfunc (s *Sq) Area() float64 {\n\treturn s.S * s.S\n}\n\nfunc TestArea(t *testing.T) {\n}\n";
        let o = outline_of(Lang::Go, src, "sq_test.go");
        assert_eq!(names(&o), "const Max@3, interface Shape@5{method Area@6}, struct Sq@9{field S@10}, method Area@13, fn TestArea@17!");
    }

    #[test]
    fn c_and_cpp_outline() {
        let src = "#define N 3\ntypedef struct { int a; } P;\nstruct S {\n  int x;\n};\nint add(int a, int b);\nint main(void) {\n  return 0;\n}\n";
        let o = outline_of(Lang::C, src, "a.c");
        assert_eq!(names(&o), "const N@1, struct P@2{field a@2}, struct S@3{field x@4}, fn add@6, fn main@7");
        let cpp = "namespace ns {\nclass A {\npublic:\n  void f();\n  int g() { return 1; }\n};\n}\nvoid ns::A::f() {}\n";
        let o = outline_of(Lang::Cpp, cpp, "a.cpp");
        assert_eq!(names(&o), "ns ns@1{class A@2{method f@4, method g@5}}, method ns::A::f@8");
    }

    #[test]
    fn markup_and_data_outlines() {
        let md = "# Title\n\nText\n\n## Install\n\nmore\n\n### Deep\n\n## Use\n";
        let o = outline_of(Lang::Markdown, md, "README.md");
        assert_eq!(names(&o), "heading Title@1{heading Install@5{heading Deep@9}, heading Use@11}");
        // A section folds whole (its last line is text, not a closer).
        assert!(o.folds.iter().any(|f| f.0 == 4), "{:?}", o.folds);

        let css = ".a, .b {\n  color: red;\n}\n@media (max-width: 600px) {\n  .c { color: blue; }\n}\n";
        let o = outline_of(Lang::Css, css, "a.css");
        assert_eq!(names(&o), "class .a, .b@1, mod @media (max-width: 600px)@4{class .c@5}");

        let json = "{\n  \"name\": \"x\",\n  \"scripts\": {\n    \"build\": \"tsc\"\n  },\n  \"list\": [ { \"a\": 1 } ]\n}\n";
        let o = outline_of(Lang::Json, json, "package.json");
        assert_eq!(names(&o), "heading name@2, mod scripts@3{heading build@4}, array list@6{object 0@6{value a@6}}");

        let yaml = "name: CI\non:\n  push:\n    branches: [main]\njobs:\n  build:\n    steps:\n      - name: Checkout\n        uses: x\n";
        let o = outline_of(Lang::Yaml, yaml, "ci.yml");
        assert!(names(&o).starts_with("key name@1, mod on@2{mod push@3{array branches@4}}, mod jobs@5{mod build@6{array steps@7{object - Checkout@8{"), "{}", names(&o));

        let toml = "title = \"x\"\n[package]\nname = \"a\"\n[[bin]]\nname = \"b\"\n";
        let o = outline_of(Lang::Toml, toml, "Cargo.toml");
        assert_eq!(names(&o), "heading title@1, mod package@2{heading name@3}, array bin@4{heading name@5}");

        let sh = "X=1\nfoo() {\n  local y=2\n}\n";
        let o = outline_of(Lang::Bash, sh, "a.sh");
        assert_eq!(names(&o), "const X@1, fn foo@2");

        let html = "<html>\n<body id=\"main\">\n  <div class=\"a b\">x</div>\n  <script>\n    function hi() {}\n  </script>\n</body>\n</html>\n";
        let o = outline_of(Lang::Html, html, "a.html");
        assert_eq!(names(&o), "field html@1{field body#main@2{field div.a@3, field script@4{fn hi@5}}}");
    }

    #[test]
    fn scss_and_dart_outline() {
        let scss = "$main: red;\n.a {\n  .b { color: $main; }\n}\n@mixin m($x) {\n  color: $x;\n}\n";
        let o = outline_of(Lang::Scss, scss, "a.scss");
        assert_eq!(names(&o), "var $main@1, class .a@2{class .b@3}, fn @mixin m@5");
        let dart = "class A {\n  int x = 1;\n  void f() {}\n}\nvoid main() {}\n";
        let o = outline_of(Lang::Dart, dart, "a.dart");
        assert_eq!(names(&o), "class A@1{prop x@2, method f@3}, fn main@5");
    }

    #[test]
    fn incremental_reparse_matches_a_fresh_one() {
        let mut cache = TreeCache::default();
        let a = "fn a() {}\nfn b() {}\n";
        let o1 = cache.outline(Job { uri: "u".into(), lang: Lang::Rust, version: 1, text: Rope::from_str(a), file_name: "x.rs".into(), tree: None });
        assert_eq!(names(&o1), "fn a@1, fn b@2");
        let b = "fn a() {}\nfn zed() {}\nfn b() {}\n";
        let o2 = cache.outline(Job { uri: "u".into(), lang: Lang::Rust, version: 2, text: Rope::from_str(b), file_name: "x.rs".into(), tree: None });
        assert_eq!(names(&o2), "fn a@1, fn zed@2, fn b@3");
        assert_eq!(o2.version, 2);
        assert_eq!(names(&o2), names(&outline_of(Lang::Rust, b, "x.rs")));
    }

    #[test]
    fn server_symbols_parse_and_merge() {
        let v = serde_json::json!([
            {"name": "Square", "kind": 5, "detail": "class", "range": {"start": {"line": 0, "character": 0}, "end": {"line": 4, "character": 1}},
             "selectionRange": {"start": {"line": 0, "character": 6}, "end": {"line": 0, "character": 12}},
             "children": [{"name": "area", "kind": 6, "detail": "(): number", "range": {"start": {"line": 1, "character": 2}, "end": {"line": 3, "character": 3}}, "selectionRange": {"start": {"line": 1, "character": 2}, "end": {"line": 1, "character": 6}}}]}
        ]);
        let s = from_lsp(&v, &|_| None);
        assert_eq!(s.len(), 2);
        assert_eq!((s[1].parent, s[0].next, s[1].depth), (Some(0), 2, 1));
        // Tree-sitter outline of a newer version (a line added on top).
        let ts = outline_of(Lang::Ts, "\nclass Square {\n  area() {\n    return 1;\n  }\n}\n", "a.ts");
        let m = merge(&ts, &s);
        assert_eq!(m.source, Source::Merged);
        let area = m.symbols.iter().find(|x| x.name == "area").unwrap();
        assert_eq!((area.sel.0, area.detail.as_str()), (2, "(): number"));
        // Flat SymbolInformation answers are nested by range.
        let flat = serde_json::json!([
            {"name": "A", "kind": 5, "location": {"uri": "u", "range": {"start": {"line": 0, "character": 0}, "end": {"line": 5, "character": 0}}}},
            {"name": "f", "kind": 6, "location": {"uri": "u", "range": {"start": {"line": 1, "character": 0}, "end": {"line": 2, "character": 0}}}},
            {"name": "g", "kind": 12, "location": {"uri": "u", "range": {"start": {"line": 7, "character": 0}, "end": {"line": 8, "character": 0}}}}
        ]);
        let s = from_lsp(&flat, &|_| None);
        assert_eq!(s.iter().map(|x| (x.name.as_str(), x.depth)).collect::<Vec<_>>(), [("A", 0), ("f", 1), ("g", 0)]);
        assert_eq!(s[0].next, 2);
    }

    #[test]
    #[ignore]
    fn print_trees() {
        for (lang, src) in [(Lang::Dart, "class A {\n  int x = 1;\n  void f() {}\n}\nvoid main() {}\n"), (Lang::Scss, "$main: red;\n.a {\n  .b { color: $main; }\n}\n@mixin m($x) {\n  color: $x;\n}\n")] {
            let mut p = Parser::new();
            p.set_language(&crate::syntax::language(lang)).unwrap();
            let t = p.parse(src, None).unwrap();
            eprintln!("{lang:?}: {}", t.root_node().to_sexp());
            eprintln!("{}", outline_of(lang, src, "x").describe(50));
        }
    }

    #[test]
    fn fold_levels_nest() {
        assert_eq!(fold_levels(&[(0, 10), (1, 4), (2, 3), (6, 9), (12, 14)]), [1, 2, 3, 2, 1]);
    }

    #[test]
    fn large_file_outline_is_fast_enough() {
        let src: String = (0..20_000).map(|i| if i % 5 == 0 { format!("pub fn f{i}(a: &str) -> usize {{\n") } else if i % 5 == 4 { "}\n".to_string() } else { format!("    let x{i} = a.len() + {i};\n") }).collect();
        let t = std::time::Instant::now();
        let o = outline_of(Lang::Rust, &src, "big.rs");
        assert_eq!(o.symbols.len(), 4000);
        // Generous: the debug build on a busy machine.
        assert!(t.elapsed() < std::time::Duration::from_secs(5), "{:?}", t.elapsed());
        let t = std::time::Instant::now();
        for l in 0..20_000 {
            let _ = o.path_at(l);
        }
        assert!(t.elapsed() < std::time::Duration::from_secs(2), "{:?}", t.elapsed());
    }
}
