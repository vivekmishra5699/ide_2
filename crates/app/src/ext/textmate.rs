//! TextMate grammars: syntax highlighting for languages that come from
//! extensions.
//!
//! A grammar is a tree of rules — `match` (one regex), `begin`/`end` and
//! `begin`/`while` (a region with its own nested rules) — written for the
//! Oniguruma regex engine. Tokenizing is line by line: the rule stack at the
//! end of a line is the state the next line starts from, which is what makes
//! it incremental (only lines after an edit, until the state settles, are
//! redone).
//!
//! This follows the algorithm of `vscode-textmate` (the engine VS Code
//! uses), including the parts grammars in the wild depend on: `\G` / `\A`
//! anchors, back-references from `end` into `begin`, captures that are
//! tokenized again with their own patterns, `while` rules, includes across
//! grammars and injections. Tokens come out as highlight kinds (indices into
//! `syntax::HIGHLIGHT_NAMES`), so extension languages are coloured by the
//! same themes as the built-in ones.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use onig::{Regex, RegexOptions, Region, SearchOptions, Syntax};
use serde_json::Value;

use crate::syntax::{Span, HIGHLIGHT_NAMES};

/// A character that no line contains: put where `\A` / `\G` may not match.
const NEVER: char = '\u{ffff}';

// ---------------------------------------------------------------- scopes

/// The highlight kind a scope name gives a token, if any.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    /// Says nothing; the enclosing scope decides.
    Inherit,
    /// Embedded code: stops inheriting (code inside a string template is
    /// not string-coloured).
    Reset,
    Is(u16),
}

fn kind_index(name: &str) -> u16 {
    HIGHLIGHT_NAMES.iter().position(|n| *n == name).unwrap_or(0) as u16
}

/// Map a TextMate scope to a highlight kind. Most specific rules first.
fn kind_for_scope(scope: &str) -> Kind {
    let is = |n: &str| Kind::Is(kind_index(n));
    let has = |p: &str| scope == p || (scope.starts_with(p) && scope.as_bytes().get(p.len()) == Some(&b'.'));
    // Code embedded in something else (a string template, another
    // language's block) starts afresh.
    if has("meta.embedded") || has("meta.interpolation") || has("meta.template.expression") || (has("source") && !scope.contains("string")) {
        return Kind::Reset;
    }
    // The dotted path of an import / package line is plain text in most
    // themes, though grammars file it under `storage`.
    if has("storage.modifier.import") || has("storage.modifier.package") {
        return Kind::Inherit;
    }
    if has("comment") || has("punctuation.definition.comment") {
        return is("comment");
    }
    if has("string.regexp") {
        return is("string.special");
    }
    if has("constant.character.escape") {
        return is("string.escape");
    }
    if has("string") || has("punctuation.definition.string") || has("markup.inline.raw") || has("markup.raw") || has("markup.fenced_code") {
        return is("string");
    }
    if has("constant.numeric") {
        return is("number");
    }
    if has("constant.language") || has("support.constant") {
        return is("constant.builtin");
    }
    if has("constant.other.symbol") || has("constant.other.placeholder") || has("markup.underline.link") {
        return is("string.special");
    }
    if has("constant") || has("variable.other.constant") || has("variable.other.enummember") {
        return is("constant");
    }
    if has("keyword.operator") {
        // Operators spelled as words read as keywords.
        const WORDY: &[&str] = &["new", "expression", "word", "wordlike", "logical.python", "delete", "typeof", "instanceof", "sizeof", "alignof", "in", "of", "is", "as", "cast", "void", "await", "spread.kotlin", "non-symbolic"];
        // Whole segments only: `.as` must not catch `.assignment`.
        let rest = &scope["keyword.operator".len()..];
        let wordy = WORDY.iter().any(|w| rest.strip_prefix('.').and_then(|r| r.strip_prefix(w)).is_some_and(|after| after.is_empty() || after.starts_with('.')));
        return if wordy { is("keyword") } else { is("operator") };
    }
    if has("storage.type.primitive") || has("storage.type.built-in") || has("storage.type.builtin") || has("storage.type.numeric") || has("storage.type.boolean") || has("support.type.primitive") || has("support.type.builtin") || has("keyword.type") {
        return is("type.builtin");
    }
    // Java-family grammars put class names under `storage.type.<lang>`.
    if matches!(scope, "storage.type.java" | "storage.type.generic.java" | "storage.type.object.array.java" | "storage.type.groovy" | "storage.type.scala" | "storage.type.cs") {
        return is("type");
    }
    if has("keyword") || has("storage") || has("markup.deleted") {
        return is("keyword");
    }
    if has("entity.name.function.macro") || has("entity.name.function.preprocessor") || has("support.function.macro") {
        return is("function.macro");
    }
    if has("entity.name.function.decorator") || has("meta.decorator") || has("punctuation.decorator") || has("entity.other.attribute-name") || has("storage.type.annotation") || has("meta.annotation.identifier") {
        return is("attribute");
    }
    if has("entity.name.function.member") || has("entity.name.method") {
        return is("function.method");
    }
    if has("support.function.builtin") {
        return is("function.builtin");
    }
    if has("entity.name.function") || has("support.function") || has("entity.name.section") || has("markup.heading") {
        return is("function");
    }
    if has("entity.name.tag") {
        return is("tag");
    }
    if has("entity.name.label") {
        return is("label");
    }
    if has("entity.name.type") || has("entity.name.class") || has("entity.name.struct") || has("entity.name.enum") || has("entity.name.interface") || has("entity.name.namespace") || has("entity.name.module") || has("entity.other.inherited-class") || has("support.class") || has("support.type") || has("markup.changed") {
        return is("type");
    }
    if has("variable.parameter") {
        return is("variable.parameter");
    }
    if has("variable.language") || has("support.variable") {
        return is("variable.builtin");
    }
    if has("variable.other.property") || has("variable.other.member") || has("variable.other.object.property") || has("meta.object-literal.key") || has("support.type.property-name") || has("entity.name.tag.yaml") {
        return is("property");
    }
    if has("variable") {
        return is("variable");
    }
    if has("punctuation.section.embedded") || has("punctuation.definition.template-expression") || has("punctuation.definition.interpolation") {
        return is("punctuation.special");
    }
    if has("punctuation.separator") || has("punctuation.terminator") || has("punctuation.accessor") {
        return is("punctuation.delimiter");
    }
    if has("punctuation.definition.tag") || has("punctuation.section") || has("punctuation.definition.block") || has("punctuation.definition.parameters") || has("punctuation.definition.arguments") || has("meta.brace") || scope.contains("bracket") || scope.contains("brace") || scope.contains("paren") {
        return is("punctuation.bracket");
    }
    if has("punctuation") {
        return is("punctuation");
    }
    if has("markup.quote") {
        return is("comment");
    }
    if has("markup.inserted") {
        return is("string");
    }
    Kind::Inherit
}

/// One scope on the stack a token sits in.
struct ScopeNode {
    parent: Scopes,
    name: Rc<str>,
    /// Kind of a token whose innermost scope this is (already resolved
    /// through the parents).
    kind: Option<u16>,
}

type Scopes = Option<Rc<ScopeNode>>;

fn scope_kind(s: &Scopes) -> Option<u16> {
    s.as_ref().and_then(|n| n.kind)
}

/// `base` with the (space-separated) scope names in `names` pushed on.
fn push_scopes(base: &Scopes, names: &str) -> Scopes {
    let mut cur = base.clone();
    for name in names.split_whitespace() {
        let kind = match kind_for_scope(name) {
            Kind::Is(k) => Some(k),
            Kind::Reset => None,
            Kind::Inherit => scope_kind(&cur),
        };
        cur = Some(Rc::new(ScopeNode { parent: cur, name: Rc::from(name), kind }));
    }
    cur
}

fn scope_names(s: &Scopes) -> Vec<&str> {
    let mut out = Vec::new();
    let mut cur = s.as_ref();
    while let Some(n) = cur {
        out.push(&*n.name);
        cur = n.parent.as_ref();
    }
    out.reverse();
    out
}

fn scopes_equal(a: &Scopes, b: &Scopes) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => Rc::ptr_eq(x, y) || (x.name == y.name && scopes_equal(&x.parent, &y.parent)),
        _ => false,
    }
}

