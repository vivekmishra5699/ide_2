//! Several Claude conversations at once.
//!
//! Each conversation has its own CLI process (`ClaudeSession`, started on
//! its first message and put to sleep like the single one was), transcript,
//! queue, approvals, questions, edited files, draft, model, mode and effort
//! (everything in `ChatPanel` except the panel's own state). The one the user
//! looks at sits in `App::chat` / `App::claude`, so every existing handler
//! works on it unchanged; the others are parked here.
//!
//! The CLI's events carry their conversation (`UserEvent::ClaudeConv`).
//! An event for a parked conversation is handled by bringing that
//! conversation to the front for the length of the handler
//! (`threads_as`), with the panel's visibility, menu and focus left alone:
//! a background conversation keeps streaming, asks for approval, queues,
//! fails and retries exactly as the front one does, and its notification
//! names it.
//!
//! **Editor tools from the background.** The browser panel and the debugger
//! are shared, visible, stateful things: only the conversation in front may
//! drive them. A background conversation calling a `browser_*` / `debug_*`
//! tool (or asking permission for one) gets a tool error saying so and naming
//! the conversation in front; `diagnostics` only reads and always works. A
//! debugging session keeps belonging to the conversation that started it
//! (its turn's end, Stop or reset hand it back, not another conversation's).
//!
//! Requests the CLI waits on carry their conversation in their id
//! (`claude_cli::tag_request`), so an answer given later — a page that
//! loaded after the user switched, an Accept on a review tab — reaches the
//! process that asked.

use std::path::{Path, PathBuf};
use std::time::Instant;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use winit::event_loop::ActiveEventLoop;

use crate::commands::KeyInput;
use crate::field::{FieldEvent, FieldState};
use crate::{ai, claude_cli, App, ToastKind, UserEvent};

/// The conversation the window starts with.
pub const FIRST: u64 = 1;
/// What a conversation is called until its first prompt names it.
pub const UNTITLED: &str = "New conversation";
/// Rows the conversations strip shows before it keeps to the ones around
/// the active one.
pub const MAX_ROWS: usize = 7;

/// What a conversation is doing, for its dot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// A turn is running.
    Working,
    /// An approval card or a question waits for the user.
    Waiting,
    /// A turn ended while the user was looking elsewhere.
    Unread,
    /// Its last turn failed.
    Error,
    /// Its CLI is running and doing nothing.
    Idle,
    /// It has a conversation with the CLI but no process (slept, restored).
    Asleep,
    /// Nothing sent yet.
    New,
}

impl Status {
    pub fn label(self) -> &'static str {
        match self {
            Status::Working => "working",
            Status::Waiting => "waiting for you",
            Status::Unread => "done",
            Status::Error => "failed",
            Status::Idle => "idle",
            Status::Asleep => "asleep",
            Status::New => "new",
        }
    }
}

/// A conversation's own facts, kept whichever one is in front.
#[derive(Clone, Debug)]
pub struct Meta {
    pub id: u64,
    pub title: String,
    /// The user named it: its first prompt no longer does.
    pub named: bool,
    /// Created / last activity, ms since the epoch.
    pub created: i64,
    pub activity: i64,
    /// A turn ended while it was not shown.
    pub unread: bool,
    /// A conversation of another project (opened from History's "All
    /// projects"): its folder.
    pub cwd: Option<PathBuf>,
    /// Its saved transcript has been read back (restored conversations are
    /// read when first shown).
    pub loaded: bool,
    /// Its CLI was put to sleep: when, how much that freed, by auto-sleep.
    pub asleep: Option<(Instant, u64, bool)>,
}

impl Meta {
    fn new(id: u64) -> Meta {
        let now = now_ms();
        Meta { id, title: UNTITLED.into(), named: false, created: now, activity: now, unread: false, cwd: None, loaded: true, asleep: None }
    }

    /// The project folder name, for a conversation of another project.
    pub fn project(&self) -> Option<String> {
        self.cwd.as_ref().map(|c| c.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| c.to_string_lossy().into_owned()))
    }
}

/// A conversation that is not in front.
pub struct Parked {
    pub chat: ai::ChatPanel,
    pub session: claude_cli::ClaudeSession,
    /// Its per-hunk review of Claude's edits in the editor (`agent_review.rs`):
    /// kept with it, so what was kept stays kept when it comes back.
    pub review: crate::agent_review::AgentReview,
}

pub struct Thread {
    pub meta: Meta,
    /// `None` for the conversation in front (its state is `App::chat`).
    pub parked: Option<Box<Parked>>,
}

pub struct Threads {
    /// In the order the strip shows them; the one in front included.
    pub list: Vec<Thread>,
    /// The conversation the user looks at.
    pub active: u64,
    /// The conversation in `App::chat` right now: `active`, except while a
    /// background conversation's event is handled.
    pub front: u64,
    next: u64,
    /// A background conversation's event is being handled.
    pub bg: bool,
    /// The conversation whose debugging session it is.
    pub debug_owner: Option<u64>,
    /// What test runs would have posted as notifications, all conversations.
    pub notified: Vec<String>,
    /// The last state written to disk (`threads_save` skips unchanged).
    saved: std::cell::RefCell<String>,
}

impl Default for Threads {
    fn default() -> Self {
        Threads { list: vec![Thread { meta: Meta::new(FIRST), parked: None }], active: FIRST, front: FIRST, next: FIRST + 1, bg: false, debug_owner: None, notified: Vec::new(), saved: Default::default() }
    }
}

impl Threads {
    pub fn index(&self, id: u64) -> Option<usize> {
        self.list.iter().position(|t| t.meta.id == id)
    }

    pub fn meta(&self, id: u64) -> Option<&Meta> {
        self.list.iter().find(|t| t.meta.id == id).map(|t| &t.meta)
    }

    fn meta_mut(&mut self, id: u64) -> Option<&mut Meta> {
        self.list.iter_mut().find(|t| t.meta.id == id).map(|t| &mut t.meta)
    }

    pub fn title(&self, id: u64) -> String {
        self.meta(id).map(|m| m.title.clone()).unwrap_or_default()
    }

    fn take_id(&mut self) -> u64 {
        let id = self.next;
        self.next += 1;
        id
    }
}

// ---------------------------------------------------------------- panel UI

/// One row of the conversations strip.
#[derive(Clone, Debug)]
pub struct RowView {
    pub id: u64,
    pub title: String,
    pub status: Status,
    pub activity: i64,
    pub project: Option<String>,
    pub active: bool,
}

/// Renaming a conversation in its row.
#[derive(Clone, Debug)]
pub struct Rename {
    pub id: u64,
    pub text: String,
    pub field: FieldState,
}

/// ⌘F in the transcript.
#[derive(Clone, Debug, Default)]
pub struct FindState {
    pub query: String,
    pub field: FieldState,
    /// Which match is current (the renderer wraps it by the count; -1 is
    /// the newest).
    pub current: i64,
    /// Bumped to scroll the current match into view on the next frame.
    pub reveal: u64,
    /// The find field has the keyboard (else the prompt has).
    pub focused: bool,
}

/// The panel's own state around the conversations (not swapped with them).
#[derive(Default)]
pub struct ThreadsUi {
    pub rows: Vec<RowView>,
    pub collapsed: bool,
    /// Follow: the editor shows each file the conversation in view reads
    /// or edits (as a preview tab).
    pub follow: bool,
    pub rename: Option<Rename>,
    pub find: Option<FindState>,
    pub history: Option<crate::threads_history::HistoryView>,
}

/// Click targets (`OverlayHit::Threads`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThreadsHit {
    /// The header's Follow toggle.
    Follow,
    Switch(u64),
    Close(u64),
    Rename(u64),
    RenameField,
    New,
    ToggleStrip,
    /// The status-bar summary: show who needs the user.
    Chip,
    FindField,
    FindNext,
    FindPrev,
    FindClose,
    HistoryClose,
    HistoryField,
    /// This project (false) / all projects (true).
    HistoryScope(bool),
    HistoryOpen(usize),
    HistoryDelete(usize),
    HistoryConfirm(usize),
    HistoryCancel,
    HistoryBody,
}

