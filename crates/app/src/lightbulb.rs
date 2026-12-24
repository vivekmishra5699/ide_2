//! The code-action lightbulb: when the caret rests on a line for which the
//! language server offers code actions, a lightbulb in the gutter on that
//! line (in the run marks' slot when the line has no run mark, as Zed
//! shares it: `renderer/lightbulb_view.rs`) — yellow when one of them
//! fixes a problem, dimmer when they are refactorings only. Clicking it
//! (or ⌘.) opens the code-actions list there. Setting `lightbulb`.
//!
//! Asked 250 ms after the caret settles (every key press or move starts
//! the wait again, so nothing is asked while typing); an answer for an
//! older caret is dropped (the LSP client has no `$/cancelRequest`, so a
//! request already sent runs to its end, unseen). Nothing is timed while
//! nothing moves: an idle window never wakes for it. Drawing is
//! `renderer/lightbulb_view.rs`.

use std::time::{Duration, Instant};

use crate::lsp::CodeAction;
use crate::{App, UserEvent};

/// How long the caret must rest before the server is asked.
const SETTLE: Duration = Duration::from_millis(250);

#[derive(Default)]
pub struct Lightbulb {
    /// The caret it was last looked at for: `(uri, version, anchor, head)`.
    key: Option<(String, u64, usize, usize)>,
    /// When to ask, once the caret has rested.
    due: Option<Instant>,
    /// Bumped by every move: answers carry the number they were asked with.
    seq: u64,
    /// The question out: `(seq, uri, line, servers yet to answer, any fix,
    /// any other action)`.
    asking: Option<(u64, String, u32, usize, bool, bool)>,
    /// On screen: `(uri, line, fix)`.
    shown: Option<(String, u32, bool)>,
    /// Requests sent, answers taken, answers dropped as stale (`dump`).
    stats: (u64, u64, u64),
}

/// `(a fix of a problem, another action)` among a server's answer. Source
/// actions (organize imports, fix all) are for the whole file and never
/// light the bulb; disabled ones neither.
pub fn classify(actions: &[CodeAction]) -> (bool, bool) {
    let mut fix = false;
    let mut other = false;
    for a in actions.iter().filter(|a| a.disabled.is_none()) {
        let kind = a.kind.as_deref().unwrap_or("");
        if kind.starts_with("source") {
            continue;
        }
        let has_diag = a.raw.get("diagnostics").and_then(|d| d.as_array()).is_some_and(|d| !d.is_empty());
        if kind.starts_with("quickfix") || has_diag {
            fix = true;
        } else {
            other = true;
        }
    }
    (fix, other)
}

impl App {
    /// From `about_to_wait`: notice the caret moving, ask once it rests.
    /// Returns when to wake for that.
    pub(crate) fn lightbulb_tick(&mut self, now: Instant) -> Option<Instant> {
        let f = self.active_file();
        let on = self.user_settings.lightbulb && f.is_doc() && !f.untitled && self.code_actions.is_none();
        let has_server = on && self.active_server_with("textDocument/codeAction").is_some();
        if !has_server {
            let lb = &mut self.lightbulb;
            lb.key = None;
            lb.due = None;
            lb.asking = None;
            if lb.shown.take().is_some() {
                self.request_redraw();
            }
            return None;
        }
        let sel = *f.editor.buffer.selections.primary();
        let key = (f.uri.clone(), f.editor.buffer.version(), sel.anchor, sel.head);
        let line = f.editor.buffer.offset_to_line_col(sel.head).0 as u32;
        let lb = &mut self.lightbulb;
        if lb.key.as_ref() != Some(&key) {
            // Edited, or moved to another line: the old answer is wrong now.
            let edited = lb.key.as_ref().is_some_and(|k| k.0 != key.0 || k.1 != key.1);
            let off_line = lb.shown.as_ref().is_some_and(|s| s.0 != key.0 || s.1 != line);
            lb.key = Some(key);
            lb.seq += 1;
            lb.asking = None;
            lb.due = Some(now + SETTLE);
            if (edited || off_line) && lb.shown.take().is_some() {
                self.request_redraw();
            }
        }
        let lb = &mut self.lightbulb;
        match lb.due {
            Some(d) if now >= d => {
                lb.due = None;
                self.lightbulb_ask();
                None
            }
            d => d,
        }
    }

