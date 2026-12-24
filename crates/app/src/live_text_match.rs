//! Live Values' fallback for console calls whose stack lost the caller.
//!
//! WebKit runs module code with proper tail calls: when an arrow function's
//! whole body is a call (`onClick={() => console.log('x')}`,
//! `.then((r) => console.log(r))`), the arrow's own frame is gone by the time
//! `console.log` runs, and the stack holds only React's or the promise
//! machinery's frames (or nothing). Such a call is placed by its text
//! instead: the console calls that are the expression body of an arrow
//! function in the page's workspace files (`arrow_logs`, worked out once per
//! file text on the resolving worker) are filtered by method, first argument
//! and argument count (`matches`); exactly one survivor gets the value, and
//! more than one gets nothing rather than a guess.
//! (A child module of `live_values`.)

use std::path::Path;

use tree_sitter::{Node, Parser};

/// A candidate's first argument, as far as the source says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FirstArg {
    /// A string literal: the logged first argument is exactly this.
    Str(String),
    /// A template literal: the logged first argument starts with this.
    Prefix(String),
    /// Anything else (or no argument): it can log anything.
    Other,
}

/// `console.<method>(…)` as the expression body of an arrow function.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArrowLog {
    /// 0-based line of the call.
    pub line: u32,
    pub method: String,
    /// Arguments written (a spread makes the count unknown).
    pub args: u32,
    pub spread: bool,
    pub first: FirstArg,
}

const METHODS: [&str; 5] = ["log", "info", "warn", "error", "debug"];

/// The arrow-bodied console calls of a JavaScript / TypeScript file
/// (empty for other files or text that doesn't parse).
pub fn arrow_logs(path: &Path, text: &str) -> Vec<ArrowLog> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    let lang: tree_sitter::Language = match ext.as_str() {
        "js" | "jsx" | "mjs" | "cjs" => tree_sitter_javascript::LANGUAGE.into(),
        "ts" | "mts" | "cts" => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
        "tsx" => tree_sitter_typescript::LANGUAGE_TSX.into(),
        _ => return Vec::new(),
    };
    // Cheap test first: most files have no console call at all.
    if !text.contains("console.") || !text.contains("=>") {
        return Vec::new();
    }
    let mut p = Parser::new();
    if p.set_language(&lang).is_err() {
        return Vec::new();
    }
    let Some(tree) = p.parse(text, None) else { return Vec::new() };
    let mut out = Vec::new();
    let mut stack = vec![tree.root_node()];
    while let Some(n) = stack.pop() {
        if n.kind() == "arrow_function" {
            if let Some(c) = n.child_by_field_name("body").and_then(|b| arrow_call(b, text)) {
                out.push(c);
            }
        }
        let mut cur = n.walk();
        stack.extend(n.named_children(&mut cur));
    }
    out.sort_by_key(|c| c.line);
    out
}

/// The body, when it is a console call (through parentheses).
fn arrow_call(mut body: Node, src: &str) -> Option<ArrowLog> {
    while body.kind() == "parenthesized_expression" {
        body = body.named_child(0)?;
    }
    if body.kind() != "call_expression" {
        return None;
    }
    let f = body.child_by_field_name("function")?;
    if f.kind() != "member_expression" {
        return None;
    }
    let obj = f.child_by_field_name("object")?;
    let prop = f.child_by_field_name("property")?;
    let method = &src[prop.byte_range()];
    if &src[obj.byte_range()] != "console" || !METHODS.contains(&method) {
        return None;
    }
    let args_node = body.child_by_field_name("arguments")?;
    let mut cur = args_node.walk();
    let args: Vec<Node> = args_node.named_children(&mut cur).filter(|a| a.kind() != "comment").collect();
    let first = match args.first() {
        Some(a) if a.kind() == "string" => unquote(&src[a.byte_range()]).map(FirstArg::Str).unwrap_or(FirstArg::Other),
        Some(a) if a.kind() == "template_string" => {
            let raw = &src[a.byte_range()];
            let inner = raw.strip_prefix('`').unwrap_or(raw);
            match inner.find("${") {
                Some(i) => FirstArg::Prefix(inner[..i].to_string()),
                None => FirstArg::Str(inner.strip_suffix('`').unwrap_or(inner).to_string()),
            }
        }
        _ => FirstArg::Other,
    };
    Some(ArrowLog {
        line: body.start_position().row as u32,
        method: method.to_string(),
        args: args.len() as u32,
        spread: args.iter().any(|a| a.kind() == "spread_element"),
        first,
    })
}

