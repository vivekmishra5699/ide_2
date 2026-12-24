//! The inline assistant (⌘I).
//!
//! In the editor: a prompt field opens above the selection (or the
//! enclosing function, found with tree-sitter, or the caret line; at an
//! empty line it writes there). Enter sends the instruction, the text, the
//! lines around it, the file's language and path to a one-shot `claude -p`
//! (the local CLI on the owner's subscription; no tools, no session, a
//! system prompt that asks for the replacement text only). The answer
//! streams into the buffer in place and shows as a diff against the
//! original: removed lines as an `InlineBlock`, added lines tinted. Accept
//! (Enter / ⌘↵) makes the whole thing one undo step; Reject (Esc) puts the
//! original back and leaves nothing in the undo history; Retry asks again
//! (the answers can be cycled); editing the prompt and pressing Enter asks
//! anew. Esc while it streams stops it. An error or a refusal leaves the
//! buffer as it was and shows the message in the field.
//!
//! Files matching `inline_completions_disabled_globs` (`.env`, keys…) are
//! refused. What goes out is capped (`MAX_REQUEST`) and can be shown in
//! Output › Claude Inline ("What was sent").
//!
//! In a focused terminal the same key asks for a shell command (the
//! terminal's directory and shell are named in the request); it is typed at
//! the prompt and never run: the user presses Enter.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use ide_buffer::anchor::{Anchor, Bias};

use crate::commands::KeyInput;
use crate::field::{FieldEvent, FieldState};
use crate::hunks::{self, BlockButton, BlockField, InlineBlock};
use crate::renderer::OverlayHit;
use crate::{App, ToastKind, UserEvent};

/// The block source tag on `OpenFile::inline_blocks`.
pub const BLOCK_SOURCE: &str = "assist";
/// Most text sent in one request (instruction, code, context).
pub const MAX_REQUEST: usize = 24 * 1024;
/// Lines of context on each side of the text, at most.
const CONTEXT_LINES: usize = 60;
const HISTORY_MAX: usize = 50;

const SYSTEM_PROMPT: &str = "You are the inline code assistant of a code editor. You receive an instruction, a file's path and language, and a region of the file marked with <rewrite> tags (or an <insert_here/> mark), with the lines around it (<before>, <after>) for context only. Your reply replaces the whole <rewrite> region, so write out the complete new version of it: every line of it, the unchanged ones too, with the instruction applied to that region only. Reply with ONLY that text, exactly as it should appear in the file: no explanations, no Markdown, no code fences, no surrounding quotes, and none of the context lines. Keep the file's indentation and style. If the instruction asks a question about the code, answer it as a comment in the file's comment syntax placed above the code, followed by the code unchanged. If you cannot do it, reply with one line that starts with ERROR: and says why. You never use tools.";

const TERMINAL_PROMPT: &str = "You write shell commands for a terminal on macOS. Reply with ONLY the command line, on one line (use && or ; or \\ continuations if several steps are needed): no explanations, no Markdown, no code fences, no leading $ prompt. If the request is unclear or unsafe, reply with one line that starts with ERROR: and says why. You never use tools.";

/// Things that arrive off the UI thread: Timeline snapshots for the
/// per-hunk review (`agent_review.rs`), and the assistant's answer.
#[derive(Debug, Clone)]
pub enum AssistEvent {
    Blobs(Vec<(String, Option<String>)>),
    Text { run: u64, text: String },
    Done { run: u64, result: Result<String, String> },
}

/// Buttons and fields of the assistant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AssistHit {
    Field,
    Send,
    Stop,
    Accept,
    Reject,
    Retry,
    EditPrompt,
    ShowSent,
    /// Show the next of the answers so far.
    Alternative,
    Close,
    TermField,
    TermClose,
    /// "Fix with Claude" on the hover's `n`-th problem.
    FixProblem(u8),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// The instruction is being typed.
    Prompt,
    Streaming,
    /// The answer is in the buffer, waiting for Accept or Reject.
    Done,
}

/// A running `claude -p`: cancel kills it.
#[derive(Clone, Default)]
pub struct Job {
    child: Arc<Mutex<Option<std::process::Child>>>,
    cancelled: Arc<AtomicBool>,
}

impl Job {
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        if let Some(mut c) = self.child.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }
}

/// The assistant at work in one buffer.
pub struct Session {
    pub buffer_id: u64,
    pub path: PathBuf,
    /// The region: its ends follow edits made before the answer arrives.
    start: Anchor,
    end: Anchor,
    /// The region's text before the answer.
    pub original: String,
    /// Nothing to rewrite: write at an empty line.
    pub generate: bool,
    pub prompt: String,
    pub field: FieldState,
    pub focused: bool,
    pub phase: Phase,
    pub status: String,
    pub error: bool,
    /// The instruction the answer in the buffer answers.
    pub asked: String,
    /// The whole request as sent (Output › Claude Inline).
    pub sent: String,
    /// Undo history mark before the answer's first edit.
    mark: Option<usize>,
    /// Buffer version after our last edit (anything else: someone typed).
    version: u64,
    run: u64,
    job: Option<Job>,
    hist: Option<usize>,
    /// Answers so far (Retry adds one), and the one in the buffer.
    pub answers: Vec<String>,
    pub shown: usize,
    pub model: String,
}

/// The assistant over a terminal.
pub struct TermSession {
    pub term_id: u32,
    pub prompt: String,
    pub field: FieldState,
    pub phase: Phase,
    pub status: String,
    pub error: bool,
    pub sent: String,
    run: u64,
    job: Option<Job>,
    hist: Option<usize>,
}

#[derive(Default)]
pub struct InlineAssist {
    pub editor: Option<Session>,
    pub term: Option<TermSession>,
    history: Vec<String>,
    run: u64,
    /// The terminal field as the renderer draws it.
    term_view: Option<BlockField>,
    /// What test runs would have typed into a terminal.
    pub typed: Vec<String>,
}

impl InlineAssist {
    pub fn term_field(&self) -> Option<&BlockField> {
        self.term_view.as_ref()
    }
}

// ---------------------------------------------------------------- the reply

/// The model's answer as text for the file: code fences and a stray
/// preamble taken off. `Err` for a refusal (`ERROR: …`). While streaming
/// (`done == false`) only what is certain is returned.
pub fn clean_reply(s: &str, done: bool) -> Result<String, String> {
    let t = s.trim_start_matches(['\n', '\r']);
    if let Some(e) = t.trim_start().strip_prefix("ERROR:") {
        return Err(e.trim().lines().next().unwrap_or("Claude could not do it").to_string());
    }
    if !done && "ERROR:".starts_with(t.trim_start()) && !t.trim().is_empty() {
        return Ok(String::new());
    }
    let lines: Vec<&str> = t.split_inclusive('\n').collect();
    let fence = |l: &str| l.trim_start().starts_with("```");
    // A fenced block somewhere: its inside (prose around it is dropped).
    if let Some(open) = lines.iter().position(|l| fence(l)) {
        if open + 1 > lines.len() || (!done && !lines[open].ends_with('\n')) {
            return Ok(String::new());
        }
        let body = &lines[open + 1..];
        let close = body.iter().position(|l| fence(l)).unwrap_or(body.len());
        let mut out: String = body[..close].concat();
        if close == body.len() && !done {
            // A closing fence may be on its way: hold back a partial line
            // that could be one.
            if let Some(last) = out.rsplit_inclusive_last() {
                if "```".starts_with(last.trim()) || last.trim_start().starts_with("```") {
                    out.truncate(out.len() - last.len());
                }
            }
        }
        return Ok(out);
    }
    if !done && (t.trim_start().starts_with('`') && "```".starts_with(t.trim())) {
        return Ok(String::new());
    }
    Ok(t.to_string())
}

