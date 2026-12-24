//! Inspect to Source: where in the source an element of the page was
//! written. Pure functions over source text (tree-sitter), no app state:
//!
//! * HTML — `HtmlDoc::parse` builds the element tree the browser would
//!   build from the file (implied `<html>` / `<head>` / `<body>`, `<tbody>`
//!   around bare table rows, `<template>` contents left out, optional end
//!   tags), so that a DOM element's path from the root (`Step`s: tag, index
//!   among its parent's element children, index among same-tag siblings,
//!   id) can be matched back to a tag in the file (`match_path`), and a tag
//!   in the file turned into a DOM path (`path_of`, for Reveal in Page).
//! * JSX — `JsxDoc` finds the JSX element a source-mapped position points
//!   at (`exact_at`), the element around a child's position (`enclosing`),
//!   the JSX of a component by tag and class (`in_component`), and the
//!   component a position is in.
//! * CSS — `find_rule` finds a rule by its selector (as CSSOM serializes
//!   it) in a stylesheet's text, nested rules by their selector chain.

use tree_sitter::{Node, Parser, Tree};

/// A position in a text: byte offset and 0-based line / column (chars).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Pos {
    pub byte: usize,
    pub line: u32,
    pub col: u32,
}

/// Line starts of `text`, for byte → line/column.
pub struct Lines<'a> {
    text: &'a str,
    starts: Vec<usize>,
}

impl<'a> Lines<'a> {
    pub fn new(text: &'a str) -> Self {
        let mut starts = vec![0];
        for (i, b) in text.bytes().enumerate() {
            if b == b'\n' {
                starts.push(i + 1);
            }
        }
        Lines { text, starts }
    }

    pub fn pos(&self, byte: usize) -> Pos {
        let byte = byte.min(self.text.len());
        let line = self.starts.partition_point(|&s| s <= byte).saturating_sub(1);
        let start = self.starts[line];
        let col = self.text.get(start..byte).map(|s| s.chars().count()).unwrap_or(byte - start);
        Pos { byte, line: line as u32, col: col as u32 }
    }

    /// The byte at 0-based `line`, `col` (chars), clamped to the line.
    pub fn byte(&self, line: u32, col: u32) -> usize {
        let Some(&start) = self.starts.get(line as usize) else { return self.text.len() };
        let end = self.starts.get(line as usize + 1).map(|e| e - 1).unwrap_or(self.text.len());
        let line_text = &self.text[start..end.max(start)];
        start + line_text.char_indices().nth(col as usize).map(|(i, _)| i).unwrap_or(line_text.len())
    }
}

// ---------------------------------------------------------------- HTML

/// One element of the tree the browser builds from an HTML file.
#[derive(Clone, Debug)]
pub struct HNode {
    /// Lowercase tag name.
    pub tag: String,
    /// Byte range of the start tag (`<td class=x>`); for an implied
    /// element, that of the first real element inside it (or empty).
    pub start: usize,
    pub tag_end: usize,
    /// End of the element (after its end tag, or its last content).
    pub end: usize,
    pub id: Option<String>,
    #[allow(dead_code)]
    pub class: Vec<String>,
    /// Implied by the parser (`<tbody>`, `<head>`…), not in the file.
    pub implied: bool,
    pub children: Vec<usize>,
    pub parent: Option<usize>,
}

/// A step of a DOM element's path from `<html>`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    pub tag: String,
    /// Index among the parent's element children.
    pub idx: usize,
    /// Index among the parent's children with the same tag.
    pub same: usize,
    pub id: Option<String>,
}

pub struct HtmlDoc {
    pub nodes: Vec<HNode>,
    /// The `<html>` element (implied when the file has none).
    pub root: usize,
}

/// How a DOM path was matched to the file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HtmlMatch {
    pub node: usize,
    /// Every step of the path matched an element of the file.
    pub exact: bool,
    /// Steps matched (all of them when `exact`).
    pub depth: usize,
    pub how: &'static str,
}

const HEAD_TAGS: &[&str] = &["meta", "title", "link", "style", "script", "base", "noscript", "template"];

fn attr_value(n: Node, src: &str) -> Option<String> {
    let mut c = n.walk();
    for ch in n.children(&mut c) {
        match ch.kind() {
            "attribute_value" => return Some(src[ch.byte_range()].to_string()),
            "quoted_attribute_value" => {
                let mut c2 = ch.walk();
                let inner = ch.children(&mut c2).find(|x| x.kind() == "attribute_value").map(|x| src[x.byte_range()].to_string());
                return Some(inner.unwrap_or_default());
            }
            _ => {}
        }
    }
    None
}

impl HtmlDoc {
    pub fn parse(src: &str) -> Option<HtmlDoc> {
        let mut p = Parser::new();
        p.set_language(&tree_sitter_html::LANGUAGE.into()).ok()?;
        let tree = p.parse(src, None)?;
        let mut doc = HtmlDoc { nodes: Vec::new(), root: 0 };
        let mut top: Vec<usize> = Vec::new();
        doc.collect(tree.root_node(), src, None, &mut top);
        doc.normalize(top, src.len());
        Some(doc)
    }

    fn push(&mut self, n: HNode) -> usize {
        self.nodes.push(n);
        self.nodes.len() - 1
    }