// ---------------------------------------------------------------- regexes

/// A grammar regex. `\A` and `\G` only hold at certain positions, which the
/// regex engine can't be told per search; so up to four variants are
/// compiled (each anchor either live or replaced by a never-matching
/// character), on first use.
struct Pat {
    id: usize,
    src: String,
    has_a: bool,
    has_g: bool,
    compiled: [RefCell<Option<Option<Rc<Regex>>>>; 4],
}

thread_local! {
    static NEXT_PAT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl Pat {
    fn new(src: &str) -> Pat {
        let (mut has_a, mut has_g) = (false, false);
        let b = src.as_bytes();
        let mut i = 0;
        while i + 1 < b.len() {
            if b[i] == b'\\' {
                has_a |= b[i + 1] == b'A';
                has_g |= b[i + 1] == b'G';
                i += 2;
            } else {
                i += 1;
            }
        }
        let id = NEXT_PAT.with(|n| {
            let v = n.get();
            n.set(v + 1);
            v
        });
        Pat { id, src: src.to_string(), has_a, has_g, compiled: Default::default() }
    }

    /// The regex for a search where `\A` / `\G` may (`allow_*`) match.
    fn regex(&self, allow_a: bool, allow_g: bool) -> Option<Rc<Regex>> {
        let (a, g) = (allow_a || !self.has_a, allow_g || !self.has_g);
        let slot = &self.compiled[usize::from(a) * 2 + usize::from(g)];
        if let Some(r) = slot.borrow().as_ref() {
            return r.clone();
        }
        let mut src = String::with_capacity(self.src.len());
        let mut chars = self.src.chars();
        while let Some(c) = chars.next() {
            if c != '\\' {
                src.push(c);
                continue;
            }
            match chars.next() {
                Some('A') if !a => src.push(NEVER),
                Some('G') if !g => src.push(NEVER),
                Some(n) => {
                    src.push('\\');
                    src.push(n);
                }
                None => src.push('\\'),
            }
        }
        let built = match Regex::with_options(&src, RegexOptions::REGEX_OPTION_CAPTURE_GROUP, Syntax::default()) {
            Ok(r) => Some(Rc::new(r)),
            Err(e) => {
                tracing::debug!("grammar regex does not compile ({e}): {}", self.src.chars().take(80).collect::<String>());
                None
            }
        };
        *slot.borrow_mut() = Some(built.clone());
        built
    }

    /// Whether a result of this pattern can be reused at a later position
    /// on the same line (not if it depends on where the search starts).
    fn position_independent(&self) -> bool {
        !self.has_g
    }
}

/// Capture groups of one match: byte ranges into the line.
type Caps = Rc<Vec<Option<(usize, usize)>>>;

/// Per-line memo of searches: a pattern that matched at or after the
/// current position (or not at all) needn't be searched again.
#[derive(Default)]
struct SearchCache {
    epoch: u32,
    entries: HashMap<(usize, bool), (u32, usize, Option<Caps>)>,
}

impl SearchCache {
    fn next_line(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        if self.entries.len() > 20_000 {
            self.entries.clear();
        }
    }

    fn search(&mut self, pat: &Pat, line: &str, pos: usize, allow_a: bool, allow_g: bool) -> Option<Caps> {
        let cacheable = pat.position_independent();
        let key = (pat.id, allow_a);
        if cacheable {
            if let Some((epoch, from, res)) = self.entries.get(&key) {
                if *epoch == self.epoch && *from <= pos {
                    match res {
                        None => return None,
                        Some(c) if c[0].is_some_and(|m| m.0 >= pos) => return Some(c.clone()),
                        _ => {}
                    }
                }
            }
        }
        let re = pat.regex(allow_a, allow_g)?;
        let mut region = Region::new();
        let found = re.search_with_options(line, pos, line.len(), SearchOptions::SEARCH_OPTION_NONE, Some(&mut region));
        let res = found.map(|_| Rc::new((0..region.len()).map(|i| region.pos(i)).collect::<Vec<_>>()));
        if cacheable {
            self.entries.insert(key, (self.epoch, pos, res.clone()));
        }
        res
    }
}

// ---------------------------------------------------------------- grammar

/// A reference to a rule: `(grammar index, rule index)`.
type RuleRef = (usize, usize);

/// What a `patterns` entry points at.
#[derive(Clone, Debug)]
enum Inc {
    Rule(usize),
    /// `$self`: this grammar's top level.
    SelfRef,
    /// `$base`: the top level of the grammar the document started in.
    Base,
    /// Another grammar by scope name, or one rule of its repository.
    External(String, Option<String>),
}

/// A capture group's styling.
struct Capture {
    name: Option<String>,
    /// A rule whose patterns tokenize the captured text.
    rule: Option<usize>,
}

type Captures = Rc<HashMap<usize, Capture>>;

enum RuleKind {
    /// Only groups other patterns.
    Group,
    Match { pat: Pat, captures: Captures },
    /// `end_pat` is the `end` regex as written; when it refers back to
    /// `begin`'s groups it is rebuilt per region instead.
    BeginEnd { begin: Pat, end: String, end_has_backrefs: bool, end_pat: Rc<Pat>, begin_captures: Captures, end_captures: Captures, apply_end_last: bool },
    BeginWhile { begin: Pat, while_: String, while_has_backrefs: bool, while_pat: Rc<Pat>, begin_captures: Captures, while_captures: Captures },
}

struct Rule {
    kind: RuleKind,
    name: Option<String>,
    content_name: Option<String>,
    patterns: Vec<Inc>,
}

struct Grammar {
    rules: Vec<Rule>,
    root: usize,
    repository: HashMap<String, usize>,
    /// `injections`: selector → rule.
    injections: Vec<(Selector, usize)>,
    /// Selector under which this whole grammar injects itself (`injectTo`).
    injection_selector: Option<Selector>,
}

fn has_backrefs(src: &str) -> bool {
    let b = src.as_bytes();
    let mut i = 0;
    while i + 1 < b.len() {
        if b[i] == b'\\' {
            if b[i + 1].is_ascii_digit() && b[i + 1] != b'0' {
                return true;
            }
            i += 2;
        } else {
            i += 1;
        }
    }
    false
}

/// `end` / `while` source with `\1`… replaced by what the `begin` groups
/// matched (escaped so it is taken literally).
fn resolve_backrefs(src: &str, line: &str, caps: &[Option<(usize, usize)>]) -> String {
    let mut out = String::with_capacity(src.len());
    let mut chars = src.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.peek().copied() {
            Some(d) if d.is_ascii_digit() && d != '0' => {
                chars.next();
                let text = caps.get(d.to_digit(10).unwrap_or(0) as usize).copied().flatten().map(|(s, e)| &line[s..e]).unwrap_or("");
                for ch in text.chars() {
                    if "\\^$.|?*+()[]{}-#/ ".contains(ch) {
                        out.push('\\');
                    }
                    out.push(ch);
                }
            }
            Some(n) => {
                chars.next();
                out.push('\\');
                out.push(n);
            }
            None => out.push('\\'),
        }
    }
    out
}

struct Compiler {
    rules: Vec<Rule>,
    /// Innermost repository last.
    repos: Vec<HashMap<String, usize>>,
}

impl Compiler {
    fn alloc(&mut self) -> usize {
        self.rules.push(Rule { kind: RuleKind::Group, name: None, content_name: None, patterns: Vec::new() });
        self.rules.len() - 1
    }

    /// Reserve ids for a repository's rules, then compile them (so rules can
    /// refer to each other, and to themselves).
    fn repository(&mut self, v: Option<&Value>) -> HashMap<String, usize> {
        let Some(obj) = v.and_then(Value::as_object) else { return HashMap::new() };
        let map: HashMap<String, usize> = obj.keys().map(|k| (k.clone(), self.alloc())).collect();
        self.repos.push(map.clone());
        for (k, def) in obj {
            let id = map[k];
            let rule = self.rule(def);
            self.rules[id] = rule;
        }
        self.repos.pop();
        map
    }

