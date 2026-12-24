//! Structural search and replace: find code by the shape of its syntax tree
//! instead of its text, and rewrite it from a template.
//!
//! A pattern is code in the target language with metavariables in it:
//! `$NAME` matches exactly one syntax node and captures it, `$$$NAME` zero or
//! more sibling nodes (arguments, statements, parameters), `$_` and `$$$`
//! match without capturing, and a name used twice must match the same code
//! both times. Names are upper case (`$MSG`, `$A1`), so `$el` or `$scope` in
//! JavaScript stay ordinary identifiers.
//!
//! How a pattern is matched: each metavariable is swapped for a placeholder
//! identifier every supported grammar accepts (`__SSR0__`), the result is
//! parsed with the target language's grammar (inside a small wrapper such as
//! a function body when the language only allows statements there), and the
//! node covering exactly the pattern's text is turned into a [`PNode`] tree.
//! A file is matched by walking its syntax tree and comparing node kinds and
//! leaf text, binding metavariables as it goes. Comments, whitespace and
//! layout play no part; a `;`/`,` the pattern has and the code lacks (or the
//! reverse) is forgiven, so `foo(a, b,)` and semicolon-free JavaScript match.
//!
//! A match can be narrowed by a relation to a second pattern: `inside` /
//! `not inside` (some enclosing node matches it) and `has` / `not has` (some
//! node within the match matches it). They share metavariables with the main
//! pattern, so `$X` in both must be the same code.
//!
//! A replacement template uses the captures (`$MSG`, `$$$ARGS`) and gets the
//! captured source text verbatim. Template lines after the first are indented
//! to the match's line, and a multi-line capture is re-indented to where it
//! lands. A match inside another match's capture is rewritten there first, so
//! `foo($A) → bar($A)` turns `foo(foo(1))` into `bar(bar(1))`.

use std::collections::HashMap;
use std::ops::Range;

use tree_sitter::{Language, Node, Parser, Tree};

use crate::syntax::Lang;

// ------------------------------------------------------------ languages

/// The languages a pattern can be written in, as the user picks them (one
/// family can cover several grammars: TypeScript is `.ts` and `.tsx`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Family {
    JavaScript,
    TypeScript,
    Python,
    Rust,
    Go,
    C,
    Cpp,
    Dart,
    Css,
    Scss,
    Less,
    Bash,
}

impl Family {
    pub const ALL: [Family; 12] = [
        Family::JavaScript,
        Family::TypeScript,
        Family::Python,
        Family::Rust,
        Family::Go,
        Family::C,
        Family::Cpp,
        Family::Dart,
        Family::Css,
        Family::Scss,
        Family::Less,
        Family::Bash,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Family::JavaScript => "JavaScript",
            Family::TypeScript => "TypeScript",
            Family::Python => "Python",
            Family::Rust => "Rust",
            Family::Go => "Go",
            Family::C => "C",
            Family::Cpp => "C++",
            Family::Dart => "Dart",
            Family::Css => "CSS",
            Family::Scss => "SCSS",
            Family::Less => "Less",
            Family::Bash => "Shell",
        }
    }

    /// Chip label in the language row.
    pub fn short(self) -> &'static str {
        match self {
            Family::JavaScript => "JS",
            Family::TypeScript => "TS",
            other => other.label(),
        }
    }

    /// The grammars this family's files are parsed with.
    pub fn langs(self) -> &'static [Lang] {
        match self {
            Family::JavaScript => &[Lang::Js],
            Family::TypeScript => &[Lang::Ts, Lang::Tsx],
            Family::Python => &[Lang::Python],
            Family::Rust => &[Lang::Rust],
            Family::Go => &[Lang::Go],
            Family::C => &[Lang::C],
            Family::Cpp => &[Lang::Cpp],
            Family::Dart => &[Lang::Dart],
            Family::Css => &[Lang::Css],
            Family::Scss => &[Lang::Scss],
            Family::Less => &[Lang::Less],
            Family::Bash => &[Lang::Bash],
        }
    }

    pub fn of(lang: Lang) -> Option<Family> {
        Family::ALL.into_iter().find(|f| f.langs().contains(&lang))
    }

    /// `js`, `typescript`, `py`, `c++`… (the harness and tests name
    /// languages this way).
    pub fn from_name(name: &str) -> Option<Family> {
        let n = name.trim().to_ascii_lowercase();
        Family::ALL.into_iter().find(|f| f.label().eq_ignore_ascii_case(&n) || f.short().eq_ignore_ascii_case(&n)).or(match n.as_str() {
            "ts" | "tsx" => Some(Family::TypeScript),
            "js" | "jsx" => Some(Family::JavaScript),
            "py" => Some(Family::Python),
            "rs" => Some(Family::Rust),
            "golang" => Some(Family::Go),
            "cpp" | "cxx" => Some(Family::Cpp),
            "sh" | "bash" | "zsh" => Some(Family::Bash),
            _ => None,
        })
    }
}

/// The tree-sitter grammar of a language structural search supports.
pub fn ts_language(lang: Lang) -> Option<Language> {
    Some(match lang {
        Lang::Rust => tree_sitter_rust::LANGUAGE.into(),
        Lang::Js => tree_sitter_javascript::LANGUAGE.into(),
        Lang::Ts => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
        Lang::Tsx => tree_sitter_typescript::LANGUAGE_TSX.into(),
        Lang::Python => tree_sitter_python::LANGUAGE.into(),
        Lang::Go => tree_sitter_go::LANGUAGE.into(),
        Lang::C => tree_sitter_c::LANGUAGE.into(),
        Lang::Cpp => tree_sitter_cpp::LANGUAGE.into(),
        Lang::Dart => tree_sitter_dart::LANGUAGE.into(),
        Lang::Css => tree_sitter_css::LANGUAGE.into(),
        Lang::Scss => tree_sitter_scss::language(),
        Lang::Less => tree_sitter_less::language(),
        Lang::Bash => tree_sitter_bash::LANGUAGE.into(),
        _ => return None,
    })
}

/// Code a pattern is parsed inside of, tried in order: the first that parses
/// cleanly wins. Languages that only allow declarations at the top level
/// try a function body first (so `foo($A)` is a call, not a declaration).
fn wrappers(lang: Lang) -> &'static [(&'static str, &'static str)] {
    match lang {
        Lang::Js | Lang::Ts | Lang::Tsx => &[("", ""), ("class __SsrW {\n", "\n}")],
        Lang::Rust => &[("fn __ssr_w() {\n", "\n}"), ("", ""), ("fn __ssr_w() { match __ssr_x {\n", "\n} }"), ("type __SsrW = ", ";")],
        Lang::Go => &[("func __ssrW() {\n", "\n}"), ("", "")],
        Lang::C | Lang::Cpp => &[("void __ssr_w(void) {\n", "\n}"), ("void __ssr_w(void) {\n", ";\n}"), ("", "")],
        Lang::Dart => &[("void __ssrW() {\n", "\n}"), ("void __ssrW() {\n", ";\n}"), ("", "")],
        Lang::Css | Lang::Scss | Lang::Less => &[("", ""), ("a {\n", "\n}")],
        _ => &[("", "")],
    }
}

pub fn parse(parser: &mut Parser, lang: Lang, src: &str) -> Option<Tree> {
    parser.set_language(&ts_language(lang)?).ok()?;
    parser.parse(src, None)
}

// ------------------------------------------------------------ metavariables

/// One `$NAME` / `$$$NAME` / `$_` / `$$$` in a pattern or template.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MetaVar {
    /// `None` for `$_` / `$$$` (match without capturing).
    pub name: Option<String>,
    pub multi: bool,
}

fn is_name(s: &str) -> bool {
    let mut cs = s.chars();
    matches!(cs.next(), Some(c) if c.is_ascii_uppercase() || c == '_') && cs.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

/// The metavariables in `text`, with their byte ranges, in order.
pub fn scan_metavars(text: &str) -> Vec<(Range<usize>, MetaVar)> {
    let b = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'$' {
            i += 1;
            continue;
        }
        let multi = text[i..].starts_with("$$$");
        let name_at = if multi { i + 3 } else { i + 1 };
        let mut j = name_at;
        while j < b.len() && (b[j].is_ascii_alphanumeric() || b[j] == b'_') {
            j += 1;
        }
        let word = &text[name_at..j];
        if (multi && word.is_empty()) || is_name(word) {
            let name = (word != "_" && !word.is_empty()).then(|| word.to_string());
            out.push((i..j, MetaVar { name, multi }));
            i = j;
        } else {
            // `$el`, `$(`, `$$`: ordinary text.
            i = if multi { i + 3 } else { i + 1 };
        }
    }
    out
}

/// Names captured by `pattern` (sorted, without `$_`).
pub fn defined_names(pattern: &str) -> Vec<String> {
    let mut v: Vec<String> = scan_metavars(pattern).into_iter().filter_map(|(_, m)| m.name).collect();
    v.sort();
    v.dedup();
    v
}

fn placeholder(i: usize) -> String {
    format!("__SSR{i}__")
}

fn placeholder_index(text: &str) -> Option<usize> {
    text.strip_prefix("__SSR")?.strip_suffix("__")?.parse().ok()
}

/// A pattern with its metavariables swapped for placeholders.
struct Substituted {
    text: String,
    vars: Vec<MetaVar>,
    /// Byte offset in `text` → byte offset in the original pattern.
    map: Vec<usize>,
}

fn substitute(pattern: &str) -> Substituted {
    let mut text = String::with_capacity(pattern.len() + 16);
    let mut map = Vec::with_capacity(pattern.len() + 16);
    let mut vars = Vec::new();
    let mut at = 0;
    for (range, mv) in scan_metavars(pattern) {
        for (k, ch) in pattern[at..range.start].char_indices() {
            for _ in 0..ch.len_utf8() {
                map.push(at + k);
            }
            text.push(ch);
        }
        let ph = placeholder(vars.len());
        for _ in 0..ph.len() {
            map.push(range.start);
        }
        text.push_str(&ph);
        vars.push(mv);
        at = range.end;
    }
    for (k, ch) in pattern[at..].char_indices() {
        for _ in 0..ch.len_utf8() {
            map.push(at + k);
        }
        text.push(ch);
    }
    map.push(pattern.len());
    Substituted { text, vars, map }
}

/// Remove the indentation every non-blank line shares (a pattern pasted from
/// indented code).
fn dedent(text: &str) -> String {
    let common = text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.len() - l.trim_start_matches([' ', '\t']).len())
        .min()
        .unwrap_or(0);
    if common == 0 {
        return text.to_string();
    }
    text.lines().map(|l| if l.len() >= common { &l[common..] } else { l.trim_start() }).collect::<Vec<_>>().join("\n")
}

// ------------------------------------------------------------ patterns

/// A pattern turned into a tree that does not borrow its parse.
#[derive(Clone, Debug)]
pub enum PNode {
    /// A metavariable: `name` indexes the query's name table.
    Var { name: Option<u16>, multi: bool },
    /// A token. Anonymous ones (`(`, `if`) compare by kind only.
    Leaf { kind: u16, named: bool, text: String },
    Tree { kind: u16, children: Vec<PNode> },
}

impl PNode {
    fn is_var(&self) -> bool {
        matches!(self, PNode::Var { .. })
    }
    fn kind(&self) -> Option<u16> {
        match self {
            PNode::Var { .. } => None,
            PNode::Leaf { kind, .. } | PNode::Tree { kind, .. } => Some(*kind),
        }
    }
}

