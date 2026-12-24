//! In-memory suggestion cache with VSCode-style "typing-as-suggested"
//! continuation. If the user is typing along with the last-shown suggestion,
//! we slice it and return without hitting the network.

use serde_json::Value;
use std::collections::VecDeque;
use std::sync::Mutex;

const CAPACITY: usize = 64;

#[derive(Clone, Debug)]
pub struct CachedSuggestion {
    pub uri: String,
    pub line: u32,
    pub character: u32,
    pub insert_text: String,
    pub range: Option<Value>,
    pub command: Option<Value>,
}

pub struct SuggestionCache {
    entries: Mutex<VecDeque<CachedSuggestion>>,
}

impl SuggestionCache {
    pub fn new() -> Self {
        Self { entries: Mutex::new(VecDeque::with_capacity(CAPACITY)) }
    }

    /// Record a suggestion that was shown to the user.
    pub fn insert(&self, s: CachedSuggestion) {
        let mut q = self.entries.lock().unwrap();
        if q.len() >= CAPACITY {
            q.pop_front();
        }
        q.push_back(s);
    }

    /// If the user has typed the first `n` characters of the last shown
    /// suggestion at the same line, return the remainder as a new suggestion —
    /// no network call required.
    ///
    /// Matches what VSCode calls "typing-as-suggested detection".
    pub fn continuation(
        &self,
        uri: &str,
        line: u32,
        character: u32,
        current_line_text_before_cursor: &str,
    ) -> Option<CachedSuggestion> {
        let q = self.entries.lock().unwrap();
        for s in q.iter().rev() {
            if s.uri != uri || s.line != line { continue; }
            if character < s.character { continue; }
            let advanced = (character - s.character) as usize;
            if advanced == 0 {
                return Some(s.clone());
            }
            if advanced > s.insert_text.len() { continue; }
            // The user should have typed exactly the first `advanced` chars of
            // the original suggestion. We approximate by checking the tail of
            // the line text against that prefix.
            let needle = &s.insert_text[..advanced];
            if current_line_text_before_cursor.ends_with(needle) {
                let remainder = s.insert_text[advanced..].to_string();
                if remainder.is_empty() { return None; }
                return Some(CachedSuggestion {
                    uri: s.uri.clone(),
                    line,
                    character,
                    insert_text: remainder,
                    range: s.range.clone(),
                    command: s.command.clone(),
                });
            }
        }
        None
    }

    pub fn clear(&self) {
        self.entries.lock().unwrap().clear();
    }
}

impl Default for SuggestionCache {
    fn default() -> Self { Self::new() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn continuation_returns_remainder_after_typed_prefix() {
        let cache = SuggestionCache::new();
        cache.insert(CachedSuggestion {
            uri: "file:///x".into(),
            line: 0, character: 4,
            insert_text: "println!(\"hi\");".into(),
            range: None, command: None,
        });
        let cont = cache.continuation("file:///x", 0, 7, "    pri").unwrap();
        assert_eq!(cont.insert_text, "ntln!(\"hi\");");
    }

    #[test]
    fn continuation_rejects_divergent_typing() {
        let cache = SuggestionCache::new();
        cache.insert(CachedSuggestion {
            uri: "file:///x".into(),
            line: 0, character: 4,
            insert_text: "println!(\"hi\");".into(),
            range: None, command: None,
        });
        assert!(cache.continuation("file:///x", 0, 7, "    xyz").is_none());
    }
}