    fn include(&self, target: &str) -> Option<Inc> {
        if target == "$self" {
            return Some(Inc::SelfRef);
        }
        if target == "$base" {
            return Some(Inc::Base);
        }
        if let Some(name) = target.strip_prefix('#') {
            return self.repos.iter().rev().find_map(|r| r.get(name)).map(|id| Inc::Rule(*id));
        }
        Some(match target.split_once('#') {
            Some((scope, name)) => Inc::External(scope.to_string(), Some(name.to_string())),
            None => Inc::External(target.to_string(), None),
        })
    }

    fn patterns(&mut self, v: Option<&Value>) -> Vec<Inc> {
        let Some(list) = v.and_then(Value::as_array) else { return Vec::new() };
        let mut out = Vec::new();
        for p in list {
            if let Some(target) = p.get("include").and_then(Value::as_str) {
                out.extend(self.include(target));
            } else {
                let id = self.alloc();
                let rule = self.rule(p);
                self.rules[id] = rule;
                out.push(Inc::Rule(id));
            }
        }
        out
    }

    fn captures(&mut self, v: Option<&Value>) -> Captures {
        let mut out: HashMap<usize, Capture> = HashMap::new();
        let Some(obj) = v.and_then(Value::as_object) else { return Rc::new(out) };
        for (k, def) in obj {
            let Ok(i) = k.parse::<usize>() else { continue };
            let name = def.get("name").and_then(Value::as_str).map(str::to_string);
            let rule = if def.get("patterns").is_some() {
                let id = self.alloc();
                let r = self.rule(def);
                self.rules[id] = r;
                Some(id)
            } else {
                None
            };
            out.insert(i, Capture { name, rule });
        }
        Rc::new(out)
    }

    fn rule(&mut self, v: &Value) -> Rule {
        let s = |k: &str| v.get(k).and_then(Value::as_str);
        // A rule may carry its own repository, visible to its patterns.
        let local = v.get("repository").filter(|r| r.is_object());
        if local.is_some() {
            let map = self.repository(local);
            self.repos.push(map);
        }
        let name = s("name").map(str::to_string);
        let content_name = s("contentName").map(str::to_string);
        let rule = if let Some(m) = s("match") {
            Rule { kind: RuleKind::Match { pat: Pat::new(m), captures: self.captures(v.get("captures")) }, name, content_name, patterns: Vec::new() }
        } else if let Some(begin) = s("begin") {
            let caps = v.get("captures");
            let begin_captures = self.captures(v.get("beginCaptures").or(caps));
            let patterns = self.patterns(v.get("patterns"));
            if let Some(w) = s("while") {
                let while_captures = self.captures(v.get("whileCaptures").or(caps));
                Rule { kind: RuleKind::BeginWhile { begin: Pat::new(begin), while_: w.to_string(), while_has_backrefs: has_backrefs(w), while_pat: Rc::new(Pat::new(w)), begin_captures, while_captures }, name, content_name, patterns }
            } else {
                // No `end`: the region never closes on its own.
                let end = s("end").unwrap_or("\u{ffff}");
                let end_captures = self.captures(v.get("endCaptures").or(caps));
                Rule {
                    kind: RuleKind::BeginEnd {
                        begin: Pat::new(begin),
                        end: end.to_string(),
                        end_has_backrefs: has_backrefs(end),
                        end_pat: Rc::new(Pat::new(end)),
                        begin_captures,
                        end_captures,
                        apply_end_last: v.get("applyEndPatternLast").is_some_and(|x| x.as_bool() == Some(true) || x.as_i64() == Some(1)),
                    },
                    name,
                    content_name,
                    patterns,
                }
            }
        } else {
            Rule { kind: RuleKind::Group, name, content_name, patterns: self.patterns(v.get("patterns")) }
        };
        if local.is_some() {
            self.repos.pop();
        }
        rule
    }
}

impl Grammar {
    fn compile(v: &Value) -> Result<Grammar, String> {
        v.get("scopeName").and_then(Value::as_str).ok_or("the grammar has no scopeName")?;
        let mut c = Compiler { rules: Vec::new(), repos: Vec::new() };
        let root = c.alloc();
        let repository = c.repository(v.get("repository"));
        c.repos.push(repository.clone());
        let patterns = c.patterns(v.get("patterns"));
        c.rules[root] = Rule { kind: RuleKind::Group, name: None, content_name: None, patterns };
        let mut injections = Vec::new();
        if let Some(obj) = v.get("injections").and_then(Value::as_object) {
            for (sel, def) in obj {
                let id = c.alloc();
                let rule = c.rule(def);
                c.rules[id] = rule;
                injections.push((Selector::parse(sel), id));
            }
        }
        Ok(Grammar { rules: c.rules, root, repository, injections, injection_selector: v.get("injectionSelector").and_then(Value::as_str).map(Selector::parse) })
    }
}

/// Read a grammar file: JSON (with comments) or a property list.
fn read_grammar(path: &Path) -> Result<Value, String> {
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    let text = String::from_utf8_lossy(&bytes);
    let trimmed = text.trim_start_matches('\u{feff}').trim_start();
    if trimmed.starts_with('{') {
        // Most are plain JSON; fall back to the comment-tolerant reader.
        return serde_json::from_str(trimmed).or_else(|_| serde_json::from_str(&crate::tasks::strip_jsonc(trimmed))).map_err(|e| format!("not valid JSON: {e}"));
    }
    plist::from_bytes::<Value>(&bytes).map_err(|e| format!("not a JSON or plist grammar: {e}"))
}

// ---------------------------------------------------------------- selectors

/// A scope selector (`text.html - meta.embedded`, `L:source.js string`),
/// as used by injections.
#[derive(Debug, Clone)]
struct Selector {
    /// Any of these may match.
    alternatives: Vec<Vec<Term>>,
    /// `L:` — the injection wins ties against the grammar's own rules.
    left: bool,
}

#[derive(Debug, Clone)]
enum Term {
    /// A scope (prefix) that must appear, after the previous term's match.
    Scope(String),
    /// `- x`: must not match.
    Not(Box<Selector>),
    /// `( … )`
    Group(Box<Selector>),
}

impl Selector {
    fn parse(src: &str) -> Selector {
        let mut src = src.trim();
        let mut left = false;
        if let Some(rest) = src.strip_prefix("L:") {
            left = true;
            src = rest.trim();
        } else if let Some(rest) = src.strip_prefix("R:") {
            src = rest.trim();
        }
        let tokens: Vec<String> = {
            let mut out = Vec::new();
            let mut cur = String::new();
            for c in src.chars() {
                if matches!(c, '(' | ')' | ',' | '|') || c.is_whitespace() {
                    if !cur.is_empty() {
                        out.push(std::mem::take(&mut cur));
                    }
                    if !c.is_whitespace() {
                        out.push(c.to_string());
                    }
                } else {
                    cur.push(c);
                }
            }
            if !cur.is_empty() {
                out.push(cur);
            }
            out
        };
        let mut i = 0;
        let mut sel = Self::parse_alternatives(&tokens, &mut i);
        sel.left = left;
        sel
    }

    fn parse_alternatives(t: &[String], i: &mut usize) -> Selector {
        let mut alternatives = vec![Vec::new()];
        while *i < t.len() {
            match t[*i].as_str() {
                ")" => break,
                "," | "|" => {
                    *i += 1;
                    alternatives.push(Vec::new());
                }
                "(" => {
                    *i += 1;
                    let inner = Self::parse_alternatives(t, i);
                    if t.get(*i).map(String::as_str) == Some(")") {
                        *i += 1;
                    }
                    alternatives.last_mut().expect("alt").push(Term::Group(Box::new(inner)));
                }
                "-" => {
                    *i += 1;
                    // Negates the next operand (a scope or a group).
                    let operand = match t.get(*i).map(String::as_str) {
                        Some("(") => {
                            *i += 1;
                            let inner = Self::parse_alternatives(t, i);
                            if t.get(*i).map(String::as_str) == Some(")") {
                                *i += 1;
                            }
                            inner
                        }
                        Some(s) if !matches!(s, ")" | "," | "|") => {
                            *i += 1;
                            Selector { alternatives: vec![vec![Term::Scope(s.to_string())]], left: false }
                        }
                        _ => continue,
                    };
                    alternatives.last_mut().expect("alt").push(Term::Not(Box::new(operand)));
                }
                s => {
                    // `L:`/`R:` may also prefix an alternative.
                    let s = s.strip_prefix("L:").or_else(|| s.strip_prefix("R:")).unwrap_or(s);
                    if !s.is_empty() {
                        alternatives.last_mut().expect("alt").push(Term::Scope(s.to_string()));
                    }
                    *i += 1;
                }
            }
        }
        alternatives.retain(|a| !a.is_empty());
        Selector { alternatives, left: false }
    }