trait LastLine {
    fn rsplit_inclusive_last(&self) -> Option<&str>;
}

impl LastLine for String {
    /// The last line if it has no newline yet.
    fn rsplit_inclusive_last(&self) -> Option<&str> {
        if self.is_empty() || self.ends_with('\n') {
            return None;
        }
        Some(self.rsplit('\n').next().unwrap_or(self))
    }
}

/// The answer as the region's new text: a trailing newline exactly when
/// the region had one.
fn fit_ending(mut t: String, original: &str) -> String {
    let want = original.ends_with('\n');
    while t.ends_with("\n\n") && want {
        t.pop();
    }
    match (want, t.ends_with('\n')) {
        (true, false) if !t.is_empty() => t.push('\n'),
        (false, true) => {
            while t.ends_with('\n') {
                t.pop();
            }
        }
        _ => {}
    }
    t
}

/// The shell command in a reply: one line, no `$ `.
pub fn clean_command(s: &str) -> Result<String, String> {
    let t = clean_reply(s, true)?;
    let t = t.trim().trim_start_matches("$ ").trim().to_string();
    if t.is_empty() {
        return Err("Claude returned no command".into());
    }
    Ok(t)
}

/// The request for the editor: instruction, where, the text and the lines
/// around it, capped at `MAX_REQUEST` (context goes first).
pub fn build_request(instruction: &str, rel: &str, lang: &str, before: &str, region: &str, after: &str, generate: bool) -> Result<String, String> {
    let head = format!("File: {rel}\nLanguage: {lang}\nInstruction: {}\n\n", instruction.trim());
    let (open, close, tail) = if generate {
        ("<insert_here/>", "", "Reply with the text to insert at <insert_here/> only.")
    } else {
        ("<rewrite>\n", "</rewrite>\n", "Reply with the complete new text of the <rewrite> region (all of its lines, changed or not) and nothing else.")
    };
    let fixed = head.len() + region.len() + open.len() + close.len() + tail.len() + 40;
    if fixed > MAX_REQUEST {
        return Err(format!("The text is too long for the inline assistant ({} KB; the limit is {} KB). Select less.", (fixed + 1023) / 1024, MAX_REQUEST / 1024));
    }
    // Context: as many lines as fit, nearest first.
    let budget = MAX_REQUEST - fixed;
    let mut b_lines: Vec<&str> = before.split_inclusive('\n').collect();
    let mut a_lines: Vec<&str> = after.split_inclusive('\n').collect();
    b_lines.reverse();
    let (mut bk, mut ak, mut used) = (0usize, 0usize, 0usize);
    loop {
        let mut took = false;
        if bk < b_lines.len() && bk < CONTEXT_LINES && used + b_lines[bk].len() <= budget / 2 + budget / 4 {
            used += b_lines[bk].len();
            bk += 1;
            took = true;
        }
        if ak < a_lines.len() && ak < CONTEXT_LINES && used + a_lines[ak].len() <= budget {
            used += a_lines[ak].len();
            ak += 1;
            took = true;
        }
        if !took {
            break;
        }
    }
    b_lines.truncate(bk);
    b_lines.reverse();
    a_lines.truncate(ak);
    let mut out = head;
    out.push_str("<before>\n");
    out.push_str(&b_lines.concat());
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str("</before>\n");
    out.push_str(open);
    out.push_str(region);
    if !generate && !region.ends_with('\n') && !region.is_empty() {
        out.push('\n');
    }
    out.push_str(close);
    if generate {
        out.push('\n');
    }
    out.push_str("<after>\n");
    out.push_str(&a_lines.concat());
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str("</after>\n\n");
    out.push_str(tail);
    Ok(out)
}

/// Start `claude -p` with `system` and `prompt`; `on_text` gets the answer
/// so far as it streams, `on_done` the end. Both run on the job's thread.
fn start_claude(job: &Job, root: &Path, model: &str, system: &str, prompt: String, on_text: impl Fn(String) + Send + 'static, on_done: impl FnOnce(Result<String, String>) + Send + 'static) -> Result<(), String> {
    let bin = crate::git_cli::claude_bin();
    let mut cmd = Command::new(&bin);
    cmd.args(["-p", "--model", model, "--output-format", "stream-json", "--verbose", "--include-partial-messages", "--no-session-persistence", "--strict-mcp-config", "--tools", "", "--system-prompt", system])
        .current_dir(root)
        .env_remove("CLAUDECODE")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| format!("Could not start {bin}: {e}"))?;
    if let Some(mut sin) = child.stdin.take() {
        std::thread::spawn(move || {
            let _ = sin.write_all(prompt.as_bytes());
        });
    }
    let stdout = child.stdout.take().ok_or("no stdout")?;
    let mut stderr = child.stderr.take();
    *job.child.lock().unwrap_or_else(|e| e.into_inner()) = Some(child);
    let job = job.clone();
    std::thread::Builder::new()
        .name("ide2-inline-assist".into())
        .spawn(move || {
            use std::io::BufRead;
            let mut text = String::new();
            let mut final_text: Option<String> = None;
            let mut error: Option<String> = None;
            for line in std::io::BufReader::new(stdout).lines().map_while(Result::ok) {
                let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) else { continue };
                match v["type"].as_str().unwrap_or("") {
                    "stream_event" => {
                        let ev = &v["event"];
                        if ev["type"] == "content_block_delta" && ev["delta"]["type"] == "text_delta" {
                            text.push_str(ev["delta"]["text"].as_str().unwrap_or(""));
                            on_text(text.clone());
                        }
                    }
                    "result" => {
                        if v["is_error"].as_bool().unwrap_or(false) {
                            error = Some(v["result"].as_str().unwrap_or("Claude failed").to_string());
                        } else if let Some(r) = v["result"].as_str() {
                            final_text = Some(r.to_string());
                        }
                    }
                    _ => {}
                }
            }
            let mut err_text = String::new();
            if let Some(e) = stderr.as_mut() {
                let _ = e.read_to_string(&mut err_text);
            }
            let reaped = job.child.lock().unwrap_or_else(|e| e.into_inner()).take().map(|mut c| c.wait().ok());
            let result = if job.is_cancelled() || reaped.is_none() {
                Err("Cancelled".into())
            } else if let Some(e) = error {
                Err(e)
            } else {
                let t = final_text.unwrap_or(text);
                if t.trim().is_empty() {
                    Err(err_text.lines().find(|l| !l.trim().is_empty()).unwrap_or("Claude returned nothing").trim().to_string())
                } else {
                    Ok(t)
                }
            };
            on_done(result);
        })
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// The language's name for the request.
fn language_name(path: &Path) -> String {
    if let Some(l) = crate::syntax::Lang::from_path(path) {
        return format!("{l:?}");
    }
    path.extension().and_then(|e| e.to_str()).map(|e| e.to_string()).unwrap_or_else(|| "plain text".into())
}

// ---------------------------------------------------------------- App glue

impl App {
    fn assist_view_index(&self, buffer_id: u64) -> Option<usize> {
        self.files.iter().position(|f| f.editor.buffer.id.0 == buffer_id)
    }