#[derive(Clone, Debug)]
pub enum Root {
    One(PNode),
    /// Several statements in a row.
    Seq(Vec<PNode>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Relation {
    Inside,
    NotInside,
    Has,
    NotHas,
}

impl Relation {
    pub const ALL: [Relation; 4] = [Relation::Inside, Relation::NotInside, Relation::Has, Relation::NotHas];
    pub fn label(self) -> &'static str {
        match self {
            Relation::Inside => "inside",
            Relation::NotInside => "not inside",
            Relation::Has => "has",
            Relation::NotHas => "not has",
        }
    }
    pub fn from_name(s: &str) -> Option<Relation> {
        let s: String = s.chars().filter(|c| c.is_ascii_alphabetic()).collect::<String>().to_ascii_lowercase();
        Relation::ALL.into_iter().find(|r| r.label().replace(' ', "") == s)
    }
    fn positive(self) -> bool {
        matches!(self, Relation::Inside | Relation::Has)
    }
}

/// Token kinds that are interchangeable or forgivable in one grammar.
#[derive(Clone, Copy, Debug, Default)]
struct Seps {
    semi: u16,
    newline: u16,
    comma: u16,
}

impl Seps {
    fn of(lang: &Language) -> Seps {
        let id = |s: &str| lang.id_for_node_kind(s, false);
        Seps { semi: id(";"), newline: id("\n"), comma: id(",") }
    }
    fn is_term(&self, k: u16) -> bool {
        k != 0 && (k == self.semi || k == self.newline)
    }
    fn same(&self, a: u16, b: u16) -> bool {
        a == b || (self.is_term(a) && self.is_term(b))
    }
    fn is_sep_kind(&self, k: u16) -> bool {
        k != 0 && (k == self.semi || k == self.newline || k == self.comma)
    }
    fn is_sep(&self, n: Node) -> bool {
        !n.is_named() && self.is_sep_kind(n.kind_id())
    }
    fn is_sep_p(&self, p: &PNode) -> bool {
        matches!(p, PNode::Leaf { kind, named: false, .. } if self.is_sep_kind(*kind))
    }
}

/// A query compiled for one grammar.
#[derive(Clone, Debug)]
pub struct LangPattern {
    pub lang: Lang,
    pub root: Root,
    pub constraint: Option<(Relation, PNode)>,
    /// The pattern was a statement with a trailing `;` that was dropped to
    /// match the expression inside: a template's trailing `;` goes too.
    pub strip_semi: bool,
    /// Text every matching file must contain (identifiers and keywords of
    /// the pattern), checked before parsing.
    pub literals: Vec<String>,
    /// Pattern tokens to search from (see `find_matches`).
    anchors: Vec<(String, usize)>,
    seps: Seps,
}

/// What the user asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Query {
    pub pattern: String,
    pub relation: Relation,
    /// Empty = no constraint.
    pub constraint: String,
    /// `None` = every language the pattern parses in.
    pub family: Option<Family>,
}

impl Query {
    pub fn new(pattern: &str) -> Query {
        Query { pattern: pattern.to_string(), relation: Relation::NotInside, constraint: String::new(), family: None }
    }
}

#[derive(Clone, Debug)]
pub struct Compiled {
    pub langs: Vec<LangPattern>,
    /// Families searched, and every family the pattern parses in (the
    /// language chips offer these).
    pub families: Vec<Family>,
    pub candidates: Vec<Family>,
    /// Metavariable names (main and constraint), indexed by `PNode::Var::name`.
    table: Vec<String>,
    /// Per name: used more than once (so its bindings must agree).
    repeated: Vec<bool>,
}

/// Why one grammar rejected a pattern.
#[derive(Clone, Debug)]
struct ParseFail {
    msg: String,
}

/// Find the node(s) covering exactly `[s, e)` in a parse.
fn isolate<'t>(tree: &'t Tree, s: usize, e: usize) -> Option<Vec<Node<'t>>> {
    let mut n = tree.root_node().descendant_for_byte_range(s, e)?;
    // The smallest node spanning the range may still be narrower than it
    // when the range covers several siblings; climb until it covers.
    while n.start_byte() > s || n.end_byte() < e {
        n = n.parent()?;
    }
    if n.start_byte() == s && n.end_byte() == e {
        while let Some(p) = n.parent() {
            if p.start_byte() == s && p.end_byte() == e {
                n = p;
            } else {
                break;
            }
        }
        // The whole file (`program`, `module`): what the pattern is made of
        // are its children, one statement or several.
        if n.parent().is_none() {
            let mut c = n.walk();
            let kids: Vec<Node> = n.children(&mut c).filter(|k| !k.is_extra()).collect();
            if !kids.is_empty() {
                return Some(kids);
            }
        }
        return Some(vec![n]);
    }
    let mut c = n.walk();
    let kids: Vec<Node> = n.children(&mut c).filter(|k| !k.is_extra() && k.end_byte() > s && k.start_byte() < e).collect();
    // Every child touching the range must lie wholly inside it.
    if kids.is_empty() || kids.iter().any(|k| k.start_byte() < s || k.end_byte() > e) {
        return None;
    }
    if kids[0].start_byte() != s || kids.last()?.end_byte() != e {
        return None;
    }
    Some(kids)
}

/// Walk down single-child wrappers (`program > expression_statement > call`)
/// to the node that carries the pattern's meaning. Returns it and whether a
/// trailing `;` was left behind.
fn descend(mut n: Node) -> (Node, bool) {
    let mut semi = false;
    loop {
        let mut c = n.walk();
        let kids: Vec<Node> = n.children(&mut c).filter(|k| !k.is_extra()).collect();
        let named: Vec<&Node> = kids.iter().filter(|k| k.is_named()).collect();
        if named.len() != 1 {
            break;
        }
        let only = *named[0];
        let rest_is_semi = kids.iter().all(|k| k.id() == only.id() || (!k.is_named() && k.kind() == ";"));
        if !rest_is_semi || only.start_byte() != n.start_byte() {
            break;
        }
        if kids.len() > 1 {
            semi = true;
        }
        n = only;
    }
    (n, semi)
}

/// The first syntax error in `node`, for the message.
fn first_error(node: Node) -> Option<Node> {
    if !node.has_error() {
        return None;
    }
    if node.is_error() || node.is_missing() {
        return Some(node);
    }
    let mut c = node.walk();
    let kids: Vec<Node> = node.children(&mut c).collect();
    for k in kids {
        if k.is_error() || k.is_missing() {
            return Some(k);
        }
        if let Some(e) = first_error(k) {
            return Some(e);
        }
    }
    None
}

/// A bracket that is never closed, or closed by the wrong one: the most
/// common reason a half-typed pattern does not parse, said plainly.
/// `rust`: a `'` starts a char literal only (`'x'`), else it is a lifetime.
fn bracket_problem(text: &str, rust: bool) -> Option<String> {
    let mut stack: Vec<(char, usize)> = Vec::new();
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut i = 0;
    let at = |b: usize| {
        let (l, c) = line_col(text, b);
        if text.contains('\n') { format!("line {l}, column {c}") } else { format!("column {c}") }
    };
    while i < chars.len() {
        let (b, c) = chars[i];
        match c {
            '\'' if rust => {
                // `'x'` / `'\n'`, or a lifetime (`'a`).
                let lit = chars[i + 1..].iter().take(3).position(|&(_, d)| d == '\'');
                i += lit.map(|k| k + 2).unwrap_or(1);
                continue;
            }
            '"' | '`' | '\'' => {
                // Skip a string (a `'` only when it closes on the same line).
                let close = chars[i + 1..].iter().position(|&(_, d)| d == c || (c != '`' && d == '\n'));
                match close {
                    Some(k) if chars[i + 1 + k].1 == c => i += k + 2,
                    _ if c == '\'' => i += 1,
                    _ => return Some(format!("the string at {} is never closed", at(b))),
                }
                continue;
            }
            '(' | '[' | '{' => stack.push((c, b)),
            ')' | ']' | '}' => {
                let want = match c {
                    ')' => '(',
                    ']' => '[',
                    _ => '{',
                };
                match stack.pop() {
                    Some((o, _)) if o == want => {}
                    Some((o, ob)) => return Some(format!("the `{o}` at {} is closed by `{c}` at {}", at(ob), at(b))),
                    None => return Some(format!("the `{c}` at {} has no opening `{want}`", at(b))),
                }
            }
            _ => {}
        }
        i += 1;
    }
    stack.pop().map(|(o, ob)| format!("the `{o}` at {} is never closed", at(ob)))
}

/// A named node of no width inside `n` (tree-sitter's way of filling in a
/// block the code left out, like a Python `def` with no indented body).
fn hollow(n: Node) -> Option<Node> {
    if n.is_named() && !n.is_extra() && n.start_byte() == n.end_byte() {
        return Some(n);
    }
    let mut c = n.walk();
    let kids: Vec<Node> = n.children(&mut c).collect();
    kids.into_iter().find_map(hollow)
}

fn line_col(text: &str, at: usize) -> (usize, usize) {
    let at = at.min(text.len());
    let before = &text[..at];
    let line = before.matches('\n').count();
    let col = before.rsplit('\n').next().unwrap_or("").chars().count();
    (line + 1, col + 1)
}

struct Builder<'a> {
    sub: &'a Substituted,
    src: &'a str,
    /// Pattern var index → name-table index.
    name_of: &'a [Option<u16>],
}

impl Builder<'_> {
    fn convert(&self, n: Node) -> PNode {
        let text = &self.src[n.byte_range()];
        let trimmed = text.trim();
        if let Some(i) = placeholder_index(trimmed).filter(|&i| i < self.sub.vars.len()) {
            return PNode::Var { name: self.name_of[i], multi: self.sub.vars[i].multi };
        }
        // `$$$B;` standing for "any statements".
        if let Some(i) = placeholder_index(trimmed.trim_end_matches(';').trim_end()).filter(|&i| i < self.sub.vars.len() && self.sub.vars[i].multi) {
            return PNode::Var { name: self.name_of[i], multi: true };
        }
        let mut c = n.walk();
        let kids: Vec<Node> = n.children(&mut c).filter(|k| !k.is_extra() && !k.is_missing()).collect();
        if kids.is_empty() {
            return PNode::Leaf { kind: n.kind_id(), named: n.is_named(), text: text.to_string() };
        }
        PNode::Tree { kind: n.kind_id(), children: kids.into_iter().map(|k| self.convert(k)).collect() }
    }
}