    fn matches(&self, scopes: &[&str]) -> bool {
        self.alternatives.iter().any(|terms| {
            // Scope terms must appear in order along the stack.
            let mut from = 0;
            for term in terms {
                match term {
                    Term::Scope(want) => {
                        let hit = scopes[from..].iter().position(|s| *s == want || (s.starts_with(want.as_str()) && s.as_bytes().get(want.len()) == Some(&b'.')));
                        match hit {
                            Some(k) => from += k + 1,
                            None => return false,
                        }
                    }
                    Term::Not(sel) => {
                        if sel.matches(scopes) {
                            return false;
                        }
                    }
                    Term::Group(sel) => {
                        if !sel.matches(scopes) {
                            return false;
                        }
                    }
                }
            }
            true
        })
    }
}

// ---------------------------------------------------------------- state

/// One open region on the rule stack.
struct Frame {
    parent: State,
    rule: RuleRef,
    /// Scopes of the region's delimiters (`name`) and of its content
    /// (`contentName` on top).
    name_scopes: Scopes,
    content_scopes: Scopes,
    /// The resolved `end` / `while` pattern.
    end: Option<Rc<Pat>>,
    /// Where on the current line the region was entered (for the endless
    /// loop guard), and where `\G` holds; -1 on later lines.
    enter_pos: i64,
    anchor: i64,
}

type State = Option<Rc<Frame>>;

fn states_equal(a: &State, b: &State) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => {
            Rc::ptr_eq(x, y)
                || (x.rule == y.rule
                    && x.end.as_ref().map(|p| p.src.as_str()) == y.end.as_ref().map(|p| p.src.as_str())
                    && scopes_equal(&x.content_scopes, &y.content_scopes)
                    && states_equal(&x.parent, &y.parent))
        }
        _ => false,
    }
}

/// The state as a later line sees it: positions on the line it was left on
/// mean nothing any more.
fn carry_over(s: &State) -> State {
    let f = s.as_ref()?;
    if f.enter_pos == -1 && f.anchor == -1 {
        return s.clone();
    }
    Some(Rc::new(Frame { parent: carry_over(&f.parent), rule: f.rule, name_scopes: f.name_scopes.clone(), content_scopes: f.content_scopes.clone(), end: f.end.clone(), enter_pos: -1, anchor: -1 }))
}

/// Where grammars come from.
#[derive(Clone, Debug, PartialEq)]
pub struct GrammarSource {
    pub scope: String,
    pub path: PathBuf,
    /// Scopes of other grammars this one injects itself into.
    pub inject_to: Vec<String>,
}

/// File name patterns of a language, and the grammar that highlights it.
#[derive(Clone, Debug, PartialEq)]
pub struct LanguageMatch {
    /// Human name ("Kotlin"), for the status bar.
    pub name: String,
    /// Lower-case, with the dot (`.kt`).
    pub extensions: Vec<String>,
    pub filenames: Vec<String>,
    pub scope: String,
}

/// Compiled grammars, loaded on demand.
struct GrammarSet {
    sources: Vec<GrammarSource>,
    grammars: Vec<Grammar>,
    /// Scope name → index into `grammars`, or `None` if loading failed.
    by_scope: HashMap<String, Option<usize>>,
    /// Flattened pattern lists per `(base grammar, rule)`.
    expanded: HashMap<(usize, RuleRef), Rc<Vec<RuleRef>>>,
}

impl GrammarSet {
    fn grammar(&mut self, scope: &str) -> Option<usize> {
        if let Some(g) = self.by_scope.get(scope) {
            return *g;
        }
        let loaded = self.sources.iter().find(|s| s.scope == scope).map(|s| s.path.clone()).and_then(|path| match read_grammar(&path).and_then(|v| Grammar::compile(&v)) {
            Ok(g) => Some(g),
            Err(e) => {
                tracing::warn!("grammar {}: {e}", path.display());
                None
            }
        });
        let idx = loaded.map(|g| {
            self.grammars.push(g);
            self.grammars.len() - 1
        });
        self.by_scope.insert(scope.to_string(), idx);
        idx
    }

    fn rule(&self, r: RuleRef) -> &Rule {
        &self.grammars[r.0].rules[r.1]
    }

    /// The rules that can match directly inside `rule`: its patterns with
    /// includes and groups followed through.
    fn expand(&mut self, base: usize, rule: RuleRef) -> Rc<Vec<RuleRef>> {
        if let Some(e) = self.expanded.get(&(base, rule)) {
            return e.clone();
        }
        let mut out = Vec::new();
        let mut seen = std::collections::HashSet::new();
        self.expand_into(base, rule, &mut out, &mut seen);
        let out = Rc::new(out);
        self.expanded.insert((base, rule), out.clone());
        out
    }

    fn expand_into(&mut self, base: usize, rule: RuleRef, out: &mut Vec<RuleRef>, seen: &mut std::collections::HashSet<RuleRef>) {
        if !seen.insert(rule) {
            return;
        }
        let incs = self.rule(rule).patterns.clone();
        for inc in incs {
            let target: Option<RuleRef> = match inc {
                Inc::Rule(id) => Some((rule.0, id)),
                Inc::SelfRef => Some((rule.0, self.grammars[rule.0].root)),
                Inc::Base => Some((base, self.grammars[base].root)),
                Inc::External(scope, name) => self.grammar(&scope).and_then(|g| match name {
                    Some(n) => self.grammars[g].repository.get(&n).map(|id| (g, *id)),
                    None => Some((g, self.grammars[g].root)),
                }),
            };
            let Some(t) = target else { continue };
            if matches!(self.rule(t).kind, RuleKind::Group) {
                self.expand_into(base, t, out, seen);
            } else if !out.contains(&t) {
                out.push(t);
            }
        }
    }
}

// ---------------------------------------------------------------- tokenizer

/// A token: byte range of the line and its highlight kind.
type Token = (usize, usize, Option<u16>);

struct LineTokens {
    out: Vec<Token>,
    last: usize,
}

impl LineTokens {
    fn produce(&mut self, end: usize, scopes: &Scopes) {
        if end <= self.last {
            return;
        }
        let kind = scope_kind(scopes);
        match self.out.last_mut() {
            Some(t) if t.2 == kind && t.1 == self.last => t.1 = end,
            _ => self.out.push((self.last, end, kind)),
        }
        self.last = end;
    }
}

struct Tokenizer<'a> {
    set: &'a mut GrammarSet,
    cache: &'a mut SearchCache,
    /// Grammar the document started in (`$base`).
    base: usize,
    /// Injections that apply to this document: `(selector, rule)`.
    injections: &'a [(Selector, RuleRef)],
}

/// The best candidate at a position.
struct Found {
    caps: Caps,
    /// `None`: the current region's `end` matched.
    rule: Option<RuleRef>,
}