    /// ⌘I: open the field (in the editor, or over a focused terminal); with
    /// one already open, give it the keyboard.
    pub(crate) fn inline_assist_open(&mut self, preset: Option<String>) {
        if self.terminal_focused && self.terminal_visible && preset.is_none() {
            self.assist_term_open();
            return;
        }
        // The work-tree diff's right side is the file: the assistant works
        // in the file's own tab, with the same selection (`diff_tab.rs`).
        if self.diff_tab_editable(self.active_idx) {
            self.diff_tab_reveal_file();
        }
        let i = self.active_idx;
        let f = &self.files[i];
        if !f.is_doc() {
            self.toast(ToastKind::Info, "The inline assistant works in a file's text (not in a diff or a picture)");
            return;
        }
        if !f.untitled && crate::inline_policy::is_excluded(&f.path, &self.workspace_root, &self.settings_for(&f.path).inline_completions_disabled_globs) {
            let name = f.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            self.toast(ToastKind::Error, format!("The inline assistant is off for {name}: it matches inline_completions_disabled_globs (secrets such as .env files and keys are never sent to Claude)."));
            return;
        }
        let buffer_id = f.editor.buffer.id.0;
        let name = f.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        if let Some(s) = self.assist.editor.as_mut() {
            if s.buffer_id == buffer_id {
                s.focused = true;
                if let Some(p) = preset {
                    s.prompt = p;
                    s.field = FieldState::at_end(&s.prompt);
                }
                self.assist_blocks();
                return;
            }
            // Another view's (another file, or the other pane of a split):
            // one answer at a time. One still being written, or waiting for
            // Accept / Reject, is never accepted behind the user's back.
            if s.mark.is_some() || s.phase == Phase::Streaming {
                let other = s.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                let same = s.path == self.files[i].path;
                self.toast(
                    ToastKind::Info,
                    format!("Claude's inline answer in {other}{} is still open: accept or reject it first", if same { " (the other view)" } else { "" }),
                );
                return;
            }
            // Only the field was open there: it closes, leaving no trace.
            self.assist_reject();
        }
        let f = &self.files[i];
        // One region at a time: several cursors would each need an answer.
        if f.editor.buffer.selections.all().len() > 1 {
            self.toast(ToastKind::Info, "The inline assistant works on one selection: Esc keeps a single cursor, then ⌘I");
            return;
        }
        // A file the editor cannot write: the answer could never be saved.
        if !f.untitled && std::fs::metadata(&f.path).is_ok_and(|m| m.permissions().readonly()) {
            self.toast(ToastKind::Info, format!("{name} is read-only on disk: the inline assistant does not change it"));
            return;
        }
        let buf = &f.editor.buffer;
        let sel = *buf.selections.primary();
        let (mut a, mut b);
        let mut generate = false;
        if !sel.is_empty() {
            // Whole lines: from the first line's start to after the last.
            let (l0, _) = buf.offset_to_line_col(sel.start());
            let (mut l1, c1) = buf.offset_to_line_col(sel.end());
            if c1 == 0 && l1 > l0 {
                l1 -= 1;
            }
            a = buf.line_col_to_offset(l0, 0).unwrap_or(0);
            b = buf.line_col_to_offset(l1 + 1, 0).unwrap_or(buf.len_chars());
        } else {
            let (line, _) = buf.offset_to_line_col(sel.head);
            let text = buf.line(line).unwrap_or_default();
            a = buf.line_col_to_offset(line, 0).unwrap_or(0);
            if text.trim().is_empty() {
                // An empty line: write here.
                generate = true;
                b = a + text.trim_end_matches(['\n', '\r']).chars().count();
            } else {
                b = buf.line_col_to_offset(line + 1, 0).unwrap_or(buf.len_chars());
                // The enclosing function, when tree-sitter finds one.
                if let Some(lang) = crate::syntax::Lang::from_path(&f.path) {
                    let all = buf.text();
                    let nodes = crate::vim_app::syntax_nodes(lang, &all, ide_editor::vim::SyntaxKind::Function);
                    if let Some(n) = nodes.iter().filter(|n| n.start <= sel.head && sel.head <= n.end).min_by_key(|n| n.end - n.start) {
                        let (l0, _) = buf.offset_to_line_col(n.start);
                        let (l1, _) = buf.offset_to_line_col(n.end.saturating_sub(1).max(n.start));
                        a = buf.line_col_to_offset(l0, 0).unwrap_or(a);
                        b = buf.line_col_to_offset(l1 + 1, 0).unwrap_or(buf.len_chars());
                    }
                }
            }
        }
        let original = buf.rope().slice(a..b).to_string();
        let start = buf.anchor_at(a, Bias::Left);
        let end = buf.anchor_at(b, Bias::Right);
        let path = f.path.clone();
        let prompt = preset.unwrap_or_default();
        let field = FieldState::at_end(&prompt);
        let n_lines = original.lines().count().max(1);
        let status = if generate { "Describe what to write here · Enter sends · Esc closes".to_string() } else { format!("Rewrite {n_lines} line{} · Enter sends · Esc closes · ↑ earlier prompts", if n_lines == 1 { "" } else { "s" }) };
        self.assist.editor = Some(Session {
            buffer_id,
            path,
            start,
            end,
            original,
            generate,
            prompt,
            field,
            focused: true,
            phase: Phase::Prompt,
            status,
            error: false,
            asked: String::new(),
            sent: String::new(),
            mark: None,
            version: buf.version(),
            run: 0,
            job: None,
            hist: None,
            answers: Vec::new(),
            shown: 0,
            model: self.user_settings.inline_assist_model.clone(),
        });
        // The field sits above the region's first line: keep it on screen.
        let first = self.files[i].editor.buffer.offset_to_line_col(a).0 as u32;
        let vp = &mut self.files[i].editor.viewport;
        if first < vp.top_line {
            vp.set_top(first, 0);
        }
        self.assist_blocks();
        self.sync_viewport();
        self.request_redraw();
    }

    /// The region's offsets now.
    fn assist_region(&self) -> Option<(usize, usize, usize)> {
        let s = self.assist.editor.as_ref()?;
        let i = self.assist_view_index(s.buffer_id)?;
        let buf = &self.files[i].editor.buffer;
        let a = buf.resolve(s.start);
        let b = buf.resolve(s.end).max(a);
        Some((i, a, b))
    }