/// What the renderer works out while drawing and hands back (find matches,
/// the scroll that shows the current one) plus the status-bar summary the
/// app hands it.
#[derive(Default)]
pub struct DrawOut {
    /// Matches of the find query: `(row, first char, chars, current)`.
    pub matches: Vec<(usize, usize, usize, bool)>,
    pub total: usize,
    pub current: usize,
    /// The last `FindState::reveal` acted on, and the scroll it chose.
    pub revealed: u64,
    pub scroll: Option<usize>,
    /// `(working, waiting)` across conversations, when worth showing.
    pub chip: Option<(usize, usize)>,
    /// History rows that fit the panel (the wheel stops at the last page).
    pub hist_fit: usize,
}

// ---------------------------------------------------------------- helpers

pub fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// A conversation's title from its first prompt: the first line as typed,
/// cut at a word near 60 characters.
pub fn title_from_prompt(text: &str) -> Option<String> {
    let t = claude_cli::strip_ide_context(text);
    let line = t.lines().map(str::trim).find(|l| !l.is_empty())?;
    if line.starts_with('/') {
        return None;
    }
    const MAX: usize = 60;
    if line.chars().count() <= MAX {
        return Some(line.to_string());
    }
    let cut: String = line.chars().take(MAX).collect();
    let cut = match cut.rfind(' ') {
        Some(i) if i > MAX / 2 => cut[..i].to_string(),
        _ => cut,
    };
    Some(format!("{}…", cut.trim_end_matches([',', '.', ';', ':', ' '])))
}

/// The keyboard is in the strip's rename field or the find field, not the
/// prompt.
pub fn field_elsewhere(chat: &ai::ChatPanel) -> bool {
    chat.threads_ui.rename.is_some() || chat.threads_ui.find.as_ref().is_some_and(|f| f.focused)
}

/// A field holding `text`, all of it selected.
pub fn field_all(text: &str) -> FieldState {
    let mut f = FieldState::at_end(text);
    f.select_all(text);
    f
}

/// "now", "4 m", "2 h", "3 d" since `ms`.
pub fn ago(ms: i64, now: i64) -> String {
    let s = ((now - ms) / 1000).max(0);
    match s {
        0..=59 => "now".into(),
        60..=3599 => format!("{} m", s / 60),
        3600..=86_399 => format!("{} h", s / 3600),
        _ => format!("{} d", s / 86_400),
    }
}

/// What a conversation is doing.
pub fn status_of(chat: &ai::ChatPanel, session: &claude_cli::ClaudeSession, unread: bool) -> Status {
    let waiting = chat.asks.values().any(|a| a.state == ai::AskState::Pending) || chat.extra.form_pending();
    if waiting {
        Status::Waiting
    } else if chat.streaming || chat.stopping {
        Status::Working
    } else if chat.extra.failure.is_some() && unread {
        Status::Error
    } else if unread {
        Status::Unread
    } else if session.pid().is_some() {
        Status::Idle
    } else if session.has_session() {
        Status::Asleep
    } else if chat.extra.failure.is_some() {
        Status::Error
    } else {
        Status::New
    }
}

/// Swap what belongs to a conversation between the panel and `parked`;
/// the panel's own state (shown, focus, provider, menus, what the CLI
/// offers, ↑ recall, the strip) stays where it was.
fn swap_conversation(front: &mut ai::ChatPanel, parked: &mut ai::ChatPanel) {
    std::mem::swap(front, parked);
    macro_rules! keep {
        ($($f:ident),*) => { $( std::mem::swap(&mut front.$f, &mut parked.$f); )* };
    }
    keep!(visible, focused, provider, copilot_auth, copilot_models, copilot_model, model_picker_open, include_context, menu, claude_commands, claude_models, claude_account, prompt_history, threads_ui);
}

/// The tool result a background conversation gets for the browser or the
/// debugger.
fn busy_text(own: &str, front: &str) -> String {
    format!(
        "Not done: this conversation (\u{201c}{own}\u{201d}) is running in the background of the editor's Claude panel. The browser panel and the debugger belong to the conversation the user is looking at (\u{201c}{front}\u{201d}), so a background conversation cannot drive them. Carry on without them if you can; otherwise say what you need and ask the user to switch to this conversation. The diagnostics tool still works."
    )
}

// ---------------------------------------------------------------- App glue

impl App {
    // ---- routing ----

    /// An event from conversation `conv`'s CLI.
    pub(crate) fn threads_route(&mut self, el: &ActiveEventLoop, conv: u64, ev: UserEvent) {
        let Some(_) = self.threads.index(conv) else {
            // A closed conversation: its process is gone with it.
            return;
        };
        let turn_end = matches!(ev, UserEvent::ChatAssistantDone);
        if let Some(m) = self.threads.meta_mut(conv) {
            m.activity = now_ms();
        }
        let in_front = conv == self.threads.front && !self.threads.bg;
        if in_front {
            // The debugger belongs to the conversation that drives it.
            if let UserEvent::ClaudeIdeTool { name, .. } = &ev {
                if name.starts_with("debug_") {
                    self.threads.debug_owner = Some(conv);
                }
            }
            winit::application::ApplicationHandler::user_event(self, el, ev);
        } else {
            match &ev {
                // The browser and debugger only for the one in front.
                UserEvent::ClaudeIdeTool { request_id, rpc_id, name, .. } if name != "diagnostics" => {
                    let text = busy_text(&self.threads.title(conv), &self.threads.title(self.threads.active));
                    tracing::info!("threads: refused {name} from background conversation {conv}");
                    self.claude.respond_ide_tool(request_id, rpc_id, vec![json!({"type": "text", "text": text})], true);
                    return;
                }
                UserEvent::ClaudePermission { request_id, tool, .. } if tool.starts_with("mcp__ide2__debug_") || tool.starts_with("mcp__ide2__browser") => {
                    let text = busy_text(&self.threads.title(conv), &self.threads.title(self.threads.active));
                    self.claude.deny_with(request_id, &text);
                    return;
                }
                _ => {}
            }
            self.threads_as(conv, |app| {
                let (visible, focused, menu) = (app.chat.visible, app.chat.focused, app.chat.menu.take());
                app.threads.bg = true;
                winit::application::ApplicationHandler::user_event(app, el, ev);
                app.threads.bg = false;
                app.chat.visible = visible;
                app.chat.focused = focused;
                app.chat.menu = menu;
            });
        }
        if turn_end && !(conv == self.threads.active && self.chat.visible) {
            if let Some(m) = self.threads.meta_mut(conv) {
                m.unread = true;
            }
        }
        self.request_redraw();
    }

    /// Run `f` with conversation `conv` in front (`App::chat` / `claude`),
    /// then put things back. `None` if there is no such conversation.
    pub(crate) fn threads_as<R>(&mut self, conv: u64, f: impl FnOnce(&mut App) -> R) -> Option<R> {
        if conv == self.threads.front {
            return Some(f(self));
        }
        let prev = self.threads.front;
        self.threads_bring(conv)?;
        let r = f(self);
        if self.threads.index(prev).is_some() {
            self.threads_bring(prev);
        }
        Some(r)
    }

    /// Make `conv` the one in `App::chat`, parking the one there.
    fn threads_bring(&mut self, conv: u64) -> Option<()> {
        let prev = self.threads.front;
        if conv == prev {
            return Some(());
        }
        let i = self.threads.index(conv)?;
        let mut p = self.threads.list[i].parked.take()?;
        swap_conversation(&mut self.chat, &mut p.chat);
        std::mem::swap(&mut self.claude, &mut p.session);
        std::mem::swap(&mut self.review, &mut p.review);
        self.timeline_claude_switch(prev, conv);
        // The Resource Meter keeps the front one's sleep as its own.
        let out = self.res.claude_asleep.take().map(|s| (s.since, s.freed, s.auto));
        if let Some(m) = self.threads.meta_mut(prev) {
            m.asleep = out.or(m.asleep);
        }
        if let Some(m) = self.threads.meta_mut(conv) {
            self.res.claude_asleep = m.asleep.take().map(|(since, freed, auto)| crate::resources::Sleeper { since, freed, auto, name: "Claude Code CLI".into() });
        }
        match self.threads.index(prev) {
            Some(j) => self.threads.list[j].parked = Some(p),
            // The one in front was closed: its state goes.
            None => drop(p),
        }
        self.threads.front = conv;
        Some(())
    }