impl Tokenizer<'_> {
    /// `name` with `$1` / `${1:/downcase}` replaced by capture text.
    fn scope_name(name: &str, line: &str, caps: &[Option<(usize, usize)>]) -> String {
        if !name.contains('$') {
            return name.to_string();
        }
        let mut out = String::new();
        let c: Vec<char> = name.chars().collect();
        let mut i = 0;
        let group = |n: usize| caps.get(n).copied().flatten().map(|(s, e)| &line[s..e]).unwrap_or("");
        while i < c.len() {
            if c[i] == '$' && c.get(i + 1).is_some_and(char::is_ascii_digit) {
                out.push_str(group(c[i + 1].to_digit(10).unwrap_or(0) as usize));
                i += 2;
            } else if c[i] == '$' && c.get(i + 1) == Some(&'{') {
                let Some(end) = c[i..].iter().position(|x| *x == '}').map(|p| p + i) else {
                    out.push(c[i]);
                    i += 1;
                    continue;
                };
                let inner: String = c[i + 2..end].iter().collect();
                let digits: String = inner.chars().take_while(char::is_ascii_digit).collect();
                let g = group(digits.parse().unwrap_or(0));
                out.push_str(&match &inner[digits.len()..] {
                    ":/downcase" => g.to_lowercase(),
                    ":/upcase" => g.to_uppercase(),
                    _ => g.to_string(),
                });
                i = end + 1;
            } else {
                out.push(c[i]);
                i += 1;
            }
        }
        out
    }

    /// Style the capture groups of a match (vscode-textmate's
    /// `handleCaptures`).
    fn captures(&mut self, grammar: usize, line: &str, is_first: bool, state: &State, base_scopes: &Scopes, tokens: &mut LineTokens, captures: &Captures, caps: &[Option<(usize, usize)>], depth: u8) {
        if captures.is_empty() {
            return;
        }
        let Some(Some((_, max_end))) = caps.first() else { return };
        let max_end = *max_end;
        // Open capture scopes: `(scopes, end of the group)`.
        let mut local: Vec<(Scopes, usize)> = Vec::new();
        let n = caps.len().min(captures.keys().max().map(|m| m + 1).unwrap_or(0));
        for i in 0..n {
            let Some(cap) = captures.get(&i) else { continue };
            let Some((cs, ce)) = caps[i] else { continue };
            if cs == ce {
                continue;
            }
            if cs > max_end {
                break;
            }
            while local.last().is_some_and(|l| l.1 <= cs) {
                let (sc, end) = local.pop().expect("local");
                tokens.produce(end, &sc);
            }
            let cur = local.last().map(|l| l.0.clone()).unwrap_or_else(|| base_scopes.clone());
            tokens.produce(cs, &cur);
            if let Some(rule) = cap.rule.filter(|_| depth < 8) {
                // The group's text is tokenized with the capture's own
                // patterns, as if the line ended there.
                let name = cap.name.as_deref().map(|n| Self::scope_name(n, line, caps));
                let name_scopes = match &name {
                    Some(n) => push_scopes(&cur, n),
                    None => cur.clone(),
                };
                let content_scopes = match self.set.rule((grammar, rule)).content_name.clone() {
                    Some(cn) => push_scopes(&name_scopes, &Self::scope_name(&cn, line, caps)),
                    None => name_scopes.clone(),
                };
                let frame: State = Some(Rc::new(Frame { parent: state.clone(), rule: (grammar, rule), name_scopes, content_scopes, end: None, enter_pos: cs as i64, anchor: -1 }));
                self.cache.next_line();
                self.tokenize(&line[..ce], is_first && cs == 0, cs, frame, tokens, false, depth + 1);
                self.cache.next_line();
                continue;
            }
            if let Some(name) = &cap.name {
                let sc = push_scopes(&cur, &Self::scope_name(name, line, caps));
                local.push((sc, ce));
            }
        }
        while let Some((sc, end)) = local.pop() {
            tokens.produce(end, &sc);
        }
    }

    /// The leftmost match at `pos` among the current region's patterns,
    /// its `end`, and the injections that apply.
    fn find(&mut self, line: &str, pos: usize, is_first: bool, state: &State, anchor: i64) -> Option<Found> {
        let frame = state.as_ref()?;
        let allow_g = anchor == pos as i64;
        let mut best: Option<(usize, Found)> = None;
        let consider = |start: usize, found: Found, wins_ties: bool, best: &mut Option<(usize, Found)>| {
            if best.as_ref().is_none_or(|(b, _)| start < *b || (wins_ties && start == *b)) {
                *best = Some((start, found));
            }
        };
        // The region's own end first (it wins ties) unless the rule asks
        // for it to be tried last.
        let end_last = matches!(&self.set.rule(frame.rule).kind, RuleKind::BeginEnd { apply_end_last: true, .. });
        let end_match = match (&frame.end, &self.set.rule(frame.rule).kind) {
            (Some(pat), RuleKind::BeginEnd { .. }) => self.cache.search(pat, line, pos, is_first, allow_g),
            _ => None,
        };
        if let (Some(c), false) = (&end_match, end_last) {
            if let Some((s, _)) = c[0] {
                consider(s, Found { caps: c.clone(), rule: None }, false, &mut best);
            }
        }
        let list = self.set.expand(self.base, frame.rule);
        for r in list.iter() {
            if best.as_ref().is_some_and(|(b, _)| *b == pos) {
                break;
            }
            let c = {
                let rule = self.set.rule(*r);
                let pat = match &rule.kind {
                    RuleKind::Match { pat, .. } => pat,
                    RuleKind::BeginEnd { begin, .. } | RuleKind::BeginWhile { begin, .. } => begin,
                    RuleKind::Group => continue,
                };
                self.cache.search(pat, line, pos, is_first, allow_g)
            };
            if let Some(c) = c {
                if let Some((s, _)) = c[0] {
                    consider(s, Found { caps: c, rule: Some(*r) }, false, &mut best);
                }
            }
        }
        if let (Some(c), true) = (&end_match, end_last) {
            if let Some((s, _)) = c[0] {
                consider(s, Found { caps: c.clone(), rule: None }, false, &mut best);
            }
        }
        // Injections.
        if !self.injections.is_empty() {
            let names = scope_names(&frame.content_scopes);
            let applicable: Vec<(bool, RuleRef)> = self.injections.iter().filter(|(sel, _)| sel.matches(&names)).map(|(sel, r)| (sel.left, *r)).collect();
            for (left, inj) in applicable {
                let list = if matches!(self.set.rule(inj).kind, RuleKind::Group) { self.set.expand(self.base, inj) } else { Rc::new(vec![inj]) };
                for r in list.iter() {
                    let c = {
                        let rule = self.set.rule(*r);
                        let pat = match &rule.kind {
                            RuleKind::Match { pat, .. } => pat,
                            RuleKind::BeginEnd { begin, .. } | RuleKind::BeginWhile { begin, .. } => begin,
                            RuleKind::Group => continue,
                        };
                        self.cache.search(pat, line, pos, is_first, allow_g)
                    };
                    if let Some(c) = c {
                        if let Some((s, _)) = c[0] {
                            consider(s, Found { caps: c, rule: Some(*r) }, left, &mut best);
                        }
                    }
                }
            }
        }
        best.map(|b| b.1)
    }

    /// `while` rules on the stack must match at the start of each line, or
    /// their regions (and everything inside) end.
    fn check_while(&mut self, line: &str, is_first: bool, mut pos: usize, state: State, tokens: &mut LineTokens) -> (State, usize, i64) {
        // A new line: `\G` holds nowhere until a rule matches on it.
        let mut anchor: i64 = -1;
        // Outermost first.
        let mut frames: Vec<Rc<Frame>> = Vec::new();
        let mut cur = state.clone();
        while let Some(f) = cur {
            if matches!(self.set.rule(f.rule).kind, RuleKind::BeginWhile { .. }) {
                frames.push(f.clone());
            }
            cur = f.parent.clone();
        }
        frames.reverse();
        let mut state = state;
        for f in frames {
            let Some(pat) = f.end.clone() else { continue };
            let hit = self.cache.search(&pat, line, pos, is_first, anchor == pos as i64).filter(|c| c[0].is_some_and(|m| m.0 == pos));
            match hit {
                Some(c) => {
                    let (_, end) = c[0].expect("match");
                    tokens.produce(pos, &f.content_scopes);
                    let grammar = f.rule.0;
                    let caps_def = match &self.set.rule(f.rule).kind {
                        RuleKind::BeginWhile { while_captures, .. } => while_captures.clone(),
                        _ => continue,
                    };
                    self.captures(grammar, line, is_first, &Some(f.clone()), &f.content_scopes, tokens, &caps_def, &c, 0);
                    tokens.produce(end, &f.content_scopes);
                    anchor = end as i64;
                    if end > pos {
                        pos = end;
                    }
                }
                None => {
                    state = f.parent.clone();
                    break;
                }
            }
        }
        (state, pos, anchor)
    }

    /// Tokenize `line` from `pos` with rule stack `state`. Returns the stack
    /// at the end.
    #[allow(clippy::too_many_arguments)]
    fn tokenize(&mut self, line: &str, is_first: bool, pos: usize, state: State, tokens: &mut LineTokens, check_while: bool, depth: u8) -> State {
        let mut state = state;
        let mut pos = pos;
        let mut anchor: i64 = -1;
        if check_while {
            (state, pos, anchor) = self.check_while(line, is_first, pos, state, tokens);
        }
        // A grammar bug (or one of ours) must not hang the editor.
        let mut steps = 0usize;
        loop {
            steps += 1;
            if steps > 20_000 || pos > line.len() {
                break;
            }
            let Some(frame) = state.clone() else { break };
            let Some(found) = self.find(line, pos, is_first, &state, anchor) else {
                tokens.produce(line.len(), &frame.content_scopes);
                break;
            };
            let (ms, me) = found.caps[0].expect("whole match");
            let advanced = me > pos;
            match found.rule {
                None => {
                    // The region ends.
                    tokens.produce(ms, &frame.content_scopes);
                    let caps_def = match &self.set.rule(frame.rule).kind {
                        RuleKind::BeginEnd { end_captures, .. } => end_captures.clone(),
                        _ => break,
                    };
                    self.captures(frame.rule.0, line, is_first, &state, &frame.name_scopes, tokens, &caps_def, &found.caps, depth);
                    tokens.produce(me, &frame.name_scopes);
                    let entered_here = frame.enter_pos == pos as i64;
                    anchor = frame.anchor;
                    state = frame.parent.clone();
                    if !advanced && entered_here {
                        // A region that opened and closed without consuming
                        // anything would loop forever: stay in it for the
                        // rest of the line.
                        state = Some(frame.clone());
                        tokens.produce(line.len(), &frame.content_scopes);
                        break;
                    }
                    pos = me;
                }
                Some(r) => {
                    tokens.produce(ms, &frame.content_scopes);
                    let (name, content_name) = {
                        let rule = self.set.rule(r);
                        (rule.name.clone(), rule.content_name.clone())
                    };
                    let name_scopes = match &name {
                        Some(n) => push_scopes(&frame.content_scopes, &Self::scope_name(n, line, &found.caps)),
                        None => frame.content_scopes.clone(),
                    };
                    enum Step {
                        Match(Captures),
                        Begin(Captures, Option<Rc<Pat>>),
                    }
                    let step = match &self.set.rule(r).kind {
                        RuleKind::Match { captures, .. } => Step::Match(captures.clone()),
                        RuleKind::BeginEnd { end, end_has_backrefs, end_pat, begin_captures, .. } => {
                            let pat = if *end_has_backrefs { Rc::new(Pat::new(&resolve_backrefs(end, line, &found.caps))) } else { end_pat.clone() };
                            Step::Begin(begin_captures.clone(), Some(pat))
                        }
                        RuleKind::BeginWhile { while_, while_has_backrefs, while_pat, begin_captures, .. } => {
                            let pat = if *while_has_backrefs { Rc::new(Pat::new(&resolve_backrefs(while_, line, &found.caps))) } else { while_pat.clone() };
                            Step::Begin(begin_captures.clone(), Some(pat))
                        }
                        RuleKind::Group => break,
                    };
                    match step {
                        Step::Match(caps_def) => {
                            self.captures(r.0, line, is_first, &state, &name_scopes, tokens, &caps_def, &found.caps, depth);
                            tokens.produce(me, &name_scopes);
                            if !advanced {
                                // An empty match that changes nothing: step
                                // over one character.
                                let next = line[pos..].chars().next().map(|c| pos + c.len_utf8()).unwrap_or(line.len() + 1);
                                tokens.produce(next.min(line.len()), &frame.content_scopes);
                                pos = next;
                            } else {
                                pos = me;
                            }
                        }
                        Step::Begin(caps_def, end) => {
                            let pushed = Rc::new(Frame { parent: state.clone(), rule: r, name_scopes: name_scopes.clone(), content_scopes: name_scopes.clone(), end: end.clone(), enter_pos: pos as i64, anchor });
                            let pushed_state: State = Some(pushed);
                            self.captures(r.0, line, is_first, &pushed_state, &name_scopes, tokens, &caps_def, &found.caps, depth);
                            tokens.produce(me, &name_scopes);
                            let content_scopes = match &content_name {
                                Some(cn) => push_scopes(&name_scopes, &Self::scope_name(cn, line, &found.caps)),
                                None => name_scopes.clone(),
                            };
                            // The same region entered again at the same spot
                            // without consuming anything: give up on it.
                            let looping = !advanced && frame.rule == r && frame.enter_pos == pos as i64;
                            if looping {
                                tokens.produce(line.len(), &frame.content_scopes);
                                break;
                            }
                            anchor = me as i64;
                            state = Some(Rc::new(Frame { parent: state.clone(), rule: r, name_scopes, content_scopes, end, enter_pos: pos as i64, anchor }));
                            pos = me;
                        }
                    }
                }
            }
        }
        state
    }
}