    /// Element-like nodes under `n` (through anything else) become
    /// children of `parent`.
    fn collect(&mut self, n: Node, src: &str, parent: Option<usize>, out: &mut Vec<usize>) {
        let mut c = n.walk();
        for ch in n.children(&mut c) {
            match ch.kind() {
                "element" | "script_element" | "style_element" => {
                    let mut c2 = ch.walk();
                    let Some(tag_node) = ch.children(&mut c2).find(|x| matches!(x.kind(), "start_tag" | "self_closing_tag")) else {
                        // An element with only an end tag: nothing the DOM keeps.
                        continue;
                    };
                    let mut c3 = tag_node.walk();
                    let mut tag = String::new();
                    let (mut id, mut class) = (None, Vec::new());
                    for t in tag_node.children(&mut c3) {
                        match t.kind() {
                            "tag_name" => tag = src[t.byte_range()].to_ascii_lowercase(),
                            "attribute" => {
                                let mut c4 = t.walk();
                                let name = t.children(&mut c4).find(|x| x.kind() == "attribute_name").map(|x| src[x.byte_range()].to_ascii_lowercase());
                                match name.as_deref() {
                                    Some("id") => id = attr_value(t, src).filter(|v| !v.is_empty()),
                                    Some("class") => class = attr_value(t, src).unwrap_or_default().split_whitespace().map(str::to_string).collect(),
                                    _ => {}
                                }
                            }
                            _ => {}
                        }
                    }
                    if tag.is_empty() {
                        continue;
                    }
                    let i = self.push(HNode { tag, start: ch.start_byte(), tag_end: tag_node.end_byte(), end: ch.end_byte(), id, class, implied: false, children: Vec::new(), parent });
                    out.push(i);
                    // A template's contents are a fragment of their own, not children.
                    if self.nodes[i].tag != "template" && ch.kind() == "element" {
                        let mut kids = Vec::new();
                        self.collect(ch, src, Some(i), &mut kids);
                        self.nodes[i].children = kids;
                    }
                }
                "start_tag" | "end_tag" | "self_closing_tag" | "text" | "comment" | "doctype" | "raw_text" | "entity" => {}
                // Error recovery wraps things in other nodes: look inside.
                _ => self.collect(ch, src, parent, out),
            }
        }
    }

    fn implied(&mut self, tag: &str, parent: Option<usize>, children: Vec<usize>, at: usize) -> usize {
        let (start, tag_end, end) = match (children.first(), children.last()) {
            (Some(&a), Some(&b)) => (self.nodes[a].start, self.nodes[a].tag_end, self.nodes[b].end),
            _ => (at, at, at),
        };
        let i = self.push(HNode { tag: tag.to_string(), start, tag_end, end, id: None, class: Vec::new(), implied: true, children: children.clone(), parent });
        for c in children {
            self.nodes[c].parent = Some(i);
        }
        i
    }

    /// Make the tree the one the HTML parser builds.
    fn normalize(&mut self, top: Vec<usize>, len: usize) {
        // <html>
        let html = match top.iter().copied().find(|&i| self.nodes[i].tag == "html") {
            Some(h) => {
                // Elements outside <html> (before or after) end up inside it.
                let mut kids: Vec<usize> = top.iter().copied().filter(|&i| i != h && self.nodes[i].start < self.nodes[h].start).collect();
                kids.extend(self.nodes[h].children.iter().copied());
                kids.extend(top.iter().copied().filter(|&i| i != h && self.nodes[i].start >= self.nodes[h].end));
                for &k in &kids {
                    self.nodes[k].parent = Some(h);
                }
                self.nodes[h].children = kids;
                h
            }
            None => self.implied("html", None, top, 0),
        };
        self.root = html;
        self.nodes[html].parent = None;
        // <head> and <body>
        let kids = std::mem::take(&mut self.nodes[html].children);
        let head = kids.iter().copied().find(|&i| self.nodes[i].tag == "head");
        let body = kids.iter().copied().find(|&i| self.nodes[i].tag == "body");
        let mut rest: Vec<usize> = kids.iter().copied().filter(|&i| Some(i) != head && Some(i) != body).collect();
        let head = match head {
            Some(h) => h,
            None => {
                // Leading head-only elements go to an implied <head>.
                let n = if body.is_some() {
                    rest.iter().take_while(|&&i| body.is_none_or(|b| self.nodes[i].start < self.nodes[b].start)).count()
                } else {
                    rest.iter().take_while(|&&i| HEAD_TAGS.contains(&self.nodes[i].tag.as_str())).count()
                };
                let head_kids: Vec<usize> = rest.drain(..n).collect();
                let at = head_kids.first().map(|&i| self.nodes[i].start).unwrap_or(0);
                self.implied("head", Some(html), head_kids, at)
            }
        };
        let body = match body {
            Some(b) => {
                // Stray elements before or after <body> are put into it.
                let (before, after): (Vec<usize>, Vec<usize>) = rest.iter().partition(|&&i| self.nodes[i].start < self.nodes[b].start);
                let mut all = before;
                all.extend(self.nodes[b].children.iter().copied());
                all.extend(after);
                for &k in &all {
                    self.nodes[k].parent = Some(b);
                }
                self.nodes[b].children = all;
                b
            }
            None => {
                let at = rest.first().map(|&i| self.nodes[i].start).unwrap_or(len);
                self.implied("body", Some(html), rest, at)
            }
        };
        self.nodes[head].parent = Some(html);
        self.nodes[body].parent = Some(html);
        self.nodes[html].children = vec![head, body];
        // Bare table rows get a <tbody>.
        for i in 0..self.nodes.len() {
            if self.nodes[i].tag != "table" || self.nodes[i].implied {
                continue;
            }
            let kids = std::mem::take(&mut self.nodes[i].children);
            let mut out = Vec::new();
            let mut run: Vec<usize> = Vec::new();
            for k in kids {
                if self.nodes[k].tag == "tr" {
                    run.push(k);
                    continue;
                }
                if !run.is_empty() {
                    let r = std::mem::take(&mut run);
                    out.push(self.implied("tbody", Some(i), r, 0));
                }
                out.push(k);
            }
            if !run.is_empty() {
                out.push(self.implied("tbody", Some(i), run, 0));
            }
            self.nodes[i].children = out;
        }
    }