    /// A background conversation's event is being handled: nothing that
    /// takes over the screen (review tabs, the panel) may happen.
    pub(crate) fn threads_bg(&self) -> bool {
        self.threads.bg
    }

    /// The conversation in front may end, stop or reset the debugging
    /// session (it started it, or nobody did).
    pub(crate) fn threads_owns_debugger(&self) -> bool {
        self.threads.debug_owner.is_none_or(|o| o == self.threads.front)
    }

    /// The conversation a request id belongs to, if it is parked.
    fn threads_parked_owner(&self, rid: &str) -> Option<u64> {
        let (conv, _) = claude_cli::request_conv(rid)?;
        (conv != self.threads.front && self.threads.index(conv).is_some()).then_some(conv)
    }

    /// Accept / Reject on a review tab whose request is a background
    /// conversation's: answer it there. True when handled.
    pub(crate) fn threads_review_elsewhere(&mut self, rid: &str, allow: bool) -> bool {
        let Some(conv) = self.threads_parked_owner(rid) else { return false };
        self.threads_as(conv, |app| {
            if let Some(i) = app.chat.asks.iter().find(|(_, a)| a.request_id == rid && a.state == ai::AskState::Pending).map(|(i, _)| *i) {
                let a = &app.chat.asks[&i];
                app.claude.respond_permission(&a.request_id, allow, &a.input, None);
                if let Some(a) = app.chat.asks.get_mut(&i) {
                    a.state = if allow { ai::AskState::Allowed } else { ai::AskState::Denied };
                }
                app.chat_awake_sync();
            }
        });
        true
    }

    // ---- switching, new, close ----

    /// Show conversation `id`.
    pub(crate) fn threads_switch(&mut self, id: u64) {
        if self.threads.bg || id == self.threads.active || self.threads.index(id).is_none() {
            return;
        }
        // An unsent rename is kept.
        self.threads_rename_commit();
        self.chat.menu = None;
        self.chat.history_pos = None;
        if self.threads_bring(id).is_none() {
            return;
        }
        self.threads.active = id;
        if let Some(f) = self.chat.threads_ui.find.as_mut() {
            f.current = -1;
            f.reveal += 1;
        }
        if self.chat.visible {
            if let Some(m) = self.threads.meta_mut(id) {
                m.unread = false;
            }
        }
        // Read a restored conversation's transcript the first time it shows.
        if !self.threads.meta(id).is_some_and(|m| m.loaded) {
            self.threads_load_transcript();
        }
        // What its turns changed while it was parked.
        self.chat_edits_sync();
        // The editor's per-hunk review shows this conversation's edits.
        self.agent_review_sync();
        self.agent_review_setting_changed();
        // Its edit approvals open their review tabs now.
        let pending: Vec<(String, Value)> = self.chat.asks.values().filter(|a| a.state == ai::AskState::Pending && matches!(a.tool.as_str(), "Edit" | "MultiEdit" | "Write")).map(|a| (a.request_id.clone(), a.input.clone())).collect();
        for (rid, input) in pending {
            if !self.files.iter().any(|f| f.diff.as_ref().is_some_and(|d| d.review.as_deref() == Some(rid.as_str()))) {
                self.open_claude_review(&rid, &input);
            }
        }
        tracing::info!("threads: showing conversation {id} ({})", self.threads.title(id));
        self.request_redraw();
    }

    /// Next (`step` 1) / previous (-1) conversation in the strip's order.
    pub(crate) fn threads_cycle(&mut self, step: i64) {
        let n = self.threads.list.len() as i64;
        if n < 2 {
            self.toast(ToastKind::Info, "Only one conversation — ⌘N in the prompt starts another");
            return;
        }
        let i = self.threads.index(self.threads.active).unwrap_or(0) as i64;
        let id = self.threads.list[(i + step).rem_euclid(n) as usize].meta.id;
        self.threads_switch(id);
        self.chat.visible = true;
        self.sync_right_layout();
    }

    /// A new conversation beside the others, shown and ready to type in.
    pub(crate) fn threads_new(&mut self) {
        self.threads_new_with(false);
    }

    /// `force`: even when the one in front is still empty (tests).
    fn threads_new_with(&mut self, force: bool) {
        if self.threads.bg {
            return;
        }
        self.chat.visible = true;
        self.chat.focused = true;
        self.sync_right_layout();
        // The one in front has nothing in it yet: use it.
        if !force && self.chat.messages.is_empty() && !self.chat.streaming && !self.claude.has_session() && self.chat.extra.queue.is_empty() {
            self.request_redraw();
            return;
        }
        let id = self.threads.take_id();
        let mut chat = ai::ChatPanel::new();
        let s = &self.user_settings;
        chat.claude_model = Some(s.claude_model.clone()).filter(|m| !m.is_empty());
        if claude_cli::MODES.iter().any(|(m, _, _)| *m == s.claude_mode) {
            chat.claude_mode = s.claude_mode.clone();
        }
        chat.claude_effort = s.claude_effort.clone();
        let session = claude_cli::ClaudeSession::for_conv(id);
        if !s.claude_effort.is_empty() {
            session.set_effort(Some(&s.claude_effort));
        }
        let at = self.threads.index(self.threads.active).map(|i| i + 1).unwrap_or(self.threads.list.len());
        self.threads.list.insert(at, Thread { meta: Meta::new(id), parked: Some(Box::new(Parked { chat, session, review: Default::default() })) });
        self.threads_switch(id);
        self.chat.focused = true;
        self.request_redraw();
    }

    /// Close conversation `id` (it stays in History). Its CLI is stopped;
    /// a turn it was running is cut off there.
    pub(crate) fn threads_close(&mut self, id: u64) {
        if self.threads.bg {
            return;
        }
        let Some(i) = self.threads.index(id) else { return };
        let title = self.threads.title(id);
        let busy = if id == self.threads.front { self.chat.streaming } else { self.threads.list[i].parked.as_ref().is_some_and(|p| p.chat.streaming) };
        if self.threads.list.len() == 1 {
            // The last one: start over in a fresh one.
            self.chat_new();
            self.threads.list[0].meta = Meta::new(id);
            self.chat.input.clear();
            self.chat.input_field = FieldState::default();
            return;
        }
        if id == self.threads.active {
            let next = if i + 1 < self.threads.list.len() { self.threads.list[i + 1].meta.id } else { self.threads.list[i - 1].meta.id };
            self.threads_switch(next);
            if self.threads.active == id {
                return;
            }
        }
        if self.threads.debug_owner == Some(id) {
            self.threads.debug_owner = None;
            self.claude_debug_cancel("The conversation was closed.");
        }
        // Its waiting review tabs go with it.
        let rids: Vec<String> = self.threads.list[i].parked.as_ref().map(|p| p.chat.asks.values().filter(|a| a.state == ai::AskState::Pending).map(|a| a.request_id.clone()).collect()).unwrap_or_default();
        for rid in rids {
            self.close_review_tabs(&rid);
        }
        let Some(i) = self.threads.index(id) else { return };
        // Dropping the session stops its CLI.
        let t = self.threads.list.remove(i);
        drop(t);
        self.timeline_claude_forget(id);
        self.toast(ToastKind::Info, if busy { format!("Closed \u{201c}{title}\u{201d} and stopped its turn — it is in History") } else { format!("Closed \u{201c}{title}\u{201d} — it is in History") });
        self.request_redraw();
    }