    /// Send the field's instruction.
    fn assist_send(&mut self) {
        let Some((i, a, b)) = self.assist_region() else { return };
        let root = self.workspace_root.clone();
        let Some(s) = self.assist.editor.as_mut() else { return };
        if s.prompt.trim().is_empty() {
            s.status = "Type what Claude should do first".into();
            s.error = true;
            self.assist_blocks();
            return;
        }
        let buf = &self.files[i].editor.buffer;
        // The region as it is now (it may have been edited since).
        if s.mark.is_none() {
            s.original = buf.rope().slice(a..b).to_string();
        }
        let f = &self.files[i];
        let (l0, _) = buf.offset_to_line_col(a);
        let (l1, c1) = buf.offset_to_line_col(b);
        let before_from = buf.line_col_to_offset(l0.saturating_sub(CONTEXT_LINES), 0).unwrap_or(0);
        let after_to = buf.line_col_to_offset(l1 + if c1 == 0 { 0 } else { 1 } + CONTEXT_LINES, 0).unwrap_or(buf.len_chars());
        let after_from = if c1 == 0 { b } else { buf.line_col_to_offset(l1 + 1, 0).unwrap_or(buf.len_chars()) };
        let before = buf.rope().slice(before_from..a).to_string();
        let after = buf.rope().slice(after_from.max(b)..after_to.max(after_from.max(b))).to_string();
        let rel = if f.untitled { "untitled (not saved yet)".to_string() } else { f.path.strip_prefix(&root).unwrap_or(&f.path).to_string_lossy().to_string() };
        let lang = language_name(&f.path);
        let request = match build_request(&s.prompt, &rel, &lang, &before, &s.original, &after, s.generate) {
            Ok(r) => r,
            Err(e) => {
                s.status = e;
                s.error = true;
                self.assist_blocks();
                return;
            }
        };
        s.sent = request.clone();
        s.asked = s.prompt.clone();
        self.assist.run += 1;
        let run = self.assist.run;
        let s = self.assist.editor.as_mut().expect("session");
        s.run = run;
        s.phase = Phase::Streaming;
        s.error = false;
        s.model = self.user_settings.inline_assist_model.clone();
        s.status = format!("Claude ({}) is writing… · Esc stops", s.model);
        let p = s.prompt.trim().to_string();
        if self.assist.history.last() != Some(&p) {
            self.assist.history.push(p);
            if self.assist.history.len() > HISTORY_MAX {
                self.assist.history.remove(0);
            }
        }
        let job = Job::default();
        let model = s.model.clone();
        s.job = Some(job.clone());
        let (p1, p2) = (self.proxy.clone(), self.proxy.clone());
        let started = start_claude(
            &job,
            &root,
            &model,
            SYSTEM_PROMPT,
            request,
            move |text| {
                let _ = p1.send_event(UserEvent::Assist(AssistEvent::Text { run, text }));
            },
            move |result| {
                let _ = p2.send_event(UserEvent::Assist(AssistEvent::Done { run, result }));
            },
        );
        if let Err(e) = started {
            self.assist_failed(e);
        }
        self.assist_blocks();
        self.request_redraw();
    }

    /// Put `text` in the region (the smallest edit), recording the undo
    /// mark before the first one.
    fn assist_set_region(&mut self, text: &str) {
        let Some((i, a, b)) = self.assist_region() else { return };
        let Some(s) = self.assist.editor.as_mut() else { return };
        let buf = &mut self.files[i].editor.buffer;
        let cur: String = buf.rope().slice(a..b).to_string();
        if cur == text {
            return;
        }
        if s.mark.is_none() {
            buf.undo_boundary();
            s.mark = Some(buf.undo_mark());
        }
        // Common prefix / suffix in chars: only the middle is replaced.
        let (cv, tv): (Vec<char>, Vec<char>) = (cur.chars().collect(), text.chars().collect());
        let mut p = 0;
        while p < cv.len() && p < tv.len() && cv[p] == tv[p] {
            p += 1;
        }
        let mut q = 0;
        while q < cv.len() - p && q < tv.len() - p && cv[cv.len() - 1 - q] == tv[tv.len() - 1 - q] {
            q += 1;
        }
        let ins: String = tv[p..tv.len() - q].iter().collect();
        let (x0, old_end, new_end) = (a + p, a + cv.len() - q, a + tv.len() - q);
        let sels: Vec<ide_buffer::selection::Selection> = buf.selections.all().to_vec();
        buf.replace(x0, old_end, &ins);
        // Carets and selections follow the text (the edit may shrink it
        // under them).
        let shift = |o: usize| -> usize {
            if o >= old_end {
                o + new_end - old_end
            } else if o > x0 {
                x0 + (o - x0).min(new_end - x0)
            } else {
                o
            }
        };
        buf.selections.set_all(sels.into_iter().map(|s| ide_buffer::selection::Selection::new(shift(s.anchor), shift(s.head))).collect());
        let new_end = a + tv.len();
        s.start = buf.anchor_at(a, Bias::Left);
        s.end = buf.anchor_at(new_end, Bias::Right);
        s.version = buf.version();
        self.sync_lsp_after_edit_at(i);
    }

    /// Language servers and the git gutter hear about an edit in view `i`.
    fn sync_lsp_after_edit_at(&mut self, i: usize) {
        let prev = self.active_idx;
        self.active_idx = i;
        self.sync_lsp_after_edit();
        self.active_idx = prev.min(self.files.len().saturating_sub(1));
    }

    /// The region back to its original text, and no trace in the undo
    /// history.
    fn assist_restore(&mut self) {
        let original = match self.assist.editor.as_ref() {
            Some(s) if s.mark.is_some() => s.original.clone(),
            _ => return,
        };
        self.assist_set_region(&original);
        let Some(i) = self.assist.editor.as_ref().and_then(|s| self.assist_view_index(s.buffer_id)) else { return };
        let s = self.assist.editor.as_mut().expect("session");
        if let Some(m) = s.mark.take() {
            let buf = &mut self.files[i].editor.buffer;
            buf.drop_undo_since(m);
            s.version = buf.version();
        }
    }

    pub(crate) fn assist_event(&mut self, ev: AssistEvent) {
        match ev {
            AssistEvent::Blobs(b) => self.agent_review_blobs(b),
            AssistEvent::Text { run, text } => {
                if self.assist.term.as_ref().is_some_and(|t| t.run == run) {
                    return;
                }
                if !self.assist.editor.as_ref().is_some_and(|s| s.run == run && s.phase == Phase::Streaming) {
                    return;
                }
                if self.assist_foreign_edit() {
                    return;
                }
                // Whole lines only while it streams (the original's removed
                // lines show above them).
                if let Ok(t) = clean_reply(&text, false) {
                    if let Some(upto) = t.rfind('\n').map(|i| i + 1) {
                        self.assist_set_region(&t[..upto]);
                    }
                }
                self.assist_blocks();
            }
            AssistEvent::Done { run, result } => {
                if self.assist.term.as_ref().is_some_and(|t| t.run == run) {
                    self.assist_term_done(result);
                    return;
                }
                let Some(s) = self.assist.editor.as_mut().filter(|s| s.run == run) else { return };
                s.job = None;
                if s.phase != Phase::Streaming {
                    return;
                }
                if self.assist_foreign_edit() {
                    return;
                }
                let original = self.assist.editor.as_ref().map(|s| s.original.clone()).unwrap_or_default();
                match result.and_then(|t| clean_reply(&t, true)) {
                    Ok(t) if !t.trim().is_empty() || !original.trim().is_empty() => {
                        let t = fit_ending(t, &original);
                        self.assist_set_region(&t);
                        let s = self.assist.editor.as_mut().expect("session");
                        s.answers.push(t);
                        s.shown = s.answers.len() - 1;
                        s.phase = Phase::Done;
                        s.error = false;
                        s.status = if s.answers.len() > 1 {
                            format!("Enter or ⌘↩ accepts · Esc rejects · answer {} of {}", s.shown + 1, s.answers.len())
                        } else {
                            "Enter or ⌘↩ accepts · Esc rejects · type to change the instruction".into()
                        };
                    }
                    Ok(_) => self.assist_failed("Claude returned nothing".into()),
                    Err(e) => self.assist_failed(e),
                }
                self.assist_blocks();
            }
        }
        self.request_redraw();
    }