    /// The file's element for a DOM path (`path[0]` is `<html>`). When a
    /// step finds no element (one a script added), the deepest match so far.
    pub fn match_path(&self, path: &[Step]) -> Option<HtmlMatch> {
        if path.first().map(|s| s.tag.as_str()) != Some("html") {
            return None;
        }
        let mut cur = self.root;
        for (d, step) in path.iter().enumerate().skip(1) {
            let kids = &self.nodes[cur].children;
            let by_idx = kids.get(step.idx).copied().filter(|&k| self.nodes[k].tag == step.tag);
            let by_same = || kids.iter().copied().filter(|&k| self.nodes[k].tag == step.tag).nth(step.same);
            let by_id = || step.id.as_ref().and_then(|id| kids.iter().copied().find(|&k| self.nodes[k].id.as_ref() == Some(id)));
            match by_idx.or_else(by_same).or_else(by_id) {
                Some(k) => cur = k,
                None => {
                    // The element itself may still be found by its id.
                    if let Some(id) = path.last().and_then(|s| s.id.as_ref()) {
                        let with: Vec<usize> = (0..self.nodes.len()).filter(|&i| self.nodes[i].id.as_ref() == Some(id)).collect();
                        if with.len() == 1 && path.last().is_some_and(|s| s.tag == self.nodes[with[0]].tag) {
                            return Some(HtmlMatch { node: with[0], exact: true, depth: path.len(), how: "id" });
                        }
                    }
                    return Some(HtmlMatch { node: cur, exact: false, depth: d, how: "nearest ancestor" });
                }
            }
        }
        // A unique id that disagrees with the position wins (the page moved things).
        if let Some(id) = path.last().and_then(|s| s.id.as_ref()) {
            if self.nodes[cur].id.as_ref() != Some(id) {
                let with: Vec<usize> = (0..self.nodes.len()).filter(|&i| self.nodes[i].id.as_ref() == Some(id)).collect();
                if with.len() == 1 {
                    return Some(HtmlMatch { node: with[0], exact: true, depth: path.len(), how: "id" });
                }
            }
        }
        Some(HtmlMatch { node: cur, exact: true, depth: path.len(), how: "position" })
    }

    /// The DOM path of node `n` (inverse of `match_path`).
    pub fn path_of(&self, n: usize) -> Vec<Step> {
        let mut out = Vec::new();
        let mut cur = n;
        loop {
            let node = &self.nodes[cur];
            let Some(p) = node.parent else {
                out.push(Step { tag: node.tag.clone(), idx: 0, same: 0, id: node.id.clone() });
                break;
            };
            let kids = &self.nodes[p].children;
            let idx = kids.iter().position(|&k| k == cur).unwrap_or(0);
            let same = kids[..idx].iter().filter(|&&k| self.nodes[k].tag == node.tag).count();
            out.push(Step { tag: node.tag.clone(), idx, same, id: node.id.clone() });
            cur = p;
        }
        out.reverse();
        out
    }

    /// The innermost element of the file around `byte` (implied ones are
    /// skipped: the caret is in what the file says).
    pub fn node_at(&self, byte: usize) -> Option<usize> {
        let mut best: Option<usize> = None;
        for (i, n) in self.nodes.iter().enumerate() {
            if n.implied || byte < n.start || byte >= n.end.max(n.tag_end) {
                continue;
            }
            if best.is_none_or(|b| self.nodes[b].end - self.nodes[b].start >= n.end - n.start) {
                best = Some(i);
            }
        }
        best
    }

    /// Range to select for `n`: its start tag; an implied element shows
    /// where its first real child is.
    pub fn select_range(&self, n: usize) -> (usize, usize) {
        let node = &self.nodes[n];
        (node.start, node.tag_end)
    }
}

// ---------------------------------------------------------------- JSX

/// A JSX element of a source file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JsxEl {
    /// `<` of the element and the end of its opening tag.
    pub start: usize,
    pub open_end: usize,
    pub end: usize,
    /// `li`, `TodoItem`, `Foo.Bar`; empty for a fragment.
    pub name: String,
    /// The `className` (or `class`) attribute, name to end of value.
    pub class_attr: Option<(usize, usize)>,
    /// Class names written in it as string literals (also inside
    /// expressions: `cond ? 'a b' : 'c'`).
    pub classes: Vec<String>,
    pub id: Option<String>,
}

pub struct JsxDoc<'a> {
    pub src: &'a str,
    tree: Tree,
}

fn is_jsx(n: Node) -> bool {
    matches!(n.kind(), "jsx_element" | "jsx_self_closing_element")
}

/// Function-like nodes (the body of a component).
fn is_function(n: Node) -> bool {
    matches!(n.kind(), "function_declaration" | "function_expression" | "arrow_function" | "method_definition" | "function" | "generator_function_declaration" | "class_declaration" | "class")
}

/// Words of the string literals in `n` (class names in a `className`).
fn string_words(n: Node, src: &str, out: &mut Vec<String>) {
    if n.kind() == "string_fragment" {
        for w in src[n.byte_range()].split_whitespace() {
            if !out.iter().any(|o| o == w) {
                out.push(w.to_string());
            }
        }
        return;
    }
    let mut c = n.walk();
    for ch in n.children(&mut c) {
        string_words(ch, src, out);
    }
}