    // ---- titles ----

    /// A message went to Claude: the first one names the conversation.
    pub(crate) fn threads_note_sent(&mut self, text: &str) {
        let id = self.threads.front;
        if let Some(m) = self.threads.meta_mut(id) {
            m.activity = now_ms();
            m.asleep = None;
            if !m.named && m.title == UNTITLED {
                if let Some(t) = title_from_prompt(text) {
                    m.title = t;
                }
            }
        }
    }

    /// `/clear` started the conversation in front over: it is untitled
    /// again unless the user named it.
    pub(crate) fn threads_cleared(&mut self) {
        let id = self.threads.front;
        if let Some(m) = self.threads.meta_mut(id) {
            if !m.named {
                m.title = UNTITLED.into();
            }
            m.cwd = None;
        }
        self.claude.set_cwd(None);
    }

    fn threads_rename_start(&mut self, id: u64) {
        let text = self.threads.title(id);
        self.chat.threads_ui.collapsed = false;
        self.chat.threads_ui.rename = Some(Rename { id, field: field_all(&text), text });
        self.chat.focused = true;
        if let Some(f) = self.chat.threads_ui.find.as_mut() {
            f.focused = false;
        }
        self.request_redraw();
    }

    /// Rename the conversation shown (the command).
    pub(crate) fn threads_rename_active(&mut self) {
        self.chat.visible = true;
        self.sync_right_layout();
        self.chat.threads_ui.history = None;
        self.threads_rename_start(self.threads.active);
    }

    fn threads_rename_commit(&mut self) {
        let Some(r) = self.chat.threads_ui.rename.take() else { return };
        let t = r.text.trim();
        if let Some(m) = self.threads.meta_mut(r.id) {
            if t.is_empty() {
                // Cleared: named by its first prompt again.
                m.named = false;
            } else if t != m.title {
                m.title = t.chars().take(120).collect();
                m.named = true;
            }
        }
        self.request_redraw();
    }

    // ---- keys and clicks ----

    /// Keys for the strip's rename field, the find field and History, and
    /// the conversation keys of the prompt: ⌘N new, ⌘⇧] / ⌘⇧[ next /
    /// previous, ⌘F find. True when used.
    pub(crate) fn threads_key(&mut self, ev: &KeyInput) -> bool {
        let mods = self.modifiers;
        if self.chat.threads_ui.history.is_some() {
            return self.history_key(ev);
        }
        if let Some(r) = self.chat.threads_ui.rename.as_mut() {
            let mut text = std::mem::take(&mut r.text);
            let out = r.field.key(&mut text, ev, mods, false);
            r.text = text;
            match out {
                FieldEvent::Submit => self.threads_rename_commit(),
                FieldEvent::Cancel => self.chat.threads_ui.rename = None,
                FieldEvent::Ignored => return false,
                _ => {}
            }
            self.request_redraw();
            return true;
        }
        // (⌘N, ⌘⇧] / ⌘⇧[, ⌘F and ⌘G / ⇧⌘G are context bindings, `chatFocus`,
        // `keymap.rs`, run before this.)
        if let Some(f) = self.chat.threads_ui.find.as_mut().filter(|f| f.focused) {
            let mut q = std::mem::take(&mut f.query);
            let out = f.field.key(&mut q, ev, mods, false);
            let changed = q != f.query;
            f.query = q;
            match out {
                FieldEvent::Submit => {
                    let back = mods.shift_key();
                    self.threads_find_step(if back { -1 } else { 1 });
                }
                FieldEvent::Cancel => self.threads_find_close(),
                FieldEvent::Ignored => return false,
                _ => {
                    if changed {
                        f.current = -1;
                        f.reveal += 1;
                    }
                }
            }
            self.request_redraw();
            return true;
        }
        false
    }

    pub(crate) fn threads_click(&mut self, hit: ThreadsHit) {
        match hit {
            ThreadsHit::Switch(id) => {
                self.threads_rename_commit();
                self.threads_switch(id);
                self.chat.focused = true;
            }
            ThreadsHit::Close(id) => self.threads_close(id),
            ThreadsHit::Rename(id) => self.threads_rename_start(id),
            ThreadsHit::RenameField => self.chat.focused = true,
            ThreadsHit::New => self.threads_new(),
            ThreadsHit::ToggleStrip => self.chat.threads_ui.collapsed = !self.chat.threads_ui.collapsed,
            ThreadsHit::Chip => self.threads_bring_attention(),
            ThreadsHit::Follow => self.threads_toggle_follow(),
            ThreadsHit::FindField => {
                if let Some(f) = self.chat.threads_ui.find.as_mut() {
                    f.focused = true;
                }
                self.chat.focused = true;
            }
            ThreadsHit::FindNext => self.threads_find_step(1),
            ThreadsHit::FindPrev => self.threads_find_step(-1),
            ThreadsHit::FindClose => self.threads_find_close(),
            h => self.history_click(h),
        }
        self.request_redraw();
    }

    /// The status-bar summary was clicked: show the conversation that waits
    /// for the user (else one that works).
    fn threads_bring_attention(&mut self) {
        let rows = self.threads_rows();
        let pick = rows.iter().find(|r| r.status == Status::Waiting).or_else(|| rows.iter().find(|r| r.status == Status::Working && !r.active)).or_else(|| rows.iter().find(|r| r.status == Status::Working)).map(|r| r.id);
        if let Some(id) = pick {
            self.threads_switch(id);
        }
        self.chat.visible = true;
        self.chat.focused = true;
        self.sync_right_layout();
        if let Some(m) = self.threads.meta_mut(self.threads.active) {
            m.unread = false;
        }
    }

    /// A notification about `conv` was clicked.
    pub(crate) fn threads_focus(&mut self, conv: u64) {
        if self.threads.index(conv).is_none() {
            return;
        }
        self.threads_switch(conv);
        self.chat.visible = true;
        self.chat.focused = true;
        self.sync_right_layout();
        if let Some(m) = self.threads.meta_mut(conv) {
            m.unread = false;
        }
        self.request_redraw();
    }

    // ---- follow, export ----

    pub(crate) fn threads_toggle_follow(&mut self) {
        let on = !self.chat.threads_ui.follow;
        self.chat.threads_ui.follow = on;
        self.toast(ToastKind::Info, if on { "Following Claude: the editor shows each file it reads or edits" } else { "Stopped following Claude" });
        self.request_redraw();
    }

    /// Claude called a tool: with Follow on, show the file it reads or
    /// edits — only for the conversation in view.
    pub(crate) fn threads_follow(&mut self, name: &str, input: &Value) {
        if !self.chat.threads_ui.follow || self.threads.bg || !self.chat.visible {
            return;
        }
        if !matches!(name, "Read" | "Edit" | "MultiEdit" | "Write" | "NotebookEdit") {
            return;
        }
        let Some(p) = input["file_path"].as_str().or_else(|| input["notebook_path"].as_str()) else { return };
        let path = if Path::new(p).is_absolute() { PathBuf::from(p) } else { self.workspace_root.join(p) };
        if !path.is_file() {
            return;
        }
        // Where in it: the part read, or the text about to be replaced.
        let line = match name {
            "Read" => input["offset"].as_u64().map(|o| o.saturating_sub(1) as u32),
            "Edit" | "MultiEdit" => {
                let old = input["old_string"].as_str().or_else(|| input["edits"][0]["old_string"].as_str()).unwrap_or("");
                let first = old.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
                let text = std::fs::read_to_string(&path).unwrap_or_default();
                if first.is_empty() { None } else { text.lines().position(|l| l.contains(first)).map(|i| i as u32) }
            }
            _ => None,
        };
        tracing::info!("threads: following Claude to {} (line {line:?})", path.display());
        self.open_preview(path, true);
        if let Some(l) = line {
            self.goto_line_col(l, 0);
        }
        self.request_redraw();
    }

