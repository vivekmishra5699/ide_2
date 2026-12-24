//! Word completions: words from the open buffers offered in the usual
//! completion popup (same fuzzy filter, same accept keys) when no language
//! server answers for the file — plain text, Markdown prose, a language
//! without a server, a server asleep or still starting — and in comments
//! and strings, where servers stay quiet; merged below a server's items
//! when it answers with only a few (setting `word_completions`: `off`,
//! `fallback` (default), `always`: below the server's items every time).
//! "Show Word Completions" offers them on demand.
//!
//! The current buffer comes first, nearest occurrences first, then the
//! other open files; words of three or more characters, never the word
//! being typed. The scan is bounded: at most `SCAN_CHARS` around the caret
//! and the first `SCAN_CHARS` of each other buffer, and it runs once per
//! word typed (the popup's own filter narrows the list as the word grows).

use std::collections::HashMap;

use crate::lsp::CompletionItem;
use crate::{App, UserEvent};

/// Characters scanned per buffer (around the caret in the current one;
/// the other buffers' words are kept per buffer version).
const SCAN_CHARS: usize = 200_000;
/// Other open buffers looked at.
const OTHER_BUFFERS: usize = 8;
/// Words offered at most.
const MAX_WORDS: usize = 300;
/// A server answer with fewer items than this gets words below it.
pub const FEW: usize = 5;
/// The popup items' server key.
pub const WORDS: &str = "words";

/// Words of `text` (identifier characters, `min_len`+ characters) with the
/// char offset (from `base`) of each occurrence, in order.
fn words_in(text: &str, base: usize, out: &mut Vec<(String, usize)>) {
    let mut cur = String::new();
    let mut start = 0;
    for (i, c) in text.chars().enumerate() {
        if c.is_alphanumeric() || c == '_' {
            if cur.is_empty() {
                start = i;
            }
            cur.push(c);
        } else if !cur.is_empty() {
            push_word(&mut cur, base + start, out);
        }
    }
    if !cur.is_empty() {
        push_word(&mut cur, base + start, out);
    }
}

fn push_word(cur: &mut String, at: usize, out: &mut Vec<(String, usize)>) {
    // Not numbers; three characters or more.
    if cur.chars().count() >= 3 && !cur.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        out.push((std::mem::take(cur), at));
    } else {
        cur.clear();
    }
}

/// The words to offer for `prefix`: those `rank` accepts, `exclude` (the
/// word being typed) never, nearest to `caret` first in the current text
/// (`(text, offset of its first char)`), then the others' in order.
pub fn pick(current: (&str, usize), caret: usize, others: &[(&[String], String)], prefix: &str, exclude: &str, rank: impl Fn(&str, &str) -> Option<u32>) -> Vec<(String, Option<String>)> {
    let mut best: HashMap<String, (usize, usize)> = HashMap::new();
    let mut found = Vec::new();
    words_in(current.0, current.1, &mut found);
    // A word must begin as the typed one does (case aside): a scattered
    // match ("whose" for "os") is never what Enter should put in.
    let first = prefix.chars().next().map(|c| c.to_lowercase().collect::<String>());
    let starts = |w: &str| first.as_deref().is_none_or(|f| w.chars().next().is_some_and(|c| c.to_lowercase().collect::<String>() == f));
    let rank = |p: &str, w: &str| if starts(w) { rank(p, w) } else { None };
    for (w, at) in found.drain(..) {
        if w == exclude || rank(prefix, &w).is_none() {
            continue;
        }
        let d = at.abs_diff(caret);
        let e = best.entry(w).or_insert((0, usize::MAX));
        e.1 = e.1.min(d);
    }
    let mut from: HashMap<String, String> = HashMap::new();
    for (k, (words, name)) in others.iter().enumerate() {
        for (at, w) in words.iter().enumerate() {
            if *w == exclude || best.contains_key(w) || rank(prefix, w).is_none() {
                continue;
            }
            best.insert(w.clone(), (k + 1, at));
            from.insert(w.clone(), name.clone());
        }
    }
    let mut v: Vec<(String, (usize, usize))> = best.into_iter().collect();
    v.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
    v.truncate(MAX_WORDS);
    v.into_iter().map(|(w, _)| {
        let src = from.remove(&w);
        (w, src)
    }).collect()
}