impl<'a> JsxDoc<'a> {
    /// Parse `src` as TSX (`tsx`) or JavaScript with JSX.
    pub fn parse(src: &'a str, tsx: bool) -> Option<JsxDoc<'a>> {
        let mut p = Parser::new();
        let lang: tree_sitter::Language = if tsx { tree_sitter_typescript::LANGUAGE_TSX.into() } else { tree_sitter_javascript::LANGUAGE.into() };
        p.set_language(&lang).ok()?;
        let tree = p.parse(src, None)?;
        Some(JsxDoc { src, tree })
    }

    /// Whether a path's extension calls for the TSX grammar.
    pub fn is_tsx(path: &std::path::Path) -> bool {
        matches!(path.extension().and_then(|e| e.to_str()), Some("tsx" | "ts" | "mts" | "cts"))
    }

    fn describe(&self, n: Node) -> JsxEl {
        let src = self.src;
        let open = if n.kind() == "jsx_element" { n.child_by_field_name("open_tag").unwrap_or(n) } else { n };
        let name = open.child_by_field_name("name").map(|x| src[x.byte_range()].to_string()).unwrap_or_default();
        let (mut class_attr, mut classes, mut id) = (None, Vec::new(), None);
        let mut c = open.walk();
        for a in open.children(&mut c).filter(|a| a.kind() == "jsx_attribute") {
            let Some(key) = a.named_child(0) else { continue };
            let k = &src[key.byte_range()];
            let value = a.named_child(1);
            match k {
                "className" | "class" => {
                    class_attr = Some((a.start_byte(), a.end_byte()));
                    if let Some(v) = value {
                        string_words(v, src, &mut classes);
                    }
                }
                "id" => id = value.filter(|v| v.kind() == "string").map(|v| src[v.byte_range()].trim_matches(['"', '\'']).to_string()),
                _ => {}
            }
        }
        JsxEl { start: n.start_byte(), open_end: open.end_byte(), end: n.end_byte(), name, class_attr, classes, id }
    }

    /// The innermost JSX element containing `byte`.
    fn jsx_around(&self, byte: usize) -> Option<Node<'_>> {
        let mut n = self.tree.root_node().descendant_for_byte_range(byte, byte)?;
        loop {
            if is_jsx(n) {
                return Some(n);
            }
            n = n.parent()?;
        }
    }

    /// The JSX element a source-mapped element creation points at: one
    /// that starts at `byte` (or contains it in its opening tag) named
    /// `tag` (any name when `tag` is empty).
    pub fn exact_at(&self, byte: usize, tag: &str) -> Option<JsxEl> {
        let mut n = self.jsx_around(byte)?;
        loop {
            let el = self.describe(n);
            if byte >= el.start && byte <= el.open_end && (tag.is_empty() || el.name == tag) {
                return Some(el);
            }
            n = n.parent()?;
            while !is_jsx(n) {
                n = n.parent()?;
            }
        }
    }

    /// The element named `tag` around the JSX at `byte` (a child created in
    /// it): its nearest ancestor of that name.
    pub fn enclosing(&self, byte: usize, tag: &str) -> Option<JsxEl> {
        let start = self.jsx_around(byte)?;
        // The child's own element is not a candidate (when the position is
        // its opening tag); a position in an expression inside an element
        // (`{items.map(…)}`, where a tail call left the caller's frame) is
        // inside the element sought.
        let own = self.describe(start);
        let mut n = if byte >= own.start && byte <= own.open_end { start.parent()? } else { start };
        loop {
            if is_jsx(n) {
                let el = self.describe(n);
                if el.name == tag {
                    return Some(el);
                }
            }
            n = n.parent()?;
        }
    }

    /// A call site's frame (an element made by a tail call, so the stack
    /// shows where its maker was called): the first JSX element named `tag`
    /// in the statement around `byte`.
    pub fn near(&self, byte: usize, tag: &str) -> Option<JsxEl> {
        let mut n = self.tree.root_node().descendant_for_byte_range(byte, byte)?;
        // Up to the enclosing statement (or JSX child expression).
        loop {
            let k = n.kind();
            if k.ends_with("statement") || k == "jsx_expression" || k == "lexical_declaration" || k == "variable_declaration" {
                break;
            }
            match n.parent() {
                Some(p) => n = p,
                None => break,
            }
        }
        let mut found = None;
        self.each_jsx(n, &mut |el| {
            if found.is_none() && el.name == tag && el.start >= n.start_byte() {
                found = Some(el);
            }
        });
        found
    }

    fn each_jsx(&self, n: Node, f: &mut dyn FnMut(JsxEl)) {
        if is_jsx(n) {
            f(self.describe(n));
        }
        let mut c = n.walk();
        for ch in n.children(&mut c) {
            self.each_jsx(ch, f);
        }
    }

    /// The name a function-like node is known by: its own, or the variable
    /// / property it is assigned to.
    fn function_name(&self, n: Node) -> Option<String> {
        let src = self.src;
        if let Some(name) = n.child_by_field_name("name") {
            return Some(src[name.byte_range()].to_string());
        }
        let mut p = n.parent()?;
        // `memo(…)`, `forwardRef(…)` wrap it.
        while matches!(p.kind(), "arguments" | "call_expression" | "parenthesized_expression" | "as_expression" | "satisfies_expression") {
            p = p.parent()?;
        }
        match p.kind() {
            "variable_declarator" => p.child_by_field_name("name").map(|x| src[x.byte_range()].to_string()),
            "assignment_expression" => p.child_by_field_name("left").map(|x| src[x.byte_range()].rsplit('.').next().unwrap_or("").to_string()),
            "pair" => p.child_by_field_name("key").map(|x| src[x.byte_range()].to_string()),
            _ => None,
        }
    }

    /// The function of component `name` around `byte` (outermost function
    /// of that name; bundlers' renames like `App2` match `App`).
    pub fn component_around(&self, byte: usize, name: &str) -> Option<(usize, usize, usize)> {
        let mut n = self.tree.root_node().descendant_for_byte_range(byte, byte)?;
        let base = name.trim_end_matches(|c: char| c.is_ascii_digit());
        let mut found = None;
        loop {
            if is_function(n) {
                if let Some(fname) = self.function_name(n) {
                    if fname == name || (!base.is_empty() && fname == base) {
                        found = Some(n);
                    }
                }
            }
            match n.parent() {
                Some(p) => n = p,
                None => break,
            }
        }
        found.map(|f| self.span_of(f))
    }