/// A quoted JavaScript string's value (the common escapes only; anything
/// else gives `None`, so it can't match by accident).
fn unquote(lit: &str) -> Option<String> {
    let q = lit.chars().next()?;
    let inner = lit.strip_prefix(q)?.strip_suffix(q)?;
    let mut out = String::with_capacity(inner.len());
    let mut it = inner.chars();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match it.next()? {
            'n' => out.push('\n'),
            't' => out.push('\t'),
            'r' => out.push('\r'),
            c @ ('\\' | '\'' | '"' | '`') => out.push(c),
            _ => return None,
        }
    }
    Some(out)
}

/// What the page logged, as far as matching goes.
pub struct Logged<'a> {
    pub method: &'a str,
    /// Its first argument when that was a string.
    pub first: Option<&'a str>,
    pub args: u32,
}

/// Whether `c` could have made the call `l`.
pub fn matches(c: &ArrowLog, l: &Logged) -> bool {
    if c.method != l.method || (!c.spread && c.args != l.args) {
        return false;
    }
    match (&c.first, l.first) {
        (FirstArg::Str(s), Some(a)) => s == a,
        (FirstArg::Prefix(p), Some(a)) => a.starts_with(p.as_str()),
        (FirstArg::Str(_) | FirstArg::Prefix(_), None) => false,
        (FirstArg::Other, _) => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const APP: &str = r#"import { useEffect } from 'react'

export function App({ items }: { items: string[] }) {
  useEffect(() => {
    fetch('/todos.json').then((r) => console.log('status', r.status))
  }, [])
  const later = () => { console.log('block body') }
  return (
    <main>
      <button onClick={() => console.log('clicked one')}>one</button>
      <button onClick={() => (console.warn(`count is ${items.length}`))}>two</button>
      <button onClick={(e) => console.info(e)}>three</button>
      <button onClick={() => console.log(...items)}>four</button>
      <button onClick={() => alert('no')}>five</button>
    </main>
  )
}
"#;

    #[test]
    fn arrow_bodied_console_calls_are_found() {
        let found = arrow_logs(Path::new("src/App.tsx"), APP);
        let lines: Vec<(u32, &str)> = found.iter().map(|c| (c.line, c.method.as_str())).collect();
        assert_eq!(lines, vec![(4, "log"), (9, "log"), (10, "warn"), (11, "info"), (12, "log")]);
        assert_eq!(found[0].first, FirstArg::Str("status".into()));
        assert_eq!(found[0].args, 2);
        assert_eq!(found[2].first, FirstArg::Prefix("count is ".into()));
        assert_eq!(found[3].first, FirstArg::Other);
        assert!(found[4].spread);
        // Not a script, or no candidates in it.
        assert!(arrow_logs(Path::new("a.css"), APP).is_empty());
        assert!(arrow_logs(Path::new("a.js"), "const f = () => 1;\n").is_empty());
    }

    #[test]
    fn logged_calls_match_by_method_text_and_arity() {
        let found = arrow_logs(Path::new("src/App.tsx"), APP);
        let pick = |l: Logged| -> Vec<u32> { found.iter().filter(|c| matches(c, &l)).map(|c| c.line).collect() };
        assert_eq!(pick(Logged { method: "log", first: Some("clicked one"), args: 1 }), vec![9, 12]);
        // The spread candidate takes any count; the literal one only its own.
        assert_eq!(pick(Logged { method: "log", first: Some("clicked one"), args: 3 }), vec![12]);
        assert_eq!(pick(Logged { method: "log", first: Some("status"), args: 2 }), vec![4, 12]);
        assert_eq!(pick(Logged { method: "warn", first: Some("count is 3"), args: 1 }), vec![10]);
        assert_eq!(pick(Logged { method: "warn", first: Some("total 3"), args: 1 }), Vec::<u32>::new());
        // A non-string first argument can't come from a string literal.
        assert_eq!(pick(Logged { method: "info", first: None, args: 1 }), vec![11]);
        assert_eq!(pick(Logged { method: "error", first: None, args: 1 }), Vec::<u32>::new());
        assert_eq!(unquote(r#"'it\'s'"#).as_deref(), Some("it's"));
        assert_eq!(unquote(r#""\x41""#), None);
    }
}