/// A buffer's distinct words, in order of first appearance.
pub fn distinct_words(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    words_in(text, 0, &mut found);
    let mut seen = std::collections::HashSet::new();
    found.into_iter().map(|(w, _)| w).filter(|w| seen.insert(w.clone())).collect()
}

#[derive(Default)]
pub struct WordCompletions {
    /// Offers made, and the last one's word count (`dump`).
    offers: u64,
    last: usize,
    /// Other buffers' words: buffer id → (version, words).
    kept: HashMap<u64, (u64, std::rc::Rc<Vec<String>>)>,
}

impl App {
    /// The `word_completions` setting: `off`, `fallback` or `always`.
    fn words_mode(&self) -> &str {
        match self.user_settings.word_completions.as_str() {
            "off" => "off",
            "always" => "always",
            _ => "fallback",
        }
    }

    /// Whether a language server will answer completion for the file.
    fn completion_server_up(&self) -> bool {
        self.active_servers().iter().any(|b| b.supports("textDocument/completion"))
    }

    /// After a character was typed (`completion_after_typing`): offer words
    /// when it starts or continues a word and the setting says so.
    /// `quiet_here`: in a comment or a string, where servers say nothing.
    pub(crate) fn words_after_typing(&mut self, ch: char, quiet_here: bool) {
        if !(ch.is_alphanumeric() || ch == '_') {
            return;
        }
        let wanted = match self.words_mode() {
            "off" => false,
            "always" => true,
            _ => quiet_here || !self.completion_server_up(),
        };
        // One scan per word: the popup's filter narrows what it found.
        let have = self.completion.as_ref().is_some_and(|c| c.all.iter().any(|i| i.server == WORDS));
        if wanted && !have {
            self.offer_words(false);
        }
    }

    /// A server answered with `n` items: when that is few, words go below
    /// them (`fallback` and `always`).
    pub(crate) fn words_after_answer(&mut self, server: &str, n: usize) {
        if server == WORDS || server == "snippets" || self.words_mode() == "off" || n >= FEW {
            return;
        }
        let have = self.completion.as_ref().is_some_and(|c| c.all.iter().any(|i| i.server == WORDS));
        let (_, start, col) = self.word_start_at_cursor();
        if !have && col > start {
            self.offer_words(false);
        }
    }

    /// Words for the caret's word into the popup (as a "server" answer, so
    /// it merges with the others). `force`: even with nothing typed
    /// (Show Word Completions).
    pub(crate) fn offer_words(&mut self, force: bool) {
        let f = self.active_file();
        if f.is_view() {
            return;
        }
        let (line, start, col) = self.word_start_at_cursor();
        let buf = &f.editor.buffer;
        let line_text = buf.line(line).unwrap_or_default();
        let chars: Vec<char> = line_text.chars().collect();
        let prefix: String = chars[start.min(chars.len())..col.min(chars.len())].iter().collect();
        if prefix.is_empty() && !force {
            return;
        }
        // The whole word under the caret (it may go on past it): never offered.
        let mut end = col.min(chars.len());
        while end < chars.len() && (chars[end].is_alphanumeric() || chars[end] == '_') {
            end += 1;
        }
        let exclude: String = chars[start.min(chars.len())..end].iter().collect();
        let caret = buf.selections.primary().head;
        let rope = buf.rope();
        let lo = caret.saturating_sub(SCAN_CHARS / 2);
        let hi = (lo + SCAN_CHARS).min(rope.len_chars());
        let current = rope.slice(lo..hi).to_string();
        let mut seen = vec![f.path.clone()];
        let mut lists: Vec<(std::rc::Rc<Vec<String>>, String)> = Vec::new();
        let mut live = Vec::new();
        for o in self.files.iter().filter(|o| o.is_doc()) {
            if seen.contains(&o.path) || lists.len() >= OTHER_BUFFERS {
                continue;
            }
            seen.push(o.path.clone());
            let b = &o.editor.buffer;
            live.push(b.id.0);
            let words = match self.words.kept.get(&b.id.0) {
                Some((v, w)) if *v == b.version() => w.clone(),
                _ => {
                    let r = b.rope();
                    let w = std::rc::Rc::new(distinct_words(&r.slice(0..r.len_chars().min(SCAN_CHARS)).to_string()));
                    self.words.kept.insert(b.id.0, (b.version(), w.clone()));
                    w
                }
            };
            let name = o.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            lists.push((words, name));
        }
        self.words.kept.retain(|id, _| live.contains(id));
        let others: Vec<(&[String], String)> = lists.iter().map(|(w, n)| (w.as_slice(), n.clone())).collect();
        let words = pick((&current, lo), caret, &others, &prefix, &exclude, crate::completion_rank);
        self.words.offers += 1;
        self.words.last = words.len();
        if words.is_empty() {
            if force {
                self.toast(crate::ToastKind::Info, "No words to complete here");
            }
            return;
        }
        let items: Vec<CompletionItem> = words
            .into_iter()
            .enumerate()
            .map(|(i, (w, from))| CompletionItem {
                label: w.clone(),
                insert_text: w.clone(),
                caret: None,
                stops: Vec::new(),
                filter_text: w,
                sort_text: format!("{i:05}"),
                detail: Some(from.unwrap_or_else(|| "word".into())),
                // LSP CompletionItemKind.Text
                kind: 1,
                replace_start: None,
                additional_edits: Vec::new(),
                server: WORDS,
                raw: None,
                documentation: None,
                command: None,
            })
            .collect();
        let uri = self.active_file().uri.clone();
        let anchor_col = crate::lsp::char_to_utf16_col(&line_text, start);
        let _ = self.proxy.send_event(UserEvent::CompletionResult { file_uri: uri, server: WORDS, anchor_line: line as u32, anchor_col, items, incomplete: false });
    }