    /// The answer failed or was refused: the buffer as it was, the message
    /// in the field.
    fn assist_failed(&mut self, e: String) {
        self.assist_restore();
        if let Some(s) = self.assist.editor.as_mut() {
            s.phase = Phase::Prompt;
            s.job = None;
            s.error = e != "Cancelled";
            s.status = if e == "Cancelled" { "Stopped · Enter sends again · Esc closes".into() } else { e.lines().next().unwrap_or("").chars().take(300).collect() };
            s.focused = true;
        }
        self.assist_blocks();
    }

    /// Someone edited the buffer while an answer was in it: the answer
    /// stays as an ordinary edit (one undo step with what was typed) and
    /// the assistant closes. True when that happened.
    fn assist_foreign_edit(&mut self) -> bool {
        let Some(s) = self.assist.editor.as_ref() else { return false };
        let Some(i) = self.assist_view_index(s.buffer_id) else {
            // The tab was closed.
            if let Some(s) = self.assist.editor.take() {
                if let Some(j) = s.job {
                    j.cancel();
                }
            }
            return true;
        };
        if s.mark.is_none() || self.files[i].editor.buffer.version() == s.version {
            return false;
        }
        if let Some(j) = self.assist.editor.as_mut().and_then(|s| s.job.take()) {
            j.cancel();
        }
        self.assist_accept();
        self.toast(ToastKind::Info, "The file was edited while Claude's answer was in it: the answer stays as an ordinary edit (⌘Z takes it back)");
        true
    }

    /// Accept: the answer becomes one undo step; the field closes.
    pub(crate) fn assist_accept(&mut self) {
        let Some(s) = self.assist.editor.take() else { return };
        if let Some(j) = &s.job {
            j.cancel();
        }
        if let (Some(m), Some(i)) = (s.mark, self.assist_view_index(s.buffer_id)) {
            let buf = &mut self.files[i].editor.buffer;
            buf.squash_undo_since(m);
            let a = buf.resolve(s.end).min(buf.len_chars());
            self.files[i].editor.move_cursor_to(a);
        }
        self.assist_blocks();
        self.sync_viewport();
        self.request_redraw();
    }

    /// Reject (or close): the original back, nothing left to undo.
    pub(crate) fn assist_reject(&mut self) {
        if let Some(j) = self.assist.editor.as_mut().and_then(|s| s.job.take()) {
            j.cancel();
        }
        self.assist_restore();
        self.assist.editor = None;
        self.assist_blocks();
        self.sync_viewport();
        self.request_redraw();
    }

    /// View `idx` is closing (`Some`), or the app quits or leaves the
    /// folder (`None`): an answer that was never accepted goes and the
    /// original text comes back first, so the close / hot exit sees the
    /// file as the user left it, not Claude's proposal.
    pub(crate) fn assist_closing(&mut self, idx: Option<usize>) {
        if let Some(s) = self.assist.editor.as_ref() {
            if idx.is_none_or(|i| self.files.get(i).is_some_and(|f| f.editor.buffer.id.0 == s.buffer_id)) {
                self.assist_reject();
            }
        }
        if idx.is_none() {
            if let Some(j) = self.assist.term.as_mut().and_then(|t| t.job.take()) {
                j.cancel();
            }
        }
    }

    /// The text of view `i` as the user has it, without an inline answer
    /// that was never accepted (hot exit's copies keep that, not Claude's
    /// proposal). `None`: no answer in that buffer.
    pub(crate) fn assist_unaccepted_text(&self, i: usize) -> Option<String> {
        let s = self.assist.editor.as_ref().filter(|s| s.mark.is_some())?;
        let f = self.files.get(i).filter(|f| f.editor.buffer.id.0 == s.buffer_id)?;
        let buf = &f.editor.buffer;
        let (a, b) = (buf.resolve(s.start), buf.resolve(s.end));
        let rope = buf.rope();
        let (a, b) = (a.min(rope.len_chars()), b.min(rope.len_chars()).max(a.min(rope.len_chars())));
        let mut out = String::with_capacity(rope.len_bytes());
        out.push_str(&rope.slice(..a).to_string());
        out.push_str(&s.original);
        out.push_str(&rope.slice(b..).to_string());
        Some(out)
    }

    /// Esc while it streams: stop, the original back, the field stays.
    fn assist_stop(&mut self) {
        if let Some(j) = self.assist.editor.as_mut().and_then(|s| s.job.take()) {
            j.cancel();
        }
        self.assist_failed("Cancelled".into());
    }

    /// Ask again with the same instruction; the answers so far stay (they
    /// can be cycled).
    fn assist_retry(&mut self) {
        let Some(s) = self.assist.editor.as_mut() else { return };
        if s.asked.is_empty() {
            return;
        }
        s.prompt = s.asked.clone();
        s.field = FieldState::at_end(&s.prompt);
        self.assist_restore();
        self.assist_send();
    }

    /// Show the next answer so far in the buffer.
    fn assist_alternative(&mut self) {
        let Some(s) = self.assist.editor.as_mut() else { return };
        if s.answers.len() < 2 || s.phase != Phase::Done {
            return;
        }
        s.shown = (s.shown + 1) % s.answers.len();
        let t = s.answers[s.shown].clone();
        s.status = format!("Enter or ⌘↩ accepts · Esc rejects · answer {} of {}", s.shown + 1, s.answers.len());
        self.assist_set_region(&t);
        self.assist_blocks();
    }

    /// Output › Claude Inline: the request exactly as sent.
    fn assist_show_sent(&mut self) {
        let sent = self.assist.editor.as_ref().map(|s| s.sent.clone()).filter(|s| !s.is_empty()).or_else(|| self.assist.term.as_ref().map(|t| t.sent.clone()).filter(|s| !s.is_empty()));
        let Some(sent) = sent else {
            self.toast(ToastKind::Info, "Nothing was sent yet");
            return;
        };
        let model = self.user_settings.inline_assist_model.clone();
        let i = match self.host.channels.iter().position(|c| c.name == "Claude Inline") {
            Some(i) => i,
            None => {
                self.host.channels.push(crate::exthost::Channel { name: "Claude Inline".into(), text: String::new() });
                self.host.channels.len() - 1
            }
        };
        let c = &mut self.host.channels[i];
        c.text.push_str(&format!("> claude -p --model {model} ({} bytes)\n", sent.len()));
        c.text.push_str(&sent);
        c.text.push_str("\n\n");
        if c.text.len() > 256 * 1024 {
            let mut cut = c.text.len() - 192 * 1024;
            while !c.text.is_char_boundary(cut) {
                cut += 1;
            }
            c.text.drain(..cut);
        }
        self.host.channel = i;
        self.host.output_scroll = 0;
        self.terminal_visible = true;
        self.bottom_tab = crate::BottomTab::Output;
        self.request_redraw();
    }

