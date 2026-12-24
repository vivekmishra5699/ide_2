/// Inline completion engine.
///
/// Flow: User types → Debounce (150ms) → Build context → LLM request →
/// Stream tokens → Render as ghost text → Tab to accept.

use std::time::Duration;

pub const DEBOUNCE_DELAY: Duration = Duration::from_millis(150);

/// State of the inline completion engine.
pub enum CompletionState {
    /// Idle, no completion in progress.
    Idle,
    /// Waiting for debounce timer.
    Debouncing,
    /// Request sent, waiting for response.
    Loading,
    /// Completion text available.
    Showing { text: String, offset: usize },
}
