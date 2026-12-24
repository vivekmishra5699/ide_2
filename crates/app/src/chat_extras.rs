//! The Claude panel's working aids, around the conversation itself:
//!
//! * **Message queue** — Enter while a reply streams queues the message; the
//!   queue shows above the prompt (edit, remove, Send now) and goes out in
//!   order as turns end. Stop keeps it.
//! * **Question forms** — `AskUserQuestion` as option buttons (single / multi
//!   select, descriptions, an "Other" field), answered the way the CLI
//!   expects: the tool's input back with `answers: {question: label}` (a list
//!   of labels for a multi-select question, the typed text for "Other").
//! * **Edited-files bar** — the files Claude changed in this conversation
//!   with +/− counts, Keep / Reject / diff. Built on the Timeline, which
//!   already records every change a Claude turn makes with the file's
//!   content before it: Reject is a Timeline restore of that file to just
//!   before Claude's first change to it.
//! * **Notifications** when a turn ends or Claude waits for an answer and the
//!   window is not in front (`claude_notifications`); **keep-awake** while a
//!   turn runs; a **Retry** card for a failed turn that says what went wrong;
//!   `@diagnostics` and folder mentions; the `diagnostics` tool; the unsent
//!   draft kept across restarts.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::commands::KeyInput;
use crate::field::{FieldEvent, FieldState};
use crate::{ai, App, ToastKind};

/// Click targets of the panel's extras (`OverlayHit::ChatX`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChatHit {
    /// Queued message `i`: edit it in the prompt, drop it, send it now.
    QueueEdit(usize),
    QueueRemove(usize),
    QueueSendNow(usize),
    /// Question form at transcript entry `.0`: option `.2` of question `.1`.
    FormPick(usize, usize, usize),
    /// … its "Other" answer of question `.1`.
    FormOther(usize, usize),
    FormSubmit(usize),
    FormSkip(usize),
    /// Edited-files bar: fold / unfold, a file's diff, Keep, Reject, all.
    EditsToggle,
    EditsOpen(usize),
    EditsKeep(usize),
    EditsReject(usize),
    EditsKeepAll,
    EditsRejectAll,
    /// The failed turn's card: send the prompt again; `/compact`.
    Retry,
    Compact,
}

/// A message waiting to be sent.
#[derive(Clone, Debug, Default)]
pub struct Queued {
    pub text: String,
    pub images: Vec<ai::ImageAttachment>,
    pub elements: Vec<crate::inspect::ElementChip>,
}

// ---------------------------------------------------------------- questions

#[derive(Clone, Debug)]
pub struct Question {
    pub question: String,
    pub header: String,
    /// `(label, description)`.
    pub options: Vec<(String, String)>,
    pub multi: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FormState {
    Pending,
    Answered,
    Skipped,
    /// The turn ended (or was stopped) before an answer.
    Cancelled,
}

/// An `AskUserQuestion` call shown as a form in the transcript.
#[derive(Clone, Debug)]
pub struct QuestionForm {
    pub request_id: String,
    /// The tool's input, sent back with the answers added.
    pub input: Value,
    pub questions: Vec<Question>,
    /// Per question, the options picked (indices).
    pub picked: Vec<Vec<usize>>,
    /// Per question, the "Other" text and whether "Other" is chosen.
    pub other: Vec<String>,
    pub other_on: Vec<bool>,
    /// The question whose "Other" field has the keyboard.
    pub focus: Option<usize>,
    pub field: FieldState,
    pub state: FormState,
}

impl QuestionForm {
    /// The form for an `AskUserQuestion` input; `None` if it has no usable
    /// question (then it stays an ordinary approval card).
    pub fn parse(request_id: &str, input: &Value) -> Option<QuestionForm> {
        let questions: Vec<Question> = input["questions"]
            .as_array()?
            .iter()
            .filter_map(|q| {
                let question = q["question"].as_str()?.to_string();
                let options = q["options"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|o| Some((o["label"].as_str()?.to_string(), o["description"].as_str().unwrap_or("").to_string())))
                    .collect();
                Some(Question { question, header: q["header"].as_str().unwrap_or("").to_string(), options, multi: q["multiSelect"].as_bool().unwrap_or(false) })
            })
            .collect();
        if questions.is_empty() {
            return None;
        }
        let n = questions.len();
        Some(QuestionForm {
            request_id: request_id.to_string(),
            input: input.clone(),
            questions,
            picked: vec![Vec::new(); n],
            other: vec![String::new(); n],
            other_on: vec![false; n],
            focus: None,
            field: FieldState::default(),
            state: FormState::Pending,
        })
    }

    /// Click on option `o` of question `q`: a single-select question takes
    /// it (and drops "Other"); a multi-select one toggles it.
    pub fn pick(&mut self, q: usize, o: usize) {
        let Some(question) = self.questions.get(q) else { return };
        if o >= question.options.len() {
            return;
        }
        if question.multi {
            match self.picked[q].iter().position(|&x| x == o) {
                Some(i) => {
                    self.picked[q].remove(i);
                }
                None => {
                    self.picked[q].push(o);
                    self.picked[q].sort_unstable();
                }
            }
        } else {
            self.picked[q] = vec![o];
            self.other_on[q] = false;
            if self.focus == Some(q) {
                self.focus = None;
            }
        }
    }

    /// Click on "Other" of question `q`: choose it and give its field the
    /// keyboard (a multi-select question keeps its other picks).
    pub fn choose_other(&mut self, q: usize) {
        if q >= self.questions.len() {
            return;
        }
        if !self.questions[q].multi {
            self.picked[q].clear();
        }
        self.other_on[q] = true;
        self.focus = Some(q);
        self.field = FieldState::at_end(&self.other[q]);
    }

    pub fn answered(&self, q: usize) -> bool {
        !self.picked[q].is_empty() || (self.other_on[q] && !self.other[q].trim().is_empty())
    }

    pub fn complete(&self) -> bool {
        (0..self.questions.len()).all(|q| self.answered(q))
    }

    /// The answer of question `q` as the CLI takes it: the option's label (or
    /// the typed text) for a single-select question, a list for a
    /// multi-select one.
    pub fn answer_value(&self, q: usize) -> Value {
        let question = &self.questions[q];
        let mut labels: Vec<String> = self.picked[q].iter().filter_map(|&o| question.options.get(o)).map(|(l, _)| l.clone()).collect();
        let typed = self.other[q].trim();
        if self.other_on[q] && !typed.is_empty() {
            labels.push(typed.to_string());
        }
        if question.multi {
            json!(labels)
        } else {
            json!(labels.into_iter().next().unwrap_or_default())
        }
    }

    /// `{question text: answer}` for every answered question.
    pub fn answers(&self) -> Value {
        let mut map = serde_json::Map::new();
        for q in 0..self.questions.len() {
            if self.answered(q) {
                map.insert(self.questions[q].question.clone(), self.answer_value(q));
            }
        }
        Value::Object(map)
    }

    /// The input to send back: the tool's own, plus `answers`.
    pub fn updated_input(&self) -> Value {
        let mut v = self.input.clone();
        if let Some(o) = v.as_object_mut() {
            o.insert("answers".into(), self.answers());
        }
        v
    }