    /// Redraw the assistant's blocks: the field above the region, the
    /// answer's diff against the original.
    pub(crate) fn assist_blocks(&mut self) {
        for f in self.files.iter_mut() {
            f.inline_blocks.retain(|b| b.source != BLOCK_SOURCE);
        }
        let Some((i, a, b)) = self.assist_region() else { return };
        let Some(s) = self.assist.editor.as_ref() else { return };
        let buf = &self.files[i].editor.buffer;
        let (l0, _) = buf.offset_to_line_col(a);
        let hit = OverlayHit::Assist;
        let buttons: Vec<BlockButton> = match s.phase {
            Phase::Prompt => vec![
                BlockButton { label: "Send".into(), key: Some("↩".into()), hit: hit(AssistHit::Send), primary: true },
                BlockButton { label: "Close  ⎋".into(), key: None, hit: hit(AssistHit::Close), primary: false },
            ],
            Phase::Streaming => vec![BlockButton { label: "Stop".into(), key: Some("⎋".into()), hit: hit(AssistHit::Stop), primary: true }],
            Phase::Done => {
                let mut v = vec![
                    BlockButton { label: "Accept".into(), key: Some("⌘↩".into()), hit: hit(AssistHit::Accept), primary: true },
                    BlockButton { label: "Reject  ⎋".into(), key: None, hit: hit(AssistHit::Reject), primary: false },
                    BlockButton { label: "Retry".into(), key: None, hit: hit(AssistHit::Retry), primary: false },
                ];
                if s.answers.len() > 1 {
                    v.push(BlockButton { label: format!("Answer {} of {}", s.shown + 1, s.answers.len()), key: None, hit: hit(AssistHit::Alternative), primary: false });
                }
                v.push(BlockButton { label: "Edit prompt".into(), key: None, hit: hit(AssistHit::EditPrompt), primary: false });
                v.push(BlockButton { label: "What was sent".into(), key: None, hit: hit(AssistHit::ShowSent), primary: false });
                v
            }
        };
        let mut blocks = vec![InlineBlock {
            anchor: l0 as u32,
            buttons,
            note: format!("Claude {}", s.model),
            source: BLOCK_SOURCE,
            field: Some(BlockField {
                text: s.prompt.clone(),
                state: s.field,
                placeholder: if s.generate { "Ask Claude to write code here…".into() } else { "Ask Claude to change this code…".into() },
                status: s.status.clone(),
                error: s.error,
                focused: s.focused,
                busy: s.phase == Phase::Streaming,
                hit: Some(hit(AssistHit::Field)),
            }),
            ..Default::default()
        }];
        // The answer against the original.
        if s.mark.is_some() {
            let now: String = buf.rope().slice(a..b).to_string();
            let line_text = |l: u32| buf.line(l as usize).map(|t| t.trim_end_matches(['\n', '\r']).to_string()).unwrap_or_default();
            for mut h in hunks::diff_hunks(&s.original, &now) {
                h.new_start += l0 as u32;
                h.old_start += l0 as u32;
                let mut blk = InlineBlock::for_hunk(&h, &line_text);
                blk.source = BLOCK_SOURCE;
                blocks.push(blk);
            }
        }
        let buffer_id = s.buffer_id;
        for f in self.files.iter_mut().filter(|f| f.editor.buffer.id.0 == buffer_id) {
            f.inline_blocks.extend(blocks.iter().cloned());
            f.inline_blocks.sort_by_key(|b| b.anchor);
        }
        self.request_redraw();
    }

    /// Before a frame: an edit typed into the buffer while an answer is in
    /// it ends the assistant (the answer stays as an ordinary edit).
    pub(crate) fn assist_before_render(&mut self) {
        if self.assist.editor.as_ref().is_some_and(|s| s.mark.is_some()) {
            self.assist_foreign_edit();
        }
    }

    /// A click that is not on the assistant takes the keyboard from it.
    pub(crate) fn assist_click_outside(&mut self, hit: Option<OverlayHit>) {
        if matches!(hit, Some(OverlayHit::Assist(_))) {
            return;
        }
        let mut changed = false;
        if let Some(s) = self.assist.editor.as_mut().filter(|s| s.focused) {
            s.focused = false;
            changed = true;
        }
        if changed {
            self.assist_blocks();
        }
        if self.assist.term.is_some() {
            if let Some(t) = self.assist.term.take() {
                if let Some(j) = t.job {
                    j.cancel();
                }
            }
            self.assist_term_view();
        }
    }

    pub(crate) fn assist_click(&mut self, hit: AssistHit) {
        match hit {
            AssistHit::Field => {
                if let Some(s) = self.assist.editor.as_mut() {
                    s.focused = true;
                }
                self.assist_blocks();
            }
            AssistHit::Send => self.assist_send(),
            AssistHit::Stop => self.assist_stop(),
            AssistHit::Accept => self.assist_accept(),
            AssistHit::Reject | AssistHit::Close => self.assist_reject(),
            AssistHit::Retry => self.assist_retry(),
            AssistHit::Alternative => self.assist_alternative(),
            AssistHit::EditPrompt => {
                if let Some(s) = self.assist.editor.as_mut() {
                    s.focused = true;
                    s.field.select_all(&s.prompt);
                }
                self.assist_blocks();
            }
            AssistHit::ShowSent => self.assist_show_sent(),
            AssistHit::TermField => {}
            AssistHit::FixProblem(n) => {
                let d = self.hover.as_ref().and_then(|h| h.diags.get(n as usize)).map(|d| (d.start_line, d.message.replace('\n', " ")));
                if let Some((line, msg)) = d {
                    self.hover = None;
                    self.goto_line_col(line, 0);
                    self.inline_assist_open(Some(format!("Fix this problem: {msg}")));
                }
            }
            AssistHit::TermClose => {
                if let Some(t) = self.assist.term.take() {
                    if let Some(j) = t.job {
                        j.cancel();
                    }
                }
                self.assist_term_view();
            }
        }
        self.request_redraw();
    }

    /// Keys for the assistant's fields (before anything else sees them).
    pub(crate) fn assist_key(&mut self, ev: &KeyInput) -> bool {
        use winit::keyboard::{Key, NamedKey};
        if self.assist.term.is_some() && self.terminal_focused {
            return self.assist_term_key(ev);
        }
        // (⌘I in a focused terminal is a context binding, `terminalFocus`,
        // `keymap.rs`: Inline Assist opens the terminal's field there.)
        let active_buf = self.files.get(self.active_idx).map(|f| f.editor.buffer.id.0);
        let Some(s) = self.assist.editor.as_ref() else { return false };
        if !s.focused || Some(s.buffer_id) != active_buf || self.chat.focused || self.terminal_focused || self.palette.is_some() {
            return false;
        }
        let mods = self.modifiers;
        let cmd = crate::commands::lookup(ev, mods);
        // Saving, switching tabs and the like still work from the field.
        if cmd.is_some_and(|c| c.allowed_while_typing()) {
            return false;
        }
        let enter = matches!(ev.logical_key, Key::Named(NamedKey::Enter));
        let esc = matches!(ev.logical_key, Key::Named(NamedKey::Escape));
        let phase = s.phase;
        if enter && mods.super_key() {
            if phase == Phase::Done {
                self.assist_accept();
            }
            return true;
        }
        match phase {
            Phase::Streaming => {
                if esc {
                    self.assist_stop();
                }
                return true;
            }
            Phase::Done if esc => {
                self.assist_reject();
                return true;
            }
            Phase::Done if enter => {
                let changed = s.prompt.trim() != s.asked.trim();
                if changed {
                    self.assist_restore();
                    self.assist_send();
                } else {
                    self.assist_accept();
                }
                return true;
            }
            _ => {}
        }
        let s = self.assist.editor.as_mut().expect("session");
        let (up, down) = (matches!(ev.logical_key, Key::Named(NamedKey::ArrowUp)), matches!(ev.logical_key, Key::Named(NamedKey::ArrowDown)));
        if (up || down) && mods.is_empty() {
            let h = &self.assist.history;
            if !h.is_empty() {
                let pos = match (s.hist, up) {
                    (None, true) => Some(h.len() - 1),
                    (Some(p), true) => Some(p.saturating_sub(1)),
                    (Some(p), false) if p + 1 < h.len() => Some(p + 1),
                    _ => None,
                };
                s.hist = pos;
                s.prompt = pos.map(|p| h[p].clone()).unwrap_or_default();
                s.field = FieldState::at_end(&s.prompt);
                self.assist_blocks();
            }
            return true;
        }
        let mut text = std::mem::take(&mut s.prompt);
        let r = s.field.key(&mut text, ev, mods, false);
        s.prompt = text;
        match r {
            FieldEvent::Submit => self.assist_send(),
            FieldEvent::Cancel => self.assist_reject(),
            FieldEvent::Edited => {
                s.hist = None;
                if s.error {
                    s.error = false;
                }
                self.assist_blocks();
            }
            FieldEvent::Moved => self.assist_blocks(),
            FieldEvent::Ignored => {}
        }
        self.request_redraw();
        true
    }