/// Parse one pattern text in one grammar.
fn compile_text(lang: Lang, parser: &mut Parser, text: &str, table: &mut Vec<String>, what: &str) -> Result<(Root, bool), ParseFail> {
    let text = dedent(text);
    let sub = substitute(&text);
    let name_of: Vec<Option<u16>> = sub
        .vars
        .iter()
        .map(|v| {
            v.name.as_ref().map(|n| match table.iter().position(|t| t == n) {
                Some(i) => i as u16,
                None => {
                    table.push(n.clone());
                    (table.len() - 1) as u16
                }
            })
        })
        .collect();
    let body = sub.text.trim();
    if body.is_empty() {
        return Err(ParseFail { msg: format!("The {what} is empty") });
    }
    let lead = sub.text.len() - sub.text.trim_start().len();
    let mut first_fail: Option<ParseFail> = None;
    for (prefix, suffix) in wrappers(lang) {
        let src = format!("{prefix}{}{suffix}", sub.text);
        let Some(tree) = parse(parser, lang, &src) else { continue };
        let (s, e) = (prefix.len() + lead, prefix.len() + lead + body.len());
        let fault = first_error(tree.root_node()).or_else(|| isolate(&tree, s, e).and_then(|ns| ns.into_iter().find_map(hollow)));
        if let Some(err) = fault {
            if first_fail.is_none() {
                // Positions and text in the user's own spelling (`$MSG`,
                // not the placeholder it was parsed as).
                let to_orig = |b: usize| sub.map.get(b.saturating_sub(prefix.len()).min(sub.text.len())).copied().unwrap_or(text.len());
                let (o0, o1) = (to_orig(err.start_byte()), to_orig(err.end_byte()));
                let (l, c) = line_col(&text, o0);
                let pos = if text.contains('\n') { format!("line {l}, column {c}") } else { format!("column {c}") };
                let msg = if err.is_missing() {
                    format!("a `{}` is missing at {pos}", err.kind())
                } else if err.start_byte() == err.end_byte() {
                    format!("the code is incomplete at {pos} (an empty or unindented block?)")
                } else {
                    let snippet: String = text.get(o0..o1.max(o0)).unwrap_or("").split_whitespace().collect::<Vec<_>>().join(" ");
                    let snippet: String = if snippet.chars().count() > 28 { snippet.chars().take(27).chain(std::iter::once('…')).collect() } else { snippet };
                    if snippet.is_empty() { format!("the pattern ends too early ({pos})") } else { format!("cannot make sense of `{snippet}` at {pos}") }
                };
                first_fail = Some(ParseFail { msg });
            }
            continue;
        }
        let Some(nodes) = isolate(&tree, s, e) else {
            if first_fail.is_none() {
                first_fail = Some(ParseFail { msg: format!("the {what} is not one complete piece of code") });
            }
            continue;
        };
        let b = Builder { sub: &sub, src: &src, name_of: &name_of };
        let (root, semi) = if nodes.len() == 1 {
            let (n, semi) = descend(nodes[0]);
            (Root::One(b.convert(n)), semi)
        } else {
            (Root::Seq(nodes.iter().map(|n| b.convert(*n)).collect()), false)
        };
        let lone = match &root {
            Root::One(p) => p.is_var(),
            Root::Seq(v) => v.iter().all(|p| p.is_var() || matches!(p, PNode::Leaf { named: false, .. })),
        };
        if lone {
            return Err(ParseFail { msg: format!("A {what} made only of a metavariable matches everything: put code around it, like `foo($X)`") });
        }
        return Ok((root, semi));
    }
    Err(first_fail.unwrap_or(ParseFail { msg: format!("the {what} could not be parsed") }))
}

/// Text every match must contain: identifier-like leaves and keywords.
fn collect_literals(p: &PNode, out: &mut Vec<String>) {
    match p {
        PNode::Var { .. } => {}
        PNode::Leaf { text, named, .. } => {
            let t = text.trim();
            let wordy = t.chars().any(|c| c.is_alphanumeric());
            if t.len() >= 2 && (*named || wordy) && !t.contains('\n') {
                out.push(t.to_string());
            }
        }
        PNode::Tree { children, .. } => children.iter().for_each(|c| collect_literals(c, out)),
    }
}

fn count_vars(p: &PNode, counts: &mut HashMap<u16, usize>) {
    match p {
        PNode::Var { name: Some(n), .. } => *counts.entry(*n).or_default() += 1,
        PNode::Var { .. } | PNode::Leaf { .. } => {}
        PNode::Tree { children, .. } => children.iter().for_each(|c| count_vars(c, counts)),
    }
}

fn list_words(fams: &[Family]) -> String {
    let names: Vec<&str> = fams.iter().map(|f| f.label()).collect();
    match names.len() {
        0 => String::new(),
        1 => names[0].to_string(),
        n => format!("{} or {}", names[..n - 1].join(", "), names[n - 1]),
    }
}

/// Compile `q`. `present` lists the families that have files in the
/// workspace, most files first (empty = consider every family).
pub fn compile(q: &Query, present: &[Family]) -> Result<Compiled, String> {
    if q.pattern.trim().is_empty() {
        return Err("Type a pattern".into());
    }
    let pool: Vec<Family> = match q.family {
        Some(f) => vec![f],
        None if present.is_empty() => Family::ALL.to_vec(),
        None => present.to_vec(),
    };
    let mut parser = Parser::new();
    let mut table: Vec<String> = Vec::new();
    let mut langs: Vec<LangPattern> = Vec::new();
    let mut fails: Vec<(Family, String)> = Vec::new();
    let mut cfails: Vec<(Family, String)> = Vec::new();
    let constraint = q.constraint.trim();
    for fam in &pool {
        for &lang in fam.langs() {
            let Some(language) = ts_language(lang) else { continue };
            let (root, semi) = match compile_text(lang, &mut parser, &q.pattern, &mut table, "pattern") {
                Ok(r) => r,
                Err(f) => {
                    fails.push((*fam, f.msg));
                    continue;
                }
            };
            let cons = if constraint.is_empty() {
                None
            } else {
                match compile_text(lang, &mut parser, constraint, &mut table, "constraint") {
                    Ok((Root::One(p), _)) => Some((q.relation, p)),
                    Ok((Root::Seq(_), _)) => {
                        cfails.push((*fam, "the constraint must be a single piece of code (one expression or statement)".into()));
                        continue;
                    }
                    Err(f) => {
                        let msg = bracket_problem(&dedent(constraint), *fam == Family::Rust).unwrap_or(f.msg);
                        cfails.push((*fam, msg));
                        continue;
                    }
                }
            };
            let mut literals = Vec::new();
            match &root {
                Root::One(p) => collect_literals(p, &mut literals),
                Root::Seq(v) => v.iter().for_each(|p| collect_literals(p, &mut literals)),
            }
            if let Some((rel, p)) = &cons {
                if rel.positive() {
                    collect_literals(p, &mut literals);
                }
            }
            let mut anchors = Vec::new();
            match &root {
                Root::One(p) => collect_anchors(p, 0, &mut anchors),
                Root::Seq(v) => v.iter().for_each(|p| collect_anchors(p, 0, &mut anchors)),
            }
            literals.sort_by_key(|l| std::cmp::Reverse(l.len()));
            literals.dedup();
            literals.truncate(4);
            langs.push(LangPattern { lang, root, constraint: cons, strip_semi: semi, literals, anchors, seps: Seps::of(&language) });
        }
    }
    let mut candidates: Vec<Family> = Vec::new();
    for lp in &langs {
        if let Some(f) = Family::of(lp.lang) {
            if !candidates.contains(&f) {
                candidates.push(f);
            }
        }
    }
    // A shell parses almost anything as a command: only search it when
    // nothing else fits, or when asked to.
    if q.family.is_none() && candidates.len() > 1 && candidates.contains(&Family::Bash) {
        candidates.retain(|f| *f != Family::Bash);
        langs.retain(|l| l.lang != Lang::Bash);
    }
    if langs.is_empty() {
        if !cfails.is_empty() && fails.len() < pool.iter().map(|f| f.langs().len()).sum::<usize>() {
            let fams: Vec<Family> = dedup_fams(cfails.iter().map(|(f, _)| *f));
            return Err(format!("The constraint is not valid {}: {}", list_words(&fams), cfails[0].1));
        }
        let fams: Vec<Family> = dedup_fams(pool.iter().copied()).into_iter().take(3).collect();
        if let Some(b) = bracket_problem(&dedent(&q.pattern), fams.first() == Some(&Family::Rust)) {
            return Err(format!("Not valid {}: {b}", list_words(&fams)));
        }
        let first = fails.first().map(|(_, m)| m.clone()).unwrap_or_default();
        // Which language said so, when several were tried.
        let detail = if first.starts_with("A pattern") || first.starts_with("The pattern") || fams.len() < 2 { first } else { format!("{first} (as {})", fails.first().map(|(f, _)| f.label()).unwrap_or("")) };
        if detail.starts_with("A pattern") || detail.starts_with("The pattern") {
            return Err(detail);
        }
        return Err(format!("Not valid {}: {detail}", list_words(&fams)));
    }
    let mut counts: HashMap<u16, usize> = HashMap::new();
    if let Some(lp) = langs.first() {
        match &lp.root {
            Root::One(p) => count_vars(p, &mut counts),
            Root::Seq(v) => v.iter().for_each(|p| count_vars(p, &mut counts)),
        }
        if let Some((_, p)) = &lp.constraint {
            count_vars(p, &mut counts);
        }
    }
    let repeated = (0..table.len()).map(|i| counts.get(&(i as u16)).copied().unwrap_or(0) > 1).collect();
    Ok(Compiled { families: candidates.clone(), candidates, langs, table, repeated })
}

fn dedup_fams(it: impl Iterator<Item = Family>) -> Vec<Family> {
    let mut v: Vec<Family> = Vec::new();
    for f in it {
        if !v.contains(&f) {
            v.push(f);
        }
    }
    v
}

// ------------------------------------------------------------ matching

/// One capture of a match, in file byte offsets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Capture {
    pub name: String,
    pub start: usize,
    pub end: usize,
    /// Leading whitespace of the line the capture starts on.
    pub indent: String,
}

/// One match in a file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Match {
    /// Byte range in the file.
    pub start: usize,
    pub end: usize,
    /// 0-based line and character column of `start`, and the last line.
    pub line: u32,
    pub col: u32,
    pub end_line: u32,
    /// The matched source.
    pub text: String,
    /// Leading whitespace of the first line.
    pub indent: String,
    /// The rest of the first line before the match, and of the last line
    /// after it (to show whole lines).
    pub prefix: String,
    pub suffix: String,
    pub captures: Vec<Capture>,
    /// The pattern was a statement (`foo($X);`) and this match is a whole
    /// statement, `;` included: the template is used as written. Otherwise
    /// (the call inside `x = foo(1)`) a template's trailing `;` is dropped.
    pub stmt: bool,
}

#[derive(Clone, Copy)]
struct Bind {
    name: u16,
    start: usize,
    end: usize,
    /// Range in `Matcher::arena` of the bound nodes (repeated names only).
    from: u32,
    to: u32,
}

struct Matcher<'t, 'a> {
    src: &'a [u8],
    seps: Seps,
    repeated: &'a [bool],
    binds: Vec<Bind>,
    arena: Vec<Node<'t>>,
    budget: u32,
}

/// Steps one attempt may take before it is abandoned (patterns with several
/// `$$$` can backtrack a lot over long sibling lists).
const BUDGET: u32 = 200_000;

fn kids<'t>(n: Node<'t>) -> Vec<Node<'t>> {
    let mut c = n.walk();
    n.children(&mut c).filter(|k| !k.is_extra() && !k.is_missing()).collect()
}

impl<'t, 'a> Matcher<'t, 'a> {
    fn checkpoint(&self) -> (usize, usize) {
        (self.binds.len(), self.arena.len())
    }
    fn restore(&mut self, cp: (usize, usize)) {
        self.binds.truncate(cp.0);
        self.arena.truncate(cp.1);
    }
    fn tick(&mut self) -> bool {
        if self.budget == 0 {
            return false;
        }
        self.budget -= 1;
        true
    }

