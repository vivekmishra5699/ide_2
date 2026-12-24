//! Claude provider backed by the local Claude Code CLI — the same agent the
//! VS Code extension drives — so the user's subscription / login is used and
//! no API key is involved.
//!
//! One `claude` process lives for the whole conversation, speaking the Agent
//! SDK's streaming protocol (JSON lines both ways):
//!
//! ```text
//! claude -p --input-format stream-json --output-format stream-json --verbose
//!        --include-partial-messages --permission-prompt-tool stdio
//!        --permission-prompts host --permission-mode <mode> [--model m] [--resume id]
//! ```
//!
//! * each user message is a `{"type":"user",…}` line on stdin;
//! * text streams back as `stream_event` deltas, tool calls as `assistant`
//!   `tool_use` blocks, their outputs as `user` `tool_result` blocks, and every
//!   turn ends with a `result` (cost, duration);
//! * when a tool needs approval the CLI sends a `control_request`
//!   (`can_use_tool`) and waits for our `control_response` — the IDE shows an
//!   Allow / Deny card instead of silently refusing;
//! * `interrupt`, `set_permission_mode` and `set_model` are control requests
//!   too, so stopping or switching mode never restarts the process.

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use winit::event_loop::EventLoopProxy;

use crate::UserEvent;

/// Told to Claude so it uses the editor it is running in, instead of
/// starting another copy or an external browser.
const IDE_PROMPT: &str = "You are running inside the Claude panel of ide_2, a native code editor. \
The editor has a built-in browser panel that the user sees beside this chat. To open, show, test or \
inspect a web page (a dev server, documentation, any URL) use the mcp__ide2__browser_* tools: \
browser_navigate opens a URL in that panel, browser_screenshot captures it (the user sees the \
screenshot in this chat), browser_read returns the page text, browser_click / browser_type interact \
with elements by CSS selector, browser_eval runs JavaScript, browser_console returns console output \
and failed requests. browser_source_of {selector} tells which file and line of the project wrote an \
element of the page (the JSX of a React dev build, the tag of an HTML page), its component chain and \
CSS rules — use it to go from something on the page to its code. Load them with ToolSearch if they are not already available. Never launch \
another copy of the editor, and do not open an external browser, to do these things.\n\n\
The editor's language servers report errors and warnings as you work: mcp__ide2__diagnostics returns \
them for one file ({file}) or for the whole project, optionally only errors (severity \"error\") — check it \
after editing code instead of guessing whether the change compiles.\n\n\
The editor also has a real debugger you can drive: the mcp__ide2__debug_* tools (Python via debugpy, \
JavaScript/TypeScript via js-debug; load them with ToolSearch query \"debug\" if needed). When a problem \
depends on runtime state — a wrong value, an unexpected None/null/undefined, a crash or exception, state \
that goes bad across calls, an off-by-one that only shows with certain data — run the program and look \
instead of guessing from the source or adding print statements: debug_set_breakpoints on the suspicious \
lines (a condition stops only when it matters; a log_message traces values without stopping), then \
debug_start {file}. debug_start, debug_continue and debug_step wait until the program stops and return \
where it is, the source around it, the locals, the call stack and new output, so you rarely need to poll. \
Inspect with debug_evaluate and debug_variables. debug_start, debug_evaluate and breakpoints with a \
condition or log message run code, so the user is asked to allow them first; if they decline, say so and \
don't retry the same call. When you are done, call debug_stop and remove the \
breakpoints you set (debug_clear_breakpoints) unless the user wants them. The user watches the session in \
the editor. Never run a program under a debugger any other way (python -m pdb, node \
inspect, a second editor, an external debugger) — use these tools.";

/// The editor's tools, as an MCP `tools/list` result.
fn ide_tools() -> Value {
    let tool = |name: &str, description: &str, props: Value, required: &[&str]| {
        json!({
            "name": name,
            "description": description,
            "inputSchema": {"type": "object", "properties": props, "required": required},
        })
    };
    let mut list = json!({"tools": [
        tool("browser_navigate", "Open a URL in the editor's built-in browser panel (shown to the user beside the chat) and wait for it to load. Returns the page title and the start of its text.", json!({"url": {"type": "string", "description": "Full URL, e.g. http://localhost:3000"}}), &["url"]),
        tool("browser_screenshot", "Take a screenshot of the page shown in the editor's browser panel. The image is returned to you and also shown to the user in the chat.", json!({}), &[]),
        tool("browser_read", "Return the URL, title and visible text of the page in the editor's browser panel.", json!({}), &[]),
        tool("browser_click", "Click the first element matching a CSS selector in the editor's browser panel.", json!({"selector": {"type": "string"}}), &["selector"]),
        tool("browser_type", "Type text into the input matching a CSS selector in the editor's browser panel; optionally submit its form.", json!({"selector": {"type": "string"}, "text": {"type": "string"}, "submit": {"type": "boolean", "description": "Press Enter / submit the form afterwards"}}), &["selector", "text"]),
        tool("browser_eval", "Evaluate a JavaScript expression in the page shown in the editor's browser panel and return its value as JSON.", json!({"script": {"type": "string"}}), &["script"]),
        tool("browser_console", "Return recent console messages and failed network requests from the page in the editor's browser panel.", json!({}), &[]),
        // The Problems list (`chat_extras::diagnostics_text`).
        tool("diagnostics", "Errors, warnings and hints the editor's language servers report, as `path:line:col severity message [source code]` lines. With `file`, that file only (path relative to the project or absolute); without, every file the servers have reported on. `severity` keeps only that level and worse: error, warning, info or hint (default hint, i.e. everything).", json!({"file": {"type": "string", "description": "A file of the project; omit for the whole project"}, "severity": {"type": "string", "enum": ["error", "warning", "info", "hint"]}}), &[]),
    ]});
    // The debugger's tools (`claude_debug`).
    if let Some(tools) = list["tools"].as_array_mut() {
        tools.extend(crate::claude_debug::tool_list());
        // Inspect to Source (`inspect`).
        tools.extend(crate::inspect::tool_list());
    }
    list
}

/// `--allowedTools`: the editor's tools that run without asking.
fn pre_approved_tools() -> String {
    let list = ide_tools();
    let names = list["tools"].as_array().into_iter().flatten().filter_map(|t| t["name"].as_str());
    names
        .filter(|n| !n.starts_with("debug_") || crate::claude_debug::PRE_APPROVED.contains(n))
        .map(|n| format!("mcp__ide2__{n}"))
        .collect::<Vec<_>>()
        .join(",")
}