// ---------------------------------------------------------------- documents

fn hash_line(s: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
}

/// One tokenized line: its text (hashed), the state it was entered with,
/// the state it left, and its spans. A line whose text and incoming state
/// are both unchanged needn't be tokenized again.
struct LineEntry {
    hash: u64,
    start: State,
    end: State,
    spans: Vec<Span>,
}

struct Doc {
    scope: String,
    version: u64,
    lines: Vec<LineEntry>,
    /// Lines `[0, valid)` are known to match the current text.
    valid: usize,
}

/// Highlights documents with grammars from extensions.
pub struct Highlighter {
    languages: Vec<LanguageMatch>,
    set: GrammarSet,
    cache: SearchCache,
    docs: HashMap<String, Doc>,
    /// Order documents were last used in (oldest first), to bound `docs`.
    recent: Vec<String>,
}

/// Lines longer than this are not tokenized (minified files).
const MAX_LINE_BYTES: usize = 20_000;

impl Highlighter {
    pub fn new(languages: Vec<LanguageMatch>, sources: Vec<GrammarSource>) -> Highlighter {
        Highlighter { languages, set: GrammarSet { sources, grammars: Vec::new(), by_scope: HashMap::new(), expanded: HashMap::new() }, cache: SearchCache::default(), docs: HashMap::new(), recent: Vec::new() }
    }

    /// The extension language `path` belongs to, if any has a grammar.
    pub fn language_for(&self, path: &Path) -> Option<&LanguageMatch> {
        let name = path.file_name()?.to_str()?;
        let lower = name.to_lowercase();
        let mut best: Option<(usize, &LanguageMatch)> = None;
        for l in &self.languages {
            if l.filenames.iter().any(|f| f == name) {
                return Some(l);
            }
            if let Some(n) = l.extensions.iter().filter(|e| lower.ends_with(e.as_str()) && lower.len() > e.len()).map(String::len).max() {
                if best.is_none_or(|(b, _)| n > b) {
                    best = Some((n, l));
                }
            }
        }
        best.map(|b| b.1)
    }

    /// Scope name of the grammar for `path`, if an extension has one.
    pub fn scope_for(&self, path: &Path) -> Option<&str> {
        self.language_for(path).map(|l| l.scope.as_str())
    }