    fn tokens(&self, nodes: &[Node<'t>]) -> Vec<&'a [u8]> {
        let mut v = Vec::new();
        for n in nodes {
            leaf_tokens_into(*n, self.src, &mut v);
        }
        v
    }

    fn bind(&mut self, name: Option<u16>, nodes: &[Node<'t>], start: usize, end: usize) -> bool {
        let Some(name) = name else { return true };
        let rep = self.repeated.get(name as usize).copied().unwrap_or(false);
        if rep {
            if let Some(prev) = self.binds.iter().find(|b| b.name == name).copied() {
                let a: Vec<Node<'t>> = self.arena[prev.from as usize..prev.to as usize].to_vec();
                return self.tokens(&a) == self.tokens(nodes);
            }
        }
        let from = self.arena.len() as u32;
        if rep {
            self.arena.extend_from_slice(nodes);
        }
        self.binds.push(Bind { name, start, end, from, to: self.arena.len() as u32 });
        true
    }

    /// The range of `first..=last` widened over comments right before and
    /// after them (`f(x /* why */)`: the comment goes where `x` goes, it is
    /// not lost when the call is rewritten).
    fn widen(first: Node<'t>, last: Node<'t>) -> (usize, usize) {
        let (mut s, mut e) = (first.start_byte(), last.end_byte());
        let mut n = first;
        while let Some(p) = n.prev_sibling().filter(|p| p.is_extra()) {
            s = p.start_byte();
            n = p;
        }
        let mut n = last;
        while let Some(q) = n.next_sibling().filter(|q| q.is_extra()) {
            e = q.end_byte();
            n = q;
        }
        (s, e)
    }

    /// Bind `$$$NAME` to `ts[i..j]` (separators at either end left out).
    fn bind_multi(&mut self, name: Option<u16>, ts: &[Node<'t>], i: usize, j: usize) -> bool {
        let (mut a, mut b) = (i, j);
        while a < b && self.seps.is_sep(ts[a]) {
            a += 1;
        }
        while b > a && self.seps.is_sep(ts[b - 1]) {
            b -= 1;
        }
        let (start, end) = if a < b {
            Self::widen(ts[a], ts[b - 1])
        } else {
            let p = if i < ts.len() { ts[i].start_byte() } else if i > 0 { ts[i - 1].end_byte() } else { 0 };
            (p, p)
        };
        let slice: Vec<Node<'t>> = ts[a..b].to_vec();
        self.bind(name, &slice, start, end)
    }

    fn node(&mut self, p: &PNode, t: Node<'t>) -> bool {
        if !self.tick() {
            return false;
        }
        match p {
            PNode::Var { name, .. } => {
                let (s, e) = Self::widen(t, t);
                self.bind(*name, &[t], s, e)
            }
            PNode::Leaf { kind, named, text } => {
                if *named {
                    t.kind_id() == *kind && &self.src[t.byte_range()] == text.as_bytes()
                } else {
                    self.seps.same(*kind, t.kind_id())
                }
            }
            PNode::Tree { kind, children } => {
                if t.kind_id() != *kind {
                    return false;
                }
                let ts = kids(t);
                self.seq(children, 0, &ts, 0, true).is_some()
            }
        }
    }

    /// Match `ps[pi..]` against `ts[ti..]`; `whole` requires using up the
    /// target list. Returns where in `ts` the match ended.
    fn seq(&mut self, ps: &[PNode], pi: usize, ts: &[Node<'t>], ti: usize, whole: bool) -> Option<usize> {
        if !self.tick() {
            return None;
        }
        if pi == ps.len() {
            if !whole {
                return Some(ti);
            }
            // A trailing `,` / `;` the pattern did not spell out.
            let mut k = ti;
            while k < ts.len() && self.seps.is_sep(ts[k]) {
                k += 1;
            }
            return (k == ts.len()).then_some(k);
        }
        let p = &ps[pi];
        if let PNode::Var { name, multi: true } = p {
            let cp = self.checkpoint();
            for k in ti..=ts.len() {
                if self.bind_multi(*name, ts, ti, k) {
                    if let Some(r) = self.seq(ps, pi + 1, ts, k, whole) {
                        return Some(r);
                    }
                }
                self.restore(cp);
                // Nothing for `$$$A` in `f($$$A, $B)`: its `,` goes too.
                if k == ti && pi + 1 < ps.len() && self.seps.is_sep_p(&ps[pi + 1]) {
                    if self.bind_multi(*name, ts, ti, ti) {
                        if let Some(r) = self.seq(ps, pi + 2, ts, ti, whole) {
                            return Some(r);
                        }
                    }
                    self.restore(cp);
                }
                if self.budget == 0 {
                    return None;
                }
            }
            return None;
        }
        let cp = self.checkpoint();
        if ti < ts.len() {
            if self.node(p, ts[ti]) {
                if let Some(r) = self.seq(ps, pi + 1, ts, ti + 1, whole) {
                    return Some(r);
                }
            }
            self.restore(cp);
        }
        if self.seps.is_sep_p(p) {
            // Nothing for `$$$R` in `f($A, $$$R)`: the `,` before it goes.
            if let Some(PNode::Var { name, multi: true }) = ps.get(pi + 1) {
                if self.bind_multi(*name, ts, ti, ti) {
                    if let Some(r) = self.seq(ps, pi + 2, ts, ti, whole) {
                        return Some(r);
                    }
                }
                self.restore(cp);
            }
            // A `;` / `,` the code leaves out (semicolon-free JavaScript).
            if let Some(r) = self.seq(ps, pi + 1, ts, ti, whole) {
                return Some(r);
            }
            self.restore(cp);
        }
        // A `;` / `,` the pattern leaves out.
        if ti < ts.len() && self.seps.is_sep(ts[ti]) {
            return self.seq(ps, pi, ts, ti + 1, whole);
        }
        None
    }
}

fn leaf_tokens_into<'t, 'a>(n: Node<'t>, src: &'a [u8], out: &mut Vec<&'a [u8]>) {
    if n.is_extra() || n.is_missing() {
        return;
    }
    if n.child_count() == 0 {
        out.push(&src[n.byte_range()]);
        return;
    }
    let mut c = n.walk();
    let ks: Vec<Node> = n.children(&mut c).collect();
    for k in ks {
        leaf_tokens_into(k, src, out);
    }
}

/// Byte offsets of line starts.
fn line_starts(src: &str) -> Vec<usize> {
    let mut v = vec![0];
    v.extend(src.bytes().enumerate().filter(|(_, b)| *b == b'\n').map(|(i, _)| i + 1));
    v
}

fn indent_of(line: &str) -> String {
    line.chars().take_while(|c| *c == ' ' || *c == '\t').collect()
}

struct Lines<'a> {
    src: &'a str,
    starts: Vec<usize>,
}

impl Lines<'_> {
    fn line_of(&self, at: usize) -> usize {
        self.starts.partition_point(|&s| s <= at).saturating_sub(1)
    }
    fn line_start(&self, line: usize) -> usize {
        self.starts[line]
    }
    fn line_end(&self, line: usize) -> usize {
        self.starts.get(line + 1).map(|&s| s - 1).unwrap_or(self.src.len())
    }
}

/// Does `src` contain every literal of the pattern? (Skips parsing files
/// that cannot match.)
pub fn may_match(lp: &LangPattern, src: &str) -> bool {
    lp.literals.iter().all(|l| src.contains(l.as_str()))
}

/// A match found: (start, end, bindings, whole statement).
type Found = (usize, usize, Vec<Bind>, bool);

/// Try the pattern at `node` (for a run of statements, at runs among its
/// children). `ancestors` are `node`'s, outermost first.
fn try_at<'t>(m: &mut Matcher<'t, '_>, lp: &LangPattern, node: Node<'t>, ancestors: &[Node<'t>], found: &mut Vec<Found>) {
    match &lp.root {
        Root::One(p) => {
            if p.kind() != Some(node.kind_id()) {
                return;
            }
            m.binds.clear();
            m.arena.clear();
            m.budget = BUDGET;
            if m.node(p, node) && check_constraint(m, lp, &[node], node, ancestors, false) {
                // `foo(1);` for a statement pattern: take the `;` too.
                let stmt_end = if lp.strip_semi {
                    ancestors
                        .last()
                        .filter(|parent| {
                            let ks = kids(**parent);
                            ks.len() == 2 && ks[0].id() == node.id() && !ks[1].is_named() && ks[1].kind() == ";"
                        })
                        .map(|parent| parent.end_byte())
                } else {
                    None
                };
                found.push((node.start_byte(), stmt_end.unwrap_or(node.end_byte()), m.binds.clone(), stmt_end.is_some()));
            }
        }
        Root::Seq(ps) => {
            if node.child_count() < ps.len() {
                return;
            }
            let first_kind = ps.first().and_then(|p| p.kind());
            let ts = kids(node);
            let mut i = 0;
            while i < ts.len() {
                if first_kind.is_some_and(|k| !lp.seps.same(k, ts[i].kind_id())) {
                    i += 1;
                    continue;
                }
                m.binds.clear();
                m.arena.clear();
                m.budget = BUDGET;
                match m.seq(ps, 0, &ts, i, false) {
                    Some(end) if end > i => {
                        let mut last = end;
                        while last > i + 1 && lp.seps.is_sep(ts[last - 1]) {
                            last -= 1;
                        }
                        let parts: Vec<Node> = ts[i..last].to_vec();
                        if check_constraint(m, lp, &parts, node, ancestors, true) {
                            found.push((ts[i].start_byte(), ts[last - 1].end_byte(), m.binds.clone(), false));
                            i = end;
                            continue;
                        }
                        i += 1;
                    }
                    _ => i += 1,
                }
            }
        }
    }
}

/// Leaves of the pattern (outside metavariables) and how many levels below
/// the node a match starts at they sit (for a run of statements: below the
/// node holding the run). Every match contains each of them exactly there.
fn collect_anchors(p: &PNode, depth: usize, out: &mut Vec<(String, usize)>) {
    match p {
        PNode::Var { .. } => {}
        PNode::Leaf { text, .. } => {
            if text.trim().len() >= 2 && !text.contains('\n') && !out.iter().any(|(t, _)| t == text) {
                out.push((text.clone(), depth));
            }
        }
        PNode::Tree { children, .. } => children.iter().for_each(|c| collect_anchors(c, depth + 1, out)),
    }
}

/// `root`, its descendants down to `target`, and `target`.
fn path_to<'t>(root: Node<'t>, target: Node<'t>) -> Vec<Node<'t>> {
    let mut v = vec![root];
    let mut n = root;
    while n.id() != target.id() {
        match n.child_with_descendant(target) {
            Some(c) => {
                v.push(c);
                n = c;
            }
            None => break,
        }
    }
    v
}

/// Every match of `lp` in a parsed file, in document order (nested matches
/// included), at most `cap`.
///
/// When the pattern has a token of its own (`unwrap` in `$A.unwrap()`), each
/// place that text occurs is looked at: the node a match would start at is
/// a known number of levels above that token, so only those few nodes are
/// tried. Otherwise (`$A + $B`) every node of the tree is visited.
pub fn find_matches(c: &Compiled, lp: &LangPattern, src: &str, tree: &Tree, cap: usize) -> Vec<Match> {
    let bytes = src.as_bytes();
    let mut m = Matcher { src: bytes, seps: lp.seps, repeated: &c.repeated, binds: Vec::new(), arena: Vec::new(), budget: BUDGET };
    let mut found: Vec<Found> = Vec::new();
    // The rarest anchor in this file.
    let seq = matches!(lp.root, Root::Seq(_));
    let anchor = lp
        .anchors
        .iter()
        .map(|(t, d)| (src.matches(t.as_str()).count(), t, *d + seq as usize))
        .min_by_key(|(n, _, _)| *n);
    match anchor {
        Some((0, _, _)) => return Vec::new(),
        Some((n, text, depth)) if n < 200_000 => {
            let root = tree.root_node();
            let mut seen: std::collections::HashSet<usize> = std::collections::HashSet::new();
            for (pos, _) in src.match_indices(text.as_str()) {
                let Some(leaf) = root.descendant_for_byte_range(pos, pos + text.len()) else { continue };
                if leaf.start_byte() != pos || leaf.end_byte() != pos + text.len() {
                    continue;
                }
                let path = path_to(root, leaf);
                if path.len() <= depth || path.last().map(|l| l.id()) != Some(leaf.id()) {
                    continue;
                }
                let at = path.len() - 1 - depth;
                if !seen.insert(path[at].id()) {
                    continue;
                }
                try_at(&mut m, lp, path[at], &path[..at], &mut found);
                if found.len() >= cap {
                    break;
                }
            }
        }
        _ => {
            let mut cursor = tree.walk();
            let mut stack: Vec<Node> = Vec::new();
            'walk: loop {
                let node = cursor.node();
                try_at(&mut m, lp, node, &stack, &mut found);
                if found.len() >= cap {
                    break;
                }
                if cursor.goto_first_child() {
                    stack.push(node);
                    continue;
                }
                loop {
                    if cursor.goto_next_sibling() {
                        break;
                    }
                    if !cursor.goto_parent() {
                        break 'walk;
                    }
                    stack.pop();
                }
            }
        }
    }
    found.sort_by_key(|(s, e, _, _)| (*s, std::cmp::Reverse(*e)));
    found.dedup_by_key(|(s, e, _, _)| (*s, *e));
    let lines = Lines { src, starts: line_starts(src) };
    found
        .into_iter()
        .map(|(start, end, binds, stmt)| {
            let l0 = lines.line_of(start);
            let l1 = lines.line_of(end.saturating_sub(1).max(start));
            let ls = lines.line_start(l0);
            let first_line = &src[ls..lines.line_end(l0)];
            let mut captures: Vec<Capture> = Vec::new();
            for b in binds {
                let name = c.table[b.name as usize].clone();
                if captures.iter().any(|x| x.name == name) {
                    continue;
                }
                let (bs, be) = (b.start.clamp(start, end), b.end.clamp(start, end));
                let cl = lines.line_of(bs);
                let cline = &src[lines.line_start(cl)..lines.line_end(cl)];
                captures.push(Capture { name, start: bs, end: be.max(bs), indent: indent_of(cline) });
            }
            Match {
                start,
                end,
                line: l0 as u32,
                col: src[ls..start].chars().count() as u32,
                end_line: l1 as u32,
                text: src[start..end].to_string(),
                indent: indent_of(first_line),
                prefix: src[ls..start].to_string(),
                suffix: src[end..lines.line_end(l1).max(end)].to_string(),
                captures,
                stmt,
            }
        })
        .collect()
}

/// Apply the query's relation to a match made of `parts` (one node, or a
/// run of siblings under `parent`). `stack` holds the ancestors of the node
/// the walk is at (`parts[0]` for a single node, `parent` for a run).
fn check_constraint<'t>(m: &mut Matcher<'t, '_>, lp: &LangPattern, parts: &[Node<'t>], at: Node<'t>, stack: &[Node<'t>], run: bool) -> bool {
    let Some((rel, p)) = &lp.constraint else { return true };
    let cp = m.checkpoint();
    let saved_budget = m.budget;
    let kind = p.kind();
    let test = |m: &mut Matcher<'t, '_>, n: Node<'t>| -> bool {
        if kind.is_some_and(|k| k != n.kind_id()) {
            return false;
        }
        m.budget = BUDGET;
        let ok = m.node(p, n);
        m.restore(cp);
        ok
    };
    let found = match rel {
        Relation::Inside | Relation::NotInside => {
            let mut hit = false;
            if run && test(m, at) {
                hit = true;
            }
            if !hit {
                hit = stack.iter().rev().any(|a| test(m, *a));
            }
            hit
        }
        Relation::Has | Relation::NotHas => parts.iter().any(|&n| {
            if run && test(m, n) {
                return true;
            }
            let mut c = n.walk();
            if !c.goto_first_child() {
                return false;
            }
            loop {
                if test(m, c.node()) {
                    return true;
                }
                if c.goto_first_child() {
                    continue;
                }
                loop {
                    if c.goto_next_sibling() {
                        break;
                    }
                    if !c.goto_parent() || c.node().id() == n.id() {
                        return false;
                    }
                }
            }
        }),
    };
    m.restore(cp);
    m.budget = saved_budget;
    found == matches!(rel, Relation::Inside | Relation::Has)
}