/// How a tool is named in the transcript: the editor's own tools and other
/// MCP tools carry machine names (`mcp__server__tool`).
pub fn tool_display_name(name: &str) -> String {
    match name.strip_prefix("mcp__") {
        Some(rest) if rest.starts_with("ide2__debug_") => "Debugger".to_string(),
        Some("ide2__diagnostics") => "Diagnostics".to_string(),
        Some(rest) if rest.starts_with("ide2__") => "Browser".to_string(),
        Some(rest) => match rest.split_once("__") {
            Some((server, tool)) => format!("{}: {}", server.replace('_', " "), tool),
            None => rest.to_string(),
        },
        None => name.to_string(),
    }
}

/// The program to run: `claude`, or `IDE2_CLAUDE_BIN` (tests point it at a
/// stub that speaks the same protocol).
fn program() -> std::ffi::OsString {
    std::env::var_os("IDE2_CLAUDE_BIN").filter(|p| !p.is_empty()).unwrap_or_else(|| "claude".into())
}

/// True if the `claude` binary is reachable on `$PATH`.
pub fn available() -> bool {
    if let Some(bin) = std::env::var_os("IDE2_CLAUDE_BIN").filter(|p| !p.is_empty()) {
        return std::path::Path::new(&bin).is_file();
    }
    let Some(path) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path).any(|d| d.join("claude").is_file())
}

/// Permission modes offered in the panel: `(cli value, label, what it
/// does)`. The same four the Claude Code extension cycles through.
pub const MODES: &[(&str, &str, &str)] = &[
    ("default", "Ask before edits", "Claude asks before each file edit and command"),
    ("acceptEdits", "Edit automatically", "File edits apply without asking; commands still ask"),
    ("plan", "Plan mode", "Claude explores and proposes a plan before changing anything"),
    ("auto", "Auto mode", "Claude works on its own; a safety check reviews each action"),
];

/// Label of a permission mode value.
pub fn mode_label(mode: &str) -> &'static str {
    MODES.iter().find(|(m, _, _)| *m == mode).map(|(_, l, _)| *l).unwrap_or("Ask before edits")
}

/// A past conversation, from the CLI's own session store.
#[derive(Debug, Clone)]
pub struct SessionInfo {
    pub id: String,
    pub title: String,
    pub modified: std::time::SystemTime,
}

/// One entry of a stored conversation, in the order it happened.
#[derive(Debug, Clone)]
pub enum TranscriptEntry {
    User(String),
    Assistant(String),
    Tool { id: String, name: String, input: Value },
    ToolResult { id: String, output: String, is_error: bool },
}

/// Where the CLI keeps every project's conversations
/// (`~/.claude/projects`; `IDE2_CLAUDE_PROJECTS` in tests).
pub fn projects_base() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("IDE2_CLAUDE_PROJECTS").filter(|p| !p.is_empty()) {
        return Some(PathBuf::from(p));
    }
    Some(dirs::home_dir()?.join(".claude").join("projects"))
}

/// The folder name the CLI gives a project: its path with every
/// non-alphanumeric character as `-`.
pub fn project_slug(p: &std::path::Path) -> String {
    p.to_string_lossy().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect()
}

/// Where the CLI keeps the conversations of `workspace`
/// (`~/.claude/projects/<path with every non-alphanumeric as '-'>`).
pub fn session_dirs(workspace: &std::path::Path) -> Vec<PathBuf> {
    let Some(base) = projects_base() else { return Vec::new() };
    let slug = project_slug;
    let mut out = vec![base.join(slug(workspace))];
    if let Ok(real) = std::fs::canonicalize(workspace) {
        let d = base.join(slug(&real));
        if !out.contains(&d) {
            out.push(d);
        }
    }
    out
}