    /// Spans for lines `need` of the document `key` (whose grammar is
    /// `scope`), tokenizing what is missing for at most `budget`. Returns
    /// the spans and whether every requested line is done (if not, calling
    /// again continues where it stopped).
    pub fn highlight(&mut self, key: &str, scope: &str, version: u64, line_count: usize, line: impl Fn(usize) -> Option<String>, need: Range<usize>, budget: Duration) -> (Vec<Vec<Span>>, bool) {
        let Some(base) = self.set.grammar(scope) else { return (vec![Vec::new(); need.len()], true) };
        // Injections for this document: the grammar's own, and grammars
        // that inject themselves into it.
        let mut injections: Vec<(Selector, RuleRef)> = self.set.grammars[base].injections.iter().map(|(s, r)| (s.clone(), (base, *r))).collect();
        let injectors: Vec<String> = self.set.sources.iter().filter(|s| s.inject_to.iter().any(|t| t == scope)).map(|s| s.scope.clone()).collect();
        for sc in injectors {
            if let Some(g) = self.set.grammar(&sc) {
                if let Some(sel) = self.set.grammars[g].injection_selector.clone() {
                    injections.push((sel, (g, self.set.grammars[g].root)));
                }
            }
        }

        self.recent.retain(|k| k != key);
        self.recent.push(key.to_string());
        if self.recent.len() > 4 {
            let old = self.recent.remove(0);
            self.docs.remove(&old);
        }
        let doc = self.docs.entry(key.to_string()).or_insert_with(|| Doc { scope: scope.to_string(), version: u64::MAX, lines: Vec::new(), valid: 0 });
        if doc.scope != scope {
            *doc = Doc { scope: scope.to_string(), version: u64::MAX, lines: Vec::new(), valid: 0 };
        }
        if doc.version != version {
            // The text changed: everything is re-checked from the top (a
            // line whose text and incoming state are unchanged is reused).
            doc.version = version;
            doc.valid = 0;
        }
        doc.lines.truncate(line_count);
        doc.valid = doc.valid.min(doc.lines.len());

        let root_scopes = push_scopes(&None, scope);
        let root: State = Some(Rc::new(Frame { parent: None, rule: (base, self.set.grammars[base].root), name_scopes: root_scopes.clone(), content_scopes: root_scopes, end: None, enter_pos: -1, anchor: -1 }));
        let started = Instant::now();
        let end = need.end.min(line_count);
        let mut i = doc.valid;
        let mut complete = true;
        while i < end {
            // Check the clock every few lines.
            if i % 8 == 0 && started.elapsed() > budget {
                complete = false;
                break;
            }
            let text = line(i).unwrap_or_default();
            let text = text.trim_end_matches(['\n', '\r']);
            let hash = hash_line(text);
            let start_state = if i == 0 { root.clone() } else { carry_over(&doc.lines[i - 1].end) };
            if doc.lines.get(i).is_some_and(|e| e.hash == hash && states_equal(&e.start, &start_state)) {
                i += 1;
                doc.valid = i;
                continue;
            }
            let entry = if text.len() > MAX_LINE_BYTES {
                LineEntry { hash, start: start_state.clone(), end: start_state, spans: Vec::new() }
            } else {
                let mut with_nl = String::with_capacity(text.len() + 1);
                with_nl.push_str(text);
                with_nl.push('\n');
                let mut tokens = LineTokens { out: Vec::new(), last: 0 };
                self.cache.next_line();
                let mut tk = Tokenizer { set: &mut self.set, cache: &mut self.cache, base, injections: &injections };
                let end_state = tk.tokenize(&with_nl, i == 0, 0, start_state.clone(), &mut tokens, true, 0);
                LineEntry { hash, start: start_state, end: end_state, spans: to_spans(text, &tokens.out) }
            };
            if i < doc.lines.len() {
                doc.lines[i] = entry;
            } else {
                doc.lines.push(entry);
            }
            i += 1;
            doc.valid = i;
        }
        let spans = need.clone().map(|l| doc.lines.get(l).filter(|_| l < doc.valid).map(|e| e.spans.clone()).unwrap_or_default()).collect();
        (spans, complete && doc.valid >= end)
    }

}

/// Byte-range tokens → character-column spans with a kind.
fn to_spans(text: &str, tokens: &[Token]) -> Vec<Span> {
    let ascii = text.is_ascii();
    let col = |byte: usize| -> u32 {
        let b = byte.min(text.len());
        if ascii { b as u32 } else { text[..floor_boundary(text, b)].chars().count() as u32 }
    };
    let mut out: Vec<Span> = Vec::new();
    for (s, e, kind) in tokens {
        let Some(kind) = kind else { continue };
        let (start, end) = (col(*s), col(*e));
        if end <= start {
            continue;
        }
        match out.last_mut() {
            Some(last) if last.kind == *kind && last.end == start => last.end = end,
            _ => out.push(Span { start, end, kind: *kind }),
        }
    }
    out
}