    /// What the user answered, for the transcript: `(question, answer)`.
    pub fn summary(&self) -> Vec<(String, String)> {
        (0..self.questions.len())
            .map(|q| {
                let a = match self.answer_value(q) {
                    Value::Array(items) => items.iter().filter_map(|i| i.as_str()).collect::<Vec<_>>().join(", "),
                    Value::String(s) => s,
                    _ => String::new(),
                };
                (self.questions[q].question.clone(), if a.is_empty() { "(no answer)".into() } else { a })
            })
            .collect()
    }
}

// ---------------------------------------------------------------- failures

/// Why a turn failed, for the Retry card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailKind {
    RateLimit,
    ContextFull,
    Connection,
    /// The CLI exited (or never started) before the turn ended.
    Exited,
    Other,
}

#[derive(Clone, Debug)]
pub struct Failure {
    /// Transcript entry of the "✗ …" line the card replaces.
    pub msg: usize,
    pub kind: FailKind,
    pub detail: String,
}

/// `code` appears in `s` as a number of its own (not inside a longer one).
fn has_code(s: &str, code: &str) -> bool {
    let b = s.as_bytes();
    s.match_indices(code).any(|(i, _)| {
        let before = i.checked_sub(1).map(|j| b[j].is_ascii_digit()).unwrap_or(false);
        let after = b.get(i + code.len()).is_some_and(|c| c.is_ascii_digit());
        !before && !after
    })
}

/// Sort a failed turn's error text into the cases the card explains.
pub fn classify(error: &str) -> FailKind {
    let l = error.to_lowercase();
    let any = |words: &[&str]| words.iter().any(|w| l.contains(w));
    if any(&["prompt is too long", "context window", "context length", "too many tokens", "exceed context", "exceeds the context", "maximum context", "input length and", "context_length", "conversation is too long"]) {
        FailKind::ContextFull
    } else if any(&["rate limit", "rate_limit", "usage limit", "limit reached", "hit your limit", "too many requests", "overloaded", "quota"]) || has_code(&l, "429") || has_code(&l, "529") {
        FailKind::RateLimit
    } else if any(&["connection", "econnreset", "econnrefused", "enotfound", "etimedout", "fetch failed", "network", "socket hang up", "timed out", "timeout", "unable to connect", "getaddrinfo", "offline", "eai_again"]) {
        FailKind::Connection
    } else {
        FailKind::Other
    }
}

/// Heading and advice for a failure.
pub fn fail_text(kind: FailKind) -> (&'static str, &'static str) {
    match kind {
        FailKind::RateLimit => ("Usage limit reached", "Your plan's limit is used up for now, or the service is busy. Retry once it resets."),
        FailKind::ContextFull => ("The conversation is too long for the model", "Compact summarises the conversation to free the context window; or start a new conversation."),
        FailKind::Connection => ("Connection lost", "Claude Code could not reach the service. Check the network, then retry."),
        FailKind::Exited => ("Claude Code stopped unexpectedly", "The CLI exited before the reply finished. Retry starts it again."),
        FailKind::Other => ("The turn failed", "Retry sends the same message again."),
    }
}

/// "resets at 14:00" for the CLI's `…|<unix seconds>` limit message.
fn reset_note(error: &str) -> Option<String> {
    let secs: i64 = error.rsplit('|').next()?.trim().parse().ok()?;
    if secs < 1_000_000_000 {
        return None;
    }
    Some(format!("Resets at {}", crate::timeline::fmt_clock(secs * 1000, false)))
}

// ---------------------------------------------------------------- edited files

#[derive(Clone, Debug)]
pub struct EditedFile {
    pub path: PathBuf,
    /// Workspace-relative, `/`-separated (as the Timeline stores it).
    pub rel: String,
    /// Just before Claude's first change to it in this conversation (or
    /// since it was last kept): what Reject puts back.
    pub base_ts: i64,
    pub added: u32,
    pub removed: u32,
    /// Claude created it (Reject deletes it).
    pub created: bool,
    /// No copy from before was recorded: it can't be rejected.
    pub unknown: bool,
    /// Moved or renamed in the explorer since (Reject would put a second
    /// copy back at the old path).
    pub moved_to: Option<PathBuf>,
    /// Claude's hunks in it, `(reviewed, all)`, once the editor's per-hunk
    /// review has them (`agent_review.rs`).
    pub review: Option<(u32, u32)>,
}

#[derive(Default)]
pub struct EditedFiles {
    /// Timeline events of this conversation's Claude turns.
    pub turns: Vec<u64>,
    /// Changes already looked at: `(event, change seq)`.
    seen: HashSet<(u64, u64)>,
    pub files: Vec<EditedFile>,
    pub collapsed: bool,
    seq: u64,
}

impl EditedFiles {
    /// The recount last asked for (its answer is routed by it).
    pub fn seq(&self) -> u64 {
        self.seq
    }

    /// For the editor's per-hunk review (`agent_review.rs`): each listed
    /// file Claude changed (not created by it, with a copy from before),
    /// its workspace-relative path, the moment just before Claude's first
    /// change to it, and the Timeline events of this conversation's turns.
    pub(crate) fn agent_file_baselines(&self) -> Vec<(PathBuf, String, i64, Vec<u64>)> {
        self.files.iter().filter(|f| !f.unknown && f.moved_to.is_none()).map(|f| (f.path.clone(), f.rel.clone(), f.base_ts, self.turns.clone())).collect()
    }
}


/// Recounts of every conversation share one sequence, so an answer finds
/// the conversation that asked (`threads.rs`).
static EDITS_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

// ---------------------------------------------------------------- state

#[derive(Default)]
pub struct ChatExtras {
    pub queue: Vec<Queued>,
    /// The queued message being edited in the prompt, and what the prompt
    /// held before.
    pub editing: Option<usize>,
    stash: Option<(String, FieldState)>,
    /// Stop was pressed to send the queue's first message now: send it once
    /// the interrupted turn reports its end.
    pub send_after_stop: bool,
    pub forms: HashMap<usize, QuestionForm>,
    pub edits: EditedFiles,
    pub failure: Option<Failure>,
    /// The last message sent, for Retry.
    pub last_sent: Option<Queued>,
    /// A CLI turn is under way / has reported its end (`result`).
    pub turn_running: bool,
    pub turn_result_seen: bool,
    pub awake: Option<crate::notify::Awake>,
    /// What a background test run would have posted as notifications.
    pub notified: Vec<String>,
    /// The queue came back after a restart: nothing goes out on its own
    /// until the user sends one of them (Send now).
    pub held: bool,
    /// Folders of the project for `@` mentions: `(file count it was built
    /// from, folders)`.
    dirs: RefCell<Option<(usize, std::rc::Rc<Vec<String>>)>>,
}

impl ChatExtras {
    /// A question form or permission card waits for the user.
    pub fn form_pending(&self) -> bool {
        self.forms.values().any(|f| f.state == FormState::Pending)
    }

    /// The prompt put aside while a queued message is edited in it.
    pub fn stash_text(&self) -> String {
        self.stash.as_ref().map(|s| s.0.clone()).unwrap_or_default()
    }
}

// ---------------------------------------------------------------- draft file

fn drafts_path() -> PathBuf {
    crate::settings::config_dir().join("chat-drafts.json")
}

