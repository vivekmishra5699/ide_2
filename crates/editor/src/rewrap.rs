//! Rewrap: reflow paragraphs to a line length, keeping each line's prefix —
//! indentation, the comment marker (`//`, `///`, `#`, `--`, ` * ` inside a
//! block comment, `>` quotes) and list markers (`- `, `* `, `1. `), whose
//! continuation lines are indented to the text. Used by vim's `gq` / `gw` /
//! `:reflow` and the Rewrap command.
//!
//! A paragraph is a run of lines with the same prefix; blank lines, code
//! fences, Markdown headings and table rows end one and are kept as they
//! are.

use crate::editor::Editor;

/// One line split into its prefix and text.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Parsed {
    /// Indentation + comment marker + the spaces after it.
    base: String,
    /// A list marker with its trailing space (`- `, `12. `), if any.
    marker: String,
    /// The text after both.
    rest: String,
    /// Kept as it is, and ends a paragraph.
    hard: bool,
}

/// Comment markers recognised for a language whose line comment is `comment`
/// (longest first).
fn comment_tokens(comment: &str) -> Vec<String> {
    let c = comment.trim();
    let mut v: Vec<String> = Vec::new();
    match c {
        "//" => v.extend(["///", "//!", "//"].map(String::from)),
        "#" => v.extend(["##", "#"].map(String::from)),
        "--" => v.extend(["---", "--"].map(String::from)),
        ";" => v.extend([";;;", ";;", ";"].map(String::from)),
        "" => {}
        // Block-comment languages (HTML, CSS): no line marker.
        c if c.starts_with("<!--") || c.starts_with("/*") => {}
        c => v.push(c.to_string()),
    }
    v
}

fn parse_line(line: &str, tokens: &[String], comment: &str) -> Parsed {
    let indent: String = line.chars().take_while(|c| *c == ' ' || *c == '\t').collect();
    let mut rest = &line[indent.len()..];
    let mut base = indent.clone();
    let c_like = matches!(comment.trim(), "//" | "/*");
    let markdown = comment.trim().starts_with("<!--");
    let mut token = None;
    for t in tokens {
        if rest.starts_with(t.as_str()) {
            token = Some(t.clone());
            break;
        }
    }
    // ` * ` continuing a `/** … */` block comment.
    if token.is_none() && c_like && (rest == "*" || rest.starts_with("* ")) && !rest.starts_with("*/") {
        token = Some("*".into());
    }
    // Markdown block quotes.
    if token.is_none() && markdown && rest.starts_with('>') {
        token = Some(">".into());
    }
    if let Some(t) = token {
        base.push_str(&t);
        rest = &rest[t.len()..];
        let sp: String = rest.chars().take_while(|c| *c == ' ').collect();
        base.push_str(&sp);
        rest = &rest[sp.len()..];
    }
    let blank = rest.trim().is_empty();
    let hard = blank
        || rest.starts_with("```")
        || rest.starts_with("~~~")
        || rest.starts_with('|')
        || (comment.trim() != "#" && rest.starts_with('#') && (rest.starts_with("# ") || rest.starts_with("##")))
        || rest.starts_with("*/")
        || rest.starts_with("/*");
    // List marker.
    let mut marker = String::new();
    if !hard {
        let b = rest.as_bytes();
        if b.len() >= 2 && matches!(b[0], b'-' | b'*' | b'+') && b[1] == b' ' && !(c_like && b[0] == b'*' && base.trim().is_empty()) {
            marker = rest[..2].to_string();
        } else {
            let digits = rest.chars().take_while(|c| c.is_ascii_digit()).count();
            if digits > 0 && digits < 4 && b.len() > digits + 1 && matches!(b[digits], b'.' | b')') && b[digits + 1] == b' ' {
                marker = rest[..digits + 2].to_string();
            }
        }
    }
    let rest = rest[marker.len()..].to_string();
    Parsed { base, marker, rest, hard }
}

/// Whether a parsed line starts a new paragraph even when its prefix
/// matches (a list item, a doc-comment tag).
fn starts_paragraph(p: &Parsed) -> bool {
    !p.marker.is_empty() || (p.rest.starts_with('@') && !p.base.trim().is_empty())
}