    /// Ask every server of the file for the actions at the caret (the
    /// selection, when there is one), with the line's problems as context.
    fn lightbulb_ask(&mut self) {
        let f = self.active_file();
        let buf = &f.editor.buffer;
        let sel = *buf.selections.primary();
        let lsp_pos = |off: usize| {
            let (l, c) = buf.offset_to_line_col(off);
            let text = buf.line(l).unwrap_or_default();
            (l as u32, crate::lsp::char_to_utf16_col(&text, c))
        };
        let (start, end) = (lsp_pos(sel.start()), lsp_pos(sel.end()));
        let line = buf.offset_to_line_col(sel.head).0 as u32;
        let uri = f.uri.clone();
        let seq = self.lightbulb.seq;
        let mut n = 0;
        for lsp in self.active_servers().into_iter().filter(|b| b.supports("textDocument/codeAction")) {
            let diags: Vec<serde_json::Value> = self
                .active_file()
                .diagnostics
                .iter()
                .filter(|d| d.server == lsp.key() && d.start_line <= line && line <= d.end_line)
                .map(|d| (*d.raw).clone())
                .collect();
            lsp.request_lightbulb(self.proxy.clone(), seq, uri.clone(), start, end, serde_json::Value::Array(diags));
            n += 1;
        }
        self.lightbulb.stats.0 += n as u64;
        self.lightbulb.asking = (n > 0).then(|| (seq, uri, line, n, false, false));
    }

    /// A server's answer (`UserEvent::LightbulbResult`).
    pub(crate) fn lightbulb_answer(&mut self, seq: u64, fix: bool, other: bool) {
        let lb = &mut self.lightbulb;
        let current = lb.seq;
        let Some(a) = lb.asking.as_mut().filter(|a| a.0 == seq && seq == current) else {
            lb.stats.2 += 1;
            return;
        };
        lb.stats.1 += 1;
        a.3 = a.3.saturating_sub(1);
        a.4 |= fix;
        a.5 |= other;
        // Shown as soon as one server has something; hidden only when
        // every server has said there is nothing.
        let next = (a.4 || a.5).then(|| (a.1.clone(), a.2, a.4));
        let settle = next.is_some() || a.3 == 0;
        if a.3 == 0 {
            lb.asking = None;
        }
        if settle && lb.shown != next {
            lb.shown = next;
            self.request_redraw();
        }
    }

    /// For the renderer: `(line, fix)` of the bulb in the active file.
    pub(crate) fn lightbulb_view(&self) -> Option<(u32, bool)> {
        let (uri, line, fix) = self.lightbulb.shown.as_ref()?;
        (self.user_settings.lightbulb && *uri == self.active_file().uri).then_some((*line, *fix))
    }

    /// The bulb was clicked: the code-actions list at that line (it is
    /// the caret's line).
    pub(crate) fn lightbulb_click(&mut self, line: u32) {
        if self.lightbulb_view().is_some_and(|(l, _)| l == line) {
            self.open_code_actions();
        }
    }

    /// `STATE lightbulb: …` for `dump`.
    pub(crate) fn lightbulb_state(&self) -> String {
        let lb = &self.lightbulb;
        let shown = match &lb.shown {
            Some((_, line, fix)) => format!("line={} {}", line + 1, if *fix { "fix" } else { "refactor" }),
            None => "none".into(),
        };
        format!("STATE lightbulb: {shown} asked={} answers={} stale={} waiting={}", lb.stats.0, lb.stats.1, lb.stats.2, lb.due.is_some() || lb.asking.is_some())
    }
}

/// Send the answer back to the UI thread.
pub fn send(proxy: &winit::event_loop::EventLoopProxy<UserEvent>, seq: u64, actions: &[CodeAction]) {
    let (fix, other) = classify(actions);
    let _ = proxy.send_event(UserEvent::LightbulbResult { seq, fix, other });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn act(kind: Option<&str>, diags: bool, disabled: bool) -> CodeAction {
        CodeAction {
            title: "x".into(),
            kind: kind.map(str::to_string),
            is_preferred: false,
            edits: Vec::new(),
            server: "ts",
            command: None,
            raw: if diags { serde_json::json!({ "diagnostics": [{ "message": "m" }] }) } else { serde_json::json!({}) },
            disabled: disabled.then(|| "no".to_string()),
        }
    }

    #[test]
    fn fixes_refactors_and_what_never_lights_it() {
        assert_eq!(classify(&[]), (false, false));
        assert_eq!(classify(&[act(Some("quickfix"), false, false)]), (true, false));
        assert_eq!(classify(&[act(None, true, false)]), (true, false));
        assert_eq!(classify(&[act(Some("refactor.extract.function"), false, false)]), (false, true));
        assert_eq!(classify(&[act(Some("source.organizeImports"), false, false), act(Some("source.fixAll"), true, false)]), (false, false));
        assert_eq!(classify(&[act(Some("quickfix"), false, true)]), (false, false));
        assert_eq!(classify(&[act(Some("refactor.rewrite"), false, false), act(Some("quickfix.import"), true, false)]), (true, true));
    }
}