/// Parse `src` as `lang` and search it.
#[cfg(test)]
pub fn search_source(c: &Compiled, lang: Lang, src: &str, cap: usize) -> Vec<Match> {
    let Some(lp) = c.langs.iter().find(|l| l.lang == lang) else { return Vec::new() };
    let mut parser = Parser::new();
    let Some(tree) = parse(&mut parser, lang, src) else { return Vec::new() };
    find_matches(c, lp, src, &tree, cap)
}

// ------------------------------------------------------------ rewriting

/// A replacement template: text and capture references.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Seg {
    Lit(String),
    Var(String),
}

pub fn parse_template(t: &str) -> Vec<Seg> {
    let mut out = Vec::new();
    let mut at = 0;
    for (r, mv) in scan_metavars(t) {
        let Some(name) = mv.name else { continue };
        if r.start > at {
            out.push(Seg::Lit(t[at..r.start].to_string()));
        }
        out.push(Seg::Var(name));
        at = r.end;
    }
    if at < t.len() {
        out.push(Seg::Lit(t[at..].to_string()));
    }
    out
}

/// Why a template cannot be used with a pattern defining `names`, in plain
/// words; `None` when it is fine.
pub fn template_error(t: &str, names: &[String]) -> Option<String> {
    for (_, mv) in scan_metavars(t) {
        match mv.name {
            None => {
                let spelled = if mv.multi { "$$$" } else { "$_" };
                return Some(format!("{spelled} matches without capturing, so the replacement cannot use it: give it a name in the pattern (like $X)"));
            }
            Some(n) if !names.contains(&n) => {
                let spelled = if mv.multi { format!("$$${n}") } else { format!("${n}") };
                return Some(if names.is_empty() {
                    format!("The replacement uses {spelled}, but the pattern captures nothing")
                } else {
                    let have: Vec<String> = names.iter().map(|n| format!("${n}")).collect();
                    format!("The replacement uses {spelled}, which the pattern does not capture (it has {})", have.join(", "))
                });
            }
            Some(_) => {}
        }
    }
    None
}

/// Move a capture's continuation lines from the indentation it had in the
/// source (`from`, its first line's) to `to`.
fn reindent(text: &str, from: &str, to: &str) -> String {
    if !text.contains('\n') || from == to {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len() + 16);
    for (i, line) in text.split('\n').enumerate() {
        if i == 0 {
            out.push_str(line);
            continue;
        }
        out.push('\n');
        if line.trim().is_empty() {
            continue;
        }
        let rest = match line.strip_prefix(from) {
            Some(r) => r,
            None => {
                let lead = line.len() - line.trim_start_matches([' ', '\t']).len();
                &line[lead.min(from.len())..]
            }
        };
        out.push_str(to);
        out.push_str(rest);
    }
    out
}

/// How a file's matches are rewritten.
pub struct Rewrite<'a> {
    pub matches: &'a [Match],
    pub segs: &'a [Seg],
    pub strip_semi: bool,
    /// Which matches take part (skipped ones do not).
    pub active: &'a dyn Fn(usize) -> bool,
}

impl Rewrite<'_> {
    /// What match `i` becomes.
    pub fn render(&self, i: usize) -> String {
        self.render_depth(i, 0)
    }

    fn render_depth(&self, i: usize, depth: usize) -> String {
        let m = &self.matches[i];
        let mut segs: Vec<Seg> = self.segs.to_vec();
        if self.strip_semi && !m.stmt {
            if let Some(Seg::Lit(s)) = segs.last_mut() {
                let t = s.trim_end();
                if let Some(t) = t.strip_suffix(';') {
                    *s = t.to_string();
                }
            }
        }
        let mut out = String::new();
        let mut line_no = 0usize;
        for seg in &segs {
            match seg {
                Seg::Lit(s) => {
                    for (k, part) in s.split('\n').enumerate() {
                        if k > 0 {
                            out.push('\n');
                            if !part.is_empty() {
                                out.push_str(&m.indent);
                            }
                            line_no += 1;
                        }
                        out.push_str(part);
                    }
                }
                Seg::Var(name) => {
                    let Some(c) = m.captures.iter().find(|c| c.name == *name) else { continue };
                    let text = self.capture_text(i, c, depth);
                    let ls = out.rfind('\n').map(|p| p + 1).unwrap_or(0);
                    let ind = if line_no == 0 { m.indent.clone() } else { indent_of(&out[ls..]) };
                    // A capture that began a line of its own in the source
                    // (`f(\n  a,\n  b\n)`) but lands after code on its
                    // line (`g(` + `a,\n  b`): keep its lines where they
                    // were relative to the match's line, not to its own
                    // first line (which is no longer at a line start).
                    let lands_mid_line = !out[ls..].trim().is_empty() || (line_no == 0 && !m.prefix.trim().is_empty());
                    let own_line = m.text.get(..c.start.saturating_sub(m.start)).and_then(|before| before.rfind('\n').map(|k| before[k + 1..].trim().is_empty())).unwrap_or(false);
                    let from = if lands_mid_line && own_line { &m.indent } else { &c.indent };
                    let placed = reindent(&text, from, &ind);
                    line_no += placed.matches('\n').count();
                    out.push_str(&placed);
                }
            }
        }
        out
    }

    /// A capture's source text with the matches inside it rewritten.
    fn capture_text(&self, i: usize, c: &Capture, depth: usize) -> String {
        let m = &self.matches[i];
        let (a, b) = (c.start - m.start, c.end - m.start);
        let mut text = m.text.get(a..b).unwrap_or("").to_string();
        if depth > 32 || c.start == c.end {
            return text;
        }
        let mut inner: Vec<usize> = (0..self.matches.len())
            .filter(|&j| j != i && (self.active)(j) && self.matches[j].start >= c.start && self.matches[j].end <= c.end && self.matches[j].end > self.matches[j].start)
            .collect();
        inner.sort_by_key(|&j| (self.matches[j].start, std::cmp::Reverse(self.matches[j].end)));
        let mut top: Vec<usize> = Vec::new();
        for j in inner {
            if top.last().is_some_and(|&t| self.matches[j].start < self.matches[t].end) {
                continue;
            }
            top.push(j);
        }
        for &j in top.iter().rev() {
            let r = self.render_depth(j, depth + 1);
            let (s, e) = (self.matches[j].start - c.start, self.matches[j].end - c.start);
            text.replace_range(s..e, &r);
        }
        text
    }

    /// The edits that apply every active match: outermost ones only (inner
    /// ones are rewritten inside them), sorted by position.
    pub fn edits(&self) -> Vec<(usize, usize, String)> {
        let mut idx: Vec<usize> = (0..self.matches.len()).filter(|&j| (self.active)(j)).collect();
        idx.sort_by_key(|&j| (self.matches[j].start, std::cmp::Reverse(self.matches[j].end)));
        let mut out: Vec<(usize, usize, String)> = Vec::new();
        for j in idx {
            if out.last().is_some_and(|(_, e, _)| self.matches[j].start < *e) {
                continue;
            }
            out.push((self.matches[j].start, self.matches[j].end, self.render(j)));
        }
        out
    }
}

/// Splice `edits` (sorted, non-overlapping byte ranges) into `src`, from the
/// end backwards so earlier offsets stay valid.
pub fn apply_edits(src: &str, edits: &[(usize, usize, String)]) -> String {
    let mut out = src.to_string();
    for (s, e, r) in edits.iter().rev() {
        if *e <= out.len() && s <= e && out.is_char_boundary(*s) && out.is_char_boundary(*e) {
            out.replace_range(*s..*e, r);
        }
    }
    out
}

/// A cheap fingerprint of file contents (to notice a file changed since it
/// was searched).
pub fn fingerprint(text: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut h);
    h.finish()
}

// ------------------------------------------------------------ examples

/// Built-in example patterns: (title, pattern, relation, constraint, template, family).
pub const EXAMPLES: [(&str, &str, Relation, &str, &str, Option<Family>); 5] = [
    ("Calls that are not in a try block", "fetch($$$ARGS)", Relation::NotInside, "try { $$$B } catch ($E) { $$$C }", "", None),
    ("Turn console.log into a logger", "console.log($$$ARGS)", Relation::NotInside, "", "logger.debug($$$ARGS)", None),
    ("Swap two arguments", "assertEquals($A, $B)", Relation::NotInside, "", "assertEquals($B, $A)", None),
    ("Rust: unwrap() to ?", "$E.unwrap()", Relation::Inside, "fn $F($$$P) -> Result<$$$T> { $$$B }", "$E?", Some(Family::Rust)),
    ("Python: print to logging", "print($$$ARGS)", Relation::NotInside, "", "logging.info($$$ARGS)", Some(Family::Python)),
];