fn floor_boundary(s: &str, mut i: usize) -> usize {
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_grammar(tag: &str, json: &str) -> PathBuf {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!("ide2-tm-{}-{}", std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join(format!("{tag}.tmLanguage.json"));
        std::fs::write(&p, json).unwrap();
        p
    }

    const TOY: &str = r##"{
        "scopeName": "source.toy",
        "patterns": [{ "include": "#comment" }, { "include": "#string" }, { "include": "#heredoc" }, { "include": "#keyword" }, { "include": "#number" }, { "include": "#fn" }, { "include": "#block" }],
        "repository": {
            "comment": { "patterns": [
                { "name": "comment.line.toy", "match": "//.*$" },
                { "name": "comment.block.toy", "begin": "/\\*", "end": "\\*/" }
            ] },
            "string": { "name": "string.quoted.double.toy", "begin": "\"", "end": "\"", "patterns": [
                { "name": "constant.character.escape.toy", "match": "\\\\." },
                { "name": "meta.embedded.toy", "begin": "\\$\\{", "end": "\\}", "beginCaptures": { "0": { "name": "punctuation.section.embedded.toy" } }, "endCaptures": { "0": { "name": "punctuation.section.embedded.toy" } }, "patterns": [{ "include": "$self" }] }
            ] },
            "heredoc": { "name": "string.unquoted.heredoc.toy", "begin": "<<(\\w+)", "end": "^\\1$", "beginCaptures": { "1": { "name": "keyword.control.heredoc.toy" } } },
            "keyword": { "name": "keyword.control.toy", "match": "\\b(if|else|return|let|fn)\\b" },
            "number": { "name": "constant.numeric.toy", "match": "\\b\\d+\\b" },
            "fn": { "match": "(?<=fn )(\\w+)\\((\\w*)\\)", "captures": { "1": { "name": "entity.name.function.toy" }, "2": { "patterns": [{ "name": "variable.parameter.toy", "match": "\\w+" }] } } },
            "block": { "begin": "\\{", "end": "\\}", "patterns": [{ "include": "$self" }] }
        }
    }"##;

    fn toy() -> Highlighter {
        let path = write_grammar("toy", TOY);
        Highlighter::new(vec![LanguageMatch { name: "Toy".into(), extensions: vec![".toy".into()], filenames: vec!["Toyfile".into()], scope: "source.toy".into() }], vec![GrammarSource { scope: "source.toy".into(), path, inject_to: vec![] }])
    }

    /// `(text, kind name)` for each highlighted run of each line.
    fn runs(h: &mut Highlighter, scope: &str, src: &str) -> Vec<Vec<(String, &'static str)>> {
        let lines: Vec<&str> = src.split('\n').collect();
        let (spans, done) = h.highlight("doc", scope, 1, lines.len(), |i| lines.get(i).map(|l| l.to_string()), 0..lines.len(), Duration::from_secs(5));
        assert!(done);
        spans
            .iter()
            .zip(&lines)
            .map(|(sp, l)| {
                let chars: Vec<char> = l.chars().collect();
                sp.iter().map(|s| (chars[s.start as usize..s.end as usize].iter().collect::<String>(), HIGHLIGHT_NAMES[s.kind as usize])).collect()
            })
            .collect()
    }

    fn kinds_of<'a>(line: &'a [(String, &'static str)]) -> Vec<(&'a str, &'static str)> {
        line.iter().map(|(t, k)| (t.as_str(), *k)).collect()
    }

    #[test]
    fn matches_regions_and_captures() {
        let mut h = toy();
        let r = runs(&mut h, "source.toy", "let x = 42 // answer\nfn add(a) { return \"hi\\n\" }");
        assert_eq!(kinds_of(&r[0]), vec![("let", "keyword"), ("42", "number"), ("// answer", "comment")]);
        assert_eq!(
            kinds_of(&r[1]),
            vec![("fn", "keyword"), ("add", "function"), ("a", "variable.parameter"), ("return", "keyword"), ("\"hi", "string"), ("\\n", "string.escape"), ("\"", "string")]
        );
    }

    #[test]
    fn state_carries_across_lines() {
        let mut h = toy();
        let r = runs(&mut h, "source.toy", "/* one\n   two 2 */ let\n3");
        assert_eq!(kinds_of(&r[0]), vec![("/* one", "comment")]);
        assert_eq!(kinds_of(&r[1]), vec![("   two 2 */", "comment"), ("let", "keyword")]);
        assert_eq!(kinds_of(&r[2]), vec![("3", "number")]);
    }

    #[test]
    fn end_pattern_uses_what_begin_captured() {
        let mut h = toy();
        let r = runs(&mut h, "source.toy", "<<EOT\nlet 1\nEOTX\nEOT\nlet");
        assert_eq!(kinds_of(&r[0]), vec![("<<", "string"), ("EOT", "keyword")]);
        // Inside the heredoc nothing is a keyword or a number.
        assert_eq!(kinds_of(&r[1]), vec![("let 1", "string")]);
        assert_eq!(kinds_of(&r[2]), vec![("EOTX", "string")]);
        assert_eq!(kinds_of(&r[3]), vec![("EOT", "string")]);
        assert_eq!(kinds_of(&r[4]), vec![("let", "keyword")]);
    }

    #[test]
    fn embedded_code_is_not_string_coloured() {
        let mut h = toy();
        let r = runs(&mut h, "source.toy", "\"a ${ 1 + x } b\"");
        assert_eq!(kinds_of(&r[0]), vec![("\"a ", "string"), ("${", "punctuation.special"), ("1", "number"), ("}", "punctuation.special"), (" b\"", "string")]);
    }

    #[test]
    fn non_ascii_text_gets_character_columns() {
        let mut h = toy();
        let r = runs(&mut h, "source.toy", "// héllo ✓\n\"ünï\" 7");
        assert_eq!(kinds_of(&r[0]), vec![("// héllo ✓", "comment")]);
        assert_eq!(kinds_of(&r[1]), vec![("\"ünï\"", "string"), ("7", "number")]);
    }

    #[test]
    fn an_edit_only_redoes_what_it_must() {
        let mut h = toy();
        let mut lines: Vec<String> = (0..200).map(|i| format!("let v{i} = {i}")).collect();
        let call = |h: &mut Highlighter, lines: &Vec<String>, version: u64| h.highlight("d", "source.toy", version, lines.len(), |i| lines.get(i).cloned(), 0..lines.len(), Duration::from_secs(5));
        let (first, done) = call(&mut h, &lines, 1);
        assert!(done && first[150].len() == 2);
        // Open a block comment on line 10: everything after it is comment…
        lines[10] = "/* start".into();
        let (after, _) = call(&mut h, &lines, 2);
        assert_eq!(after[9], first[9]);
        assert_eq!(HIGHLIGHT_NAMES[after[150][0].kind as usize], "comment");
        // …and closing it again restores the rest.
        lines[10] = "/* start */".into();
        let (closed, _) = call(&mut h, &lines, 3);
        assert_eq!(closed[150], first[150]);
        // A budget of zero makes no progress but says so, and continues
        // when called again.
        lines[0] = "return 0".into();
        let (_, done) = h.highlight("d", "source.toy", 4, lines.len(), |i| lines.get(i).cloned(), 0..lines.len(), Duration::ZERO);
        assert!(!done);
        let (redo, done) = call(&mut h, &lines, 4);
        assert!(done);
        assert_eq!(HIGHLIGHT_NAMES[redo[0][0].kind as usize], "keyword");
    }

    #[test]
    fn while_rules_end_when_the_prefix_stops() {
        let path = write_grammar(
            "quote",
            r##"{ "scopeName": "text.q", "patterns": [
                { "name": "markup.quote.q", "begin": "^>", "while": "^>", "patterns": [{ "name": "constant.numeric.q", "match": "\\d+" }] },
                { "name": "keyword.q", "match": "\\bkey\\b" } ] }"##,
        );
        let mut h = Highlighter::new(vec![], vec![GrammarSource { scope: "text.q".into(), path, inject_to: vec![] }]);
        let r = runs(&mut h, "text.q", "> a 1\n> key 2\nkey 3");
        assert_eq!(kinds_of(&r[0]), vec![("> a ", "comment"), ("1", "number")]);
        // Still quoted: `key` is not a keyword here.
        assert_eq!(kinds_of(&r[1]), vec![("> key ", "comment"), ("2", "number")]);
        assert_eq!(kinds_of(&r[2]), vec![("key", "keyword")]);
    }

    #[test]
    fn injections_and_includes_across_grammars() {
        let host = write_grammar(
            "host",
            r##"{ "scopeName": "text.host", "patterns": [
                { "name": "meta.embedded.block.toy", "begin": "<toy>", "end": "</toy>", "patterns": [{ "include": "source.toy" }] },
                { "name": "string.quoted.host", "begin": "'", "end": "'" } ],
              "injections": { "text.host - string": { "patterns": [{ "name": "keyword.todo.host", "match": "TODO" }] } } }"##,
        );
        let toy = write_grammar("toy", TOY);
        let inj = write_grammar("inj", r##"{ "scopeName": "inject.at", "injectionSelector": "L:text.host", "patterns": [{ "name": "entity.name.tag.at", "match": "@\\w+" }] }"##);
        let mut h = Highlighter::new(
            vec![],
            vec![
                GrammarSource { scope: "text.host".into(), path: host, inject_to: vec![] },
                GrammarSource { scope: "source.toy".into(), path: toy, inject_to: vec![] },
                GrammarSource { scope: "inject.at".into(), path: inj, inject_to: vec!["text.host".into()] },
            ],
        );
        let r = runs(&mut h, "text.host", "TODO 'TODO' @me\n<toy>let 5</toy> let");
        // The injection applies outside strings only.
        assert_eq!(kinds_of(&r[0]), vec![("TODO", "keyword"), ("'TODO'", "string"), ("@me", "tag")]);
        // The embedded grammar's rules apply between the tags only.
        assert_eq!(kinds_of(&r[1]), vec![("let", "keyword"), ("5", "number")]);
    }

    #[test]
    fn selectors() {
        let m = |sel: &str, scopes: &[&str]| Selector::parse(sel).matches(scopes);
        assert!(m("text.html", &["text.html.basic", "meta.tag"]));
        assert!(!m("text.htm", &["text.html.basic"]));
        assert!(m("text.html meta.tag", &["text.html.basic", "meta.tag.inline"]));
        assert!(!m("meta.tag text.html", &["text.html.basic", "meta.tag.inline"]));
        assert!(m("L:text.html - (meta.embedded | string)", &["text.html.basic", "meta.tag"]));
        assert!(!m("L:text.html - (meta.embedded | string)", &["text.html.basic", "string.quoted"]));
        assert!(m("source.js, source.ts", &["source.ts"]));
        assert!(Selector::parse("L:source.x").left);
    }

    #[test]
    fn files_map_to_grammars() {
        let h = toy();
        assert_eq!(h.scope_for(Path::new("a/b/main.TOY")), Some("source.toy"));
        assert_eq!(h.scope_for(Path::new("Toyfile")), Some("source.toy"));
        assert_eq!(h.scope_for(Path::new("main.rs")), None);
    }

    #[test]
    fn broken_grammars_and_regexes_do_not_panic() {
        let bad_regex = write_grammar("bad", r##"{ "scopeName": "source.bad", "patterns": [{ "name": "keyword.bad", "match": "(unclosed" }, { "name": "constant.numeric.bad", "match": "\\d+" }] }"##);
        let not_json = write_grammar("nope", "this is not a grammar");
        let mut h = Highlighter::new(vec![], vec![GrammarSource { scope: "source.bad".into(), path: bad_regex, inject_to: vec![] }, GrammarSource { scope: "source.nope".into(), path: not_json, inject_to: vec![] }]);
        let r = runs(&mut h, "source.bad", "(unclosed 12");
        assert_eq!(kinds_of(&r[0]), vec![("12", "number")]);
        let r = runs(&mut h, "source.nope", "anything");
        assert!(r[0].is_empty());
        let r = runs(&mut h, "source.missing", "anything");
        assert!(r[0].is_empty());
    }

    #[test]
    fn property_list_grammars_load() {
        let dir = std::env::temp_dir().join(format!("ide2-tm-plist-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("x.tmLanguage");
        std::fs::write(
            &p,
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>scopeName</key><string>source.px</string>
  <key>patterns</key><array>
    <dict><key>name</key><string>comment.line.px</string><key>match</key><string>#.*$</string></dict>
    <dict><key>name</key><string>constant.numeric.px</string><key>match</key><string>\d+</string></dict>
  </array>
</dict></plist>"#,
        )
        .unwrap();
        let mut h = Highlighter::new(vec![], vec![GrammarSource { scope: "source.px".into(), path: p, inject_to: vec![] }]);
        let r = runs(&mut h, "source.px", "12 # twelve");
        assert_eq!(kinds_of(&r[0]), vec![("12", "number"), ("# twelve", "comment")]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