    /// The conversation in view as Markdown, in a new tab.
    pub(crate) fn threads_export_markdown(&mut self) {
        let title = self.threads.title(self.threads.active);
        let md = transcript_markdown(&self.chat, &title);
        let slug: String = title.chars().map(|c| if c.is_alphanumeric() { c.to_ascii_lowercase() } else { '-' }).collect::<String>().split('-').filter(|w| !w.is_empty()).take(6).collect::<Vec<_>>().join("-");
        let name = format!("claude-{}.md", if slug.is_empty() { "conversation".to_string() } else { slug });
        let path = self.workspace_root.join(&name);
        let id = self.next_buffer_id;
        self.next_buffer_id += 1;
        let mut f = crate::OpenFile::new(path, md, id);
        f.untitled = true;
        f.group = self.focused_group();
        self.files.push(f);
        self.active_idx = self.files.len() - 1;
        self.dismiss_overlays();
        self.on_active_file_changed();
        self.chat.focused = false;
        self.request_redraw();
    }

    // ---- find in the transcript ----

    pub(crate) fn threads_find_open(&mut self) {
        self.chat.threads_ui.rename = None;
        let f = self.chat.threads_ui.find.get_or_insert_with(Default::default);
        f.focused = true;
        f.field = field_all(&f.query);
        f.current = -1;
        f.reveal += 1;
        self.request_redraw();
    }

    pub(crate) fn threads_find_step(&mut self, step: i64) {
        if let Some(f) = self.chat.threads_ui.find.as_mut() {
            let total = self.renderer.as_ref().map(|r| r.threads_draw.total).unwrap_or(0) as i64;
            let cur = self.renderer.as_ref().map(|r| r.threads_draw.current).unwrap_or(0) as i64;
            f.current = if total > 0 { (cur + step).rem_euclid(total) } else { 0 };
            f.reveal += 1;
        }
        self.request_redraw();
    }

    fn threads_find_close(&mut self) {
        self.chat.threads_ui.find = None;
        self.request_redraw();
    }

    /// The prompt was clicked: the strip's and find's fields let go.
    pub(crate) fn threads_blur(&mut self) {
        self.threads_rename_commit();
        if let Some(f) = self.chat.threads_ui.find.as_mut() {
            f.focused = false;
        }
    }

    // ---- drawing ----

    /// The strip's rows, the one in front included.
    pub(crate) fn threads_rows(&self) -> Vec<RowView> {
        self.threads
            .list
            .iter()
            .map(|t| {
                let status = match &t.parked {
                    Some(p) => status_of(&p.chat, &p.session, t.meta.unread),
                    None => status_of(&self.chat, &self.claude, t.meta.unread),
                };
                RowView { id: t.meta.id, title: t.meta.title.clone(), status, activity: t.meta.activity, project: t.meta.project(), active: t.meta.id == self.threads.active }
            })
            .collect()
    }

    /// Before each frame: the strip's rows and the status-bar summary.
    pub(crate) fn threads_before_render(&mut self) -> Option<(usize, usize)> {
        if self.chat.visible {
            let id = self.threads.active;
            if let Some(m) = self.threads.meta_mut(id) {
                m.unread = false;
            }
        }
        let rows = self.threads_rows();
        // History marks the conversations open now.
        if self.chat.threads_ui.history.is_some() {
            let open: std::collections::HashSet<String> = self.threads.list.iter().filter_map(|t| match &t.parked {
                Some(p) => p.session.session_id(),
                None => self.claude.session_id(),
            }).collect();
            if let Some(v) = self.chat.threads_ui.history.as_mut() {
                v.open = open;
            }
        }
        let working = rows.iter().filter(|r| r.status == Status::Working).count();
        let waiting = rows.iter().filter(|r| r.status == Status::Waiting).count();
        let behind = rows.iter().any(|r| !r.active && matches!(r.status, Status::Working | Status::Waiting));
        self.chat.threads_ui.rows = if rows.len() > 1 || self.chat.threads_ui.rename.is_some() { rows } else { Vec::new() };
        (working + waiting > 0 && (!self.chat.visible || behind)).then_some((working, waiting))
    }

    /// After each frame: the scroll the renderer chose to show a find match.
    pub(crate) fn threads_after_render(&mut self) {
        if let Some(s) = self.renderer.as_mut().and_then(|r| r.threads_draw.scroll.take()) {
            self.chat.scroll_lines = s;
        }
    }

    // ---- notifications ----

    /// The title of a notification about the conversation in front:
    /// the project, and the conversation when there are several.
    pub(crate) fn threads_notify_title(&self, project: &str) -> String {
        if self.threads.list.len() > 1 {
            format!("{project} \u{b7} {}", self.threads.title(self.threads.front))
        } else {
            project.to_string()
        }
    }

    // ---- sleep ----

    /// Put conversation `id`'s CLI to sleep (`auto`: by the idle policy).
    pub(crate) fn threads_sleep(&mut self, id: u64, auto: bool) -> bool {
        let r = self.threads_as(id, |app| {
            if app.chat.streaming || app.chat.asks.values().any(|a| a.state == ai::AskState::Pending) || app.chat.extra.form_pending() {
                return None;
            }
            let freed = app.claude.pid().map(|p| crate::resources::subtree_footprint(p as i32)).unwrap_or(0);
            app.claude.sleep().then_some(freed)
        });
        match r.flatten() {
            Some(freed) => {
                if id == self.threads.front {
                    // The meter's own row for the one in front.
                    self.res.claude_asleep = Some(crate::resources::Sleeper { since: Instant::now(), freed, auto, name: "Claude Code CLI".into() });
                } else if let Some(m) = self.threads.meta_mut(id) {
                    m.asleep = Some((Instant::now(), freed, auto));
                }
                tracing::info!("threads: conversation {id} asleep ({} KB freed, auto {auto})", freed / 1024);
                true
            }
            None => false,
        }
    }

    /// Idle conversations sleep like idle language servers (`lsp_sleep_minutes`):
    /// any not in front (or all, with the panel hidden) whose CLI has said
    /// and been sent nothing for that long, with no turn or approval open.
    pub(crate) fn threads_auto_sleep(&mut self, after: std::time::Duration) {
        if after.is_zero() {
            return;
        }
        let ids: Vec<u64> = self
            .threads
            .list
            .iter()
            .filter(|t| {
                let (chat, session) = match &t.parked {
                    Some(p) => (&p.chat, &p.session),
                    None => (&self.chat, &self.claude),
                };
                let shown = t.parked.is_none() && self.chat.visible;
                !shown && session.pid().is_some() && session.quiet_for() >= after && status_of(chat, session, false) == Status::Idle
            })
            .map(|t| t.meta.id)
            .collect();
        for id in ids {
            self.threads_sleep(id, true);
        }
    }

    /// Parked conversations' CLIs: `(conversation, pid, title)`.
    pub(crate) fn threads_pids(&self) -> Vec<(u64, u32, String)> {
        self.threads.list.iter().filter_map(|t| Some((t.meta.id, t.parked.as_ref()?.session.pid()?, t.meta.title.clone()))).collect()
    }

    // ---- edited files of parked conversations ----

    /// The Timeline reported changes: parked conversations pick theirs up.
    pub(crate) fn threads_edits_sync_parked(&mut self) {
        if self.threads.bg {
            return;
        }
        let ids: Vec<u64> = self.threads.list.iter().filter(|t| t.parked.as_ref().is_some_and(|p| !p.chat.extra.edits.turns.is_empty())).map(|t| t.meta.id).collect();
        for id in ids {
            self.threads_as(id, |app| app.chat_edits_sync());
        }
    }

    /// The Timeline answered a recount: for whichever conversation asked.
    pub(crate) fn threads_edits_owner(&self, seq: u64) -> Option<u64> {
        self.threads.list.iter().find(|t| t.parked.as_ref().is_some_and(|p| p.chat.extra.edits.seq() == seq)).map(|t| t.meta.id)
    }