fn load_drafts() -> HashMap<String, String> {
    std::fs::read_to_string(drafts_path()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

/// Severity rank of a filter word (LSP numbering: 1 error … 4 hint).
fn severity_rank(word: Option<&str>) -> u32 {
    match word.map(|w| w.to_ascii_lowercase()) {
        Some(w) if w.starts_with("err") => 1,
        Some(w) if w.starts_with("warn") => 2,
        Some(w) if w.starts_with("info") => 3,
        _ => 4,
    }
}

fn severity_word(s: u32) -> &'static str {
    match s {
        1 => "error",
        2 => "warning",
        3 => "info",
        _ => "hint",
    }
}

fn first_line(s: &str, max: usize) -> String {
    let l = s.lines().map(str::trim).find(|l| !l.is_empty() && !l.starts_with("```")).unwrap_or("").trim_start_matches(['#', '*', '-', ' ']).replace("**", "").replace('`', "");
    if l.chars().count() > max {
        format!("{}…", l.chars().take(max - 1).collect::<String>())
    } else {
        l
    }
}

// ---------------------------------------------------------------- App glue

impl App {
    // ---- queue ----

    /// `chat_send` while a reply streams (or a stopped one winds down):
    /// queue the prompt instead. Also saves an edited queued message. True
    /// when the prompt was taken.
    pub(crate) fn chat_queue_if_busy(&mut self) -> bool {
        if let Some(i) = self.chat.extra.editing {
            self.chat_queue_save_edit(i);
            return true;
        }
        if !(self.chat.streaming || self.chat.stopping) {
            return false;
        }
        let text = self.chat.input.trim().to_string();
        if text.is_empty() && self.chat.images.is_empty() && self.chat.elements.is_empty() {
            return true;
        }
        let item = Queued { text, images: std::mem::take(&mut self.chat.images), elements: std::mem::take(&mut self.chat.elements) };
        if !self.chat.streaming {
            // Stop was pressed and the turn is ending: this one was meant
            // to go now.
            self.chat.extra.queue.insert(0, item);
            self.chat.extra.send_after_stop = true;
        } else {
            self.chat.extra.queue.push(item);
        }
        if !self.chat.input.trim().is_empty() && self.chat.prompt_history.last().map(String::as_str) != Some(self.chat.input.trim()) {
            self.chat.prompt_history.push(self.chat.input.trim().to_string());
        }
        self.chat.input.clear();
        self.chat.input_field = FieldState::default();
        self.chat.menu = None;
        self.chat.history_pos = None;
        self.request_redraw();
        true
    }

    fn chat_queue_save_edit(&mut self, i: usize) {
        let text = self.chat.input.trim().to_string();
        self.chat.extra.editing = None;
        if i < self.chat.extra.queue.len() {
            if text.is_empty() && self.chat.extra.queue[i].images.is_empty() {
                self.chat.extra.queue.remove(i);
            } else {
                self.chat.extra.queue[i].text = text;
            }
        }
        self.chat_queue_unstash();
        // The turn may have ended while it was being edited.
        self.chat_queue_flush();
    }

    fn chat_queue_unstash(&mut self) {
        let (text, field) = self.chat.extra.stash.take().unwrap_or_default();
        self.chat.input = text;
        self.chat.input_field = field;
        self.request_redraw();
    }

    /// Send the next queued message, if nothing is running.
    fn chat_queue_flush(&mut self) {
        if self.chat.streaming || self.chat.stopping || self.chat.extra.held {
            return;
        }
        let editing = self.chat.extra.editing;
        let Some(i) = (0..self.chat.extra.queue.len()).find(|&i| Some(i) != editing) else { return };
        let item = self.chat.extra.queue.remove(i);
        if let Some(e) = self.chat.extra.editing.as_mut().filter(|e| **e > i) {
            *e -= 1;
        }
        self.chat_send_item(item);
    }

    /// Send `item` as if typed, leaving whatever is in the prompt alone.
    pub(crate) fn chat_send_item(&mut self, item: Queued) {
        let draft = std::mem::replace(&mut self.chat.input, item.text);
        let field = std::mem::replace(&mut self.chat.input_field, FieldState::default());
        let images = std::mem::replace(&mut self.chat.images, item.images);
        let elements = std::mem::replace(&mut self.chat.elements, item.elements);
        let editing = self.chat.extra.editing.take();
        self.chat_send();
        self.chat.extra.editing = editing;
        self.chat.input = draft;
        self.chat.input_field = field;
        self.chat.images = images;
        self.chat.elements = elements;
    }

    /// The message just went to Claude Code (a CLI turn starts).
    pub(crate) fn chat_extras_sent(&mut self, text: &str, images: &[ai::ImageAttachment], elements: &[crate::inspect::ElementChip]) {
        self.chat.extra.last_sent = Some(Queued { text: text.to_string(), images: images.to_vec(), elements: elements.to_vec() });
        self.chat.extra.failure = None;
        self.chat.extra.turn_running = true;
        self.chat.extra.turn_result_seen = false;
        self.chat_edits_turn_started();
        self.chat_awake_sync();
        // The first message names the conversation (`threads.rs`).
        self.threads_note_sent(text);
    }

    /// A turn ended (`ChatAssistantDone`). `was_stopping`: it was stopped.
    pub(crate) fn chat_turn_ended(&mut self, was_stopping: bool) {
        let running = std::mem::take(&mut self.chat.extra.turn_running);
        if running && !was_stopping && !self.chat.extra.turn_result_seen {
            // No `result`: the CLI died or never started.
            let detail = match self.chat.messages.last() {
                Some(m) if m.role == ai::ChatRole::Assistant && (m.content.contains("Claude Code CLI") || m.content.contains("CLI is not running")) => {
                    // What the CLI printed as it died, else the message.
                    let tail = m.content.split("**Claude Code CLI:**").nth(1).unwrap_or(&m.content);
                    first_line(tail, 300)
                }
                _ => String::new(),
            };
            self.chat.messages.push(ai::ChatMessage { role: ai::ChatRole::System, content: format!("✗ {}", fail_text(FailKind::Exited).0) });
            self.chat.extra.failure = Some(Failure { msg: self.chat.messages.len() - 1, kind: FailKind::Exited, detail });
        }
        for f in self.chat.extra.forms.values_mut().filter(|f| f.state == FormState::Pending) {
            f.state = FormState::Cancelled;
        }
        self.chat_awake_sync();
        let go = if was_stopping { std::mem::take(&mut self.chat.extra.send_after_stop) } else { true };
        if go {
            self.chat_queue_flush();
        }
        if running {
            // Final counts once the turn's writes are in.
            self.chat_edits_recount();
        }
    }

    /// `ClaudeTurnDone`: the turn reported its end, with an error or not.
    pub(crate) fn chat_turn_result(&mut self, error: Option<String>, command_turn: bool) {
        self.chat.extra.turn_result_seen = true;
        if self.chat.stopping {
            return;
        }
        match error {
            Some(e) => {
                let msg = self.chat.messages.len().saturating_sub(1);
                if self.chat.messages.get(msg).is_some_and(|m| m.role == ai::ChatRole::System) {
                    let f = Failure { msg, kind: classify(&e), detail: e.clone() };
                    // What stays in the transcript once a newer turn
                    // replaces the card: the kind of failure, readably.
                    self.chat.messages[msg].content = format!("✗ {} — {}", fail_text(f.kind).0, first_line(&failure_detail(&f), 200));
                    self.chat.extra.failure = Some(f);
                }
                let f = Failure { msg: 0, kind: classify(&e), detail: e.clone() };
                self.chat_notify("failed", format!("{} — {}", fail_text(f.kind).0, first_line(&failure_detail(&f), 120)));
            }
            None if !command_turn => {
                let body = self.chat.messages.iter().rev().find(|m| m.role == ai::ChatRole::Assistant).map(|m| first_line(&m.content, 160)).filter(|s| !s.is_empty()).unwrap_or_else(|| "Claude finished.".into());
                self.chat_notify("done", body);
            }
            None => {}
        }
    }

    // ---- questions ----

    /// A `can_use_tool` request: an `AskUserQuestion` becomes a form in the
    /// transcript (true); anything else is left to the approval card.
    pub(crate) fn chat_question_asked(&mut self, request_id: &str, tool: &str, tool_use_id: &str, input: &Value) -> bool {
        if tool != "AskUserQuestion" {
            return false;
        }
        let Some(form) = QuestionForm::parse(request_id, input) else { return false };
        self.chat.thinking = false;
        // It takes the place of the call's own card.
        let existing = self.chat.tools.iter().find(|(_, c)| !tool_use_id.is_empty() && c.id == tool_use_id).map(|(i, _)| *i);
        let slot = existing.unwrap_or_else(|| {
            self.chat.messages.push(ai::ChatMessage { role: ai::ChatRole::Tool, content: tool.to_string() });
            self.chat.messages.len() - 1
        });
        let first = form.questions[0].question.clone();
        self.chat.extra.forms.insert(slot, form);
        self.chat.scroll_lines = 0;
        self.chat.visible = true;
        self.chat_awake_sync();
        self.chat_notify("question", format!("Claude asks: {first}"));
        self.request_redraw();
        true
    }

    /// The CLI withdrew a request (the turn was interrupted).
    pub(crate) fn chat_forms_cancel(&mut self, request_id: &str) {
        for f in self.chat.extra.forms.values_mut().filter(|f| f.request_id == request_id && f.state == FormState::Pending) {
            f.state = FormState::Cancelled;
            f.focus = None;
        }
    }

    /// The prompt was clicked: no "Other" field keeps the keyboard (nor
    /// the conversations' rename or find fields).
    pub(crate) fn chat_forms_blur(&mut self) {
        for f in self.chat.extra.forms.values_mut() {
            f.focus = None;
        }
        self.threads_blur();
    }

    fn chat_form_submit(&mut self, slot: usize, skip: bool) {
        let Some(form) = self.chat.extra.forms.get_mut(&slot).filter(|f| f.state == FormState::Pending) else { return };
        if skip {
            form.state = FormState::Skipped;
            form.focus = None;
            let rid = form.request_id.clone();
            self.claude.respond_permission(&rid, false, &Value::Null, None);
        } else {
            if !form.complete() {
                self.toast(ToastKind::Info, "Answer every question first (or Skip)");
                return;
            }
            form.state = FormState::Answered;
            form.focus = None;
            let (rid, updated) = (form.request_id.clone(), form.updated_input());
            tracing::debug!("AskUserQuestion answered: {}", updated["answers"]);
            self.claude.respond_permission(&rid, true, &updated, None);
        }
        self.chat_awake_sync();
        self.request_redraw();
    }

    // ---- permission cards from the keyboard ----

    /// The latest approval card still waiting.
    pub(crate) fn chat_pending_ask(&self) -> Option<usize> {
        self.chat.asks.iter().filter(|(_, a)| a.state == ai::AskState::Pending).map(|(i, _)| *i).max()
    }

    /// Answer the approval card at `slot`: 0 deny, 1 allow, 2 always allow
    /// (as its buttons do).
    pub(crate) fn chat_answer_ask(&mut self, slot: usize, decision: u8) {
        let rid = self.chat.asks.get(&slot).filter(|a| a.state == ai::AskState::Pending).map(|a| a.request_id.clone());
        let Some(rid) = rid else { return };
        self.close_review_tabs(&rid);
        if let Some(a) = self.chat.asks.get_mut(&slot) {
            let always = if decision == 2 { a.suggestion.as_ref() } else { None };
            self.claude.respond_permission(&a.request_id, decision > 0, &a.input, always);
            a.state = match decision {
                0 => ai::AskState::Denied,
                2 if always.is_some() => ai::AskState::AlwaysAllowed,
                _ => ai::AskState::Allowed,
            };
            if let Some(m) = always.and_then(|s| s["mode"].as_str()) {
                self.chat.claude_mode = m.to_string();
            }
        }
        self.chat_awake_sync();
        self.request_redraw();
    }

    /// Keys for the extras while the prompt has focus: an "Other" field,
    /// Esc out of editing a queued message.
    pub(crate) fn chat_extras_key(&mut self, ev: &KeyInput) -> bool {
        // (The approval keys are context bindings: `keymap.rs`.)
        // A question's "Other" field.
        let focused = self.chat.extra.forms.iter().find(|(_, f)| f.state == FormState::Pending && f.focus.is_some()).map(|(s, f)| (*s, f.focus.unwrap_or(0)));
        if let Some((slot, q)) = focused {
            let mods = self.modifiers;
            let r = {
                let Some(form) = self.chat.extra.forms.get_mut(&slot) else { return false };
                let mut text = std::mem::take(&mut form.other[q]);
                let r = form.field.key(&mut text, ev, mods, false);
                form.other[q] = text;
                match r {
                    FieldEvent::Cancel => form.focus = None,
                    FieldEvent::Edited => form.other_on[q] = true,
                    _ => {}
                }
                r
            };
            match r {
                FieldEvent::Submit => self.chat_form_submit(slot, false),
                FieldEvent::Ignored => return false,
                _ => {}
            }
            self.request_redraw();
            return true;
        }
        if self.chat.extra.editing.is_some() && matches!(ev.logical_key, winit::keyboard::Key::Named(winit::keyboard::NamedKey::Escape)) {
            self.chat.extra.editing = None;
            self.chat_queue_unstash();
            self.chat_queue_flush();
            return true;
        }
        false
    }

    // ---- clicks ----

    pub(crate) fn chat_extras_click(&mut self, hit: ChatHit) {
        if !matches!(hit, ChatHit::FormOther(..)) {
            self.chat_forms_blur();
        }
        match hit {
            ChatHit::QueueEdit(i) => {
                if i >= self.chat.extra.queue.len() {
                    return;
                }
                if self.chat.extra.editing == Some(i) {
                    // Again: put it back unchanged.
                    self.chat.extra.editing = None;
                    self.chat_queue_unstash();
                    return;
                }
                if let Some(j) = self.chat.extra.editing.take() {
                    if j < self.chat.extra.queue.len() {
                        self.chat.extra.queue[j].text = self.chat.input.trim().to_string();
                    }
                } else {
                    self.chat.extra.stash = Some((std::mem::take(&mut self.chat.input), self.chat.input_field));
                }
                self.chat.input = self.chat.extra.queue[i].text.clone();
                self.chat.input_field = FieldState::at_end(&self.chat.input);
                self.chat.extra.editing = Some(i);
                self.chat.focused = true;
            }
            ChatHit::QueueRemove(i) => {
                if i >= self.chat.extra.queue.len() {
                    return;
                }
                self.chat.extra.queue.remove(i);
                match self.chat.extra.editing {
                    Some(e) if e == i => {
                        self.chat.extra.editing = None;
                        self.chat_queue_unstash();
                    }
                    Some(e) if e > i => self.chat.extra.editing = Some(e - 1),
                    _ => {}
                }
            }
            ChatHit::QueueSendNow(i) => {
                if i >= self.chat.extra.queue.len() || self.chat.extra.editing == Some(i) {
                    return;
                }
                // A restored queue goes from here on, in order.
                self.chat.extra.held = false;
                let item = self.chat.extra.queue.remove(i);
                if let Some(e) = self.chat.extra.editing.as_mut().filter(|e| **e > i) {
                    *e -= 1;
                }
                if self.chat.streaming || self.chat.stopping {
                    // Interrupt the turn; it goes as soon as the turn ends.
                    self.chat.extra.queue.insert(0, item);
                    if let Some(e) = self.chat.extra.editing.as_mut() {
                        *e += 1;
                    }
                    self.chat.extra.send_after_stop = true;
                    self.chat_stop();
                } else {
                    self.chat_send_item(item);
                }
            }
            ChatHit::FormPick(slot, q, o) => {
                if let Some(f) = self.chat.extra.forms.get_mut(&slot).filter(|f| f.state == FormState::Pending) {
                    f.pick(q, o);
                }
            }
            ChatHit::FormOther(slot, q) => {
                self.chat_forms_blur();
                if let Some(f) = self.chat.extra.forms.get_mut(&slot).filter(|f| f.state == FormState::Pending && q < f.questions.len()) {
                    if f.questions[q].multi && f.other_on[q] && f.focus.is_none() && f.other[q].is_empty() {
                        f.other_on[q] = false;
                    } else {
                        f.choose_other(q);
                    }
                    self.chat.focused = true;
                }
            }
            ChatHit::FormSubmit(slot) => self.chat_form_submit(slot, false),
            ChatHit::FormSkip(slot) => self.chat_form_submit(slot, true),
            ChatHit::EditsToggle => self.chat.extra.edits.collapsed = !self.chat.extra.edits.collapsed,
            ChatHit::EditsOpen(i) => {
                if let Some(f) = self.chat.extra.edits.files.get(i).cloned() {
                    if f.unknown {
                        self.toast(ToastKind::Info, format!("No copy of {} from before Claude's change was recorded, so it can't be compared.", f.rel));
                    } else {
                        self.timeline_file_diff(f.path, f.base_ts);
                    }
                }
            }
            ChatHit::EditsKeep(i) => {
                if i < self.chat.extra.edits.files.len() {
                    self.chat.extra.edits.files.remove(i);
                }
            }
            ChatHit::EditsKeepAll => self.chat.extra.edits.files.clear(),
            ChatHit::EditsReject(i) => {
                if let Some(f) = self.chat.extra.edits.files.get(i).cloned() {
                    self.chat_edits_reject(&[f]);
                }
            }
            ChatHit::EditsRejectAll => {
                let all = self.chat.extra.edits.files.clone();
                self.chat_edits_reject(&all);
            }
            ChatHit::Retry => {
                if let Some(item) = self.chat.extra.last_sent.clone() {
                    self.chat.extra.failure = None;
                    self.chat_send_item(item);
                }
            }
            ChatHit::Compact => {
                self.chat.extra.failure = None;
                self.chat_send_item(Queued { text: "/compact".into(), ..Default::default() });
            }
        }
        self.request_redraw();
    }

    // ---- edited files ----

    fn chat_edits_turn_started(&mut self) {
        if let Some(id) = self.timeline_claude_turn_id() {
            if !self.chat.extra.edits.turns.contains(&id) {
                self.chat.extra.edits.turns.push(id);
            }
        }
    }

    /// The Timeline reported events: pick up changes Claude's turns made.
    pub(crate) fn chat_edits_sync(&mut self) {
        if self.chat.extra.edits.turns.is_empty() {
            return;
        }
        let mut new_files = false;
        let root = self.workspace_root.clone();
        let edits = &mut self.chat.extra.edits;
        for &id in &edits.turns {
            let Some(i) = self.tl.index_of(id) else { continue };
            for c in &self.tl.events[i].changes {
                if !edits.seen.insert((id, c.seq)) {
                    continue;
                }
                new_files = true;
                if !edits.files.iter().any(|f| f.rel == c.path) {
                    edits.files.push(EditedFile {
                        path: root.join(&c.path),
                        rel: c.path.clone(),
                        base_ts: c.ts - 1,
                        added: c.added,
                        removed: c.removed,
                        created: c.before == crate::timeline::FileState::Absent,
                        unknown: c.before == crate::timeline::FileState::Unknown,
                        moved_to: None,
                        review: None,
                    });
                }
            }
        }
        // A listed file saved since (by the user, a formatter, a tool):
        // its counts change too, and Reject would take that back as well.
        if !new_files && !edits.files.is_empty() {
            let since = edits.files.iter().map(|f| f.base_ts).min().unwrap_or(i64::MAX);
            for e in &self.tl.events {
                for c in &e.changes {
                    if c.ts > since && edits.files.iter().any(|f| f.rel == c.path) && edits.seen.insert((e.ev.id, c.seq)) {
                        new_files = true;
                    }
                }
            }
        }
        if new_files {
            self.chat_edits_recount();
        }
    }

    /// Ask the Timeline how each listed file differs from its base now.
    fn chat_edits_recount(&mut self) {
        if self.chat.extra.edits.files.is_empty() {
            return;
        }
        self.chat.extra.edits.seq = EDITS_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let items = self.chat.extra.edits.files.iter().map(|f| (f.path.clone(), f.base_ts)).collect();
        let seq = self.chat.extra.edits.seq;
        self.timeline_compare(items, seq);
    }

    /// The Timeline's answer to `chat_edits_recount`.
    pub(crate) fn chat_edits_compared(&mut self, seq: u64, rows: Vec<(PathBuf, Option<crate::timeline::Row>)>) {
        if seq != self.chat.extra.edits.seq {
            // A parked conversation's recount (`threads.rs`).
            if let Some(conv) = self.threads_edits_owner(seq) {
                self.threads_as(conv, |app| app.chat_edits_compared(seq, rows));
            }
            return;
        }
        for (path, row) in rows {
            let files = &mut self.chat.extra.edits.files;
            let Some(i) = files.iter().position(|f| f.path == path) else { continue };
            // Renamed or moved in the explorer since: the old path is gone,
            // which is not Claude deleting the file. Its counts stay.
            if files[i].moved_to.is_some() {
                continue;
            }
            match row {
                // Back as it was: nothing to review.
                None => {
                    files.remove(i);
                }
                Some(r) => {
                    let f = &mut files[i];
                    f.added = r.added;
                    f.removed = r.removed;
                    f.created = r.what == crate::timeline::What::CreatedSince;
                    f.unknown = r.what == crate::timeline::What::Unknown;
                }
            }
        }
        // The editor's hunks, where it has them, give the counts.
        self.agent_review_bar();
        self.request_redraw();
    }

    fn chat_edits_reject(&mut self, files: &[EditedFile]) {
        let mut cannot = Vec::new();
        let mut unsaved = Vec::new();
        let mut gone = Vec::new();
        for f in files {
            if f.unknown {
                cannot.push(f.rel.clone());
                continue;
            }
            // Claude's hunks only, in the buffer (the user's own edits stay,
            // unsaved ones too): `agent_review.rs`.
            if !f.created && f.moved_to.is_none() && self.agent_review_reject_file(&f.path) {
                continue;
            }
            // The restore rewrites the file and reloads its tabs: unsaved
            // typing there (and its hot-exit copy) would be thrown away.
            if self.files.iter().any(|o| o.is_doc() && !o.untitled && o.path == f.path && o.editor.buffer.is_modified()) {
                unsaved.push(f.rel.clone());
                continue;
            }
            // Renamed or deleted since by someone else (the explorer, a
            // shell): putting the old file back would leave a second copy
            // beside the renamed one. A file Claude itself deleted comes back.
            if let Some(to) = &f.moved_to {
                gone.push(format!("{} (now {})", f.rel, to.strip_prefix(&self.workspace_root).unwrap_or(to).display()));
                continue;
            }
            if !f.created && !f.path.exists() {
                let last = self.tl.events.iter().flat_map(|e| e.changes.iter().filter(|c| c.path == f.rel).map(move |c| (c.ts, e.ev.id))).max();
                if !last.is_some_and(|(_, id)| self.chat.extra.edits.turns.contains(&id)) {
                    gone.push(f.rel.clone());
                    continue;
                }
            }
            self.chat.extra.edits.files.retain(|x| x.path != f.path);
            self.timeline_restore_file(f.path.clone(), f.base_ts);
        }
        if !cannot.is_empty() {
            self.toast(ToastKind::Error, format!("Can't reject {}: no copy from before Claude's change was recorded.", cannot.join(", ")));
        }
        if !unsaved.is_empty() {
            self.toast(ToastKind::Error, format!("Not rejected: {} has unsaved changes. Save or undo them first.", unsaved.join(", ")));
        }
        if !gone.is_empty() {
            self.toast(ToastKind::Error, format!("Not rejected: {} was renamed or deleted after Claude changed it.", gone.join(", ")));
        }
    }

    /// The explorer moved or renamed `old` (a file or a folder) to `new`.
    pub(crate) fn chat_edits_moved(&mut self, old: &Path, new: &Path) {
        for f in self.chat.extra.edits.files.iter_mut().filter(|f| f.path.starts_with(old)) {
            f.moved_to = Some(new.join(f.path.strip_prefix(old).unwrap_or(Path::new(""))));
        }
        self.threads_edits_moved(old, new);
    }

    // ---- notifications, keep-awake ----

    /// Tell the user Claude needs them or is done, when the window is not
    /// in front (`claude_notifications`). Test runs only record it.
    pub(crate) fn chat_notify(&mut self, kind: &str, body: String) {
        let mode = self.user_settings.claude_notifications.as_str();
        if mode == "off" || (mode != "always" && self.window_focused) {
            return;
        }
        let project = self.workspace_root.file_name().and_then(|n| n.to_str()).unwrap_or("ide2").to_string();
        // With several conversations it says which (`threads.rs`); a click
        // shows that one.
        let title = self.threads_notify_title(&project);
        let conv = self.threads.front;
        let body: String = body.chars().take(220).collect();
        if crate::background_launch() {
            self.chat.extra.notified.push(format!("{kind}: {title} — {body}"));
            self.threads.notified.push(format!("{kind}: conv {conv}: {title} — {body}"));
            return;
        }
        if let Err(e) = crate::notify::post_for(&title, &body, &format!("c{conv}")) {
            tracing::warn!("notification: {e}");
        }
    }

    /// A permission card appeared: say what Claude waits for.
    pub(crate) fn chat_notify_ask(&mut self, tool: &str, input: &Value) {
        let body = match tool {
            "Bash" => format!("Claude wants to run: {}", input["command"].as_str().unwrap_or("")),
            "Edit" | "MultiEdit" | "Write" => format!("Claude wants to edit {}", crate::claude_cli::tool_summary(tool, input)),
            t => format!("Claude wants to use {}", crate::claude_cli::tool_display_name(t)),
        };
        self.chat_awake_sync();
        self.chat_notify("approval", body);
    }

    /// Hold the keep-awake assertion exactly while a turn works (not while
    /// it waits for the user).
    pub(crate) fn chat_awake_sync(&mut self) {
        let waiting = self.chat.asks.values().any(|a| a.state == ai::AskState::Pending) || self.chat.extra.form_pending();
        let busy = self.chat.streaming && self.chat.extra.turn_running && !waiting;
        match (busy, self.chat.extra.awake.is_some()) {
            (true, false) => self.chat.extra.awake = crate::notify::Awake::hold("ide2: Claude is working"),
            (false, true) => self.chat.extra.awake = None,
            _ => {}
        }
    }

    /// New conversation / resumed one: nothing of the old one carries over.
    pub(crate) fn chat_extras_reset(&mut self) {
        let x = &mut self.chat.extra;
        x.queue.clear();
        x.editing = None;
        x.send_after_stop = false;
        x.forms.clear();
        x.edits = EditedFiles::default();
        x.failure = None;
        x.turn_running = false;
        x.turn_result_seen = false;
        x.held = false;
        if let Some((text, field)) = x.stash.take() {
            self.chat.input = text;
            self.chat.input_field = field;
        }
        self.chat_awake_sync();
    }

    // ---- mentions, diagnostics ----

    /// The project's folders (workspace-relative, ending in `/`), built
    /// once per file list.
    fn chat_project_dirs(&self) -> std::rc::Rc<Vec<String>> {
        let n = self.workspace_files.len();
        if let Some((m, dirs)) = self.chat.extra.dirs.borrow().as_ref() {
            if *m == n {
                return dirs.clone();
            }
        }
        let mut set: HashSet<String> = HashSet::new();
        for p in self.workspace_files.iter() {
            let Ok(rel) = p.strip_prefix(&self.workspace_root) else { continue };
            let mut d = rel.parent();
            while let Some(dir) = d.filter(|d| !d.as_os_str().is_empty()) {
                if !set.insert(format!("{}/", dir.to_string_lossy())) {
                    break;
                }
                d = dir.parent();
            }
        }
        let mut dirs: Vec<String> = set.into_iter().collect();
        dirs.sort();
        let dirs = std::rc::Rc::new(dirs);
        *self.chat.extra.dirs.borrow_mut() = Some((n, dirs.clone()));
        dirs
    }

    /// `@` menu rows beyond files: `@diagnostics`, then folders matching
    /// `q` (top-level ones when nothing is typed).
    pub(crate) fn chat_mention_extras(&self, q: &str, items: &mut Vec<ai::MenuItem>) {
        let mut front: Vec<ai::MenuItem> = Vec::new();
        if "diagnostics".starts_with(q) || (q.len() >= 3 && "problems".starts_with(q)) {
            let (e, w) = self.diagnostics_counts();
            front.push(ai::MenuItem { label: "diagnostics".into(), hint: String::new(), detail: format!("Problems now: {e} error{}, {w} warning{}", if e == 1 { "" } else { "s" }, if w == 1 { "" } else { "s" }), value: "diagnostics".into(), checked: false });
        }
        let dirs = self.chat_project_dirs();
        let mut scored: Vec<(u32, &String)> = dirs
            .iter()
            .filter_map(|d| {
                let trimmed = d.trim_end_matches('/');
                let name = trimmed.rsplit('/').next().unwrap_or(trimmed).to_lowercase();
                if q.is_empty() {
                    return (!trimmed.contains('/')).then_some((0, d));
                }
                if name.starts_with(q) {
                    Some((name.len() as u32, d))
                } else {
                    d.to_lowercase().find(q).map(|pos| (100 + pos as u32, d))
                }
            })
            .collect();
        scored.sort_by_key(|(s, d)| (*s, d.len()));
        let folders: Vec<ai::MenuItem> = scored
            .into_iter()
            .take(if q.is_empty() { 12 } else { 8 })
            .map(|(_, d)| {
                let trimmed = d.trim_end_matches('/');
                let (parent, name) = trimmed.rsplit_once('/').unwrap_or(("", trimmed));
                ai::MenuItem { label: format!("{name}/"), hint: "folder".into(), detail: parent.to_string(), value: d.clone(), checked: false }
            })
            .collect();
        if q.is_empty() {
            // Files first (open ones), then the top-level folders.
            items.splice(0..0, front).for_each(drop);
            items.extend(folders);
        } else {
            front.extend(folders);
            items.splice(0..0, front).for_each(drop);
        }
    }

    /// What the prompt's `@diagnostics` adds to the message.
    pub(crate) fn chat_mention_attachments(&self, prompt: &str) -> String {
        let wants = prompt.split_whitespace().any(|t| t.trim_end_matches([',', '.', ';', ':', ')', '?', '!']) == "@diagnostics");
        if !wants {
            return String::new();
        }
        format!("\n\nThe editor's problems list (@diagnostics):\n{}", self.diagnostics_text(None, None))
    }

    /// Errors and warnings known for the project now.
    pub(crate) fn diagnostics_counts(&self) -> (usize, usize) {
        let mut e = 0;
        let mut w = 0;
        for (_, d) in self.diagnostics_all() {
            match d.severity {
                1 => e += 1,
                2 => w += 1,
                _ => {}
            }
        }
        (e, w)
    }

    /// Every diagnostic: open files (once each), then the rest of the
    /// project, as the Problems view gathers them.
    fn diagnostics_all(&self) -> Vec<(&Path, &crate::lsp::Diagnostic)> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for f in &self.files {
            if !f.is_doc() || f.untitled || !seen.insert(f.uri.as_str()) {
                continue;
            }
            out.extend(f.diagnostics.iter().map(|d| (f.path.as_path(), d)));
        }
        for (uri, (path, diags)) in &self.project_diags {
            if self.files.iter().any(|f| f.is_doc() && crate::lsp::same_uri(&f.uri, uri)) {
                continue;
            }
            out.extend(diags.iter().map(|d| (path.as_path(), d)));
        }
        out
    }

    /// The `diagnostics` tool's answer: `path:line:col severity message`
    /// lines, worst first, for one file or the project.
    pub(crate) fn diagnostics_text(&self, file: Option<&str>, severity: Option<&str>) -> String {
        let max = severity_rank(severity);
        let target: Option<PathBuf> = file.filter(|f| !f.trim().is_empty()).map(|f| {
            let p = Path::new(f.trim());
            if p.is_absolute() { p.to_path_buf() } else { self.workspace_root.join(p) }
        });
        let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        let target_c = target.as_deref().map(canon);
        let rel = |p: &Path| p.strip_prefix(&self.workspace_root).unwrap_or(p).to_string_lossy().into_owned();
        let mut rows: Vec<(u32, String, u32, u32, String)> = Vec::new();
        for (path, d) in self.diagnostics_all() {
            if d.severity > max {
                continue;
            }
            if let (Some(t), Some(tc)) = (target.as_deref(), target_c.as_deref()) {
                if path != t && canon(path) != tc {
                    continue;
                }
            }
            let mut msg = d.message.replace('\n', " ");
            match (&d.source, &d.code) {
                (Some(s), Some(c)) => msg.push_str(&format!(" [{s} {c}]")),
                (Some(s), None) => msg.push_str(&format!(" [{s}]")),
                (None, Some(c)) => msg.push_str(&format!(" [{c}]")),
                _ => {}
            }
            rows.push((d.severity, rel(path), d.start_line + 1, d.start_col + 1, msg));
        }
        rows.sort_by(|a, b| (a.0, &a.1, a.2, a.3).cmp(&(b.0, &b.1, b.2, b.3)));
        let scope = match (&target, file) {
            (Some(t), _) => rel(t),
            _ => "the project".into(),
        };
        if rows.is_empty() {
            let mut s = format!("No {} reported for {scope}.", if max == 1 { "errors" } else if max == 2 { "errors or warnings" } else { "problems" });
            if let Some(t) = &target {
                if !t.exists() {
                    s = format!("{scope} does not exist.");
                } else if !self.files.iter().any(|f| f.is_doc() && &f.path == t) {
                    s.push_str(" (It is not open in the editor; language servers may not have checked it.)");
                }
            }
            return s;
        }
        let errors = rows.iter().filter(|r| r.0 == 1).count();
        let warnings = rows.iter().filter(|r| r.0 == 2).count();
        let files: HashSet<&String> = rows.iter().map(|r| &r.1).collect();
        let mut out = format!("{errors} error{}, {warnings} warning{}, {} other in {} file{} ({scope}):\n", if errors == 1 { "" } else { "s" }, if warnings == 1 { "" } else { "s" }, rows.len() - errors - warnings, files.len(), if files.len() == 1 { "" } else { "s" });
        const MAX: usize = 300;
        for (sev, path, line, col, msg) in rows.iter().take(MAX) {
            out.push_str(&format!("{path}:{line}:{col} {} {msg}\n", severity_word(*sev)));
        }
        if rows.len() > MAX {
            out.push_str(&format!("… {} more\n", rows.len() - MAX));
        }
        out
    }

    /// The `diagnostics` tool of the `ide2` MCP server.
    pub(crate) fn diagnostics_tool_call(&mut self, request_id: String, rpc_id: Value, args: &Value) {
        let text = self.diagnostics_text(args["file"].as_str(), args["severity"].as_str());
        self.claude.respond_ide_tool(&request_id, &rpc_id, vec![json!({"type": "text", "text": text})], false);
    }

    // ---- draft ----

    /// Keep the unsent prompt for the next start (with the session).
    pub(crate) fn chat_draft_save(&self) {
        // Every open conversation, its draft and queue (`threads.rs`).
        self.threads_save();
        let key = self.workspace_root.to_string_lossy().to_string();
        let mut all = load_drafts();
        let draft = match self.chat.extra.editing {
            // Mid-edit of a queued message: the draft is what was put aside.
            Some(_) => self.chat.extra.stash.as_ref().map(|s| s.0.clone()).unwrap_or_default(),
            None => self.chat.input.clone(),
        };
        let changed = if draft.trim().is_empty() { all.remove(&key).is_some() } else { all.insert(key, draft.clone()).as_deref() != Some(draft.as_str()) };
        if !changed {
            return;
        }
        if let Ok(json) = serde_json::to_string_pretty(&all) {
            let p = drafts_path();
            if let Some(dir) = p.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let _ = std::fs::write(p, json);
        }
    }

    /// Put the saved draft back into an empty prompt.
    pub(crate) fn chat_draft_load(&mut self) {
        // The open conversations, each with its own draft (`threads.rs`).
        if self.threads_restore() {
            return;
        }
        if !self.chat.input.is_empty() {
            return;
        }
        if let Some(d) = load_drafts().get(&self.workspace_root.to_string_lossy().to_string()) {
            self.chat.input = d.clone();
            self.chat.input_field = FieldState::at_end(&self.chat.input);
        }
    }

    // ---- test harness ----

    /// `cmd chatx:…` hooks: `type:TEXT` (put TEXT in the prompt without
    /// sending), `diag:FILE:SEVERITY` (print the diagnostics tool's answer),
    /// `answer:SLOT` / `skip:SLOT` (submit a form), `key:allow|always|deny`.
    pub(crate) fn chat_extras_hook(&mut self, rest: &str) {
        let (verb, arg) = rest.split_once(':').unwrap_or((rest, ""));
        match verb {
            "type" => {
                self.chat.visible = true;
                self.chat.input = arg.to_string();
                self.chat.input_field = FieldState::at_end(&self.chat.input);
            }
            "diag" => {
                let (f, s) = arg.split_once(':').unwrap_or((arg, ""));
                let text = self.diagnostics_text(Some(f).filter(|f| !f.is_empty()), Some(s).filter(|s| !s.is_empty()));
                for l in text.lines() {
                    eprintln!("STATE chatx diag: {l}");
                }
            }
            "save-draft" => self.chat_draft_save(),
            // The `claude_notifications` setting, as the settings page sets it.
            "notifications" => self.user_settings.claude_notifications = arg.to_string(),
            _ => eprintln!("SCRIPT ! unknown chatx hook {rest:?}"),
        }
        self.request_redraw();
    }

    /// `STATE chatx …` lines for `dump`.
    pub(crate) fn chat_extras_state_lines(&self) -> Vec<String> {
        let x = &self.chat.extra;
        let mut out = vec![format!(
            "STATE chatx queue: n={} editing={:?} send_after_stop={} items={:?}",
            x.queue.len(),
            x.editing,
            x.send_after_stop,
            x.queue.iter().map(|q| q.text.chars().take(60).collect::<String>()).collect::<Vec<_>>()
        )];
        let mut slots: Vec<&usize> = x.forms.keys().collect();
        slots.sort();
        for s in slots {
            let f = &x.forms[s];
            out.push(format!("STATE chatx form[{s}]: state={:?} questions={} picked={:?} other={:?} focus={:?} answers={}", f.state, f.questions.len(), f.picked, f.other, f.focus, f.answers()));
        }
        out.push(format!(
            "STATE chatx edits: turns={} collapsed={} files={:?}",
            x.edits.turns.len(),
            x.edits.collapsed,
            x.edits.files.iter().map(|f| format!("{} +{} -{}{}{}", f.rel, f.added, f.removed, if f.created { " created" } else { "" }, if f.unknown { " unknown" } else { "" }) + if f.moved_to.is_some() { " moved" } else { "" }).collect::<Vec<_>>()
        ));
        if let Some(f) = &x.failure {
            out.push(format!("STATE chatx failure: kind={:?} msg={} detail={:?}", f.kind, f.msg, f.detail.chars().take(160).collect::<String>()));
        }
        out.push(format!(
            "STATE chatx awake: {} | turn_running={} | notify setting={} focused={} would={:?}",
            x.awake.as_ref().map(|a| format!("held id={}", a.id())).unwrap_or_else(|| "none".into()),
            x.turn_running,
            self.user_settings.claude_notifications,
            self.window_focused,
            x.notified
        ));
        out
    }
}