/// Paragraphs of `lines`: `(first, last, wrap)` line indices; `wrap` false
/// for hard lines kept as they are, and — with `only_comments` — for lines
/// that are not comments (the Rewrap command in code).
fn paragraphs(lines: &[&str], comment: &str, only_comments: bool) -> Vec<(usize, usize, bool)> {
    let tokens = comment_tokens(comment);
    let parsed: Vec<Parsed> = lines.iter().map(|l| parse_line(l, &tokens, comment)).collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < parsed.len() {
        let p = &parsed[i];
        if p.hard || (only_comments && p.base.trim().is_empty()) {
            out.push((i, i, false));
            i += 1;
            continue;
        }
        // Continuation lines carry the base plus spaces for the marker.
        let cont = format!("{}{}", p.base, " ".repeat(p.marker.chars().count()));
        let mut j = i + 1;
        while j < parsed.len() {
            let q = &parsed[j];
            if q.hard || starts_paragraph(q) {
                break;
            }
            let lead = format!("{}{}", q.base, q.marker);
            // `//` and `// ` (a marker with or without its space) match.
            let same_marker = p.marker.is_empty() && !p.base.trim().is_empty() && lead.trim_end() == cont.trim_end();
            if lead != cont && !same_marker {
                break;
            }
            j += 1;
        }
        out.push((i, j - 1, true));
        i = j;
    }
    out
}

/// Reflow the words of one paragraph.
fn wrap_paragraph(lines: &[&str], width: usize, comment: &str) -> Vec<String> {
    let tokens = comment_tokens(comment);
    let first = parse_line(lines[0], &tokens, comment);
    let first_lead = format!("{}{}", first.base, first.marker);
    let cont_lead = format!("{}{}", first.base, " ".repeat(first.marker.chars().count()));
    let mut words: Vec<String> = Vec::new();
    for (n, l) in lines.iter().enumerate() {
        let p = if n == 0 { first.clone() } else { parse_line(l, &tokens, comment) };
        let text = if n == 0 { p.rest.clone() } else { format!("{}{}", p.marker, p.rest) };
        words.extend(text.split_whitespace().map(String::from));
    }
    let mut out = Vec::new();
    let mut cur = first_lead.clone();
    let mut has_word = false;
    for w in words {
        let lead_len = if out.is_empty() { first_lead.chars().count() } else { cont_lead.chars().count() };
        let cur_len = cur.chars().count();
        if has_word && cur_len + 1 + w.chars().count() > width.max(lead_len + 1) {
            out.push(std::mem::replace(&mut cur, cont_lead.clone()));
            has_word = false;
        }
        if has_word {
            cur.push(' ');
        } else if !cur.is_empty() && !cur.ends_with(' ') && !cur.ends_with('\t') && cur.trim() != "" && cur.chars().count() == lead_len {
            // A marker written without a space (`//foo`) gets one.
            cur.push(' ');
        }
        cur.push_str(&w);
        has_word = true;
    }
    out.push(cur);
    out
}

/// Rewrap the text of whole lines (joined by `\n`, no trailing newline).
pub fn rewrap(text: &str, width: usize, comment: &str) -> String {
    rewrap_with(text, width, comment, false)
}

/// `rewrap`; with `only_comments`, lines that are not comments stay.
pub fn rewrap_with(text: &str, width: usize, comment: &str, only_comments: bool) -> String {
    let lines: Vec<&str> = text.split('\n').collect();
    let mut out: Vec<String> = Vec::new();
    for (a, b, wrap) in paragraphs(&lines, comment, only_comments) {
        // A single line that fits is left alone (its spacing too).
        if wrap && !(a == b && lines[a].chars().count() <= width) {
            out.extend(wrap_paragraph(&lines[a..=b], width, comment));
        } else {
            out.extend(lines[a..=b].iter().map(|l| l.to_string()));
        }
    }
    out.join("\n")
}

/// The paragraph around line `line` of `lines` (for Rewrap with nothing
/// selected), or `None` on a blank / hard line.
pub fn paragraph_at(lines: &[&str], line: usize, comment: &str, only_comments: bool) -> Option<(usize, usize)> {
    paragraphs(lines, comment, only_comments).into_iter().find(|&(a, b, wrap)| wrap && a <= line && line <= b).map(|(a, b, _)| (a, b))
}

fn line_text(ed: &Editor, l: usize) -> String {
    ed.buffer.line(l).map(|s| s.trim_end_matches(['\n', '\r']).to_string()).unwrap_or_default()
}

/// Rewrap lines `[sl, el]` of the editor's buffer as one undo step.
/// Returns the new last line of the range.
pub fn rewrap_lines(ed: &mut Editor, sl: usize, el: usize, width: usize, comment: &str) -> usize {
    rewrap_lines_with(ed, sl, el, width, comment, false)
}

fn rewrap_lines_with(ed: &mut Editor, sl: usize, el: usize, width: usize, comment: &str, only_comments: bool) -> usize {
    let last = ed.buffer.line_count().saturating_sub(1);
    let el = el.min(last);
    let text: Vec<String> = (sl..=el).map(|l| line_text(ed, l)).collect();
    let joined = text.join("\n");
    let out = rewrap_with(&joined, width, comment, only_comments);
    let new_lines = out.split('\n').count();
    if out != joined {
        let start = ed.buffer.line_col_to_offset(sl, 0).unwrap_or(0);
        let end = ed.buffer.line_col_to_offset(el, text.last().map(|t| t.chars().count()).unwrap_or(0)).unwrap_or_else(|| ed.buffer.len_chars());
        ed.buffer.begin_transaction();
        ed.buffer.replace(start, end, &out);
        ed.buffer.end_transaction();
        ed.undo_boundary();
    }
    sl + new_lines - 1
}