    // ---- terminal ----

    fn assist_term_open(&mut self) {
        let Some(t) = self.term() else { return };
        let term_id = t.id;
        if let Some(ts) = self.assist.term.as_mut() {
            ts.term_id = term_id;
        } else {
            self.assist.term = Some(TermSession { term_id, prompt: String::new(), field: FieldState::default(), phase: Phase::Prompt, status: "Describe the command · Enter asks Claude · it is typed at the prompt, not run".into(), error: false, sent: String::new(), run: 0, job: None, hist: None });
        }
        self.assist_term_view();
        self.request_redraw();
    }

    fn assist_term_view(&mut self) {
        self.assist.term_view = self.assist.term.as_ref().map(|t| BlockField {
            text: t.prompt.clone(),
            state: t.field,
            placeholder: "Ask Claude for a command, e.g. find files over 100 MB".into(),
            status: t.status.clone(),
            error: t.error,
            focused: true,
            busy: t.phase == Phase::Streaming,
            hit: Some(OverlayHit::Assist(AssistHit::TermField)),
        });
        self.request_redraw();
    }

    fn assist_term_key(&mut self, ev: &KeyInput) -> bool {
        let mods = self.modifiers;
        let cmd = crate::commands::lookup(ev, mods);
        if cmd == Some(crate::commands::Command::InlineAssist) {
            return true;
        }
        let Some(t) = self.assist.term.as_mut() else { return false };
        if t.phase == Phase::Streaming {
            if matches!(ev.logical_key, winit::keyboard::Key::Named(winit::keyboard::NamedKey::Escape)) {
                if let Some(j) = t.job.take() {
                    j.cancel();
                }
                t.phase = Phase::Prompt;
                t.status = "Stopped".into();
                self.assist_term_view();
            }
            return true;
        }
        let (up, down) = (matches!(ev.logical_key, winit::keyboard::Key::Named(winit::keyboard::NamedKey::ArrowUp)), matches!(ev.logical_key, winit::keyboard::Key::Named(winit::keyboard::NamedKey::ArrowDown)));
        if (up || down) && mods.is_empty() {
            let h = &self.assist.history;
            if !h.is_empty() {
                let pos = match (t.hist, up) {
                    (None, true) => Some(h.len() - 1),
                    (Some(p), true) => Some(p.saturating_sub(1)),
                    (Some(p), false) if p + 1 < h.len() => Some(p + 1),
                    _ => None,
                };
                t.hist = pos;
                t.prompt = pos.map(|p| h[p].clone()).unwrap_or_default();
                t.field = FieldState::at_end(&t.prompt);
                self.assist_term_view();
            }
            return true;
        }
        let mut text = std::mem::take(&mut t.prompt);
        let r = t.field.key(&mut text, ev, mods, false);
        t.prompt = text;
        match r {
            FieldEvent::Submit => self.assist_term_send(),
            FieldEvent::Cancel => {
                self.assist.term = None;
            }
            FieldEvent::Edited => {
                t.hist = None;
                t.error = false;
            }
            _ => {}
        }
        self.assist_term_view();
        true
    }