    /// In the popup's order: words go below every other item.
    pub(crate) fn words_last(ranked: &mut [(u32, &CompletionItem)]) {
        ranked.sort_by_key(|(_, it)| it.server == WORDS);
    }

    /// `STATE words: …` for `dump`.
    pub(crate) fn words_state(&self) -> String {
        let shown = self.completion.as_ref().map_or(0, |c| c.items.iter().filter(|i| i.server == WORDS).count());
        let others = self.completion.as_ref().map_or(0, |c| c.items.iter().filter(|i| i.server != WORDS).count());
        let first: Vec<&str> = self.completion.as_ref().map(|c| c.items.iter().take(8).map(|i| i.label.as_str()).collect()).unwrap_or_default();
        format!("STATE words: mode={} offers={} last={} shown={shown} others={others} first={}", self.words_mode(), self.words.offers, self.words.last, first.join(","))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rank(p: &str, c: &str) -> Option<u32> {
        crate::completion_rank(p, c)
    }

    #[test]
    fn nearest_first_three_chars_never_the_typed_word() {
        // caret at offset of "pri" on the last line
        let text = "price list\nthe price of tea\nprincipal pr x\npri";
        let caret = text.chars().count();
        let w = pick((text, 0), caret, &[], "pri", "pri", rank);
        let names: Vec<&str> = w.iter().map(|x| x.0.as_str()).collect();
        // "principal" is nearer than "price"; "pr" and "x" are too short;
        // "pri" itself is the word being typed.
        assert_eq!(names, vec!["principal", "price"]);
    }

    #[test]
    fn other_buffers_after_the_current_one_with_their_names() {
        let other = distinct_words("alphabet soup alphabet");
        assert_eq!(other, vec!["alphabet".to_string(), "soup".to_string()]);
        let w = pick(("alpha beta", 0), 0, &[(&other, "b.txt".into())], "al", "al", rank);
        assert_eq!(w[0].0, "alpha");
        assert_eq!(w[1], ("alphabet".into(), Some("b.txt".into())));
    }

    #[test]
    fn a_word_begins_as_the_typed_one() {
        let text = "whose options Oscar";
        let got: Vec<String> = pick((text, 0), 0, &[], "os", "", rank).into_iter().map(|(w, _)| w).collect();
        assert!(!got.contains(&"whose".to_string()), "{got:?}");
        assert!(got.contains(&"options".to_string()) && got.contains(&"Oscar".to_string()), "{got:?}");
    }

    #[test]
    fn fuzzy_like_the_popup_and_no_numbers() {
        // Fuzzy past the first character, which must match ("automaton"
        // is a scattered match for "mtn", not offered).
        let w = pick(("tomato 12345 automaton mountain", 0), 0, &[], "mtn", "", rank);
        let names: Vec<&str> = w.iter().map(|x| x.0.as_str()).collect();
        assert_eq!(names, vec!["mountain"]);
        let w = pick(("12345 a1b2c3", 0), 0, &[], "", "", rank);
        assert_eq!(w.len(), 1);
    }
}