/// Text of a stored user message that the person actually typed: wrappers
/// the CLI adds around it (reminders, command echoes) are dropped.
pub fn typed_text(content: &Value) -> String {
    let keep = |t: &str| {
        let t = t.trim_start();
        !(t.starts_with("<system-reminder>")
            || t.starts_with("<command-")
            || t.starts_with("<local-command")
            || t.starts_with("<ide_")
            || t.starts_with("Caveat:")
            || t.is_empty())
    };
    match content {
        Value::String(t) if keep(t) => t.trim().to_string(),
        Value::Array(blocks) => blocks
            .iter()
            .filter(|b| b["type"] == "text")
            .filter_map(|b| b["text"].as_str())
            .filter(|t| keep(t))
            .map(str::trim)
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// The prompt as typed, without the "Context: I'm editing…" preamble this
/// IDE puts in front of it on the wire.
pub fn strip_ide_context(text: &str) -> &str {
    if !text.starts_with("Context: I'm editing") {
        return text;
    }
    let first_line = &text[..text.find('\n').unwrap_or(text.len())];
    if first_line.ends_with("Selected text:") {
        // The preamble ends after the selection's code fence.
        if let Some(j) = text.find("\n```\n\n") {
            return &text[j + 6..];
        }
    }
    match text.find("\n\n") {
        Some(i) => &text[i + 2..],
        None => text,
    }
}

/// The most recent conversations held in `workspace`, newest first.
pub fn list_sessions(workspace: &std::path::Path, max: usize) -> Vec<SessionInfo> {
    use std::io::{Read, Seek, SeekFrom};
    let mut files: Vec<(PathBuf, std::time::SystemTime)> = Vec::new();
    for dir in session_dirs(workspace) {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().and_then(|x| x.to_str()) != Some("jsonl") {
                continue;
            }
            if let Ok(m) = e.metadata().and_then(|m| m.modified()) {
                files.push((p, m));
            }
        }
    }
    files.sort_by(|a, b| b.1.cmp(&a.1));
    let mut out = Vec::new();
    for (path, modified) in files.into_iter().take(max * 2) {
        let Some(id) = path.file_stem().and_then(|s| s.to_str()).map(str::to_string) else { continue };
        let Ok(mut f) = std::fs::File::open(&path) else { continue };
        let len = f.metadata().map(|m| m.len()).unwrap_or(0);
        // The title the CLI generated sits near the end of the file; the
        // first prompt, near the start. Files run to hundreds of MB, so
        // only the two ends are read.
        const CHUNK: u64 = 192 * 1024;
        let mut title = String::new();
        let mut tail = Vec::new();
        if f.seek(SeekFrom::Start(len.saturating_sub(CHUNK))).is_ok() {
            let _ = std::io::Read::by_ref(&mut f).take(CHUNK).read_to_end(&mut tail);
        }
        for line in String::from_utf8_lossy(&tail).lines().rev() {
            if !(line.contains("\"ai-title\"") || line.contains("\"last-prompt\"") || line.contains("\"summary\"")) {
                continue;
            }
            let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
            let t = match v["type"].as_str() {
                Some("ai-title") => v["aiTitle"].as_str(),
                Some("summary") => v["summary"].as_str(),
                Some("last-prompt") if title.is_empty() => v["lastPrompt"].as_str(),
                _ => None,
            };
            if let Some(t) = t.filter(|t| !t.trim().is_empty()) {
                title = strip_ide_context(t).trim().to_string();
                if v["type"] != "last-prompt" {
                    break;
                }
            }
        }
        if title.is_empty() {
            let mut head = Vec::new();
            if f.seek(SeekFrom::Start(0)).is_ok() {
                let _ = std::io::Read::by_ref(&mut f).take(CHUNK).read_to_end(&mut head);
            }
            for line in String::from_utf8_lossy(&head).lines() {
                if !line.contains("\"type\":\"user\"") {
                    continue;
                }
                let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
                if v["type"] != "user" || v["isSidechain"] == true || v["isMeta"] == true {
                    continue;
                }
                let t = typed_text(&v["message"]["content"]);
                if !t.is_empty() {
                    title = strip_ide_context(&t).trim().to_string();
                    break;
                }
            }
        }
        if title.is_empty() {
            continue; // nothing was ever said in it
        }
        let title: String = title.lines().next().unwrap_or("").chars().take(90).collect();
        out.push(SessionInfo { id, title, modified });
        if out.len() >= max {
            break;
        }
    }
    out
}

/// Read a stored conversation back for display.
pub fn load_transcript(workspace: &std::path::Path, id: &str) -> Vec<TranscriptEntry> {
    let Some(path) = session_dirs(workspace).into_iter().map(|d| d.join(format!("{id}.jsonl"))).find(|p| p.is_file()) else {
        return Vec::new();
    };
    let Ok(f) = std::fs::File::open(path) else { return Vec::new() };
    let mut out: Vec<TranscriptEntry> = Vec::new();
    for line in BufReader::new(f).lines().map_while(Result::ok) {
        // Most of the file is request bookkeeping; only parse turns.
        if !(line.contains("\"type\":\"user\"") || line.contains("\"type\":\"assistant\"")) {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
        if v["isSidechain"] == true || v["isMeta"] == true {
            continue;
        }
        let content = &v["message"]["content"];
        match v["type"].as_str() {
            Some("user") => {
                let t = typed_text(content);
                if !t.is_empty() {
                    out.push(TranscriptEntry::User(strip_ide_context(&t).to_string()));
                }
                for b in content.as_array().into_iter().flatten().filter(|b| b["type"] == "tool_result") {
                    out.push(TranscriptEntry::ToolResult {
                        id: b["tool_use_id"].as_str().unwrap_or("").to_string(),
                        output: result_text(&b["content"]).chars().take(4000).collect(),
                        is_error: b["is_error"].as_bool().unwrap_or(false),
                    });
                }
            }
            Some("assistant") => {
                for b in content.as_array().into_iter().flatten() {
                    match b["type"].as_str() {
                        Some("text") => {
                            if let Some(t) = b["text"].as_str().filter(|t| !t.trim().is_empty()) {
                                out.push(TranscriptEntry::Assistant(t.to_string()));
                            }
                        }
                        Some("tool_use") => out.push(TranscriptEntry::Tool {
                            id: b["id"].as_str().unwrap_or("").to_string(),
                            name: b["name"].as_str().unwrap_or("tool").to_string(),
                            input: b["input"].clone(),
                        }),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    // A very long conversation: the recent part is what matters on screen.
    const KEEP: usize = 600;
    if out.len() > KEEP {
        out.drain(..out.len() - KEEP);
    }
    out
}

/// Slash commands that only make sense in the terminal UI, or are internal.
fn hidden_command(name: &str) -> bool {
    name.starts_with("__")
        || browser_command(name).is_some()
        || matches!(
            name,
            // Terminal UI only.
            "heapdump" | "color" | "focus" | "doctor" | "send-to-project" | "reload-plugins" | "workflow-launch-exec" | "agents" | "auto-mode-setup" | "import"
        )
}

/// Commands that do nothing here but open a web page; the page they open.
/// They are kept out of the list, and typing one shows the link instead of
/// launching a browser.
pub fn browser_command(name: &str) -> Option<&'static str> {
    match name {
        "usage-credits" | "extra-usage" => Some("https://claude.ai/settings/usage"),
        "design-consent" | "design-revoke" => Some("https://claude.ai/design"),
        "insights" | "team-onboarding" => Some(""),
        _ => None,
    }
}

fn parse_commands(list: &Value) -> Vec<crate::ai::SlashCommand> {
    list.as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| {
            let name = c["name"].as_str()?;
            if hidden_command(name) {
                return None;
            }
            Some(crate::ai::SlashCommand {
                name: name.to_string(),
                description: c["description"].as_str().unwrap_or("").to_string(),
                hint: c["argumentHint"].as_str().unwrap_or("").to_string(),
            })
        })
        .collect()
}

struct Proc {
    child: Child,
    stdin: ChildStdin,
    model: Option<String>,
    mode: String,
    /// A message was sent and its turn has not reported its end: if the
    /// process dies now, the reader still ends the turn.
    pending: Arc<std::sync::atomic::AtomicBool>,
}

/// One conversation with the CLI.
#[derive(Default)]
pub struct ClaudeSession {
    id: Arc<Mutex<Option<String>>>,
    proc: Arc<Mutex<Option<Proc>>>,
    seq: Arc<AtomicU64>,
    /// Reasoning effort picked in the panel; re-applied to every process
    /// this session starts. `None`: whatever the user's Claude settings say.
    effort: Mutex<Option<String>>,
    /// The panel's conversation this session belongs to (`threads.rs`):
    /// its events and the requests it waits on carry it. 0: untagged.
    conv: u64,
    /// The folder the CLI runs in when it is not the window's project (a
    /// conversation resumed from another project's history).
    cwd: Mutex<Option<PathBuf>>,
    /// When the CLI last said or was sent anything (ms since the epoch),
    /// for putting idle conversations to sleep.
    last_io: Arc<AtomicU64>,
}

/// Live sessions by conversation, so an answer reaches the process that
/// asked even when another conversation is in front (`respond_*`).
fn sessions() -> &'static Mutex<std::collections::HashMap<u64, std::sync::Weak<Mutex<Option<Proc>>>>> {
    static S: std::sync::OnceLock<Mutex<std::collections::HashMap<u64, std::sync::Weak<Mutex<Option<Proc>>>>>> = std::sync::OnceLock::new();
    S.get_or_init(Default::default)
}

/// A request the CLI waits on, as the editor names it: the conversation
/// in front (`c3|<the CLI's id>`), so two CLIs' ids never collide and the
/// answer finds its process.
pub fn tag_request(conv: u64, rid: &str) -> String {
    if conv == 0 {
        rid.to_string()
    } else {
        format!("c{conv}|{rid}")
    }
}

/// The conversation a tagged request belongs to, and the CLI's own id.
pub fn request_conv(rid: &str) -> Option<(u64, &str)> {
    let (c, raw) = rid.strip_prefix('c')?.split_once('|')?;
    Some((c.parse().ok()?, raw))
}

/// An event from conversation `conv`'s CLI (`threads::route` delivers it).
fn tag_event(conv: u64, e: UserEvent) -> UserEvent {
    if conv == 0 {
        e
    } else {
        UserEvent::ClaudeConv { conv, ev: Box::new(e) }
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

impl ClaudeSession {
    /// A session no conversation names (its events are not tagged).
    #[allow(dead_code)]
    pub fn new() -> Self {
        Self::default()
    }

    /// The session of the panel's conversation `conv`.
    pub fn for_conv(conv: u64) -> Self {
        let s = Self {
            id: Default::default(),
            proc: Default::default(),
            seq: Default::default(),
            effort: Default::default(),
            conv,
            cwd: Default::default(),
            last_io: Default::default(),
        };
        sessions().lock().unwrap().insert(conv, Arc::downgrade(&s.proc));
        s
    }

    /// Run the CLI in `dir` instead of the window's project (`None`: the
    /// project). Takes effect when the process next starts.
    pub fn set_cwd(&self, dir: Option<PathBuf>) {
        *self.cwd.lock().unwrap() = dir;
    }

    pub fn cwd(&self) -> Option<PathBuf> {
        self.cwd.lock().unwrap().clone()
    }

    /// How long the CLI has said and been sent nothing.
    pub fn quiet_for(&self) -> std::time::Duration {
        std::time::Duration::from_millis(now_ms().saturating_sub(self.last_io.load(Ordering::Relaxed)))
    }


    /// Forget the conversation: the next message starts a fresh session.
    pub fn reset(&self) {
        if let Some(mut p) = self.proc.lock().unwrap().take() {
            let _ = p.child.kill();
            // Reaped off the UI thread, or it stays a zombie until the
            // editor quits (the reader thread no longer finds it to wait on).
            let _ = std::thread::Builder::new().name("ide2-claude-reap".into()).spawn(move || {
                let _ = p.child.wait();
            });
        }
        *self.id.lock().unwrap() = None;
    }

    /// The CLI's process id while one runs (Resource Meter).
    pub fn pid(&self) -> Option<u32> {
        self.proc.lock().unwrap().as_ref().map(|p| p.child.id())
    }

    /// Stop the process but keep the conversation: the next message starts
    /// the CLI again with `--resume` (Resource Meter's Sleep). Returns
    /// whether a process was running.
    pub fn sleep(&self) -> bool {
        match self.proc.lock().unwrap().take() {
            Some(mut p) => {
                let _ = p.child.kill();
                // Reaped off the UI thread (it ends at once after the kill).
                let _ = std::thread::Builder::new().name("ide2-claude-reap".into()).spawn(move || {
                    let _ = p.child.wait();
                });
                true
            }
            None => false,
        }
    }

    /// Continue a stored conversation: the next message resumes `id`.
    pub fn resume(&self, id: &str) {
        self.reset();
        *self.id.lock().unwrap() = Some(id.to_string());
    }

    pub fn session_id(&self) -> Option<String> {
        self.id.lock().unwrap().clone()
    }

    fn alive(&self) -> bool {
        let mut g = self.proc.lock().unwrap();
        let running = match g.as_mut() {
            Some(p) => matches!(p.child.try_wait(), Ok(None)),
            None => false,
        };
        if !running {
            *g = None;
        }
        running
    }

    /// Start the CLI without sending anything, so its slash commands, model
    /// list and account are known before the first message. No model call
    /// is made.
    pub fn warm_up(&self, proxy: &EventLoopProxy<UserEvent>, workspace: &PathBuf, model: Option<String>, mode: &str) {
        if self.alive() {
            return;
        }
        let model = model.filter(|m| m != "default");
        if let Err(e) = self.spawn(proxy, workspace, model, mode) {
            tracing::warn!("claude warm-up failed: {e}");
        }
    }

    /// Set the reasoning effort (`low` … `max`; `None` goes back to the
    /// user's own default). Takes effect from the next message.
    pub fn set_effort(&self, level: Option<&str>) {
        *self.effort.lock().unwrap() = level.map(str::to_string);
        if self.control(json!({"subtype": "apply_flag_settings", "settings": {"effortLevel": level}})) {
            self.request_settings();
        }
    }

    /// Ask what model and effort are in force (answered as `ClaudeSettings`).
    pub fn request_settings(&self) {
        self.control(json!({"subtype": "get_settings"}));
    }

    /// Ask how the context window is used (answered as `ClaudeContext`).
    pub fn request_context(&self) -> bool {
        self.control(json!({"subtype": "get_context_usage"}))
    }

    /// Ask for the MCP servers and their state (answered as `ClaudeMcp`).
    pub fn request_mcp(&self) -> bool {
        self.control(json!({"subtype": "mcp_status"}))
    }

    /// Switch model for the running session (applied at spawn otherwise).
    pub fn set_model(&self, model: Option<&str>) {
        let changed = {
            let mut g = self.proc.lock().unwrap();
            match g.as_mut() {
                Some(p) if p.model.as_deref() != model => {
                    p.model = model.map(str::to_string);
                    true
                }
                _ => false,
            }
        };
        if changed {
            self.control(json!({"subtype": "set_model", "model": model.unwrap_or("default")}));
            // Effort is remembered per model, so it may have moved too.
            self.request_settings();
        }
    }

    pub fn has_session(&self) -> bool {
        self.id.lock().unwrap().is_some()
    }

    fn next_id(&self, prefix: &str) -> String {
        format!("{prefix}-{}", self.seq.fetch_add(1, Ordering::Relaxed))
    }

    fn write(&self, v: &Value) -> bool {
        self.last_io.store(now_ms(), Ordering::Relaxed);
        write_to(&self.proc, v)
    }

    /// Answer request `rid` (a tagged id goes to its own conversation's
    /// process, whichever session is asked to answer): `make` builds the
    /// line from the CLI's own id.
    fn answer(&self, rid: &str, make: impl Fn(&str) -> Value) -> bool {
        match request_conv(rid) {
            Some((conv, raw)) if conv != self.conv => {
                let slot = sessions().lock().unwrap().get(&conv).and_then(|w| w.upgrade());
                match slot {
                    Some(slot) => write_to(&slot, &make(raw)),
                    None => false,
                }
            }
            Some((_, raw)) => self.write(&make(raw)),
            None => self.write(&make(rid)),
        }
    }

    fn control(&self, request: Value) -> bool {
        let id = self.next_id("ide2");
        self.write(&json!({"type": "control_request", "request_id": id, "request": request}))
    }

    /// Stop the current turn (the process and session stay alive).
    pub fn stop(&self) {
        if !self.control(json!({"subtype": "interrupt"})) {
            // No live process: nothing to stop.
        }
    }

    /// Switch permission mode for the running session (applied at spawn
    /// otherwise).
    pub fn set_mode(&self, mode: &str) {
        let changed = {
            let mut g = self.proc.lock().unwrap();
            match g.as_mut() {
                Some(p) if p.mode != mode => {
                    p.mode = mode.to_string();
                    true
                }
                _ => false,
            }
        };
        if changed {
            self.control(json!({"subtype": "set_permission_mode", "mode": mode}));
        }
    }

    /// Answer a `can_use_tool` request. `always` echoes one of the CLI's
    /// permission suggestions back so it stops asking (e.g. switch the
    /// session to auto-accept edits, or allow this command from now on).
    pub fn respond_permission(&self, request_id: &str, allow: bool, input: &Value, always: Option<&Value>) {
        let response = if allow {
            let mut r = json!({"behavior": "allow", "updatedInput": input});
            if let Some(s) = always {
                r["updatedPermissions"] = json!([s]);
            }
            r
        } else {
            json!({"behavior": "deny", "message": "The user declined this action."})
        };
        self.answer(request_id, |rid| {
            json!({
                "type": "control_response",
                "response": {"subtype": "success", "request_id": rid, "response": response}
            })
        });
    }

    /// Refuse a `can_use_tool` request with `message` as the reason Claude
    /// is given.
    pub fn deny_with(&self, request_id: &str, message: &str) {
        self.answer(request_id, |rid| {
            json!({
                "type": "control_response",
                "response": {"subtype": "success", "request_id": rid, "response": {"behavior": "deny", "message": message}}
            })
        });
    }

    /// Answer a call to one of the editor's tools (`ClaudeIdeTool`).
    /// `content` is MCP content blocks (text, image).
    pub fn respond_ide_tool(&self, request_id: &str, rpc_id: &Value, content: Vec<Value>, is_error: bool) {
        // A call the test harness made (`cmd idetool:…`): print the answer.
        if let Some(tag) = request_id.strip_prefix("harness:") {
            return crate::claude_debug::harness_reply(tag, &content, is_error);
        }
        self.answer(request_id, |rid| {
            json!({
                "type": "control_response",
                "response": {
                    "subtype": "success",
                    "request_id": rid,
                    "response": {"mcp_response": {"jsonrpc": "2.0", "id": rpc_id, "result": {"content": content, "isError": is_error}}}
                }
            })
        });
    }

    /// Send one user message, starting (or resuming) the CLI process first
    /// if needed. `content` is the message's content blocks (text, images);
    /// `model` is a CLI alias (`sonnet`, `opus`, …) or `None`.
    pub fn send(
        &self,
        proxy: EventLoopProxy<UserEvent>,
        workspace: PathBuf,
        content: Vec<Value>,
        model: Option<String>,
        mode: &str,
    ) {
        let model = model.filter(|m| m != "default");
        let conv = self.conv;
        // A model switch on a live process goes through `set_model`.
        if self.alive() {
            self.set_model(model.as_deref());
            self.set_mode(mode);
        } else if let Err(e) = self.spawn(&proxy, &workspace, model, mode) {
            let _ = proxy.send_event(tag_event(
                conv,
                UserEvent::ChatAssistantDelta {
                    content: format!(
                        "**Claude Code CLI failed to start:** {e}\n\nInstall it from https://claude.ai/code and run `claude` once to sign in."
                    ),
                },
            ));
            let _ = proxy.send_event(tag_event(conv, UserEvent::ChatAssistantDone));
            return;
        }
        let ok = self.write(&json!({
            "type": "user",
            "message": {"role": "user", "content": content},
            "parent_tool_use_id": null
        }));
        if ok {
            if let Some(p) = self.proc.lock().unwrap().as_ref() {
                p.pending.store(true, Ordering::Relaxed);
            }
        }
        if !ok {
            let _ = proxy.send_event(tag_event(conv, UserEvent::ChatAssistantDelta { content: "**Claude Code CLI is not running.** Try again.".into() }));
            let _ = proxy.send_event(tag_event(conv, UserEvent::ChatAssistantDone));
        }
    }

    fn spawn(&self, proxy: &EventLoopProxy<UserEvent>, workspace: &PathBuf, model: Option<String>, mode: &str) -> std::io::Result<()> {
        // A conversation from another project's history runs there.
        let own_cwd = self.cwd();
        let workspace = own_cwd.as_ref().filter(|d| d.is_dir()).unwrap_or(workspace);
        let mut cmd = Command::new(program());
        cmd.args([
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--include-partial-messages",
            "--permission-prompt-tool",
            "stdio",
            "--permission-prompts",
            "host",
            "--permission-mode",
            mode,
        ])
        // The editor's own tools, served in-process over the control
        // channel. The browser's are pre-approved, since they only drive
        // this window; of the debugger's, those that read or steer a running
        // session (`claude_debug::PRE_APPROVED`). Starting a program,
        // evaluating code in it and conditional breakpoints ask first.
        .args(["--mcp-config", r#"{"mcpServers":{"ide2":{"type":"sdk","name":"ide2"}}}"#])
        .args(["--allowedTools", &pre_approved_tools()])
        // Stream the reasoning summaries, not just "thinking…".
        .args(["--thinking-display", "summarized"])
        .args(["--append-system-prompt", IDE_PROMPT])
        .current_dir(workspace)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
        if let Some(id) = self.id.lock().unwrap().clone() {
            cmd.arg("--resume").arg(id);
        }
        if let Some(m) = &model {
            cmd.arg("--model").arg(m);
        }
        // Running from inside a Claude Code terminal must still work.
        cmd.env_remove("CLAUDECODE");
        let mut child = cmd.spawn()?;
        let stdin = child.stdin.take().ok_or_else(|| std::io::Error::other("no stdin"))?;
        let stdout = child.stdout.take().ok_or_else(|| std::io::Error::other("no stdout"))?;
        // Drain stderr as it comes. Left unread, a chatty CLI fills the pipe
        // and blocks; only the tail is kept, for the message shown if the
        // process dies.
        let stderr_tail: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
        if let Some(err) = child.stderr.take() {
            let tail = stderr_tail.clone();
            let _ = std::thread::Builder::new().name("ide2-claude-err".into()).spawn(move || {
                for line in BufReader::new(err).lines().map_while(Result::ok) {
                    let mut t = tail.lock().unwrap();
                    t.push_str(&line);
                    t.push('\n');
                    if t.len() > 4096 {
                        let cut = t.len() - 4096;
                        let cut = (cut..t.len()).find(|i| t.is_char_boundary(*i)).unwrap_or(t.len());
                        t.drain(..cut);
                    }
                }
            });
        }
        let stderr = stderr_tail;
        let pending = Arc::new(std::sync::atomic::AtomicBool::new(false));
        *self.proc.lock().unwrap() = Some(Proc { child, stdin, model, mode: mode.to_string(), pending: pending.clone() });
        self.control(json!({"subtype": "initialize", "sdkMcpServers": ["ide2"]}));
        if let Some(level) = self.effort.lock().unwrap().clone() {
            self.control(json!({"subtype": "apply_flag_settings", "settings": {"effortLevel": level}}));
        }
        self.request_settings();

        let proxy = proxy.clone();
        let session = self.id.clone();
        let proc_slot = self.proc.clone();
        let (conv, last_io) = (self.conv, self.last_io.clone());
        last_io.store(now_ms(), Ordering::Relaxed);
        std::thread::Builder::new()
            .name("ide2-claude".into())
            .spawn(move || read_loop(proxy, stdout, stderr, session, proc_slot, pending, conv, last_io))
            .map(|_| ())
    }
}

impl Drop for ClaudeSession {
    /// A closed conversation's CLI goes with it (its reader would otherwise
    /// keep the process, and itself, alive): its input is closed so it ends
    /// as it would at the end of a session, and it is killed if it has not
    /// within two seconds.
    fn drop(&mut self) {
        let taken = self.proc.lock().map(|mut g| g.take()).unwrap_or(None);
        if let Some(Proc { mut child, stdin, .. }) = taken {
            drop(stdin);
            let _ = std::thread::Builder::new().name("ide2-claude-reap".into()).spawn(move || {
                for _ in 0..20 {
                    if matches!(child.try_wait(), Ok(Some(_))) {
                        return;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
                let _ = child.kill();
                let _ = child.wait();
            });
        }
    }
}

/// Write one JSON line to a session's process.
fn write_to(slot: &Mutex<Option<Proc>>, v: &Value) -> bool {
    let mut g = slot.lock().unwrap();
    let Some(p) = g.as_mut() else { return false };
    let mut line = v.to_string();
    line.push('\n');
    p.stdin.write_all(line.as_bytes()).and_then(|_| p.stdin.flush()).is_ok()
}

/// Text of a `tool_result` content (string or array of text blocks).
fn result_text(c: &Value) -> String {
    match c {
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .filter_map(|b| b["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn read_loop(
    proxy: EventLoopProxy<UserEvent>,
    stdout: std::process::ChildStdout,
    stderr: Arc<Mutex<String>>,
    session: Arc<Mutex<Option<String>>>,
    proc_slot: Arc<Mutex<Option<Proc>>>,
    pending: Arc<std::sync::atomic::AtomicBool>,
    conv: u64,
    last_io: Arc<AtomicU64>,
) {
    // Every event names its conversation (`threads.rs` routes it).
    let send = |e: UserEvent| {
        let _ = proxy.send_event(tag_event(conv, e));
    };
    // Message ids whose text already streamed as deltas (the full assistant
    // message repeats it).
    let mut streamed: std::collections::HashSet<String> = Default::default();
    let mut current_msg = String::new();
    let mut in_turn = false;
    for line in BufReader::new(stdout).lines() {
        let Ok(line) = line else { break };
        last_io.store(now_ms(), Ordering::Relaxed);
        let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
        match v["type"].as_str().unwrap_or("") {
            "system" if v["subtype"] == "init" => {
                if let Some(id) = v["session_id"].as_str() {
                    *session.lock().unwrap() = Some(id.to_string());
                }
                send(UserEvent::ClaudeInit {
                    model: v["model"].as_str().unwrap_or("").to_string(),
                    mode: v["permissionMode"].as_str().unwrap_or("").to_string(),
                });
            }
            // The mode changed (from here, or by an "always allow" answer).
            "system" if v["subtype"] == "status" && v["permissionMode"].is_string() => {
                send(UserEvent::ClaudeInit { model: String::new(), mode: v["permissionMode"].as_str().unwrap_or("").to_string() });
            }
            "system" if v["subtype"] == "commands_changed" => {
                send(UserEvent::ClaudeCommands { commands: parse_commands(&v["commands"]) });
            }
            // The answer to `initialize`: what this install offers.
            "control_response" if v["response"]["response"]["commands"].is_array() => {
                let r = &v["response"]["response"];
                let models = r["models"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|m| {
                        Some(crate::ai::ClaudeModel {
                            value: m["value"].as_str()?.to_string(),
                            name: m["displayName"].as_str().unwrap_or("").to_string(),
                            description: m["description"].as_str().unwrap_or("").to_string(),
                            resolved: m["resolvedModel"].as_str().unwrap_or("").to_string(),
                            efforts: m["supportedEffortLevels"].as_array().into_iter().flatten().filter_map(|e| e.as_str().map(str::to_string)).collect(),
                        })
                    })
                    .collect();
                let acct = &r["account"];
                let account = [acct["email"].as_str(), acct["subscriptionType"].as_str()].into_iter().flatten().collect::<Vec<_>>().join(" · ");
                send(UserEvent::ClaudeInfo { commands: parse_commands(&r["commands"]), models, account });
            }
            // `get_settings`: the model and reasoning effort in force.
            "control_response" if v["response"]["response"]["applied"].is_object() => {
                let a = &v["response"]["response"]["applied"];
                send(UserEvent::ClaudeSettings {
                    model: a["model"].as_str().unwrap_or("").to_string(),
                    effort: a["effort"].as_str().unwrap_or("").to_string(),
                });
            }
            // `get_context_usage`.
            "control_response" if v["response"]["response"]["categories"].is_array() => {
                let r = &v["response"]["response"];
                let categories = r["categories"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|c| (c["name"].as_str().unwrap_or("").to_string(), c["tokens"].as_u64().unwrap_or(0), c["kind"].as_str().unwrap_or("").to_string()))
                    .collect();
                send(UserEvent::ClaudeContext {
                    total: r["totalTokens"].as_u64().unwrap_or(0),
                    max: r["maxTokens"].as_u64().unwrap_or(0),
                    percent: r["percentage"].as_u64().unwrap_or(0) as u32,
                    categories,
                });
            }
            // `mcp_status`.
            "control_response" if v["response"]["response"]["mcpServers"].is_array() => {
                let servers = v["response"]["response"]["mcpServers"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|s| (s["name"].as_str().unwrap_or("").to_string(), s["status"].as_str().unwrap_or("").to_string(), s["error"].as_str().unwrap_or("").to_string()))
                    .collect();
                send(UserEvent::ClaudeMcp { servers });
            }
            "stream_event" => {
                in_turn = true;
                let ev = &v["event"];
                match ev["type"].as_str().unwrap_or("") {
                    "message_start" => current_msg = ev["message"]["id"].as_str().unwrap_or("").to_string(),
                    "content_block_delta" => {
                        if let Some(t) = ev["delta"]["text"].as_str() {
                            if !t.is_empty() {
                                streamed.insert(current_msg.clone());
                                send(UserEvent::ChatAssistantDelta { content: t.to_string() });
                            }
                        } else if ev["delta"]["type"] == "thinking_delta" {
                            send(UserEvent::ClaudeThinking { text: ev["delta"]["thinking"].as_str().unwrap_or("").to_string() });
                        }
                    }
                    _ => {}
                }
            }
            "assistant" => {
                let msg_id = v["message"]["id"].as_str().unwrap_or("").to_string();
                if let Some(blocks) = v["message"]["content"].as_array() {
                    for b in blocks {
                        match b["type"].as_str() {
                            Some("tool_use") => send(UserEvent::ClaudeTool {
                                id: b["id"].as_str().unwrap_or("").to_string(),
                                name: b["name"].as_str().unwrap_or("tool").to_string(),
                                input: b["input"].clone(),
                            }),
                            // Older CLIs without partial messages.
                            Some("text") if !streamed.contains(&msg_id) => {
                                if let Some(t) = b["text"].as_str() {
                                    send(UserEvent::ChatAssistantDelta { content: t.to_string() });
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            "user" => {
                if let Some(blocks) = v["message"]["content"].as_array() {
                    for b in blocks.iter().filter(|b| b["type"] == "tool_result") {
                        let id = b["tool_use_id"].as_str().unwrap_or("").to_string();
                        send(UserEvent::ClaudeToolResult {
                            id: id.clone(),
                            output: result_text(&b["content"]),
                            is_error: b["is_error"].as_bool().unwrap_or(false),
                        });
                        // A picture the tool returned (an image file that
                        // was read, a screenshot): show it.
                        for img in b["content"].as_array().into_iter().flatten().filter(|c| c["type"] == "image") {
                            if let Some(data) = img["source"]["data"].as_str() {
                                send(UserEvent::ClaudeToolImage {
                                    tool_use_id: id.clone(),
                                    media_type: img["source"]["media_type"].as_str().unwrap_or("").to_string(),
                                    data: data.to_string(),
                                });
                            }
                        }
                    }
                }
            }
            // The CLI talking to the editor's in-process MCP server.
            "control_request" if v["request"]["subtype"] == "mcp_message" => {
                let m = &v["request"]["message"];
                let request_id = v["request_id"].as_str().unwrap_or("").to_string();
                let rpc_id = m["id"].clone();
                let result = match m["method"].as_str() {
                    Some("initialize") => Some(json!({
                        "protocolVersion": m["params"]["protocolVersion"].as_str().unwrap_or("2025-06-18"),
                        "capabilities": {"tools": {}},
                        "serverInfo": {"name": "ide2", "version": env!("CARGO_PKG_VERSION")},
                    })),
                    Some("tools/list") => Some(ide_tools()),
                    // Carried out on the UI thread, which answers when the
                    // page has loaded / the snapshot is ready.
                    Some("tools/call") => {
                        send(UserEvent::ClaudeIdeTool {
                            request_id: tag_request(conv, &request_id),
                            rpc_id: rpc_id.clone(),
                            name: m["params"]["name"].as_str().unwrap_or("").to_string(),
                            args: m["params"]["arguments"].clone(),
                        });
                        None
                    }
                    // Notifications, pings.
                    _ => Some(json!({})),
                };
                if let Some(result) = result {
                    let reply = json!({
                        "type": "control_response",
                        "response": {
                            "subtype": "success",
                            "request_id": request_id,
                            "response": {"mcp_response": {"jsonrpc": "2.0", "id": if rpc_id.is_null() { json!(0) } else { rpc_id }, "result": result}}
                        }
                    });
                    if let Some(p) = proc_slot.lock().unwrap().as_mut() {
                        let mut line = reply.to_string();
                        line.push('\n');
                        let _ = p.stdin.write_all(line.as_bytes()).and_then(|_| p.stdin.flush());
                    }
                }
            }
            "control_request" if v["request"]["subtype"] == "can_use_tool" => {
                let r = &v["request"];
                send(UserEvent::ClaudePermission {
                    request_id: tag_request(conv, v["request_id"].as_str().unwrap_or("")),
                    // The debugger's own tools by their name (`claude_debug`
                    // words their prompt).
                    tool: r["tool_name"].as_str().filter(|n| n.starts_with("mcp__ide2__debug_")).or(r["display_name"].as_str()).or(r["tool_name"].as_str()).unwrap_or("tool").to_string(),
                    tool_use_id: r["tool_use_id"].as_str().unwrap_or("").to_string(),
                    input: r["input"].clone(),
                    suggestion: r["permission_suggestions"].as_array().and_then(|a| a.first()).cloned(),
                });
            }
            "control_cancel_request" => send(UserEvent::ClaudePermissionCancel {
                request_id: tag_request(conv, v["request_id"].as_str().unwrap_or("")),
            }),
            "result" => {
                in_turn = false;
                pending.store(false, Ordering::Relaxed);
                if let Some(id) = v["session_id"].as_str() {
                    *session.lock().unwrap() = Some(id.to_string());
                }
                let error = if v["is_error"].as_bool().unwrap_or(false) {
                    Some(
                        v["result"]
                            .as_str()
                            .map(str::to_string)
                            .unwrap_or_else(|| v["subtype"].as_str().unwrap_or("error").replace('_', " ")),
                    )
                } else {
                    None
                };
                send(UserEvent::ClaudeTurnDone {
                    turns: v["num_turns"].as_u64().unwrap_or(1),
                    duration_ms: v["duration_ms"].as_u64().unwrap_or(0),
                    cost_usd: v["total_cost_usd"].as_f64().unwrap_or(0.0),
                    error,
                });
                send(UserEvent::ChatAssistantDone);
            }
            _ => {}
        }
    }
    // The process ended (killed, crashed, or signed out). Only reap it if
    // the slot still holds this process (a newer one may have replaced it).
    {
        let mut slot = proc_slot.lock().unwrap();
        if slot.as_ref().is_some_and(|p| Arc::ptr_eq(&p.pending, &pending)) {
            if let Some(mut p) = slot.take() {
                let _ = p.child.wait();
            }
        }
    }
    // Give the stderr reader a moment to collect the last lines.
    std::thread::sleep(std::time::Duration::from_millis(60));
    let err_text: String = {
        let t = stderr.lock().unwrap();
        let lines: Vec<&str> = t.lines().collect();
        lines[lines.len().saturating_sub(20)..].join("\n")
    };
    if in_turn || pending.load(Ordering::Relaxed) || !err_text.trim().is_empty() {
        let msg = err_text.trim();
        if !msg.is_empty() {
            send(UserEvent::ChatAssistantDelta { content: format!("\n**Claude Code CLI:** {msg}\n") });
        }
        send(UserEvent::ChatAssistantDone);
    }
}

/// One-line description of a tool call (shown in its card header).
pub fn tool_summary(name: &str, input: &Value) -> String {
    let short = |v: &Value| -> String {
        let s = v.as_str().unwrap_or("").replace('\n', " ");
        if s.chars().count() > 90 {
            format!("{}…", s.chars().take(90).collect::<String>())
        } else {
            s
        }
    };
    let file = |v: &Value| -> String {
        let p = v.as_str().unwrap_or("");
        std::path::Path::new(p).file_name().and_then(|n| n.to_str()).unwrap_or(p).to_string()
    };
    match name {
        "Read" | "Write" | "Edit" | "MultiEdit" | "NotebookEdit" => file(&input["file_path"]),
        "Bash" => short(&input["command"]),
        "Grep" => short(&input["pattern"]),
        "Glob" => short(&input["pattern"]),
        "LS" => file(&input["path"]),
        "WebFetch" => short(&input["url"]),
        "WebSearch" => short(&input["query"]),
        "Task" | "Agent" => short(&input["description"]),
        "mcp__ide2__browser_navigate" => short(&input["url"]),
        "mcp__ide2__browser_screenshot" => "screenshot".into(),
        "mcp__ide2__browser_read" => "read page".into(),
        "mcp__ide2__browser_console" => "console".into(),
        "mcp__ide2__browser_click" => format!("click {}", short(&input["selector"])),
        "mcp__ide2__browser_type" => format!("type into {}", short(&input["selector"])),
        "mcp__ide2__browser_eval" => short(&input["script"]),
        "mcp__ide2__diagnostics" => match input["file"].as_str() {
            Some(f) => format!("{}{}", file(&json!(f)), input["severity"].as_str().map(|s| format!(" · {s}s")).unwrap_or_default()),
            None => format!("project{}", input["severity"].as_str().map(|s| format!(" · {s}s")).unwrap_or_default()),
        },
        "mcp__ide2__browser_source_of" => if input["selector"].is_string() { format!("source of {}", short(&input["selector"])) } else { format!("source of {}, {}", input["x"], input["y"]) },
        n if n.starts_with("mcp__ide2__debug_") => crate::claude_debug::tool_label(n, input),
        "TodoWrite" => {
            let todos = input["todos"].as_array().map(|a| a.as_slice()).unwrap_or(&[]);
            let done = todos.iter().filter(|t| t["status"] == "completed").count();
            format!("{done} of {} done", todos.len())
        }
        _ => String::new(),
    }
}

/// Lines describing what a tool call will do, for its expanded card and for
/// permission prompts: the command, or a `-`/`+` diff for edits.
pub fn tool_detail(name: &str, input: &Value) -> Vec<String> {
    let lines = |s: &str, prefix: &str, max: usize| -> Vec<String> {
        let mut v: Vec<String> = s.lines().take(max).map(|l| format!("{prefix}{l}")).collect();
        let n = s.lines().count();
        if n > max {
            v.push(format!("{prefix}… {} more lines", n - max));
        }
        v
    };
    match name {
        "Bash" => {
            let mut v = vec![format!("$ {}", input["command"].as_str().unwrap_or(""))];
            if let Some(d) = input["description"].as_str() {
                v.insert(0, format!("# {d}"));
            }
            v
        }
        "Edit" => {
            let mut v = lines(input["old_string"].as_str().unwrap_or(""), "- ", 12);
            v.extend(lines(input["new_string"].as_str().unwrap_or(""), "+ ", 12));
            v
        }
        "MultiEdit" => {
            let mut v = Vec::new();
            for e in input["edits"].as_array().into_iter().flatten().take(4) {
                v.extend(lines(e["old_string"].as_str().unwrap_or(""), "- ", 6));
                v.extend(lines(e["new_string"].as_str().unwrap_or(""), "+ ", 6));
            }
            v
        }
        "Write" => lines(input["content"].as_str().unwrap_or(""), "+ ", 16),
        // The plan as a checklist.
        "TodoWrite" => input["todos"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|t| {
                let mark = match t["status"].as_str() {
                    Some("completed") => "[x]",
                    Some("in_progress") => "[>]",
                    _ => "[ ]",
                };
                format!("{mark} {}", t["content"].as_str().unwrap_or(""))
            })
            .collect(),
        "Read" | "Glob" | "Grep" | "LS" => vec![input["file_path"]
            .as_str()
            .or(input["path"].as_str())
            .or(input["pattern"].as_str())
            .unwrap_or("")
            .to_string()],
        // The one-line label says it; the card shows the debugger's answer.
        n if n.starts_with("mcp__ide2__debug_") => Vec::new(),
        _ => {
            let s = serde_json::to_string_pretty(input).unwrap_or_default();
            lines(&s, "", 12)
        }
    }
}