/// The failure card's detail line: the error, and when a usage limit
/// resets.
pub fn failure_detail(f: &Failure) -> String {
    match reset_note(&f.detail) {
        Some(n) => format!("{} · {n}", f.detail.split('|').next().unwrap_or("").trim()),
        None => f.detail.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn form_input() -> Value {
        json!({"questions": [
            {"question": "Which database?", "header": "DB", "multiSelect": false, "options": [{"label": "Postgres", "description": "Relational"}, {"label": "SQLite", "description": "File"}]},
            {"question": "Which extras?", "header": "Extras", "multiSelect": true, "options": [{"label": "Auth", "description": ""}, {"label": "Cache", "description": ""}, {"label": "Queue", "description": ""}]}
        ]})
    }

    #[test]
    fn single_and_multi_select_answers_have_the_cli_shape() {
        let mut f = QuestionForm::parse("r1", &form_input()).unwrap();
        assert!(!f.complete());
        f.pick(0, 1);
        f.pick(1, 2);
        f.pick(1, 0);
        assert!(f.complete());
        let v = f.updated_input();
        // The tool's own input is kept as it was.
        assert_eq!(v["questions"], form_input()["questions"]);
        assert_eq!(v["answers"], json!({"Which database?": "SQLite", "Which extras?": ["Auth", "Queue"]}));
        // Picking again in a multi-select question takes it back.
        f.pick(1, 0);
        assert_eq!(f.answers()["Which extras?"], json!(["Queue"]));
        // A single-select question keeps one answer.
        f.pick(0, 0);
        assert_eq!(f.answers()["Which database?"], json!("Postgres"));
    }

    #[test]
    fn other_text_replaces_or_joins_the_picks() {
        let mut f = QuestionForm::parse("r1", &form_input()).unwrap();
        f.pick(0, 0);
        f.choose_other(0);
        assert!(f.picked[0].is_empty(), "Other replaces a single-select pick");
        assert!(!f.answered(0), "an empty Other is no answer");
        f.other[0] = "  MySQL ".into();
        assert_eq!(f.answers()["Which database?"], json!("MySQL"));
        f.pick(1, 1);
        f.choose_other(1);
        f.other[1] = "Search".into();
        assert_eq!(f.answers()["Which extras?"], json!(["Cache", "Search"]));
        assert_eq!(f.summary()[1], ("Which extras?".to_string(), "Cache, Search".to_string()));
        // Picking an option again drops Other in a single-select question.
        f.pick(0, 1);
        assert_eq!(f.answers()["Which database?"], json!("SQLite"));
    }

    #[test]
    fn a_question_list_without_questions_is_not_a_form() {
        assert!(QuestionForm::parse("r", &json!({"questions": []})).is_none());
        assert!(QuestionForm::parse("r", &json!({"command": "ls"})).is_none());
    }

    #[test]
    fn failures_are_told_apart() {
        assert_eq!(classify("Claude AI usage limit reached|1764000000"), FailKind::RateLimit);
        assert_eq!(classify("API Error: 429 {\"type\":\"error\",\"error\":{\"type\":\"rate_limit_error\"}}"), FailKind::RateLimit);
        assert_eq!(classify("API Error: 529 Overloaded"), FailKind::RateLimit);
        assert_eq!(classify("Prompt is too long: 204291 tokens > 200000 maximum"), FailKind::ContextFull);
        assert_eq!(classify("API Error: Connection error."), FailKind::Connection);
        assert_eq!(classify("Request timed out."), FailKind::Connection);
        assert_eq!(classify("fetch failed"), FailKind::Connection);
        assert_eq!(classify("Something odd happened (req_14290)"), FailKind::Other);
        assert!(reset_note("Claude AI usage limit reached|1764000000").is_some());
        assert!(reset_note("plain error").is_none());
    }

    #[test]
    fn notification_text_is_the_first_real_line() {
        assert_eq!(first_line("\n\n## Done\nmore", 50), "Done");
        assert_eq!(first_line("**Fixed** the `bug` in x", 50), "Fixed the bug in x");
        assert_eq!(first_line("```rust\ncode\n```", 50), "code");
        assert_eq!(first_line(&"a".repeat(100), 10).chars().count(), 10);
    }

    #[test]
    fn severity_words() {
        assert_eq!(severity_rank(Some("error")), 1);
        assert_eq!(severity_rank(Some("Warnings")), 2);
        assert_eq!(severity_rank(None), 4);
        assert_eq!(severity_word(2), "warning");
    }
}