impl Editor {
    /// The Rewrap command: the selected lines, or the paragraph (comment
    /// block, list item, text) around the cursor; in code (`anywhere`
    /// false) only comments. False when there was nothing to rewrap.
    pub fn rewrap(&mut self, width: usize, comment: &str, anywhere: bool) -> bool {
        let sel = *self.buffer.selections.primary();
        let (sl, _) = self.buffer.offset_to_line_col(sel.start());
        let (el, ec) = self.buffer.offset_to_line_col(sel.end());
        let (sl, el) = if sel.is_empty() {
            // The paragraph around the cursor, looked for nearby.
            let lo = sl.saturating_sub(300);
            let hi = (sl + 300).min(self.buffer.line_count().saturating_sub(1));
            let text: Vec<String> = (lo..=hi).map(|l| line_text(self, l)).collect();
            let refs: Vec<&str> = text.iter().map(|s| s.as_str()).collect();
            match paragraph_at(&refs, sl - lo, comment, !anywhere) {
                Some((a, b)) => (lo + a, lo + b),
                None => return false,
            }
        } else {
            (sl, if ec == 0 && el > sl { el - 1 } else { el })
        };
        let version = self.buffer.version();
        let last = rewrap_lines_with(self, sl, el, width, comment, !anywhere);
        let off = self.buffer.line_col_to_offset(last, 0).unwrap_or(0);
        let len = line_text(self, last).chars().count();
        self.move_cursor_to(off + len);
        self.buffer.version() != version
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_paragraphs() {
        let t = "one two three four five six seven\neight\n\nnine ten";
        assert_eq!(rewrap(t, 20, "//"), "one two three four\nfive six seven eight\n\nnine ten");
    }

    #[test]
    fn comment_prefixes_kept() {
        let t = "    // The quick brown fox jumps over the lazy dog and keeps running far away.\n    // Short.";
        assert_eq!(
            rewrap(t, 40, "//"),
            "    // The quick brown fox jumps over\n    // the lazy dog and keeps running\n    // far away. Short."
        );
        let t = "/// doc one two three four\n/// five";
        assert_eq!(rewrap(t, 18, "//"), "/// doc one two\n/// three four\n/// five");
        let t = "# a b c d e f g h\n# i j";
        assert_eq!(rewrap(t, 9, "#"), "# a b c d\n# e f g h\n# i j");
    }

    #[test]
    fn list_markers_and_continuations() {
        let t = "- first item that is long\n- second\n  continued here\n1. numbered one two three";
        assert_eq!(
            rewrap(t, 16, "<!--"),
            "- first item\n  that is long\n- second\n  continued here\n1. numbered one\n   two three"
        );
        // Inside a comment.
        let t = "# - alpha beta gamma delta";
        assert_eq!(rewrap(t, 15, "#"), "# - alpha beta\n#   gamma delta");
    }

    #[test]
    fn block_comment_stars_and_hard_lines() {
        let t = "/**\n * Lorem ipsum dolor sit amet consectetur.\n * @param x the thing\n */";
        assert_eq!(rewrap(t, 24, "//"), "/**\n * Lorem ipsum dolor sit\n * amet consectetur.\n * @param x the thing\n */");
        let t = "# Heading\ntext one two\n```\ncode here\n```";
        assert_eq!(rewrap(t, 80, "<!--"), "# Heading\ntext one two\n```\ncode here\n```");
    }

    #[test]
    fn different_prefixes_are_different_paragraphs() {
        let t = "x = 1  # set\n# a comment\n# more";
        assert_eq!(rewrap(t, 80, "#"), "x = 1  # set\n# a comment more");
    }

    #[test]
    fn paragraph_at_cursor() {
        let lines = ["fn x() {", "    // one", "    // two", "    let a = 1;", "}"];
        assert_eq!(paragraph_at(&lines, 2, "//", true), Some((1, 2)));
        assert_eq!(paragraph_at(&["", "a"], 0, "//", false), None);
        assert_eq!(paragraph_at(&lines, 3, "//", true), None, "code is not rewrapped by the command");
        assert_eq!(paragraph_at(&lines, 3, "//", false), Some((3, 3)));
    }

    #[test]
    fn indentation_alone_is_not_a_shared_prefix() {
        let t = "  add(a) {\n    body();\n  }";
        assert_eq!(rewrap(t, 80, "//"), t);
        // Code is left alone when only comments are rewrapped.
        let t = "// a b c d e f\nlet x = 1; let y = 2; let z = 3;";
        assert_eq!(rewrap_with(t, 12, "//", true), "// a b c d e\n// f\nlet x = 1; let y = 2; let z = 3;");
    }
}