    /// The explorer moved `old` to `new`: parked conversations' edited files follow.
    pub(crate) fn threads_edits_moved(&mut self, old: &Path, new: &Path) {
        for p in self.threads.list.iter_mut().filter_map(|t| t.parked.as_mut()) {
            for f in p.chat.extra.edits.files.iter_mut().filter(|f| f.path.starts_with(old)) {
                f.moved_to = Some(new.join(f.path.strip_prefix(old).unwrap_or(Path::new(""))));
            }
        }
    }

    // ---- transcripts ----

    /// Read the front conversation's saved transcript back (restored or
    /// resumed); shown when it arrives (`ClaudeTranscript`).
    pub(crate) fn threads_load_transcript(&mut self) {
        let conv = self.threads.front;
        let Some(id) = self.claude.session_id() else { return };
        if let Some(m) = self.threads.meta_mut(conv) {
            m.loaded = true;
        }
        let root = self.threads.meta(conv).and_then(|m| m.cwd.clone()).unwrap_or_else(|| self.workspace_root.clone());
        let proxy = self.proxy.clone();
        let _ = std::thread::Builder::new().name("ide2-claude-history".into()).spawn(move || {
            let entries = claude_cli::load_transcript(&root, &id);
            let _ = proxy.send_event(UserEvent::ClaudeConv { conv, ev: Box::new(UserEvent::ClaudeTranscript { id, entries }) });
        });
    }

    /// Continue stored conversation `id` (of `cwd`'s project when not this
    /// one) as a live conversation: the open one that has it, else the
    /// empty one in front, else a new one.
    pub(crate) fn threads_resume(&mut self, id: String, title: String, cwd: Option<PathBuf>) {
        let cwd = cwd.filter(|c| claude_cli::project_slug(c) != claude_cli::project_slug(&self.workspace_root));
        let open = self.threads.list.iter().find(|t| match &t.parked {
            Some(p) => p.session.session_id().as_deref() == Some(id.as_str()),
            None => self.claude.session_id().as_deref() == Some(id.as_str()),
        });
        if let Some(t) = open {
            let tid = t.meta.id;
            self.threads_switch(tid);
            self.chat.visible = true;
            return;
        }
        self.threads_new();
        let conv = self.threads.front;
        self.claude.set_cwd(cwd.clone());
        self.chat_extras_reset();
        self.chat.messages.clear();
        self.chat.tools.clear();
        self.chat.asks.clear();
        self.chat.cards.clear();
        self.chat.shots.clear();
        self.chat.streaming = false;
        self.chat.scroll_lines = 0;
        self.claude.resume(&id);
        self.chat.messages.push(ai::ChatMessage { role: ai::ChatRole::System, content: format!("Loading \u{201c}{title}\u{201d}…") });
        if let Some(m) = self.threads.meta_mut(conv) {
            m.title = title;
            m.named = false;
            m.cwd = cwd;
        }
        self.threads_load_transcript();
        self.request_redraw();
    }

    // ---- persistence ----

    /// What is kept of each open conversation across restarts.
    fn threads_snapshot(&self) -> Saved {
        let one = |t: &Thread, chat: &ai::ChatPanel, session: &claude_cli::ClaudeSession| {
            let draft = match chat.extra.editing {
                Some(_) => chat.extra.stash_text(),
                None => chat.input.clone(),
            };
            SavedThread {
                // A CLI that was only started (nothing said) has nothing to resume.
                session: session.session_id().filter(|_| !chat.messages.is_empty() || !t.meta.loaded),
                title: t.meta.title.clone(),
                named: t.meta.named,
                created: t.meta.created,
                activity: t.meta.activity,
                cwd: t.meta.cwd.clone(),
                draft,
                queue: chat.extra.queue.iter().map(|q| SavedQueued { text: q.text.clone(), images: q.images.iter().map(|i| SavedImage { name: i.name.clone(), media_type: i.media_type.clone(), data: i.data.clone(), width: i.width, height: i.height }).collect() }).collect(),
                model: chat.claude_model.clone(),
                mode: chat.claude_mode.clone(),
                effort: chat.claude_effort.clone(),
            }
        };
        let threads = self
            .threads
            .list
            .iter()
            .map(|t| match &t.parked {
                Some(p) => one(t, &p.chat, &p.session),
                None => one(t, &self.chat, &self.claude),
            })
            .collect();
        Saved { active: self.threads.index(self.threads.active).unwrap_or(0), collapsed: self.chat.threads_ui.collapsed, threads }
    }

    /// Keep the open conversations for the next start (with the session).
    pub(crate) fn threads_save(&self) {
        let snap = self.threads_snapshot();
        // Nothing worth keeping: one empty conversation.
        let empty = snap.threads.len() == 1 && snap.threads[0].session.is_none() && snap.threads[0].draft.trim().is_empty() && snap.threads[0].queue.is_empty();
        let key = self.workspace_root.to_string_lossy().to_string();
        let json = if empty { String::new() } else { serde_json::to_string(&snap).unwrap_or_default() };
        if *self.threads.saved.borrow() == json {
            return;
        }
        let mut all = load_all();
        if empty {
            if all.remove(&key).is_none() {
                *self.threads.saved.borrow_mut() = json;
                return;
            }
        } else {
            all.insert(key, snap);
        }
        if let Ok(text) = serde_json::to_string_pretty(&all) {
            let p = threads_path();
            if let Some(dir) = p.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            if std::fs::write(&p, text).is_ok() {
                *self.threads.saved.borrow_mut() = json;
            }
        }
    }

    /// Bring back the conversations open when the window last closed: each
    /// with its draft and queue (held: nothing is sent until the user says
    /// so). True when there was something to restore.
    pub(crate) fn threads_restore(&mut self) -> bool {
        // A click on a notification shows its conversation.
        let proxy = std::sync::Mutex::new(self.proxy.clone());
        crate::notify::on_click(Box::new(move |tag| {
            if let Some(conv) = tag.strip_prefix('c').and_then(|n| n.parse::<u64>().ok()) {
                if let Ok(p) = proxy.lock() {
                    let _ = p.send_event(UserEvent::ThreadsFocus { conv });
                }
            }
        }));
        let key = self.workspace_root.to_string_lossy().to_string();
        let Some(saved) = load_all().remove(&key) else { return false };
        if saved.threads.is_empty() {
            return false;
        }
        let mut list = Vec::new();
        let mut front: Option<(ai::ChatPanel, claude_cli::ClaudeSession)> = None;
        let active = saved.active.min(saved.threads.len() - 1);
        for (i, st) in saved.threads.into_iter().enumerate() {
            let id = if i == 0 { FIRST } else { self.threads.take_id() };
            let mut chat = ai::ChatPanel::new();
            chat.claude_model = st.model.clone();
            if claude_cli::MODES.iter().any(|(m, _, _)| *m == st.mode) {
                chat.claude_mode = st.mode.clone();
            }
            chat.claude_effort = st.effort.clone();
            chat.input = st.draft.clone();
            chat.input_field = FieldState::at_end(&chat.input);
            chat.extra.queue = st
                .queue
                .iter()
                .map(|q| crate::chat_extras::Queued { text: q.text.clone(), images: q.images.iter().map(|i| ai::ImageAttachment { name: i.name.clone(), media_type: i.media_type.clone(), data: i.data.clone(), width: i.width, height: i.height }).collect(), elements: Vec::new() })
                .collect();
            chat.extra.held = !chat.extra.queue.is_empty();
            let session = if i == 0 {
                // The window's first session (it holds the saved effort).
                std::mem::replace(&mut self.claude, claude_cli::ClaudeSession::for_conv(FIRST))
            } else {
                claude_cli::ClaudeSession::for_conv(id)
            };
            if !st.effort.is_empty() {
                session.set_effort(Some(&st.effort));
            }
            session.set_cwd(st.cwd.clone());
            if let Some(s) = &st.session {
                session.resume(s);
            }
            let meta = Meta { id, title: st.title.clone(), named: st.named, created: st.created, activity: st.activity, unread: false, cwd: st.cwd.clone(), loaded: st.session.is_none(), asleep: None };
            if i == active {
                front = Some((chat, session));
                list.push(Thread { meta, parked: None });
            } else {
                list.push(Thread { meta, parked: Some(Box::new(Parked { chat, session, review: Default::default() })) });
            }
        }
        let Some((chat, session)) = front else { return false };
        let active_id = list[active].meta.id;
        // Into the panel, keeping its own state.
        let mut chat = chat;
        swap_conversation(&mut self.chat, &mut chat);
        self.claude = session;
        self.threads.list = list;
        self.threads.active = active_id;
        self.threads.front = active_id;
        self.chat.threads_ui.collapsed = saved.collapsed;
        *self.threads.saved.borrow_mut() = serde_json::to_string(&self.threads_snapshot()).unwrap_or_default();
        if !self.threads.meta(active_id).is_some_and(|m| m.loaded) {
            self.threads_load_transcript();
        }
        tracing::info!("threads: restored {} conversation(s)", self.threads.list.len());
        true
    }

