//! `keybindings.json` as text: VS Code's format
//! (`[{ "key": "cmd+k cmd+s", "command": "…", "when": "…", "args": … }]`),
//! comments and trailing commas accepted, every entry with its place in the
//! file, and the small in-place edits the Keyboard Shortcuts editor makes
//! (append an entry, remove one, set or drop one field) so a change never
//! rewrites the user's file.

use serde_json::Value;

use crate::settings_layers::blank_jsonc;

/// One `{ … }` of the file.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub key: Option<String>,
    pub command: Option<String>,
    pub when: Option<String>,
    pub args: Option<Value>,
    /// Byte range of the object in the file.
    pub span: (usize, usize),
    /// 1-based line and column of its `{`.
    pub line: usize,
    pub column: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FileError {
    pub line: usize,
    pub column: usize,
    pub message: String,
}

impl std::fmt::Display for FileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "line {}, column {}: {}", self.line, self.column, self.message)
    }
}

/// 1-based line and column of byte `at`.
pub fn line_col(text: &str, at: usize) -> (usize, usize) {
    let before = &text[..at.min(text.len())];
    let line = before.matches('\n').count() + 1;
    let col = before.rfind('\n').map_or(before.chars().count(), |i| before[i + 1..].chars().count()) + 1;
    (line, col)
}

/// Spans of the top-level array's object elements, and where the array
/// closes, in `clean` (comment-blanked) text.
struct Layout {
    close: usize,
    objects: Vec<(usize, usize)>,
}