    /// The function of component `name` declared on 0-based `line`.
    pub fn component_on_line(&self, line: u32, name: &str) -> Option<(usize, usize, usize)> {
        let base = name.trim_end_matches(|c: char| c.is_ascii_digit());
        let mut best: Option<Node> = None;
        let mut st = vec![self.tree.root_node()];
        while let Some(n) = st.pop() {
            if n.start_position().row as u32 > line || (n.end_position().row as u32) < line {
                continue;
            }
            if is_function(n) {
                if let Some(fname) = self.function_name(n) {
                    if (fname == name || (!base.is_empty() && fname == base)) && best.is_none() {
                        best = Some(n);
                    }
                }
            }
            let mut c = n.walk();
            for ch in n.children(&mut c) {
                st.push(ch);
            }
        }
        best.map(|f| self.span_of(f))
    }

    /// `(start, end, name_start)` of a function node (`name_start`: the
    /// identifier it is known by, for selecting).
    fn span_of(&self, f: Node) -> (usize, usize, usize) {
        let mut name_at = f.start_byte();
        if let Some(n) = f.child_by_field_name("name") {
            name_at = n.start_byte();
        } else if let Some(p) = f.parent() {
            let mut q = p;
            while matches!(q.kind(), "arguments" | "call_expression" | "parenthesized_expression") {
                match q.parent() {
                    Some(x) => q = x,
                    None => break,
                }
            }
            if q.kind() == "variable_declarator" {
                if let Some(n) = q.child_by_field_name("name") {
                    name_at = n.start_byte();
                    // Select from the declaration (`const Card = …`).
                    return (q.parent().map(|d| d.start_byte()).unwrap_or(q.start_byte()), f.end_byte(), name_at);
                }
            }
        }
        (f.start_byte(), f.end_byte(), name_at)
    }

    /// The JSX elements named `tag` between `from` and `to` (a component's
    /// body), best match for `classes` / `id` first, with how many there are.
    pub fn in_range(&self, from: usize, to: usize, tag: &str, classes: &[String], id: Option<&str>) -> (Option<JsxEl>, usize) {
        let mut all: Vec<JsxEl> = Vec::new();
        self.each_jsx(self.tree.root_node(), &mut |el| {
            if el.name == tag && el.start >= from && el.end <= to {
                all.push(el);
            }
        });
        let n = all.len();
        let score = |el: &JsxEl| -> i32 {
            let mut s = 0;
            if let (Some(a), Some(b)) = (id, el.id.as_deref()) {
                s += if a == b { 100 } else { -50 };
            }
            for c in classes {
                if el.classes.iter().any(|x| x == c) {
                    s += 10;
                }
            }
            // Classes written that the element doesn't have count against.
            s -= el.classes.iter().filter(|x| !x.contains(['{', '$']) && !classes.contains(x)).count() as i32 * 3;
            s
        };
        let best = all.iter().enumerate().max_by_key(|(i, el)| (score(el), -(*i as i32))).map(|(_, el)| el.clone());
        (best, n)
    }
}

// ---------------------------------------------------------------- CSS

/// A selector as CSSOM serializes it vs. as it is written: whitespace,
/// quotes, `::`/`:` and case of pseudo names don't matter.
pub fn norm_selector(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_space = false;
    for ch in s.trim().chars() {
        if ch.is_whitespace() {
            prev_space = true;
            continue;
        }
        if matches!(ch, '>' | '+' | '~' | ',' | ')' | '(') {
            prev_space = false;
            while out.ends_with(' ') {
                out.pop();
            }
            out.push(ch);
            continue;
        }
        if prev_space && !out.is_empty() && !out.ends_with(['>', '+', '~', ',', '(']) {
            out.push(' ');
        }
        prev_space = false;
        if ch == '"' || ch == '\'' {
            continue;
        }
        out.push(ch);
    }
    out.replace("::", ":")
}

/// One rule of a stylesheet: its prelude (selector or at-rule) and the
/// byte range of the prelude.
#[derive(Debug)]
struct CssRule {
    prelude: String,
    start: usize,
    end: usize,
    children: Vec<CssRule>,
}

fn css_rules(css: &str) -> Vec<CssRule> {
    let b = css.as_bytes();
    let mut i = 0;
    fn block(css: &str, b: &[u8], i: &mut usize) -> Vec<CssRule> {
        let mut out = Vec::new();
        let mut pre_start = *i;
        while *i < b.len() {
            match b[*i] {
                b'/' if b.get(*i + 1) == Some(&b'*') => {
                    let end = css[*i + 2..].find("*/").map(|e| *i + 2 + e + 2).unwrap_or(b.len());
                    if css[pre_start..*i].trim().is_empty() {
                        pre_start = end;
                    }
                    *i = end;
                }
                q @ (b'"' | b'\'') => {
                    *i += 1;
                    while *i < b.len() && b[*i] != q {
                        if b[*i] == b'\\' {
                            *i += 1;
                        }
                        *i += 1;
                    }
                    *i += 1;
                }
                b'{' => {
                    let raw = &css[pre_start..*i];
                    let lead = raw.len() - raw.trim_start().len();
                    let start = pre_start + lead;
                    let end = pre_start + raw.trim_end().len();
                    *i += 1;
                    let children = block(css, b, i);
                    out.push(CssRule { prelude: css[start..end.max(start)].to_string(), start, end: end.max(start), children });
                    pre_start = *i;
                }
                b'}' => {
                    *i += 1;
                    return out;
                }
                b';' => {
                    *i += 1;
                    pre_start = *i;
                }
                _ => *i += 1,
            }
        }
        out
    }
    block(css, b, &mut i)
}

/// Where the rule with selector chain `chain` (outermost style rule first;
/// at-rules such as `@media` / `@layer` are looked through) is in `css`:
/// the byte range of its selector, for the `nth` (0-based) such rule.
pub fn find_rule(css: &str, chain: &[String], nth: usize) -> Option<(usize, usize)> {
    let hits = find_rules(css, chain);
    // With fewer occurrences than CSSOM counted, the last is the best guess.
    hits.get(nth).or(hits.last()).copied()
}