#[cfg(test)]
mod tests {
    use super::*;

    fn q(pattern: &str, family: Family) -> Query {
        Query { pattern: pattern.into(), relation: Relation::NotInside, constraint: String::new(), family: Some(family) }
    }

    fn qc(pattern: &str, rel: Relation, constraint: &str, family: Family) -> Query {
        Query { pattern: pattern.into(), relation: rel, constraint: constraint.into(), family: Some(family) }
    }

    fn lang_of(f: Family) -> Lang {
        f.langs()[0]
    }

    /// Matched texts of `query` in `src`.
    fn find(query: &Query, src: &str) -> Vec<String> {
        let c = compile(query, &[]).unwrap_or_else(|e| panic!("{:?} did not compile: {e}", query.pattern));
        let lang = lang_of(query.family.unwrap());
        search_source(&c, lang, src, 1000).into_iter().map(|m| m.text).collect()
    }

    fn matches(query: &Query, src: &str) -> Vec<Match> {
        let c = compile(query, &[]).unwrap_or_else(|e| panic!("{:?} did not compile: {e}", query.pattern));
        search_source(&c, lang_of(query.family.unwrap()), src, 1000)
    }

    fn cap<'a>(m: &'a Match, name: &str) -> &'a str {
        let c = m.captures.iter().find(|c| c.name == name).unwrap_or_else(|| panic!("no capture {name}"));
        &m.text[c.start - m.start..c.end - m.start]
    }

    /// The file after replacing every match of `query` with `template`.
    fn rewrite(query: &Query, template: &str, src: &str) -> String {
        let c = compile(query, &[]).unwrap_or_else(|e| panic!("{:?} did not compile: {e}", query.pattern));
        let lang = lang_of(query.family.unwrap());
        let ms = search_source(&c, lang, src, 1000);
        let strip = c.langs.iter().find(|l| l.lang == lang).map(|l| l.strip_semi).unwrap_or(false);
        let segs = parse_template(template);
        let all = |_: usize| true;
        let rw = Rewrite { matches: &ms, segs: &segs, strip_semi: strip, active: &all };
        apply_edits(src, &rw.edits())
    }

    #[test]
    fn metavariable_scanning() {
        let v = scan_metavars("foo($A, $$$REST, $_, $$$) + $el + $(x) + $Msg");
        let names: Vec<(Option<&str>, bool)> = v.iter().map(|(_, m)| (m.name.as_deref(), m.multi)).collect();
        assert_eq!(names, vec![(Some("A"), false), (Some("REST"), true), (None, false), (None, true)]);
        assert_eq!(defined_names("f($B, $A, $B, $_)"), vec!["A".to_string(), "B".to_string()]);
    }

    #[test]
    fn js_call_with_one_argument() {
        let src = "console.log(a);\nconsole.log(a, b);\nconsole.log();\nfoo.log(x);\nconsole.log(  \"hi\"  )\n";
        let got = find(&q("console.log($MSG)", Family::JavaScript), src);
        assert_eq!(got, vec!["console.log(a)", "console.log(  \"hi\"  )"]);
    }

    #[test]
    fn js_multi_metavariable_anywhere_in_a_list() {
        let src = "f(1); f(1, 2); f(1, 2, 3); f(); g(1, 2);";
        assert_eq!(find(&q("f($$$A)", Family::JavaScript), src), vec!["f(1)", "f(1, 2)", "f(1, 2, 3)", "f()"]);
        // `$$$` in the middle: first and last fixed.
        let ms = matches(&q("f($FIRST, $$$MID, $LAST)", Family::JavaScript), src);
        let got: Vec<(&str, &str, &str)> = ms.iter().map(|m| (cap(m, "FIRST"), cap(m, "MID"), cap(m, "LAST"))).collect();
        assert_eq!(got, vec![("1", "", "2"), ("1", "2", "3")]);
        // Leading `$$$` and trailing fixed argument, also with nothing before it.
        let ms = matches(&q("f($$$A, $B)", Family::JavaScript), src);
        let got: Vec<(&str, &str)> = ms.iter().map(|m| (cap(m, "A"), cap(m, "B"))).collect();
        assert_eq!(got, vec![("", "1"), ("1", "2"), ("1, 2", "3")]);
        // Trailing `$$$` may be empty, its comma going with it.
        assert_eq!(find(&q("f($A, $$$R)", Family::JavaScript), "f(1); f(1, 2); f();"), vec!["f(1)", "f(1, 2)"]);
    }

    #[test]
    fn whitespace_comments_and_trailing_commas_do_not_matter() {
        let src = "foo(\n  a, /* why */\n  b, // trailing\n);\nfoo(a,b)\nfoo(b, a)";
        assert_eq!(find(&q("foo(a, b)", Family::JavaScript), src), vec!["foo(\n  a, /* why */\n  b, // trailing\n)", "foo(a,b)"]);
        // Comments inside a `$$$` capture are kept verbatim, and so are
        // comments right before or after a capture.
        let ms = matches(&q("foo($$$X)", Family::JavaScript), "foo(a, /* c */ b)");
        assert_eq!(cap(&ms[0], "X"), "a, /* c */ b");
        assert_eq!(rewrite(&q("log($$$A)", Family::JavaScript), "debug($$$A)", "log(a + b /* total */);"), "debug(a + b /* total */);");
        assert_eq!(rewrite(&q("log($A)", Family::JavaScript), "debug($A)", "log(/* why */ x);"), "debug(/* why */ x);");
        // (The capture keeps its comment; it moves to where `$$$A` is in
        // the template. Its first line now follows `g(`, so its other
        // lines keep their indentation relative to the match's line.)
        assert_eq!(rewrite(&q("f($$$A)", Family::Python), "g($$$A)", "f(\n    a,  # first\n    b,\n)\n"), "g(a,  # first\n    b)\n");
        assert_eq!(rewrite(&q("f($$$A)", Family::Python), "g(\n    $$$A\n)", "f(\n    a,  # first\n    b,\n)\n"), "g(\n    a,  # first\n    b\n)\n");
        // Semicolon-free code matches a pattern written with one.
        assert_eq!(find(&q("const $X = 1;", Family::JavaScript), "const a = 1\nconst b = 2;\nconst c = 1;"), vec!["const a = 1", "const c = 1;"]);
    }

    #[test]
    fn repeated_metavariable_must_be_the_same_code() {
        let src = "a == a; a == b; f(x) == f( x ); f(x) == f(y);";
        assert_eq!(find(&q("$X == $X", Family::JavaScript), src), vec!["a == a", "f(x) == f( x )"]);
        let src = "swap(a, b, a); swap(a, b, c);";
        assert_eq!(find(&q("swap($$$L, $X, $$$L)", Family::JavaScript), src), vec!["swap(a, b, a)"]);
    }

    #[test]
    fn statements_and_expressions() {
        let src = "function f() {\n  if (ok) { return x; }\n  if (ok) { log(); return x; }\n  if (bad) return y;\n}";
        assert_eq!(find(&q("if ($COND) { return $X; }", Family::JavaScript), src), vec!["if (ok) { return x; }"]);
        // A statement pattern ending in `;` still matches the call wherever
        // it is; as a statement of its own the match takes the `;` along.
        assert_eq!(find(&q("log();", Family::JavaScript), "log(); x = log(); y = log(1);"), vec!["log();", "log()"]);
        assert_eq!(rewrite(&q("log($A);", Family::JavaScript), "info($A);", "log(1); x = log(2);"), "info(1); x = info(2);");
        // Several statements in a row.
        let src = "const a = load();\nuse(a);\nconst b = load();\nother(b);\n";
        let ms = matches(&q("const $V = load();\nuse($V);", Family::JavaScript), src);
        assert_eq!(ms.len(), 1);
        assert_eq!(ms[0].text, "const a = load();\nuse(a);");
        assert_eq!(cap(&ms[0], "V"), "a");
    }

    #[test]
    fn nested_matches_are_all_found() {
        let got = find(&q("foo($A)", Family::JavaScript), "foo(foo(foo(1)))");
        assert_eq!(got, vec!["foo(foo(foo(1)))", "foo(foo(1))", "foo(1)"]);
    }

    #[test]
    fn nested_matches_rewrite_inside_out() {
        assert_eq!(rewrite(&q("foo($A)", Family::JavaScript), "bar($A)", "foo(foo(1)); foo(2)"), "bar(bar(1)); bar(2)");
        assert_eq!(rewrite(&q("$A.unwrap()", Family::Rust), "$A?", "fn f() { let v = a.unwrap().b().unwrap(); }"), "fn f() { let v = a?.b()?; }");
    }

    #[test]
    fn swap_arguments() {
        assert_eq!(rewrite(&q("foo($A, $B)", Family::JavaScript), "foo($B, $A)", "foo(1, g(2, 3)); foo(x)"), "foo(g(2, 3), 1); foo(x)");
    }

    #[test]
    fn not_inside_try() {
        let src = "async function a() {\n  try {\n    await fetch(u);\n  } catch (e) {\n    report(e);\n  }\n  await fetch(v, opts);\n}\n";
        let query = qc("fetch($$$ARGS)", Relation::NotInside, "try { $$$B } catch ($E) { $$$C }", Family::JavaScript);
        assert_eq!(find(&query, src), vec!["fetch(v, opts)"]);
        let query = qc("fetch($$$ARGS)", Relation::Inside, "try { $$$B } catch ($E) { $$$C }", Family::JavaScript);
        assert_eq!(find(&query, src), vec!["fetch(u)"]);
        // Same in TypeScript.
        let query = qc("fetch($$$ARGS)", Relation::NotInside, "try { $$$B } catch ($E) { $$$C }", Family::TypeScript);
        assert_eq!(find(&query, "async function a(): Promise<void> { try { await fetch(u) } catch (e) {} ; fetch(w) }"), vec!["fetch(w)"]);
    }

    #[test]
    fn has_and_not_has() {
        let src = "function a() { await x(); }\nfunction b() { return 1; }\nfunction c() { if (y) { await z(); } }";
        let query = qc("function $F($$$P) { $$$B }", Relation::Has, "await $E", Family::JavaScript);
        let ms = matches(&query, src);
        let names: Vec<&str> = ms.iter().map(|m| cap(m, "F")).collect();
        assert_eq!(names, vec!["a", "c"]);
        let query = qc("function $F($$$P) { $$$B }", Relation::NotHas, "await $E", Family::JavaScript);
        let ms = matches(&query, src);
        assert_eq!(ms.iter().map(|m| cap(m, "F")).collect::<Vec<_>>(), vec!["b"]);
    }

    #[test]
    fn constraint_shares_metavariables() {
        // Calls whose argument is used again inside the same call's callback.
        let src = "use(a, () => a); use(a, () => b);";
        let query = qc("use($X, $CB)", Relation::Has, "$X", Family::JavaScript);
        // `$X` alone as a constraint is rejected (it matches everything)…
        assert!(compile(&query, &[]).is_err());
        // …but code around it works and must agree with the main capture.
        let query = qc("use($X, $CB)", Relation::Has, "() => $X", Family::JavaScript);
        assert_eq!(find(&query, src), vec!["use(a, () => a)"]);
    }

    #[test]
    fn python_patterns() {
        let src = "print(x)\nprint(x, y)\nif ok:\n    print(  'a' )\nlogging.info(x)\n";
        assert_eq!(find(&q("print($A)", Family::Python), src), vec!["print(x)", "print(  'a' )"]);
        let src = "def f(a, b):\n    pass\n\ndef g():\n    return 1\n\ndef h(): pass\n";
        let ms = matches(&q("def $F($$$P): pass", Family::Python), src);
        assert_eq!(ms.iter().map(|m| cap(m, "F")).collect::<Vec<_>>(), vec!["f", "h"]);
        // Multi-line pattern with an indented block.
        let ms = matches(&q("def $F():\n    $$$BODY", Family::Python), src);
        assert_eq!(ms.iter().map(|m| cap(m, "F")).collect::<Vec<_>>(), vec!["g", "h"]);
        assert_eq!(rewrite(&q("print($$$A)", Family::Python), "logging.info($$$A)", src_py()), "logging.info('a', b)\nif x:\n    logging.info(c)\n");
    }

    fn src_py() -> &'static str {
        "print('a', b)\nif x:\n    print(c)\n"
    }

    #[test]
    fn python_not_inside_try() {
        let src = "try:\n    requests.get(u)\nexcept Exception:\n    pass\nrequests.get(v)\n";
        let query = qc("requests.get($$$A)", Relation::NotInside, "try:\n    $$$B\nexcept $E:\n    $$$C", Family::Python);
        assert_eq!(find(&query, src), vec!["requests.get(v)"]);
    }

    #[test]
    fn rust_patterns() {
        let src = "fn main() {\n    let a = x.unwrap();\n    let b = y.expect(\"no\");\n    z.unwrap()\n}\n";
        assert_eq!(find(&q("$A.unwrap()", Family::Rust), src), vec!["x.unwrap()", "z.unwrap()"]);
        let src = "fn a() {}\nfn b(x: u8) -> u8 { x }\npub fn c(s: &str) {}\n";
        let ms = matches(&q("fn $F($$$P) { $$$B }", Family::Rust), src);
        assert_eq!(ms.iter().map(|m| cap(m, "F")).collect::<Vec<_>>(), vec!["a"]);
        assert_eq!(find(&q("let $X = $Y;", Family::Rust), "fn f() { let a = 1; let mut b = 2; }"), vec!["let a = 1;"]);
        assert_eq!(find(&q("println!($$$A)", Family::Rust), "fn f() { println!(\"{}\", x); print!(\"y\"); }"), vec!["println!(\"{}\", x)"]);
    }

    #[test]
    fn go_patterns() {
        let src = "package main\n\nfunc f() error {\n\tif err != nil {\n\t\treturn err\n\t}\n\tif err != nil {\n\t\treturn nil, err\n\t}\n\tfmt.Println(\"a\", b)\n\treturn nil\n}\n";
        assert_eq!(find(&q("fmt.Println($$$A)", Family::Go), src), vec!["fmt.Println(\"a\", b)"]);
        let got = find(&q("if err != nil { return $$$R }", Family::Go), src);
        assert_eq!(got.len(), 2, "{got:?}");
        assert_eq!(find(&q("func $F() error { $$$B }", Family::Go), src).len(), 1);
    }

    #[test]
    fn c_and_cpp_patterns() {
        let src = "#include <stdio.h>\nint main(void) {\n  printf(\"%d\\n\", x);\n  printf(\"hi\");\n  if (p == NULL) { return 1; }\n  return 0;\n}\n";
        assert_eq!(find(&q("printf($FMT)", Family::C), src), vec!["printf(\"hi\")"]);
        assert_eq!(find(&q("printf($$$A)", Family::C), src).len(), 2);
        assert_eq!(find(&q("if ($P == NULL) { return $R; }", Family::C), src), vec!["if (p == NULL) { return 1; }"]);
        let cpp = "void f() { std::cout << x; v.push_back(1); v.push_back(a + b); }";
        assert_eq!(find(&q("$V.push_back($X)", Family::Cpp), cpp), vec!["v.push_back(1)", "v.push_back(a + b)"]);
        assert_eq!(rewrite(&q("$V.push_back($X)", Family::Cpp), "$V.emplace_back($X)", cpp), "void f() { std::cout << x; v.emplace_back(1); v.emplace_back(a + b); }");
    }

    #[test]
    fn other_languages_fall_out() {
        assert_eq!(find(&q("print($X)", Family::Dart), "void main() { print(a); print(b, c); }"), vec!["print(a)"]);
        assert_eq!(find(&q("color: $C;", Family::Css), "a { color: red; margin: 0; }\nb { color: blue }").len(), 2);
        assert_eq!(find(&q("tsx_fn($A)", Family::TypeScript), "const x = tsx_fn<number>(1); tsx_fn(2);"), vec!["tsx_fn(2)"]);
    }

    #[test]
    fn auto_language_picks_what_parses() {
        let c = compile(&Query::new("print($X)"), &[Family::Python, Family::JavaScript]).unwrap();
        assert!(c.candidates.contains(&Family::Python) && c.candidates.contains(&Family::JavaScript));
        // `def … :` only parses as Python.
        let c = compile(&Query::new("def $F(): pass"), &[Family::Python, Family::JavaScript, Family::Rust]).unwrap();
        assert_eq!(c.candidates, vec![Family::Python]);
        // The shell is dropped when something else fits.
        let c = compile(&Query::new("foo($A)"), &[Family::JavaScript, Family::Bash]).unwrap();
        assert!(!c.candidates.contains(&Family::Bash));
    }

    #[test]
    fn errors_are_plain_words() {
        let e = compile(&q("console.log($MSG", Family::JavaScript), &[]).unwrap_err();
        assert!(e.starts_with("Not valid JavaScript"), "{e}");
        assert!(e.contains("column"), "{e}");
        let e = compile(&Query::new("if (x { )"), &[Family::JavaScript, Family::Python]).unwrap_err();
        assert!(e.contains("JavaScript or Python"), "{e}");
        let e = compile(&q("$X", Family::JavaScript), &[]).unwrap_err();
        assert!(e.contains("only of a metavariable"), "{e}");
        let e = compile(&qc("fetch($A)", Relation::Inside, "try {", Family::JavaScript), &[]).unwrap_err();
        assert!(e.starts_with("The constraint is not valid JavaScript"), "{e}");
        assert!(compile(&q("", Family::JavaScript), &[]).is_err());
    }

    #[test]
    fn error_messages_name_the_problem() {
        let e = compile(&q("console.log($MSG", Family::JavaScript), &[]).unwrap_err();
        assert_eq!(e, "Not valid JavaScript: the `(` at column 12 is never closed");
        let e = compile(&q("foo(a))", Family::JavaScript), &[]).unwrap_err();
        assert!(e.contains("`)` at column 7 has no opening"), "{e}");
        let e = compile(&q("f(\"x)", Family::JavaScript), &[]).unwrap_err();
        assert!(e.contains("string at column 3 is never closed"), "{e}");
        // Brackets fine, still not code: the parser's complaint, in the
        // user's spelling.
        let e = compile(&q("if $C then $X", Family::Python), &[]).unwrap_err();
        assert!(e.starts_with("Not valid Python: cannot make sense of `"), "{e}");
        assert!(!e.contains("__SSR"), "{e}");
        // A Python `def` whose body is not indented is incomplete, not a
        // pattern that silently matches nothing.
        let e = compile(&q("def $F($$$P):\n$$$BODY", Family::Python), &[]).unwrap_err();
        assert!(e.contains("incomplete") || e.contains("cannot make sense"), "{e}");
        assert!(bracket_problem("fn f<'a>(x: &'a str) -> &'a str { x }", true).is_none());
        assert!(bracket_problem("let c = '(';", true).is_none());
        assert!(bracket_problem("print('(')", false).is_none());
        assert!(bracket_problem("fn f<'a>(x: &'a str }", true).unwrap().contains("`(` at column 9 is closed by `}`"));
    }

    #[test]
    fn template_validation() {
        let names = defined_names("console.log($MSG)");
        assert_eq!(template_error("logger.info($MSG)", &names), None);
        let e = template_error("logger.info($MESSAGE)", &names).unwrap();
        assert!(e.contains("$MESSAGE") && e.contains("$MSG"), "{e}");
        assert!(template_error("f($_)", &names).unwrap().contains("without capturing"));
        // `$` that is not a metavariable is plain text.
        assert_eq!(template_error("$(sel).text($MSG)", &names), None);
    }

    #[test]
    fn multi_line_template_is_indented_to_the_match() {
        let src = "function f() {\n    if (a) {\n        doIt(x);\n    }\n}\n";
        let out = rewrite(&q("doIt($X);", Family::JavaScript), "if ($X) {\n  doIt($X);\n}", src);
        assert_eq!(out, "function f() {\n    if (a) {\n        if (x) {\n          doIt(x);\n        }\n    }\n}\n");
    }

    #[test]
    fn multi_line_capture_is_reindented() {
        // A two-level-deep block moved one level out keeps its own shape.
        let src = "class A {\n    run() {\n        wrap(() => {\n            step1();\n            step2();\n        });\n    }\n}\n";
        let out = rewrite(&q("wrap($FN)", Family::JavaScript), "go(\n  $FN\n)", src);
        assert_eq!(out, "class A {\n    run() {\n        go(\n          () => {\n              step1();\n              step2();\n          }\n        );\n    }\n}\n");
    }

    #[test]
    fn arguments_on_their_own_lines_keep_their_indent() {
        // `$$$ARGS` starts a line of its own in the source but lands after
        // `logger.debug(`: its next lines stay indented, not pulled left.
        let src = "console.log(\n  \"multi\",\n  line\n);\nfunction f() {\n    if (a) {\n        console.log(\n          x,\n          y\n        );\n    }\n}\n";
        let out = rewrite(&q("console.log($$$ARGS)", Family::JavaScript), "logger.debug($$$ARGS)", src);
        assert_eq!(out, "logger.debug(\"multi\",\n  line);\nfunction f() {\n    if (a) {\n        logger.debug(x,\n          y);\n    }\n}\n");
        // Python, a multi-line template.
        let src = "def f():\n    print(\n        a,\n        b,\n    )\n";
        let out = rewrite(&q("print($$$A)", Family::Python), "if DEBUG:\n    print($$$A)", src);
        assert_eq!(out, "def f():\n    if DEBUG:\n        print(a,\n            b)\n");
    }

    #[test]
    fn python_block_rewrite_reindents() {
        let src = "def f():\n    if ok:\n        with lock:\n            a()\n            b()\n";
        let query = q("with lock:\n    $$$BODY", Family::Python);
        let out = rewrite(&query, "lock.acquire()\ntry:\n    $$$BODY\nfinally:\n    lock.release()", src);
        assert_eq!(out, "def f():\n    if ok:\n        lock.acquire()\n        try:\n            a()\n            b()\n        finally:\n            lock.release()\n");
    }

    #[test]
    fn edits_apply_from_the_end() {
        let src = "aa bb cc";
        let out = apply_edits(src, &[(0, 2, "x".into()), (3, 5, "yyyy".into()), (6, 8, "".into())]);
        assert_eq!(out, "x yyyy ");
    }

    #[test]
    fn match_positions_are_lines_and_char_columns() {
        let ms = matches(&q("f($A)", Family::JavaScript), "// é\nlet é = 1; f(é)\n");
        assert_eq!((ms[0].line, ms[0].col, ms[0].end_line), (1, 11, 1));
        assert_eq!(ms[0].prefix, "let é = 1; ");
        assert_eq!(ms[0].suffix, "");
    }

    #[test]
    fn literals_prefilter() {
        let c = compile(&q("console.log($MSG)", Family::JavaScript), &[]).unwrap();
        let lp = &c.langs[0];
        assert!(lp.literals.iter().any(|l| l == "console"), "{:?}", lp.literals);
        assert!(may_match(lp, "x; console.log(1)"));
        assert!(!may_match(lp, "print(1)"));
    }

    #[test]
    fn compile_is_fast() {
        let t = std::time::Instant::now();
        for _ in 0..10 {
            compile(&Query::new("foo($A, $$$B)"), &[]).unwrap();
        }
        let per = t.elapsed().as_secs_f64() * 100.0;
        assert!(per < 50.0, "compile took {per:.1} ms");
    }

    #[test]
    fn comments_in_the_pattern_are_ignored_too() {
        assert_eq!(find(&q("foo(/* the value */ $A)", Family::JavaScript), "foo(1); foo(1, 2)"), vec!["foo(1)"]);
        assert_eq!(find(&q("f($A) # note", Family::Python), "f(x)\n"), vec!["f(x)"]);
    }

    #[test]
    fn metavariables_in_name_positions() {
        let ms = matches(&q("$OBJ.$METHOD($$$ARGS)", Family::JavaScript), "a.b(1); c.d.e(); f(2);");
        let got: Vec<(&str, &str)> = ms.iter().map(|m| (cap(m, "OBJ"), cap(m, "METHOD"))).collect();
        assert_eq!(got, vec![("a", "b"), ("c.d", "e")]);
        // A Rust type.
        assert_eq!(find(&q("Option<$T>", Family::Rust), "fn f(x: Option<u8>) -> Option<Vec<u8>> { None }"), vec!["Option<u8>", "Option<Vec<u8>>"]);
    }

    #[test]
    fn several_multi_metavariables_in_one_list() {
        let ms = matches(&q("f($$$A, 0, $$$B)", Family::JavaScript), "f(1, 2, 0, 3); f(0); f(1, 2);");
        let got: Vec<(&str, &str)> = ms.iter().map(|m| (cap(m, "A"), cap(m, "B"))).collect();
        assert_eq!(got, vec![("1, 2", "3"), ("", "")]);
        // A long list with three `$$$` stays quick (the step budget bounds
        // backtracking).
        let args: Vec<String> = (0..300).map(|i| i.to_string()).collect();
        let src = format!("f({});", args.join(", "));
        let t = std::time::Instant::now();
        let _ = find(&q("f($$$A, $$$B, $$$C, x)", Family::JavaScript), &src);
        assert!(t.elapsed().as_millis() < 3000, "took {:?}", t.elapsed());
    }

    #[test]
    fn tsx_and_jsx() {
        let src = "export function App() {\n  const [n, setN] = useState(0);\n  return <div onClick={() => setN(n + 1)}>{n}</div>;\n}\n";
        let query = Query { pattern: "useState($INIT)".into(), relation: Relation::NotInside, constraint: String::new(), family: Some(Family::TypeScript) };
        let c = compile(&query, &[]).unwrap();
        assert_eq!(search_source(&c, Lang::Tsx, src, 10).len(), 1);
        assert_eq!(find(&q("<div onClick={$H}>{$$$C}</div>", Family::JavaScript), src).len(), 1);
    }

    #[test]
    fn go_multi_line_pattern() {
        let src = "package p\n\nfunc f() error {\n\tv, err := load()\n\tif err != nil {\n\t\treturn err\n\t}\n\treturn use(v)\n}\n";
        let ms = matches(&q("$V, err := $CALL\nif err != nil {\n\treturn err\n}", Family::Go), src);
        assert_eq!(ms.len(), 1);
        assert_eq!(cap(&ms[0], "CALL"), "load()");
        // Written on one line with `;` it is the same code.
        assert_eq!(find(&q("if err != nil { return err; }", Family::Go), src).len(), 1);
    }

    #[test]
    fn sequences_in_python_and_rust() {
        let src = "def f():\n    a = open(p)\n    data = a.read()\n    return data\n";
        let ms = matches(&q("$F = open($P)\n$D = $F.read()", Family::Python), src);
        assert_eq!(ms.len(), 1);
        assert_eq!((cap(&ms[0], "F"), cap(&ms[0], "D")), ("a", "data"));
        let src = "fn f() { let a = 1; let b = a + 1; let c = 2; }";
        assert_eq!(find(&q("let $A = 1;\nlet $B = $A + 1;", Family::Rust), src), vec!["let a = 1; let b = a + 1;"]);
    }

    #[test]
    fn skipped_inner_matches_stay_as_they_are() {
        let src = "foo(1, foo(2));";
        let c = compile(&q("foo($$$A)", Family::JavaScript), &[]).unwrap();
        let ms = search_source(&c, Lang::Js, src, 10);
        assert_eq!(ms.len(), 2);
        let segs = parse_template("bar($$$A)");
        let all = |_: usize| true;
        let rw = Rewrite { matches: &ms, segs: &segs, strip_semi: false, active: &all };
        assert_eq!(apply_edits(src, &rw.edits()), "bar(1, bar(2));");
        let outer_only = |i: usize| i == 0;
        let rw = Rewrite { matches: &ms, segs: &segs, strip_semi: false, active: &outer_only };
        assert_eq!(apply_edits(src, &rw.edits()), "bar(1, foo(2));");
        let inner_only = |i: usize| i == 1;
        let rw = Rewrite { matches: &ms, segs: &segs, strip_semi: false, active: &inner_only };
        assert_eq!(apply_edits(src, &rw.edits()), "foo(1, bar(2));");
    }

    #[test]
    fn crlf_files() {
        let src = "if (a) {\r\n    go(1);\r\n}\r\n";
        let ms = matches(&q("go($X)", Family::JavaScript), src);
        assert_eq!((ms[0].line, ms[0].col), (1, 4));
        assert_eq!(rewrite(&q("go($X)", Family::JavaScript), "run($X)", src), "if (a) {\r\n    run(1);\r\n}\r\n");
    }

    #[test]
    fn big_file_is_quick() {
        let mut src = String::new();
        for i in 0..5000 {
            src.push_str(&format!("function f{i}(a, b) {{\n  const x = a + b * {i};\n  console.log(x, a);\n  return g(x);\n}}\n"));
        }
        let t = std::time::Instant::now();
        let c = compile(&q("console.log($$$A)", Family::JavaScript), &[]).unwrap();
        assert_eq!(search_source(&c, Lang::Js, &src, 100_000).len(), 5000);
        // The cap stops the walk early.
        assert_eq!(search_source(&c, Lang::Js, &src, 10).len(), 10);
        // Debug build; a release build is several times faster.
        assert!(t.elapsed().as_millis() < 4000, "took {:?}", t.elapsed());
    }

    /// The anchored search finds exactly what visiting every node finds.
    fn same_with_and_without_anchors(query: &Query, lang: Lang, src: &str) -> usize {
        let c = compile(query, &[]).unwrap();
        let lp = c.langs.iter().find(|l| l.lang == lang).unwrap();
        assert!(!lp.anchors.is_empty(), "{:?} has no anchor", query.pattern);
        let mut parser = Parser::new();
        let tree = parse(&mut parser, lang, src).unwrap();
        let fast = find_matches(&c, lp, src, &tree, usize::MAX);
        let mut walk = lp.clone();
        walk.anchors.clear();
        let slow = find_matches(&c, &walk, src, &tree, usize::MAX);
        assert_eq!(fast, slow, "{:?}", query.pattern);
        fast.len()
    }

    #[test]
    fn anchored_search_equals_full_walk() {
        let js = "function a() { try { fetch(x).then(r => r.json()); } catch (e) { log(e); } }\nconst v = fetch(fetch(y));\n// fetch(z) in a comment\nlet s = 'fetch(w)';\nclass K { m() { console.log(1, 2); console.log(); } }\n";
        // (Not the ones in the comment and the string.)
        assert_eq!(same_with_and_without_anchors(&q("fetch($$$A)", Family::JavaScript), Lang::Js, js), 3);
        assert_eq!(same_with_and_without_anchors(&qc("fetch($$$A)", Relation::NotInside, "try { $$$B } catch ($E) { $$$C }", Family::JavaScript), Lang::Js, js), 2);
        assert_eq!(same_with_and_without_anchors(&q("console.log($$$A)", Family::JavaScript), Lang::Js, js), 2);
        assert_eq!(same_with_and_without_anchors(&q("const $V = fetch($$$A);", Family::JavaScript), Lang::Js, js), 1);
        let py = "def f(a):\n    print(a)\n    if a:\n        print(a, 1)\n    return a\n\ndef g():\n    pass\n";
        assert_eq!(same_with_and_without_anchors(&q("print($$$A)", Family::Python), Lang::Python, py), 2);
        assert_eq!(same_with_and_without_anchors(&q("def $F($$$P):\n    $$$B", Family::Python), Lang::Python, py), 2);
        assert_eq!(same_with_and_without_anchors(&q("print($A)\nif $A:\n    $$$B", Family::Python), Lang::Python, py), 1);
        let rs = "fn f() -> Option<u8> { let a = x.unwrap(); let b = y.unwrap().z.unwrap(); if let Some(v) = a { v } else { 0 } }";
        assert_eq!(same_with_and_without_anchors(&q("$A.unwrap()", Family::Rust), Lang::Rust, rs), 3);
        assert_eq!(same_with_and_without_anchors(&q("if let Some($X) = $E { $$$B } else { $$$C }", Family::Rust), Lang::Rust, rs), 1);
        assert_eq!(same_with_and_without_anchors(&q("let $X = $Y;", Family::Rust), Lang::Rust, rs), 2);
    }

    #[test]
    fn examples_compile() {
        for (title, pat, rel, cons, tpl, fam) in EXAMPLES {
            let query = Query { pattern: pat.into(), relation: rel, constraint: cons.into(), family: fam };
            compile(&query, &[Family::JavaScript, Family::TypeScript, Family::Python, Family::Rust]).unwrap_or_else(|e| panic!("{title}: {e}"));
            if !tpl.is_empty() {
                assert_eq!(template_error(tpl, &defined_names(pat)), None, "{title}");
            }
        }
    }
}