fn layout(clean: &str) -> Option<Layout> {
    let b = clean.as_bytes();
    let mut depth = 0usize;
    let mut open = None;
    let mut start = None;
    let mut objects = Vec::new();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'"' => {
                i += 1;
                while i < b.len() && b[i] != b'"' {
                    if b[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
            }
            b'[' | b'{' => {
                if depth == 0 && b[i] == b'[' && open.is_none() {
                    open = Some(i);
                } else if depth == 1 && b[i] == b'{' {
                    start = Some(i);
                }
                depth += 1;
            }
            b']' | b'}' => {
                depth = depth.saturating_sub(1);
                if depth == 1 && b[i] == b'}' {
                    if let Some(s) = start.take() {
                        objects.push((s, i + 1));
                    }
                }
                if depth == 0 {
                    open?;
                    return Some(Layout { close: i, objects });
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// Parse the file. An empty (or comments-only) file has no entries.
pub fn parse(text: &str) -> Result<Vec<Entry>, FileError> {
    let (clean, _) = blank_jsonc(text);
    if clean.trim().is_empty() {
        return Ok(Vec::new());
    }
    match serde_json::from_str::<Value>(&clean) {
        Ok(Value::Array(_)) => {}
        Ok(_) => return Err(FileError { line: 1, column: 1, message: "the file must hold a list: [ { \"key\": …, \"command\": … } ]".into() }),
        Err(e) => {
            let full = e.to_string();
            let message = match full.rfind(" at line ") {
                Some(i) => full[..i].to_string(),
                None => full,
            };
            return Err(FileError { line: e.line().max(1), column: e.column().max(1), message });
        }
    }
    let Some(l) = layout(&clean) else { return Ok(Vec::new()) };
    let mut out = Vec::new();
    for (s, e) in l.objects {
        let Ok(Value::Object(o)) = serde_json::from_str::<Value>(&clean[s..e]) else { continue };
        let text_of = |k: &str| o.get(k).and_then(Value::as_str).map(str::to_string);
        let (line, column) = line_col(text, s);
        out.push(Entry { key: text_of("key"), command: text_of("command"), when: text_of("when"), args: o.get("args").cloned(), span: (s, e), line, column });
    }
    Ok(out)
}

fn json_str(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| format!("\"{s}\""))
}

/// `{ "key": …, "command": …, "when": … }` on one line.
pub fn entry_text(key: Option<&str>, command: &str, when: Option<&str>, args: Option<&Value>) -> String {
    let mut parts = Vec::new();
    if let Some(k) = key {
        parts.push(format!("\"key\": {}", json_str(k)));
    }
    parts.push(format!("\"command\": {}", json_str(command)));
    if let Some(w) = when.filter(|w| !w.trim().is_empty()) {
        parts.push(format!("\"when\": {}", json_str(w)));
    }
    if let Some(a) = args {
        parts.push(format!("\"args\": {a}"));
    }
    format!("{{ {} }}", parts.join(", "))
}

/// Add `entry` (an object's text) at the end of the list. A missing or
/// empty file becomes a list holding it.
pub fn append(text: &str, entry: &str) -> String {
    let (clean, trailing) = blank_jsonc(text);
    let Some(l) = layout(&clean).filter(|_| !clean.trim().is_empty()) else {
        let head = if text.trim().is_empty() { String::new() } else { format!("{}\n", text.trim_end()) };
        return format!("{head}[\n  {entry}\n]\n");
    };
    let mut out = String::with_capacity(text.len() + entry.len() + 8);
    // A comma after the last entry, unless one is there already (a
    // trailing comma, which `clean` has blanked).
    match l.objects.last() {
        Some(&(_, last_end)) if !trailing.iter().any(|&p| p >= last_end && p < l.close) && !clean[last_end..l.close].contains(',') => {
            out.push_str(&text[..last_end]);
            out.push(',');
            out.push_str(&text[last_end..l.close]);
        }
        _ => out.push_str(&text[..l.close]),
    }
    finish_append(out, &text[l.close..], entry)
}

/// `out` ends just before the closing `]`; `rest` starts with it.
fn finish_append(mut out: String, rest: &str, entry: &str) -> String {
    // `]` alone on its line: the entry goes on a line of its own above it.
    let line_start = out.rfind('\n').map_or(0, |i| i + 1);
    if out[line_start..].trim().is_empty() {
        out.truncate(line_start);
        out.push_str(&format!("  {entry}\n"));
    } else {
        out.push_str(&format!("\n  {entry}\n"));
    }
    out.push_str(rest);
    out
}

/// Remove the entry at `span` with its comma; its line goes too when
/// nothing else is on it.
pub fn remove(text: &str, span: (usize, usize)) -> String {
    let (clean, _) = blank_jsonc(text);
    let b = clean.as_bytes();
    let (mut s, mut e) = span;
    // The comma after it, else the one before it.
    let mut j = e;
    while j < b.len() && (b[j] as char).is_whitespace() {
        j += 1;
    }
    if j < b.len() && b[j] == b',' {
        e = j + 1;
        while e < b.len() && (b[e] == b' ' || b[e] == b'\t') {
            e += 1;
        }
    } else {
        let mut k = s;
        while k > 0 && (b[k - 1] as char).is_whitespace() {
            k -= 1;
        }
        if k > 0 && b[k - 1] == b',' {
            s = k - 1;
        }
    }
    // Whole lines when the entry had its own.
    let ls = text[..s].rfind('\n').map_or(0, |i| i + 1);
    let le = text[e..].find('\n').map_or(text.len(), |i| e + i + 1);
    let before_blank = clean[ls..s].trim().is_empty();
    let after_blank = clean[e..le].trim().is_empty();
    if before_blank && after_blank {
        // Keep a comma that sat before the entry on the previous line.
        return format!("{}{}", &text[..ls], &text[le..]);
    }
    format!("{}{}", &text[..s], &text[e..])
}

/// Set member `field` of the entry at `span` to the string `value`, add it
/// when missing, or remove it (`None`).
pub fn set_field(text: &str, span: (usize, usize), field: &str, value: Option<&str>) -> String {
    let (clean, _) = blank_jsonc(text);
    let b = clean.as_bytes();
    let (s, e) = span;
    // Members at the object's top level: (key start, value end, comma after).
    let mut members: Vec<(usize, usize, String)> = Vec::new();
    let mut i = s + 1;
    let mut depth = 0usize;
    let mut key_start: Option<(usize, String)> = None;
    let mut value_start: Option<usize> = None;
    while i < e - 1 {
        match b[i] {
            b'"' => {
                let st = i;
                i += 1;
                while i < e && b[i] != b'"' {
                    if b[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
                if depth == 0 && key_start.is_none() {
                    key_start = Some((st, clean[st + 1..i].to_string()));
                } else if depth == 0 && value_start.is_none() {
                    value_start = Some(st);
                }
            }
            b':' if depth == 0 => {}
            b'{' | b'[' => {
                if depth == 0 && value_start.is_none() {
                    value_start = Some(i);
                }
                depth += 1;
            }
            b'}' | b']' => depth = depth.saturating_sub(1),
            b',' if depth == 0 => {
                if let Some((ks, name)) = key_start.take() {
                    let ve = clean[..i].trim_end().len();
                    members.push((ks, ve, name));
                }
                value_start = None;
            }
            c if depth == 0 && !(c as char).is_whitespace() && key_start.is_some() && value_start.is_none() => value_start = Some(i),
            _ => {}
        }
        i += 1;
    }
    if let Some((ks, name)) = key_start.take() {
        let ve = clean[..e - 1].trim_end().len();
        members.push((ks, ve, name));
    }
    let found = members.iter().position(|m| m.2 == field);
    match (found, value) {
        (Some(k), Some(v)) => {
            let (ks, ve, _) = &members[k];
            format!("{}\"{field}\": {}{}", &text[..*ks], json_str(v), &text[*ve..])
        }
        (Some(k), None) => {
            let (ks, ve, _) = members[k].clone();
            // Drop the member with the comma before it (or after, when first).
            if k > 0 {
                let prev_end = members[k - 1].1;
                format!("{}{}", &text[..prev_end], &text[ve..])
            } else if members.len() > 1 {
                let next_start = members[1].0;
                format!("{}{}", &text[..ks], &text[next_start..])
            } else {
                format!("{}{}", &text[..ks], &text[ve..])
            }
        }
        (None, Some(v)) => {
            let at = members.last().map_or(s + 1, |m| m.1);
            let sep = if members.is_empty() { " " } else { ", " };
            format!("{}{sep}\"{field}\": {}{}", &text[..at], json_str(v), &text[at..])
        }
        (None, None) => text.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = "// mine\n[\n  // a comment, with \"quotes\" and a [bracket]\n  { \"key\": \"cmd+k cmd+s\", \"command\": \"workbench.action.openGlobalKeybindings\" },\n  { \"key\": \"cmd+shift+k\", \"command\": \"-editor.action.deleteLines\", \"when\": \"editorTextFocus\" }, // trailing\n  { \"key\": \"f6\", \"command\": \"ext.cmd\", \"args\": { \"a\": [1, 2] } },\n]\n";

    #[test]
    fn parses_entries_with_places() {
        let e = parse(FILE).unwrap();
        assert_eq!(e.len(), 3);
        assert_eq!(e[0].key.as_deref(), Some("cmd+k cmd+s"));
        assert_eq!(e[0].line, 4);
        assert_eq!(e[0].column, 3);
        assert_eq!(e[1].command.as_deref(), Some("-editor.action.deleteLines"));
        assert_eq!(e[1].when.as_deref(), Some("editorTextFocus"));
        assert_eq!(e[2].args, Some(serde_json::json!({ "a": [1, 2] })));
        assert!(FILE[e[2].span.0..e[2].span.1].starts_with("{ \"key\": \"f6\""));
        assert!(parse("").unwrap().is_empty());
        assert!(parse("// nothing yet\n").unwrap().is_empty());
        assert!(parse("[]").unwrap().is_empty());
    }

    #[test]
    fn errors_have_line_and_column() {
        let e = parse("[\n  { \"key\": \"cmd+k\" \"command\": \"x\" }\n]").unwrap_err();
        assert_eq!(e.line, 2);
        assert!(e.column > 10, "{e}");
        let e = parse("{ \"key\": 1 }").unwrap_err();
        assert!(e.message.contains("list"));
    }

    #[test]
    fn append_keeps_everything_else() {
        let new = append(FILE, "{ \"key\": \"cmd+1\", \"command\": \"x\" }");
        assert!(new.starts_with(&FILE[..FILE.rfind(']').unwrap()]), "{new}");
        let e = parse(&new).unwrap();
        assert_eq!(e.len(), 4);
        assert_eq!(e[3].key.as_deref(), Some("cmd+1"));
        // No trailing comma before: one is added after the last entry.
        let t = "[\n  { \"key\": \"a\", \"command\": \"b\" }\n]\n";
        let new = append(t, "{ \"command\": \"c\" }");
        assert_eq!(new, "[\n  { \"key\": \"a\", \"command\": \"b\" },\n  { \"command\": \"c\" }\n]\n");
        // The template (comments only inside the list).
        let t = "// hi\n[\n  // { \"key\": \"x\" }\n]\n";
        let new = append(t, "{ \"command\": \"c\" }");
        assert_eq!(new, "// hi\n[\n  // { \"key\": \"x\" }\n  { \"command\": \"c\" }\n]\n");
        assert_eq!(parse(&new).unwrap().len(), 1);
        assert_eq!(append("", "{ \"command\": \"c\" }"), "[\n  { \"command\": \"c\" }\n]\n");
        assert_eq!(append("[]", "{ \"command\": \"c\" }"), "[\n  { \"command\": \"c\" }\n]");
    }

    #[test]
    fn remove_takes_the_line_and_comma() {
        let e = parse(FILE).unwrap();
        let new = remove(FILE, e[1].span);
        assert!(!new.contains("deleteLines"));
        assert!(new.contains("// a comment"));
        let again = parse(&new).unwrap();
        assert_eq!(again.len(), 2);
        assert_eq!(new.lines().count(), FILE.lines().count() - 1);
        // The last entry without a trailing comma: the comma before goes.
        let t = "[\n  { \"command\": \"a\" },\n  { \"command\": \"b\" }\n]";
        let e = parse(t).unwrap();
        let new = remove(t, e[1].span);
        assert_eq!(parse(&new).unwrap().len(), 1);
        assert!(serde_json::from_str::<Value>(&blank_jsonc(&new).0).is_ok(), "{new}");
        // Two on one line.
        let t = "[{ \"command\": \"a\" }, { \"command\": \"b\" }]";
        let e = parse(t).unwrap();
        assert_eq!(remove(t, e[0].span), "[{ \"command\": \"b\" }]");
    }

    #[test]
    fn set_field_edits_in_place() {
        let e = parse(FILE).unwrap();
        let new = set_field(FILE, e[0].span, "key", Some("cmd+k cmd+r"));
        assert_eq!(new.len(), FILE.len());
        assert!(new.contains("\"key\": \"cmd+k cmd+r\", \"command\": \"workbench.action.openGlobalKeybindings\""));
        let new = set_field(FILE, e[0].span, "when", Some("editorTextFocus && !inQuickOpen"));
        assert!(new.contains("openGlobalKeybindings\", \"when\": \"editorTextFocus && !inQuickOpen\" }"), "{new}");
        let new = set_field(FILE, e[1].span, "when", None);
        assert!(new.contains("{ \"key\": \"cmd+shift+k\", \"command\": \"-editor.action.deleteLines\" }"), "{new}");
        let new = set_field(FILE, e[2].span, "key", Some("f7"));
        assert!(new.contains("{ \"key\": \"f7\", \"command\": \"ext.cmd\", \"args\": { \"a\": [1, 2] } }"), "{new}");
        let again = parse(&set_field(FILE, e[2].span, "args", None)).unwrap();
        assert_eq!(again[2].args, None);
        assert_eq!(again[2].key.as_deref(), Some("f6"));
    }
}