    // ---- test harness and dump ----

    /// `cmd threads:…` hooks: `new`, `add` (even beside an empty one), `switch:N` (by position, 0-based),
    /// `next`, `prev`, `close:N`, `rename:N:TITLE`, `send:N:TEXT` (send TEXT
    /// in conversation N without showing it), `find:TEXT`, `findnext`,
    /// `findprev`, `history`, `history:all`, `history:query:TEXT`,
    /// `history:open:I`, `history:delete:I`, `history:confirm:I`, `sleep:N`,
    /// `autosleep:SECS`, `warm`, `notify-click:N`, `save`, `collapse`.
    pub(crate) fn threads_hook(&mut self, rest: &str) {
        let (verb, arg) = rest.split_once(':').unwrap_or((rest, ""));
        let id_at = |app: &App, s: &str| -> Option<u64> { app.threads.list.get(s.parse::<usize>().ok()?).map(|t| t.meta.id) };
        match verb {
            "new" => self.threads_new(),
            "add" => self.threads_new_with(true),
            // Start the one in front over (what `/clear` does when idle; the
            // header's New button now opens a conversation beside it).
            "clear" => self.chat_new(),
            "switch" => {
                if let Some(id) = id_at(self, arg) {
                    self.threads_switch(id);
                    self.chat.visible = true;
                }
            }
            "next" => self.threads_cycle(1),
            "prev" => self.threads_cycle(-1),
            "close" => {
                if let Some(id) = id_at(self, arg) {
                    self.threads_close(id);
                }
            }
            "rename" => {
                let (n, title) = arg.split_once(':').unwrap_or((arg, ""));
                if let Some(id) = id_at(self, n) {
                    self.threads_rename_start(id);
                    if let Some(r) = self.chat.threads_ui.rename.as_mut() {
                        r.text = title.to_string();
                    }
                    self.threads_rename_commit();
                }
            }
            "send" => {
                let (n, text) = arg.split_once(':').unwrap_or((arg, ""));
                if let Some(id) = id_at(self, n) {
                    let text = text.to_string();
                    self.threads_as(id, |app| {
                        app.chat.input = text;
                        app.chat_send();
                    });
                }
            }
            "find" => {
                self.threads_find_open();
                if let Some(f) = self.chat.threads_ui.find.as_mut() {
                    f.query = arg.to_string();
                    f.field = FieldState::at_end(arg);
                }
            }
            "findnext" => self.threads_find_step(1),
            "findprev" => self.threads_find_step(-1),
            "sleep" => {
                if let Some(id) = id_at(self, arg) {
                    let ok = self.threads_sleep(id, false);
                    eprintln!("SCRIPT   threads sleep {id} -> {ok}");
                }
            }
            "autosleep" => self.threads_auto_sleep(std::time::Duration::from_secs(arg.parse().unwrap_or(1))),
            // Start the front conversation's CLI without sending anything
            // (memory measurements).
            "warm" => self.claude.warm_up(&self.proxy, &self.workspace_root, self.chat.claude_model.clone(), &self.chat.claude_mode.clone()),
            "notify-click" => {
                if let Some(id) = id_at(self, arg) {
                    let _ = self.proxy.send_event(UserEvent::ThreadsFocus { conv: id });
                }
            }
            "save" => self.threads_save(),
            "collapse" => self.chat.threads_ui.collapsed = !self.chat.threads_ui.collapsed,
            "history" => self.history_hook(arg),
            _ => eprintln!("SCRIPT ! unknown threads hook {rest:?}"),
        }
        self.request_redraw();
    }

    /// `STATE threads …` lines for `dump`.
    pub(crate) fn threads_state_lines(&self) -> Vec<String> {
        let rows = self.threads_rows();
        let mut out = vec![format!(
            "STATE threads: n={} active={} front={} debug_owner={:?} collapsed={} notified={:?}",
            rows.len(),
            self.threads.index(self.threads.active).unwrap_or(0),
            self.threads.front,
            self.threads.debug_owner,
            self.chat.threads_ui.collapsed,
            self.threads.notified
        )];
        for (i, t) in self.threads.list.iter().enumerate() {
            let (chat, session) = match &t.parked {
                Some(p) => (&p.chat, &p.session),
                None => (&self.chat, &self.claude),
            };
            let last = chat.messages.iter().rev().find(|m| m.role == ai::ChatRole::Assistant).map(|m| m.content.chars().take(60).collect::<String>()).unwrap_or_default();
            out.push(format!(
                "STATE thread[{i}] id={} title={:?} status={} unread={} pid={} session={:?} messages={} streaming={} asks_pending={} queue={:?} held={} draft={:?} mode={} model={:?} effort={} edits={} cwd={:?} asleep={} awake={} last={:?}",
                t.meta.id,
                t.meta.title,
                status_of(chat, session, t.meta.unread).label(),
                t.meta.unread,
                session.pid().is_some(),
                session.session_id(),
                chat.messages.len(),
                chat.streaming,
                chat.asks.values().filter(|a| a.state == ai::AskState::Pending).count(),
                chat.extra.queue.iter().map(|q| q.text.chars().take(40).collect::<String>()).collect::<Vec<_>>(),
                chat.extra.held,
                chat.input,
                chat.claude_mode,
                chat.claude_model,
                chat.claude_effort,
                chat.extra.edits.files.len(),
                t.meta.cwd,
                t.meta.asleep.is_some(),
                chat.extra.awake.is_some(),
                last.replace('\n', " ")
            ));
        }
        if let Some(f) = &self.chat.threads_ui.find {
            let (total, cur) = self.renderer.as_ref().map(|r| (r.threads_draw.total, r.threads_draw.current)).unwrap_or((0, 0));
            out.push(format!("STATE threads find: query={:?} focused={} total={total} current={} scroll={}", f.query, f.focused, if total > 0 { cur + 1 } else { 0 }, self.chat.scroll_lines));
        }
        if let Some(r) = &self.chat.threads_ui.rename {
            out.push(format!("STATE threads rename: id={} text={:?}", r.id, r.text));
        }
        out.extend(self.history_state_lines());
        out
    }
}