    fn assist_term_send(&mut self) {
        let Some(cwd) = self.term().map(|t| t.cwd()) else { return };
        let shell = {
            let s = self.user_settings.terminal_shell.clone();
            let s = if s.is_empty() { std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".into()) } else { s };
            Path::new(&s).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or(s)
        };
        let root = self.workspace_root.clone();
        let Some(t) = self.assist.term.as_mut() else { return };
        if t.prompt.trim().is_empty() {
            return;
        }
        let request = format!("Shell: {shell} on macOS\nWorking directory: {}\nRequest: {}\n\nReply with the command line only.", cwd.display(), t.prompt.trim());
        if request.len() > MAX_REQUEST {
            t.status = "The request is too long".into();
            t.error = true;
            return;
        }
        t.sent = request.clone();
        self.assist.run += 1;
        let run = self.assist.run;
        let p = t.prompt.trim().to_string();
        t.run = run;
        t.phase = Phase::Streaming;
        t.error = false;
        let model = self.user_settings.inline_assist_model.clone();
        t.status = format!("Claude ({model}) is writing the command… · Esc stops");
        let job = Job::default();
        t.job = Some(job.clone());
        if self.assist.history.last() != Some(&p) {
            self.assist.history.push(p);
        }
        let (p1, p2) = (self.proxy.clone(), self.proxy.clone());
        let started = start_claude(
            &job,
            &root,
            &model,
            TERMINAL_PROMPT,
            request,
            move |text| {
                let _ = p1.send_event(UserEvent::Assist(AssistEvent::Text { run, text }));
            },
            move |result| {
                let _ = p2.send_event(UserEvent::Assist(AssistEvent::Done { run, result }));
            },
        );
        if let Err(e) = started {
            self.assist_term_done(Err(e));
        }
    }

    fn assist_term_done(&mut self, result: Result<String, String>) {
        let Some(t) = self.assist.term.as_mut() else { return };
        t.job = None;
        match result.and_then(|r| clean_command(&r)) {
            Ok(cmd) => {
                let id = t.term_id;
                self.assist.term = None;
                if let Some(ts) = self.terminals.iter().find(|x| x.session.id == id) {
                    // Typed, not run: no newline.
                    ts.session.paste(&cmd);
                    self.assist.typed.push(cmd);
                }
            }
            Err(e) => {
                t.phase = Phase::Prompt;
                t.error = e != "Cancelled";
                t.status = if e == "Cancelled" { "Stopped".into() } else { e.lines().next().unwrap_or("").chars().take(300).collect() };
            }
        }
        self.assist_term_view();
        self.request_redraw();
    }

    // ---- Explain / Fix ----

    /// Explain or fix the selection, or the problem at the caret (its
    /// message goes into the instruction).
    pub(crate) fn assist_explain_fix(&mut self, fix: bool) {
        let f = self.active_file();
        if !f.is_doc() {
            return;
        }
        let line = f.editor.buffer.offset_to_line_col(f.editor.buffer.selections.primary().head).0 as u32;
        let diag = f.diagnostics.iter().filter(|d| d.start_line <= line && line <= d.end_line).min_by_key(|d| d.severity).map(|d| d.message.replace('\n', " "));
        let sel_empty = f.editor.buffer.selections.primary().is_empty();
        if sel_empty && diag.is_none() && f.editor.buffer.line(line as usize).is_none_or(|t| t.trim().is_empty()) {
            self.toast(ToastKind::Info, if fix { "Put the cursor in the code to fix (or select it)" } else { "Put the cursor in the code to explain (or select it)" });
            return;
        }
        let prompt = match (fix, diag) {
            (true, Some(d)) => format!("Fix this problem: {d}"),
            (true, None) => "Fix the bugs in this code".to_string(),
            (false, Some(d)) => format!("Explain this problem and how to fix it, as a comment: {d}"),
            (false, None) => "Explain what this code does, as a comment above it".to_string(),
        };
        // A problem's line(s) rather than the whole function.
        self.inline_assist_open(Some(prompt));
        self.request_redraw();
    }

    // ---- test harness ----

    /// `cmd assist:…`: `open`, `prompt:TEXT` (type into the field), `send`,
    /// `accept`, `reject`, `stop`, `retry`, `alt`, `sent`, `click:NAME`.
    pub(crate) fn assist_hook(&mut self, rest: &str) {
        let (verb, arg) = rest.split_once(':').unwrap_or((rest, ""));
        match verb {
            "open" => self.inline_assist_open(None),
            "prompt" => {
                if let Some(s) = self.assist.editor.as_mut() {
                    s.prompt = arg.to_string();
                    s.field = FieldState::at_end(&s.prompt);
                    self.assist_blocks();
                } else if let Some(t) = self.assist.term.as_mut() {
                    t.prompt = arg.to_string();
                    t.field = FieldState::at_end(&t.prompt);
                    self.assist_term_view();
                }
            }
            "send" => {
                if self.assist.term.is_some() {
                    self.assist_term_send();
                } else {
                    self.assist_send();
                }
            }
            "accept" => self.assist_accept(),
            "reject" => self.assist_reject(),
            "stop" => self.assist_stop(),
            "retry" => self.assist_retry(),
            "alt" => self.assist_alternative(),
            "sent" => self.assist_show_sent(),
            "explain" => self.assist_explain_fix(false),
            "fix" => self.assist_explain_fix(true),
            _ => eprintln!("SCRIPT ! unknown assist hook {rest:?}"),
        }
        self.request_redraw();
    }

    /// `STATE assist …` lines for `dump`.
    pub(crate) fn assist_state_lines(&self) -> Vec<String> {
        let mut out = Vec::new();
        match &self.assist.editor {
            Some(s) => {
                let region = self.assist_region().map(|(i, a, b)| {
                    let buf = &self.files[i].editor.buffer;
                    let (l0, _) = buf.offset_to_line_col(a);
                    let (l1, _) = buf.offset_to_line_col(b);
                    (l0 + 1, l1 + 1)
                });
                out.push(format!(
                    "STATE assist: file={} phase={:?} focused={} generate={} region={:?} prompt={:?} status={:?} error={} mark={} answers={} shown={} model={} sent_bytes={} undo={}",
                    s.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(),
                    s.phase,
                    s.focused,
                    s.generate,
                    region,
                    s.prompt,
                    s.status,
                    s.error,
                    s.mark.is_some(),
                    s.answers.len(),
                    s.shown,
                    s.model,
                    s.sent.len(),
                    self.assist_view_index(s.buffer_id).map(|i| self.files[i].editor.buffer.undo_mark()).unwrap_or(0),
                ));
                let blocks: Vec<String> = self.files.iter().filter(|f| f.editor.buffer.id.0 == s.buffer_id).take(1).flat_map(|f| f.inline_blocks.iter().filter(|b| b.source == BLOCK_SOURCE).map(|b| format!("@{}:{}rows-{}", b.anchor + 1, b.rows(), b.deleted.len()))).collect();
                out.push(format!("STATE assist blocks: [{}]", blocks.join(" ")));
                if !s.sent.is_empty() {
                    out.push(format!("STATE assist sent: {}", s.sent.replace('\n', " ⏎ ").chars().take(400).collect::<String>()));
                }
            }
            None => out.push(format!("STATE assist: none undo={}", self.files.get(self.active_idx).map(|f| f.editor.buffer.undo_mark()).unwrap_or(0))),
        }
        if let Some(t) = &self.assist.term {
            out.push(format!("STATE assist term: phase={:?} prompt={:?} status={:?} error={} sent={:?}", t.phase, t.prompt, t.status, t.error, t.sent.replace('\n', " ⏎ ")));
        }
        if !self.assist.typed.is_empty() {
            out.push(format!("STATE assist typed: {:?}", self.assist.typed));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replies_lose_fences_and_refusals_become_errors() {
        assert_eq!(clean_reply("```python\ndef f():\n    return 2\n```\n", true).unwrap(), "def f():\n    return 2\n");
        assert_eq!(clean_reply("Here you go:\n```\nx = 1\n```\nDone.", true).unwrap(), "x = 1\n");
        assert_eq!(clean_reply("x = 1\ny = 2\n", true).unwrap(), "x = 1\ny = 2\n");
        assert_eq!(clean_reply("ERROR: there is no function here", true), Err("there is no function here".to_string()));
        // While streaming: nothing until the fence line is complete, and no
        // half-arrived closing fence.
        assert_eq!(clean_reply("```py", false).unwrap(), "");
        assert_eq!(clean_reply("```py\nx = 1\n``", false).unwrap(), "x = 1\n");
        assert_eq!(clean_reply("ERR", false).unwrap(), "");
        assert_eq!(clean_reply("`", false).unwrap(), "");
    }

    #[test]
    fn answers_end_like_the_region() {
        assert_eq!(fit_ending("a\nb".into(), "x\n"), "a\nb\n");
        assert_eq!(fit_ending("a\nb\n\n".into(), "x\n"), "a\nb\n");
        assert_eq!(fit_ending("a\n".into(), "   "), "a");
        assert_eq!(fit_ending("a\n".into(), "x\n"), "a\n");
    }

    #[test]
    fn a_project_cannot_pick_the_model_or_switch_the_review() {
        assert!(!crate::settings_layers::project_key_allowed("inline_assist_model"));
        assert!(!crate::settings_layers::project_key_allowed("claude_review_in_editor"));
    }

    #[test]
    fn commands_are_one_clean_line() {
        assert_eq!(clean_command("```sh\nfind . -size +100M\n```").unwrap(), "find . -size +100M");
        assert_eq!(clean_command("$ ls -la\n").unwrap(), "ls -la");
        assert!(clean_command("ERROR: unclear").is_err());
    }

    #[test]
    fn requests_are_capped_and_carry_the_context() {
        let r = build_request("add types", "src/a.py", "Python", "import os\n", "def f(x):\n    return x\n", "print(f(1))\n", false).unwrap();
        assert!(r.contains("File: src/a.py\nLanguage: Python\nInstruction: add types"));
        assert!(r.contains("<before>\nimport os\n</before>\n<rewrite>\ndef f(x):\n    return x\n</rewrite>\n<after>\nprint(f(1))\n</after>"), "{r}");
        let g = build_request("write a main", "a.py", "Python", "x\n", "", "y\n", true).unwrap();
        assert!(g.contains("</before>\n<insert_here/>\n<after>"), "{g}");
        // Huge context: cut to the cap, nearest lines kept.
        let before: String = (0..5000).map(|i| format!("line {i} {}\n", "x".repeat(40))).collect();
        let r = build_request("x", "a", "b", &before, "R\n", "", false).unwrap();
        assert!(r.len() <= MAX_REQUEST, "{}", r.len());
        assert!(r.contains("line 4999 "));
        assert!(!r.contains("line 10 "));
        // A region over the cap is refused.
        assert!(build_request("x", "a", "b", "", &"y".repeat(MAX_REQUEST + 1), "", false).is_err());
    }
}