/// `SSR_BENCH_DIR=… cargo test -p ide-app --bins ssr_bench -- --ignored --nocapture`:
/// parse and match time over every `.rs` file under a folder, one thread.
#[cfg(test)]
mod ssr_bench {
    use super::*;

    #[test]
    #[ignore]
    fn ssr_bench() {
        let Ok(dir) = std::env::var("SSR_BENCH_DIR") else { return };
        let mut files = Vec::new();
        let mut stack = vec![std::path::PathBuf::from(dir)];
        while let Some(d) = stack.pop() {
            for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                } else if p.extension().is_some_and(|x| x == "rs") {
                    files.push(std::fs::read_to_string(&p).unwrap_or_default());
                }
            }
        }
        let bytes: usize = files.iter().map(|f| f.len()).sum();
        let mut parser = Parser::new();
        let t = std::time::Instant::now();
        let trees: Vec<Tree> = files.iter().map(|f| parse(&mut parser, Lang::Rust, f).unwrap()).collect();
        let parse_ms = t.elapsed().as_secs_f64() * 1e3;
        eprintln!("BENCH {} files, {} KB: parse {parse_ms:.0} ms ({:.1} MB/s)", files.len(), bytes / 1024, bytes as f64 / 1e6 / (parse_ms / 1e3));
        for pat in ["$A.unwrap()", "let $X = $Y;", "if let Some($X) = $E { $$$B }", "$X.clone()", "self.$F($$$A)"] {
            let c = compile(&Query { pattern: pat.into(), relation: Relation::NotInside, constraint: String::new(), family: Some(Family::Rust) }, &[]).unwrap();
            let lp = &c.langs[0];
            let t = std::time::Instant::now();
            let fast: Vec<Vec<Match>> = files.iter().zip(&trees).map(|(f, tr)| find_matches(&c, lp, f, tr, usize::MAX)).collect();
            let fast_ms = t.elapsed().as_secs_f64() * 1e3;
            let mut walk = lp.clone();
            walk.anchors.clear();
            let t = std::time::Instant::now();
            let slow: Vec<Vec<Match>> = files.iter().zip(&trees).map(|(f, tr)| find_matches(&c, &walk, f, tr, usize::MAX)).collect();
            let slow_ms = t.elapsed().as_secs_f64() * 1e3;
            let n: usize = fast.iter().map(|v| v.len()).sum();
            assert!(fast == slow, "{pat}: anchored and full-walk results differ");
            eprintln!("BENCH {pat:?}: {n} matches, match {fast_ms:.0} ms anchored / {slow_ms:.0} ms visiting every node");
        }
    }
}