/// A transcript as Markdown: who said what, tool calls and their outcome,
/// approvals and answers, in order.
pub fn transcript_markdown(chat: &ai::ChatPanel, title: &str) -> String {
    let mut out = format!("# {title}\n\n_Claude conversation, exported {}_\n", crate::timeline::fmt_when(now_ms(), now_ms()));
    let mut last: Option<ai::ChatRole> = None;
    for (i, m) in chat.messages.iter().enumerate() {
        match m.role {
            ai::ChatRole::User => {
                out.push_str(&format!("\n## You\n\n{}\n", m.content.trim()));
            }
            ai::ChatRole::Assistant => {
                if last != Some(ai::ChatRole::Assistant) {
                    out.push_str("\n## Claude\n");
                }
                out.push_str(&format!("\n{}\n", m.content.trim()));
            }
            ai::ChatRole::System => {
                let t = m.content.trim();
                if !t.is_empty() {
                    out.push_str(&format!("\n_{t}_\n"));
                }
            }
            ai::ChatRole::Tool => {
                if let Some(a) = chat.asks.get(&i) {
                    let state = match a.state {
                        ai::AskState::Allowed => "allowed",
                        ai::AskState::AlwaysAllowed => "always allowed",
                        ai::AskState::Denied => "denied",
                        ai::AskState::Cancelled => "expired",
                        ai::AskState::Pending => "waiting",
                    };
                    out.push_str(&format!("\n> **Approval** {} {} — {state}\n", a.tool, a.summary));
                } else if let Some(c) = chat.tools.get(&i) {
                    let state = match c.status {
                        ai::ToolStatus::Done => "",
                        ai::ToolStatus::Running => " (running)",
                        ai::ToolStatus::Failed => " (failed)",
                    };
                    if c.name == "Thinking" {
                        out.push_str(&format!("\n> _Thinking:_ {}\n", c.output.trim().replace('\n', "\n> ")));
                    } else {
                        out.push_str(&format!("\n> **{}** {}{state}\n", c.name, c.summary));
                    }
                } else if let Some(f) = chat.extra.forms.get(&i) {
                    for (q, a) in f.summary() {
                        out.push_str(&format!("\n> **Question** {q}\n> **Answer** {a}\n"));
                    }
                } else if let Some(card) = chat.cards.get(&i) {
                    out.push_str(&format!("\n> **{}**\n", card.title));
                } else if let Some(s) = chat.shots.get(&i) {
                    out.push_str(&format!("\n> _[picture: {}]_\n", s.caption));
                } else {
                    out.push_str(&format!("\n> {}\n", m.content.trim()));
                }
            }
        }
        last = Some(m.role);
    }
    out
}

// ---------------------------------------------------------------- the file

#[derive(Serialize, Deserialize, Default)]
struct Saved {
    active: usize,
    #[serde(default)]
    collapsed: bool,
    threads: Vec<SavedThread>,
}

#[derive(Serialize, Deserialize, Default)]
struct SavedThread {
    session: Option<String>,
    title: String,
    #[serde(default)]
    named: bool,
    #[serde(default)]
    created: i64,
    #[serde(default)]
    activity: i64,
    #[serde(default)]
    cwd: Option<PathBuf>,
    #[serde(default)]
    draft: String,
    #[serde(default)]
    queue: Vec<SavedQueued>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    mode: String,
    #[serde(default)]
    effort: String,
}

#[derive(Serialize, Deserialize, Default)]
struct SavedQueued {
    text: String,
    #[serde(default)]
    images: Vec<SavedImage>,
}

#[derive(Serialize, Deserialize, Default)]
struct SavedImage {
    name: String,
    media_type: String,
    data: String,
    #[serde(default)]
    width: u32,
    #[serde(default)]
    height: u32,
}

fn threads_path() -> PathBuf {
    crate::settings::config_dir().join("chat-threads.json")
}

fn load_all() -> std::collections::HashMap<String, Saved> {
    std::fs::read_to_string(threads_path()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_come_from_the_first_line_typed() {
        assert_eq!(title_from_prompt("Fix the login bug\nmore detail").as_deref(), Some("Fix the login bug"));
        assert_eq!(title_from_prompt("Context: I'm editing `a.rs` (cursor at line 3).\n\nRename foo").as_deref(), Some("Rename foo"));
        assert_eq!(title_from_prompt("/compact"), None);
        assert_eq!(title_from_prompt("   \n  "), None);
        let long = "Refactor the configuration loader so that every setting is read from one place and validated before use";
        let t = title_from_prompt(long).unwrap();
        assert!(t.ends_with('…') && t.chars().count() <= 61, "{t}");
        assert!(!t.contains("validated"));
    }

    #[test]
    fn a_transcript_exports_as_markdown() {
        let mut c = ai::ChatPanel::new();
        c.messages.push(ai::ChatMessage { role: ai::ChatRole::User, content: "Fix it".into() });
        c.messages.push(ai::ChatMessage { role: ai::ChatRole::Tool, content: "Edit".into() });
        c.tools.insert(1, ai::ToolCard { id: "t".into(), name: "Edit".into(), summary: "app.py".into(), detail: Vec::new(), output: String::new(), status: ai::ToolStatus::Done, expanded: false });
        c.messages.push(ai::ChatMessage { role: ai::ChatRole::Assistant, content: "Done — **fixed**.".into() });
        c.messages.push(ai::ChatMessage { role: ai::ChatRole::System, content: "✓ Done in 1.0 s".into() });
        let md = transcript_markdown(&c, "Fix it");
        assert!(md.starts_with("# Fix it\n"));
        assert!(md.contains("## You\n\nFix it"));
        assert!(md.contains("> **Edit** app.py"));
        assert!(md.contains("## Claude\n\nDone — **fixed**."));
        assert!(md.contains("_✓ Done in 1.0 s_"));
    }

    #[test]
    fn ago_is_short() {
        assert_eq!(ago(0, 30_000), "now");
        assert_eq!(ago(0, 5 * 60_000), "5 m");
        assert_eq!(ago(0, 3 * 3_600_000), "3 h");
        assert_eq!(ago(0, 2 * 86_400_000), "2 d");
    }

    #[test]
    fn status_follows_the_conversation() {
        let s = claude_cli::ClaudeSession::new();
        let mut c = ai::ChatPanel::new();
        assert_eq!(status_of(&c, &s, false), Status::New);
        c.streaming = true;
        assert_eq!(status_of(&c, &s, false), Status::Working);
        c.asks.insert(0, ai::PermissionAsk { request_id: "r".into(), tool: "Bash".into(), summary: String::new(), detail: Vec::new(), input: Value::Null, suggestion: None, state: ai::AskState::Pending });
        assert_eq!(status_of(&c, &s, false), Status::Waiting);
        c.asks.clear();
        c.streaming = false;
        assert_eq!(status_of(&c, &s, true), Status::Unread);
        s.resume("abc");
        assert_eq!(status_of(&c, &s, false), Status::Asleep);
    }

    #[test]
    fn swapping_keeps_the_panel_state() {
        let mut front = ai::ChatPanel::new();
        front.visible = true;
        front.focused = true;
        front.input = "mine".into();
        front.prompt_history.push("earlier".into());
        let mut parked = ai::ChatPanel::new();
        parked.input = "theirs".into();
        parked.streaming = true;
        swap_conversation(&mut front, &mut parked);
        assert_eq!(front.input, "theirs");
        assert!(front.streaming && front.visible && front.focused);
        assert_eq!(front.prompt_history, vec!["earlier".to_string()]);
        assert_eq!(parked.input, "mine");
        assert!(!parked.streaming);
    }

    #[test]
    fn request_ids_carry_their_conversation() {
        let t = claude_cli::tag_request(7, "stubreq-1");
        assert_eq!(claude_cli::request_conv(&t), Some((7, "stubreq-1")));
        assert_eq!(claude_cli::request_conv("stubreq-1"), None);
        assert_eq!(claude_cli::request_conv("harness:3"), None);
        assert_eq!(claude_cli::tag_request(0, "x"), "x");
    }

    #[test]
    fn saved_threads_round_trip() {
        let s = Saved { active: 1, collapsed: true, threads: vec![SavedThread { session: Some("s1".into()), title: "A".into(), draft: "half".into(), queue: vec![SavedQueued { text: "q1".into(), images: Vec::new() }], ..Default::default() }, SavedThread::default()] };
        let j = serde_json::to_string(&s).unwrap();
        let back: Saved = serde_json::from_str(&j).unwrap();
        assert_eq!(back.active, 1);
        assert_eq!(back.threads[0].queue[0].text, "q1");
        assert_eq!(back.threads[0].draft, "half");
        // Older files without the newer fields still load.
        let old: Saved = serde_json::from_str(r#"{"active":0,"threads":[{"session":null,"title":"x"}]}"#).unwrap();
        assert_eq!(old.threads[0].title, "x");
    }
}