/// Every rule with selector chain `chain` in `css`, in order.
pub fn find_rules(css: &str, chain: &[String]) -> Vec<(usize, usize)> {
    let want: Vec<String> = chain.iter().map(|s| norm_selector(s)).collect();
    if want.is_empty() {
        return Vec::new();
    }
    let rules = css_rules(css);
    let mut hits: Vec<(usize, usize)> = Vec::new();
    fn walk(rules: &[CssRule], want: &[String], stack: &mut Vec<String>, hits: &mut Vec<(usize, usize)>) {
        for r in rules {
            let at = r.prelude.starts_with('@');
            let sel = norm_selector(&r.prelude);
            if !at {
                stack.push(sel.clone());
                if stack.len() >= want.len() && stack[stack.len() - want.len()..] == *want {
                    hits.push((r.start, r.end));
                }
            }
            walk(&r.children, want, stack, hits);
            if !at {
                stack.pop();
            }
        }
    }
    walk(&rules, &want, &mut Vec::new(), &mut hits);
    hits
}

/// The source a bundler names before each file it put into a stylesheet
/// (`/* src/card.css */`, Bun) — the one in force at `byte`.
pub fn css_section_source(css: &str, byte: usize) -> Option<String> {
    let mut best = None;
    let mut at = 0;
    while let Some(i) = css[at..].find("/*") {
        let s = at + i;
        if s >= byte {
            break;
        }
        let Some(e) = css[s + 2..].find("*/") else { break };
        let body = css[s + 2..s + 2 + e].trim();
        if !body.contains(char::is_whitespace) && [".css", ".scss", ".sass", ".less", ".pcss", ".styl"].iter().any(|x| body.ends_with(x)) {
            best = Some(body.to_string());
        }
        at = s + 2 + e + 2;
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step(tag: &str, idx: usize, same: usize) -> Step {
        Step { tag: tag.into(), idx, same, id: None }
    }

    /// The start tag the DOM path lands on, as text.
    fn landed(src: &str, path: &[Step]) -> (String, bool) {
        let doc = HtmlDoc::parse(src).unwrap();
        let m = doc.match_path(path).unwrap();
        let (a, b) = doc.select_range(m.node);
        (src[a..b].to_string(), m.exact)
    }

    #[test]
    fn nested_elements_match_by_position() {
        let src = "<!doctype html>\n<html>\n<head><title>t</title></head>\n<body>\n  <main id=\"app\">\n    <div class=\"a\">one</div>\n    <div class=\"b\"><p>x</p><p class=\"two\">y</p></div>\n  </main>\n</body>\n</html>\n";
        let path = [step("html", 0, 0), step("body", 1, 0), step("main", 0, 0), step("div", 1, 1), step("p", 1, 1)];
        assert_eq!(landed(src, &path), ("<p class=\"two\">".to_string(), true));
        // Its line: the 7th (0-based 6).
        let doc = HtmlDoc::parse(src).unwrap();
        let m = doc.match_path(&path).unwrap();
        assert_eq!(Lines::new(src).pos(doc.nodes[m.node].start).line, 6);
    }

    #[test]
    fn implied_html_head_and_body() {
        // No <html>, <head> or <body>: the browser adds them all.
        let src = "<meta charset=utf-8>\n<title>x</title>\n<h1>Hi</h1>\n<p>para<p class=\"second\">two\n";
        let path = [step("html", 0, 0), step("body", 1, 0), step("p", 2, 1)];
        assert_eq!(landed(src, &path), ("<p class=\"second\">".to_string(), true));
        let path = [step("html", 0, 0), step("head", 0, 0), step("title", 1, 0)];
        assert_eq!(landed(src, &path).0, "<title>");
        // A script before any content is in the head.
        let src = "<script src=a.js></script><div>x</div>";
        let path = [step("html", 0, 0), step("body", 1, 0), step("div", 0, 0)];
        assert_eq!(landed(src, &path).0, "<div>");
    }

    #[test]
    fn table_rows_get_an_implied_tbody() {
        let src = "<html><body><table>\n<tr><td>a</td><td class=\"price\">1</td></tr>\n<tr><td>b<td class=\"price\">2</tr>\n</table></body></html>";
        // DOM: table > tbody > tr[1] > td[1]
        let path = [step("html", 0, 0), step("body", 1, 0), step("table", 0, 0), step("tbody", 0, 0), step("tr", 1, 1), step("td", 1, 1)];
        let (tag, exact) = landed(src, &path);
        assert_eq!((tag.as_str(), exact), ("<td class=\"price\">", true));
        let doc = HtmlDoc::parse(src).unwrap();
        let m = doc.match_path(&path).unwrap();
        assert_eq!(Lines::new(src).pos(doc.nodes[m.node].start).line, 2);
        // An explicit <thead> is kept; the rows after it still get a tbody.
        let src = "<table><thead><tr><th>h</th></tr></thead><tr><td>1</td></tr></table>";
        let path = [step("html", 0, 0), step("body", 1, 0), step("table", 0, 0), step("tbody", 1, 0), step("tr", 0, 0), step("td", 0, 0)];
        assert_eq!(landed(src, &path), ("<td>".to_string(), true));
        // Picking the implied tbody itself shows its first row.
        let path = [step("html", 0, 0), step("body", 1, 0), step("table", 0, 0), step("tbody", 1, 0)];
        assert_eq!(landed(src, &path).0, "<tr>");
    }

    #[test]
    fn comments_text_void_and_script_elements() {
        let src = "<body><!-- note --><img src=x.png><br>\ntext <span>s</span><script>var x = '<b>';</script><input id=\"q\"></body>";
        // DOM children of body: img, br, span, script, input (+ the live-reload script after).
        let path = [step("html", 0, 0), step("body", 1, 0), step("input", 4, 0)];
        assert_eq!(landed(src, &path), ("<input id=\"q\">".to_string(), true));
        let path = [step("html", 0, 0), step("body", 1, 0), step("span", 2, 0)];
        assert_eq!(landed(src, &path).0, "<span>");
    }

    #[test]
    fn optional_end_tags() {
        let src = "<ul>\n<li>one\n<li>two\n<li class=\"x\">three\n</ul>\n<p>a<div>block</div>";
        let path = [step("html", 0, 0), step("body", 1, 0), step("ul", 0, 0), step("li", 2, 2)];
        assert_eq!(landed(src, &path), ("<li class=\"x\">".to_string(), true));
        // `<p>` is closed by the `<div>`: they are siblings in the DOM.
        let path = [step("html", 0, 0), step("body", 1, 0), step("div", 2, 0)];
        assert_eq!(landed(src, &path), ("<div>".to_string(), true));
    }

    #[test]
    fn template_contents_are_not_children() {
        let src = "<body><template><b>t</b></template><i>after</i></body>";
        let path = [step("html", 0, 0), step("body", 1, 0), step("i", 1, 0)];
        assert_eq!(landed(src, &path), ("<i>".to_string(), true));
    }

    #[test]
    fn script_added_elements_land_on_the_nearest_ancestor() {
        let src = "<body><div id=\"list\"></div></body>";
        // The page put a <ul><li> into the div.
        let path = [step("html", 0, 0), step("body", 1, 0), step("div", 0, 0), step("ul", 0, 0), step("li", 0, 0)];
        let doc = HtmlDoc::parse(src).unwrap();
        let m = doc.match_path(&path).unwrap();
        assert!(!m.exact);
        assert_eq!(m.depth, 3);
        assert_eq!(doc.nodes[m.node].id.as_deref(), Some("list"));
        // An element the script moved is still found by its id.
        let src = "<body><div><p id=\"moved\">x</p></div><section></section></body>";
        let mut last = step("p", 0, 0);
        last.id = Some("moved".into());
        let path = [step("html", 0, 0), step("body", 1, 0), step("section", 1, 0), last];
        let doc = HtmlDoc::parse(src).unwrap();
        let m = doc.match_path(&path).unwrap();
        assert_eq!((m.exact, m.how), (true, "id"));
        assert_eq!(doc.nodes[m.node].tag, "p");
    }

    #[test]
    fn uppercase_tags_and_whitespace() {
        let src = "<HTML><BODY>\n\n  <DIV CLASS=\"a b\">\n    <SPAN>x</SPAN>\n  </DIV>\n</BODY></HTML>";
        let path = [step("html", 0, 0), step("body", 1, 0), step("div", 0, 0), step("span", 0, 0)];
        assert_eq!(landed(src, &path), ("<SPAN>".to_string(), true));
        let doc = HtmlDoc::parse(src).unwrap();
        let div = doc.nodes.iter().position(|n| n.tag == "div").unwrap();
        assert_eq!(doc.nodes[div].class, vec!["a", "b"]);
    }

    #[test]
    fn path_of_inverts_match_path() {
        let src = "<!doctype html><html><head><title>x</title></head><body><table><tr><td>a</td><td><b>b</b></td></tr></table><ul><li>1</li><li>2</li></ul></body></html>";
        let doc = HtmlDoc::parse(src).unwrap();
        let b = src.find("<b>").unwrap();
        let n = doc.node_at(b + 1).unwrap();
        assert_eq!(doc.nodes[n].tag, "b");
        let path = doc.path_of(n);
        let tags: Vec<&str> = path.iter().map(|s| s.tag.as_str()).collect();
        assert_eq!(tags, vec!["html", "body", "table", "tbody", "tr", "td", "b"]);
        assert_eq!(path[5].idx, 1);
        assert_eq!(doc.match_path(&path).unwrap().node, n);
        let li2 = src.find("<li>2").unwrap();
        let n = doc.node_at(li2).unwrap();
        let path = doc.path_of(n);
        assert_eq!((path.last().unwrap().idx, path.last().unwrap().same), (1, 1));
        assert_eq!(doc.match_path(&path).unwrap().node, n);
    }

    const TSX: &str = "import { useState } from 'react'\n\nfunction Badge({ n }: { n: number }) {\n  return <b className=\"badge\">{n}</b>\n}\n\nfunction TodoItem({ todo }: { todo: Todo }) {\n  return (\n    <li className={todo.done ? 'todo done' : 'todo'} data-id={todo.id}>\n      <span className=\"mark\">{todo.done ? 'x' : '.'}</span> {todo.title}\n    </li>\n  )\n}\n\nconst Card = ({ title }: P) => {\n  return (\n    <section className=\"card p-6\">\n      <h2 className=\"text-2xl\">{title}</h2>\n      <h2 className=\"sub\">sub</h2>\n    </section>\n  );\n};\n\nexport function List({ items }: { items: string[] }) {\n  return <ul>{items.map((t) => <li key={t}>{t}</li>)}</ul>\n}\n";

    fn at(src: &str, needle: &str) -> usize {
        src.find(needle).unwrap_or_else(|| panic!("{needle} not in source"))
    }

    #[test]
    fn jsx_at_a_mapped_position() {
        let d = JsxDoc::parse(TSX, true).unwrap();
        let el = d.exact_at(at(TSX, "<span"), "span").unwrap();
        assert_eq!(&TSX[el.start..el.open_end], "<span className=\"mark\">");
        assert_eq!(el.classes, vec!["mark"]);
        // A position inside the opening tag also counts.
        let el = d.exact_at(at(TSX, "data-id"), "li").unwrap();
        assert_eq!(el.name, "li");
        assert_eq!(el.classes, vec!["todo", "done"]);
        assert!(TSX[el.class_attr.unwrap().0..].starts_with("className={todo.done"));
        // Not an element of that name there.
        assert!(d.exact_at(at(TSX, "{todo.title}"), "span").is_none());
    }

    #[test]
    fn jsx_around_a_child() {
        let d = JsxDoc::parse(TSX, true).unwrap();
        // The <li> a component returns directly, found from its <span> child.
        let el = d.enclosing(at(TSX, "<span"), "li").unwrap();
        assert!(TSX[el.start..].starts_with("<li className={todo.done"));
        // <section> from its first <h2>.
        let el = d.enclosing(at(TSX, "<h2 className=\"text-2xl\""), "section").unwrap();
        assert!(TSX[el.start..].starts_with("<section"));
        assert!(d.enclosing(at(TSX, "<span"), "section").is_none());
        // A child made in `{items.map(…)}` by a tail call: its stack shows the
        // `.map(` call, inside the <ul>.
        let el = d.enclosing(at(TSX, "items.map"), "ul").unwrap();
        assert!(TSX[el.start..].starts_with("<ul>"));
    }

    #[test]
    fn jsx_in_a_component_by_tag_and_class() {
        let d = JsxDoc::parse(TSX, true).unwrap();
        let (s, e, name_at) = d.component_on_line(2, "Badge").unwrap();
        assert!(TSX[name_at..].starts_with("Badge"));
        let (el, n) = d.in_range(s, e, "b", &["badge".into()], None);
        assert_eq!((n, el.map(|e| e.start)), (1, Some(at(TSX, "<b "))));
        // Two <h2>s in Card: the class picks the right one.
        let (s, e, name_at) = d.component_around(at(TSX, "<h2 className=\"sub\""), "Card").unwrap();
        assert!(TSX[name_at..].starts_with("Card"));
        assert!(TSX[s..].starts_with("const Card"));
        let (el, n) = d.in_range(s, e, "h2", &["sub".into()], None);
        assert_eq!(n, 2);
        assert!(TSX[el.unwrap().start..].starts_with("<h2 className=\"sub\""));
        // A bundler's renamed component (`Card2`) is still found.
        assert!(d.component_around(at(TSX, "<section"), "Card2").is_some());
    }

    #[test]
    fn jsx_near_a_call_site() {
        let d = JsxDoc::parse(TSX, true).unwrap();
        // `items.map((t) => <li …>)`: the stack shows the `.map(` call.
        let el = d.near(at(TSX, "items.map"), "li").unwrap();
        assert!(TSX[el.start..].starts_with("<li key={t}>"));
    }

    #[test]
    fn plain_js_with_jsx_parses_too() {
        let js = "export default function App() {\n  return <div className=\"app\"><p>hi</p></div>;\n}\n";
        let d = JsxDoc::parse(js, false).unwrap();
        let el = d.enclosing(at(js, "<p>"), "div").unwrap();
        assert_eq!(el.classes, vec!["app"]);
    }

    #[test]
    fn selectors_normalize_like_cssom() {
        assert_eq!(norm_selector(".a  >  .b"), ".a>.b");
        assert_eq!(norm_selector(".card h2"), ".card h2");
        assert_eq!(norm_selector("a:before"), norm_selector("a::before"));
        assert_eq!(norm_selector("input[type=\"text\"]"), norm_selector("input[type=text]"));
        assert_eq!(norm_selector("h1,\n h2"), "h1,h2");
    }

    #[test]
    fn rules_are_found_by_selector() {
        let css = "/* top */\n.todo {\n  padding: 8px;\n}\n\n.todo.done {\n  color: #888;\n}\n@media (max-width: 600px) {\n  .todo { padding: 4px; }\n}\n.counter {\n  &:hover { color: red; }\n  &:focus-visible { outline: 0 }\n}\n.x { content: \"{\"; }\n.y{}\n";
        let r = find_rule(css, &[".todo".into()], 0).unwrap();
        assert_eq!(&css[r.0..r.1], ".todo");
        assert_eq!(Lines::new(css).pos(r.0).line, 1);
        let r = find_rule(css, &[".todo.done".into()], 0).unwrap();
        assert_eq!(Lines::new(css).pos(r.0).line, 5);
        // The second `.todo` (inside @media).
        let r = find_rule(css, &[".todo".into()], 1).unwrap();
        assert_eq!(Lines::new(css).pos(r.0).line, 9);
        // Nested rules by their chain.
        let r = find_rule(css, &[".counter".into(), "&:hover".into()], 0).unwrap();
        assert_eq!(&css[r.0..r.1], "&:hover");
        // A brace in a string doesn't confuse it.
        let r = find_rule(css, &[".y".into()], 0).unwrap();
        assert_eq!(&css[r.0..r.1], ".y");
        assert!(find_rule(css, &[".missing".into()], 0).is_none());
    }

    #[test]
    fn bundled_css_names_its_sources() {
        let css = "/* src/index.css */\nbody { margin: 0 }\n\n/* src/card.css */\n.card {\n  border: 1px solid;\n}\n";
        let r = find_rule(css, &[".card".into()], 0).unwrap();
        assert_eq!(css_section_source(css, r.0).as_deref(), Some("src/card.css"));
        let r = find_rule(css, &["body".into()], 0).unwrap();
        assert_eq!(css_section_source(css, r.0).as_deref(), Some("src/index.css"));
        assert_eq!(css_section_source("/*! tailwindcss v4 | MIT */ .a{}", 30), None);
    }

    #[test]
    fn lines_convert_both_ways() {
        let t = "ab\ncdé\nf";
        let l = Lines::new(t);
        assert_eq!(l.pos(4), Pos { byte: 4, line: 1, col: 1 });
        assert_eq!(l.byte(1, 3), t.find("\nf").unwrap());
        assert_eq!(l.byte(2, 0), t.len() - 1);
        assert_eq!(l.pos(t.len()).line, 2);
    }
}
