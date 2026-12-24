//! Claude drives the real debugger: the `debug_*` tools of the editor's
//! in-process MCP server (`ide2`, see `claude_cli::ide_tools`).
//!
//! The tools run on the same session the person uses by hand (`App::dap`,
//! `App::debug`): the editor follows the stopped line, breakpoints appear in
//! the gutter, output lands in the Debug Console, and a chip in the status
//! bar and the Run and Debug view says Claude is driving.
//!
//! Run control is blocking from Claude's side: `debug_start`,
//! `debug_continue`, `debug_step` and `debug_pause` answer only when the
//! program next stops (with where, why, the source around it, the locals and
//! the call stack), exits, or a timeout passes. Each such call is a `Wait`;
//! every way a session can end answers all of them, so no call is left
//! hanging (an unanswered call blocks Claude's turn).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ide_dap_client::types::{StackFrame, Variable};
use ide_dap_client::DapClient;
use serde_json::{json, Value};

use crate::dap::{DapBridge, DebugState};
use crate::{tasks, tools, App, DebugTarget, UserEvent};

// ---------------------------------------------------------------- tools

/// The debugger tools Claude may call without asking: they only read or
/// steer a session that is already running (`claude_cli::spawn` passes them
/// to `--allowedTools`). `debug_start` (runs a program), `debug_evaluate`
/// (runs code in it) and `debug_set_breakpoints` (a condition or a logpoint
/// is code too) go through the user's permission prompt like Bash does —
/// a plain breakpoint is allowed without one (`claude_debug_permission_auto`).
pub const PRE_APPROVED: &[&str] = &[
    "debug_list",
    "debug_status",
    "debug_stack_trace",
    "debug_variables",
    "debug_output",
    "debug_continue",
    "debug_step",
    "debug_pause",
    "debug_stop",
    "debug_clear_breakpoints",
];

/// `debug_start` from what the CLI calls a tool in a permission request
/// (`mcp__ide2__debug_start`, or a display name containing it).
fn debug_tool_of(tool: &str) -> Option<&str> {
    let i = tool.find("debug_")?;
    let rest = &tool[i..];
    let end = rest.find(|c: char| !(c.is_ascii_lowercase() || c == '_')).unwrap_or(rest.len());
    Some(&rest[..end])
}

/// The debugger tools, as MCP tool descriptions (appended to the browser
/// tools in `tools/list`).
pub fn tool_list() -> Vec<Value> {
    let tool = |name: &str, description: &str, props: Value, required: &[&str]| {
        json!({"name": name, "description": description, "inputSchema": {"type": "object", "properties": props, "required": required}})
    };
    let frame = json!({"type": "integer", "description": "Stack frame index as listed by debug_stack_trace; 0 (the default) is where the program is paused."});
    let timeout = json!({"type": "integer", "description": "Seconds to wait for the program to stop (default 30, at most 300)."});
    vec![
        tool(
            "debug_list",
            "List what can be debugged in this project (Python and JavaScript/TypeScript files, npm scripts, pytest), the current debug session, and every breakpoint.",
            json!({}),
            &[],
        ),
        tool(
            "debug_start",
            "Run a program under the editor's debugger (Python: debugpy, JavaScript/TypeScript: js-debug) and wait until it first stops (breakpoint, uncaught exception, stop_on_entry) or exits. Returns where it stopped with the surrounding source, the locals, the call stack and new output — or the exit code and output. Set breakpoints first with debug_set_breakpoints. Replaces a session that is already running. Uncaught exceptions always pause the program. Give exactly one of file, module, target.",
            json!({
                "file": {"type": "string", "description": "Program to run, relative to the project root, e.g. app.py or src/index.ts"},
                "module": {"type": "string", "description": "Python only: run a module like `python -m`, e.g. pytest"},
                "target": {"type": "string", "description": "A target label from debug_list, e.g. npm run dev"},
                "args": {"type": "array", "items": {"type": "string"}, "description": "Command-line arguments for the program"},
                "stop_on_entry": {"type": "boolean", "description": "Pause on the program's first line"},
                "timeout": {"type": "integer", "description": "Seconds to wait for the first stop (default 60, at most 300)"},
            }),
            &[],
        ),
        tool(
            "debug_set_breakpoints",
            "Set breakpoints in a file; they show in the editor's gutter. Adds to the file's breakpoints unless replace is true. With condition, the program only stops when it is true. With log_message the program does not stop: the message is written to its output each time the line runs ({expression} parts are interpolated) — a logpoint, for tracing values through a loop. Works before or during a session; during one, the result says which lines the debugger accepted.",
            json!({
                "file": {"type": "string", "description": "Relative to the project root"},
                "lines": {"type": "array", "items": {"type": "integer"}, "description": "1-based line numbers"},
                "condition": {"type": "string", "description": "Expression in the program's language, e.g. total > 100"},
                "log_message": {"type": "string", "description": "Logpoint text, e.g. i={i} total={total}"},
                "replace": {"type": "boolean", "description": "Remove the file's other breakpoints first"},
            }),
            &["file", "lines"],
        ),
        tool(
            "debug_clear_breakpoints",
            "Remove breakpoints: the given lines of a file, every breakpoint of a file, or (without file) all breakpoints.",
            json!({"file": {"type": "string"}, "lines": {"type": "array", "items": {"type": "integer"}}}),
            &[],
        ),
        tool(
            "debug_continue",
            "Resume the paused program and wait until it stops again (next breakpoint, exception) or exits. Returns the new location, source, locals and output.",
            json!({"timeout": timeout}),
            &[],
        ),
        tool(
            "debug_step",
            "Step the paused program and return the new location, source and locals. kind: over = run the current line (default), into = enter the function called on this line, out = run to the end of the current function.",
            json!({
                "kind": {"type": "string", "enum": ["over", "into", "out"]},
                "count": {"type": "integer", "description": "Take this many steps (default 1, at most 50); stops early at a breakpoint or exception"},
                "timeout": timeout,
            }),
            &[],
        ),
        tool("debug_pause", "Pause the running program wherever it is, and return its location, source and locals.", json!({}), &[]),
        tool("debug_stop", "End the debug session; the program is terminated.", json!({}), &[]),
        tool(
            "debug_status",
            "The session's state: where the program is paused (source, locals, call stack), or that it is running, or that there is no session.",
            json!({}),
            &[],
        ),
        tool(
            "debug_stack_trace",
            "The call stack of the paused thread, innermost frame first, with each frame's source line.",
            json!({"levels": {"type": "integer", "description": "How many frames (default 20)"}}),
            &[],
        ),
        tool(
            "debug_variables",
            "Variables of a paused stack frame. Without path: the frame's local scope (or the named scope). With path: the members of that value, e.g. cart.items[0] or config[\"db\"]. Values marked [+] have members.",
            json!({
                "frame": frame,
                "scope": {"type": "string", "description": "Scope name, e.g. Locals, Globals, Closure (default: the local scope)"},
                "path": {"type": "string", "description": "A variable and member path, e.g. order.lines[2].price"},
            }),
            &[],
        ),
        tool(
            "debug_evaluate",
            "Evaluate an expression (or run a statement) in a paused stack frame, in the program's language, and return its value, e.g. len(items), [i.price for i in items], JSON.stringify(cart).",
            json!({"expression": {"type": "string"}, "frame": frame}),
            &["expression"],
        ),
        tool(
            "debug_output",
            "Recent output of the program being debugged (stdout, stderr and logpoint messages).",
            json!({"lines": {"type": "integer", "description": "How many of the last lines (default 40, at most 400)"}}),
            &[],
        ),
    ]
}

/// One-line label of a debugger tool call for its card in the chat
/// (`name` is the full `mcp__ide2__debug_*` name).
pub fn tool_label(name: &str, input: &Value) -> String {
    let s = |k: &str| input[k].as_str().unwrap_or("").trim().to_string();
    let short = |t: String, n: usize| if t.chars().count() > n { format!("{}…", t.chars().take(n).collect::<String>()) } else { t };
    let base = |k: &str| {
        let p = s(k);
        Path::new(&p).file_name().and_then(|n| n.to_str()).map(str::to_string).unwrap_or(p)
    };
    let lines = || -> Vec<String> {
        match &input["lines"] {
            Value::Array(a) => a.iter().filter_map(|l| l.as_i64().map(|l| l.to_string()).or_else(|| l.as_str().map(str::to_string))).collect(),
            Value::Number(n) => vec![n.to_string()],
            _ => Vec::new(),
        }
    };
    match name.strip_prefix("mcp__ide2__").unwrap_or(name) {
        "debug_list" => "list targets".into(),
        "debug_start" => {
            let what = [base("file"), s("module"), s("target")].into_iter().find(|w| !w.is_empty()).unwrap_or_else(|| "program".into());
            let args = input["args"].as_array().map(|a| a.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(" ")).unwrap_or_default();
            let mut t = if args.is_empty() { format!("start {what}") } else { short(format!("start {what} {args}"), 60) };
            if input["stop_on_entry"].as_bool() == Some(true) {
                t.push_str(" (stop on entry)");
            }
            t
        }
        "debug_set_breakpoints" => {
            let l = lines();
            let kind = if !s("log_message").is_empty() { "logpoint" } else { "breakpoint" };
            let mut t = format!("{kind}{} {}:{}", if l.len() > 1 { "s" } else { "" }, base("file"), l.join(", "));
            if !s("condition").is_empty() {
                t.push_str(&format!(" if {}", short(s("condition"), 40)));
            }
            t
        }
        "debug_clear_breakpoints" => match (base("file"), lines()) {
            (f, _) if f.is_empty() => "clear all breakpoints".into(),
            (f, l) if l.is_empty() => format!("clear breakpoints in {f}"),
            (f, l) => format!("clear breakpoint{} {f}:{}", if l.len() > 1 { "s" } else { "" }, l.join(", ")),
        },
        "debug_continue" => "continue".into(),
        "debug_step" => {
            let kind = match s("kind").as_str() {
                "into" | "in" => "into",
                "out" => "out",
                _ => "over",
            };
            match input["count"].as_u64().filter(|c| *c > 1) {
                Some(c) => format!("step {kind} ×{c}"),
                None => format!("step {kind}"),
            }
        }
        "debug_pause" => "pause".into(),
        "debug_stop" => "stop".into(),
        "debug_status" => "status".into(),
        "debug_stack_trace" => "call stack".into(),
        "debug_variables" => {
            let frame = input["frame"].as_u64().filter(|f| *f > 0).map(|f| format!(" (frame {f})")).unwrap_or_default();
            match (s("path"), s("scope")) {
                (p, _) if !p.is_empty() => format!("variables {}{frame}", short(p, 50)),
                (_, sc) if !sc.is_empty() => format!("variables: {sc}{frame}"),
                _ => format!("variables{frame}"),
            }
        }
        "debug_evaluate" => format!("evaluate {}", short(s("expression").replace('\n', " "), 70)),
        "debug_output" => "program output".into(),
        other => other.trim_start_matches("debug_").replace('_', " "),
    }
}

// ---------------------------------------------------------------- state

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepKind {
    Over,
    Into,
    Out,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WaitKind {
    /// `debug_start`: answered by the first stop of the session it starts.
    Start,
    /// continue / step / pause on a live session.
    Run,
}

/// A run-control call waiting for the program to stop.
struct Wait {
    request_id: String,
    rpc_id: Value,
    kind: WaitKind,
    token: u64,
    secs: u64,
    /// `debug_step` with a count: steps still to take.
    steps: Option<(u32, StepKind)>,
    /// Put in front of the answer ("Stopped the previous session …").
    prefix: String,
}

/// How a `debug_start` wants its session launched.
struct Launch {
    /// The chip's text once the session is up ("start billing.py").
    label: String,
    stop_on_entry: bool,
    /// Program arguments for a Node file (Python targets carry their own).
    node_args: Option<Vec<String>>,
}

/// Output of the program being debugged, as lines.
#[derive(Default)]
struct OutputLog {
    lines: Vec<String>,
    /// The last line has no newline yet.
    open: bool,
    /// Lines dropped from the front (the log is capped).
    dropped: usize,
    /// Lines (counted from the very first) already shown to Claude.
    reported: usize,
}

const OUTPUT_CAP: usize = 4000;

impl OutputLog {
    fn push(&mut self, text: &str) {
        let text = crate::dap::strip_ansi(text);
        let parts: Vec<&str> = text.split('\n').collect();
        let n = parts.len();
        for (i, part) in parts.into_iter().enumerate() {
            if i > 0 {
                self.open = false;
            }
            if part.is_empty() {
                // A blank line between two newlines is kept.
                if i > 0 && i + 1 < n {
                    self.lines.push(String::new());
                }
                continue;
            }
            let part = part.replace('\t', "    ");
            match self.lines.last_mut() {
                Some(l) if self.open => l.push_str(&part),
                _ => self.lines.push(part),
            }
            self.open = true;
        }
        if self.lines.len() > OUTPUT_CAP {
            let cut = self.lines.len() - OUTPUT_CAP + 500;
            self.lines.drain(..cut);
            self.dropped += cut;
        }
    }

    fn total(&self) -> usize {
        self.dropped + self.lines.len()
    }

    /// The lines Claude has not seen yet (at most `max`, the latest), and
    /// how many earlier unseen ones were left out. Marks them seen.
    fn take_new(&mut self, max: usize) -> (Vec<String>, usize) {
        let from = self.reported.max(self.dropped) - self.dropped;
        let new = &self.lines[from.min(self.lines.len())..];
        let skip = new.len().saturating_sub(max);
        let out = new[skip..].to_vec();
        self.reported = self.total();
        (out, skip)
    }

    fn tail(&self, n: usize) -> &[String] {
        &self.lines[self.lines.len().saturating_sub(n)..]
    }
}

/// Everything about Claude's use of the debugger that lives on the App.
#[derive(Default)]
pub struct ClaudeDebug {
    waits: Vec<Wait>,
    next_token: u64,
    launch: Option<Launch>,
    out: OutputLog,
    exit_code: Option<i64>,
    /// The session has stopped at least once (for "no breakpoint was hit").
    stopped_once: bool,
    /// Claude started the live session (rather than the user).
    owns_session: bool,
    /// Why the program last stopped (`breakpoint`, `step`, `exception`…).
    last_reason: String,
    /// Bumped on every stop and session start; a stop report fetched for an
    /// older one is dropped.
    stop_gen: u64,
    harness_seq: u64,
    /// The user pressed "Take over": Claude's debugger calls are refused
    /// until its turn ends (the user asks again).
    pub taken_over: bool,
}

/// What a stop looked like, fetched off the UI thread.
#[derive(Debug, Clone)]
pub struct StopInfo {
    pub thread_id: u32,
    pub reason: String,
    pub frames: Vec<StackFrame>,
    /// The top frame's scopes (not the globals): (name, variables).
    pub scopes: Vec<(String, Vec<Variable>)>,
    /// Members of locals whose value says nothing (`<Cart object at 0x…>`).
    pub members: Vec<(String, Vec<Variable>)>,
    pub exception: Option<String>,
}

/// One tool call to answer.
struct Call {
    request_id: String,
    rpc_id: Value,
}

const NO_SESSION: &str = "No debug session is running. Call debug_start first (debug_list shows what can be debugged).";

fn not_paused(state: DebugState) -> String {
    match state {
        DebugState::Launching | DebugState::Running => {
            "The program is running, not paused. Call debug_pause to stop it where it is, or debug_continue to wait for a breakpoint.".into()
        }
        _ => NO_SESSION.into(),
    }
}

// ---------------------------------------------------------------- harness

/// `IDETOOL` lines for a tool call made by the test harness
/// (`cmd idetool:NAME:JSON`) instead of Claude. `tag` is `seq:name:t0_ms`.
pub fn harness_reply(tag: &str, content: &[Value], is_error: bool) {
    let mut it = tag.splitn(3, ':');
    let (seq, name) = (it.next().unwrap_or("?").to_string(), it.next().unwrap_or("?"));
    let t0: u128 = it.next().and_then(|t| t.parse().ok()).unwrap_or(0);
    let ms = now_ms().saturating_sub(t0);
    let dup = !harness_answered().lock().unwrap().insert(seq.clone());
    eprintln!("IDETOOL {seq} {name} {}{} after {ms} ms", if is_error { "ERROR" } else { "ok" }, if dup { " DUPLICATE-REPLY" } else { "" });
    for b in content {
        match b["text"].as_str() {
            Some(t) => {
                for l in t.lines() {
                    eprintln!("IDETOOL {seq} | {l}");
                }
            }
            None => eprintln!("IDETOOL {seq} | <{} block>", b["type"].as_str().unwrap_or("?")),
        }
    }
}

fn harness_answered() -> &'static std::sync::Mutex<HashSet<String>> {
    static S: std::sync::OnceLock<std::sync::Mutex<HashSet<String>>> = std::sync::OnceLock::new();
    S.get_or_init(Default::default)
}

fn now_ms() -> u128 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0)
}

// ---------------------------------------------------------------- formatting

/// A value on one line, at most `max` characters.
/// `text` broken at spaces into lines of about `width` characters; the
/// lines after the first are indented (a narrow chat panel shows them all).
fn wrap_words(text: &str, width: usize) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    for w in text.split(' ') {
        if !cur.is_empty() && cur.chars().count() + 1 + w.chars().count() > width {
            out.push(std::mem::take(&mut cur));
            cur.push_str("    ");
        } else if !cur.is_empty() && !cur.ends_with("    ") {
            cur.push(' ');
        }
        cur.push_str(w);
    }
    if !cur.trim().is_empty() {
        out.push(cur);
    }
    out
}

/// A word as a shell would need it written.
fn shell_word(w: &str) -> String {
    if !w.is_empty() && w.chars().all(|c| c.is_ascii_alphanumeric() || "-_./=:@%+,".contains(c)) {
        w.to_string()
    } else {
        format!("'{}'", w.replace('\'', "'\\''"))
    }
}

fn one_line(v: &str, max: usize) -> String {
    let flat: String = v.split('\n').map(str::trim_end).collect::<Vec<_>>().join(" ");
    if flat.chars().count() > max {
        format!("{}…", flat.chars().take(max).collect::<String>())
    } else {
        flat
    }
}

/// `name: type = value` (type left out when the adapter gives none).
fn fmt_var(v: &Variable, max: usize) -> String {
    let value = one_line(&v.value, max);
    match v.var_type.as_deref().filter(|t| !t.is_empty()) {
        Some(t) => format!("{}: {t} = {value}", v.name),
        None => format!("{} = {value}", v.name),
    }
}

/// debugpy's grouping nodes, not variables.
fn is_group(v: &Variable) -> bool {
    matches!(v.name.as_str(), "special variables" | "function variables" | "class variables" | "protected variables")
}

/// Values a compact view leaves out: imports, functions, classes, a
/// module-level `this`.
fn is_noise(v: &Variable) -> bool {
    is_group(v)
        || matches!(v.var_type.as_deref(), Some("module" | "function" | "type" | "builtin_function_or_method" | "method" | "ABCMeta" | "EnumType" | "EnumMeta" | "Function"))
        || (v.name.starts_with("__") && v.name.ends_with("__"))
        || (v.name == "this" && matches!(v.value.as_str(), "global" | "undefined" | "Window" | "globalThis"))
}

/// A frame inside the runtime (Node's own modules), not the user's code.
fn is_internal(f: &StackFrame) -> bool {
    f.source.as_ref().and_then(|s| s.path.as_deref().or(s.name.as_deref())).is_none_or(|p| p.starts_with("<node_internals>") || p.starts_with("node:"))
}

/// A value that only names its object (`<app.Cart object at 0x10…>`):
/// worth fetching its members for.
fn is_opaque(v: &Variable) -> bool {
    v.variables_reference > 0 && ((v.value.starts_with('<') && v.value.contains(" at 0x")) || v.value == "Object" || v.value == "{…}")
}

fn rel_path(root: &Path, p: &str) -> String {
    Path::new(p).strip_prefix(root).map(|r| r.to_string_lossy().to_string()).unwrap_or_else(|_| p.to_string())
}

/// `app.py:12` for a frame.
fn frame_loc(root: &Path, f: &StackFrame) -> String {
    match f.source.as_ref() {
        Some(s) => match (&s.path, &s.name) {
            (Some(p), _) => format!("{}:{}", rel_path(root, p), f.line),
            (None, Some(n)) => format!("{n}:{}", f.line),
            _ => format!("?:{}", f.line),
        },
        None => "(no source)".into(),
    }
}

/// Line `line` (1-based) of `path`, trimmed.
fn source_line(path: &str, line: u32) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let l = text.lines().nth(line.checked_sub(1)? as usize)?;
    Some(one_line(l.trim(), 120))
}

/// A few lines of source around `line` (1-based), the current one marked.
fn source_snippet(text: &str, line: u32, before: u32, after: u32) -> Vec<String> {
    let lines: Vec<&str> = text.lines().collect();
    if line == 0 || line as usize > lines.len() {
        return Vec::new();
    }
    let lo = line.saturating_sub(before).max(1);
    let hi = (line + after).min(lines.len() as u32);
    let width = hi.to_string().len();
    (lo..=hi)
        .map(|n| {
            let code = one_line(&lines[(n - 1) as usize].replace('\t', "    "), 140);
            let mark = if n == line { "→" } else { " " };
            format!("{mark} {n:>width$} | {code}").trim_end().to_string()
        })
        .collect()
}

/// `KeyError: 'b'` from an `exceptionInfo` answer.
fn format_exception(b: &Value) -> Option<String> {
    let id = b["exceptionId"].as_str().unwrap_or("").trim();
    let desc = b["description"].as_str().or(b["details"]["message"].as_str()).unwrap_or("").trim();
    let text = match (id.is_empty(), desc.is_empty()) {
        (true, true) => return None,
        (false, true) => id.to_string(),
        (true, false) => desc.to_string(),
        // js-debug repeats the name in the description.
        (false, false) if desc.starts_with(id) => desc.to_string(),
        (false, false) => format!("{id}: {desc}"),
    };
    // A JS description carries the whole stack; the first line says it.
    Some(one_line(text.lines().next().unwrap_or(""), 300))
}

/// Split `cart.items[0]["key"]` into `cart`, `items`, `0`, `key`.
fn split_path(p: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut chars = p.trim().chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '.' => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            '[' => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
                let mut inner = String::new();
                for d in chars.by_ref() {
                    if d == ']' {
                        break;
                    }
                    inner.push(d);
                }
                out.push(unquote(inner.trim()).to_string());
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn unquote(s: &str) -> &str {
    let s = s.trim();
    for q in ['\'', '"', '`'] {
        if s.len() >= 2 && s.starts_with(q) && s.ends_with(q) {
            return &s[1..s.len() - 1];
        }
    }
    s
}

/// The child of `vars` a path segment names (`0` matches `[0]`, `key`
/// matches `'key'`).
fn find_child<'a>(vars: &'a [Variable], seg: &str) -> Option<&'a Variable> {
    vars.iter()
        .find(|v| v.name == seg)
        .or_else(|| vars.iter().find(|v| unquote(&v.name) == seg))
        .or_else(|| vars.iter().find(|v| v.name.trim_start_matches('[').trim_end_matches(']') == seg))
}

/// The scope a `debug_variables` call means: by name, else the local one.
fn pick_scope<'a>(scopes: &'a [ide_dap_client::types::Scope], wanted: &str) -> Option<&'a ide_dap_client::types::Scope> {
    let w = wanted.trim().to_lowercase();
    if !w.is_empty() {
        return scopes.iter().find(|s| s.name.to_lowercase() == w).or_else(|| scopes.iter().find(|s| s.name.to_lowercase().starts_with(&w) || s.name.to_lowercase().contains(&w)));
    }
    scopes.iter().find(|s| s.name.to_lowercase().starts_with("local")).or_else(|| scopes.iter().find(|s| !s.expensive)).or_else(|| scopes.first())
}

// ---------------------------------------------------------------- async fetches

async fn fetch_stop(c: &DapClient, thread_id: u32, reason: &str) -> Result<StopInfo, String> {
    let frames = c.stack_trace(thread_id).await.map_err(|e| format!("{e:#}"))?;
    let mut scopes = Vec::new();
    if let Some(top) = frames.first() {
        if let Ok(list) = c.scopes(top.id).await {
            for s in list.iter().filter(|s| !s.expensive && !s.name.to_lowercase().starts_with("global")).take(3) {
                if let Ok(vars) = c.variables(s.variables_reference).await {
                    scopes.push((s.name.clone(), vars));
                }
            }
        }
    }
    let opaque: Vec<(String, u32)> = scopes.iter().flat_map(|(_, v)| v.iter()).filter(|v| is_opaque(v) && !is_noise(v)).take(4).map(|v| (v.name.clone(), v.variables_reference)).collect();
    let mut members = Vec::new();
    for (name, r) in opaque {
        if let Ok(kids) = c.variables(r).await {
            members.push((name, kids));
        }
    }
    let exception = if reason == "exception" {
        c.request_raw("exceptionInfo", json!({"threadId": thread_id})).await.ok().and_then(|b| format_exception(&b))
    } else {
        None
    };
    Ok(StopInfo { thread_id, reason: reason.to_string(), frames, scopes, members, exception })
}

/// The id of stack frame `index` of the paused thread.
async fn frame_at(c: &DapClient, thread_id: u32, index: usize) -> Result<StackFrame, String> {
    let frames = c.stack_trace(thread_id).await.map_err(|e| format!("{e:#}"))?;
    let n = frames.len();
    frames.into_iter().nth(index).ok_or_else(|| format!("There is no frame {index}: the stack has {n} frames (0 to {}). See debug_stack_trace.", n.saturating_sub(1)))
}

async fn fetch_variables(c: &DapClient, root: &Path, thread_id: u32, frame: usize, scope: &str, path: &str) -> Result<String, String> {
    let f = frame_at(c, thread_id, frame).await?;
    let scopes = c.scopes(f.id).await.map_err(|e| format!("{e:#}"))?;
    let names: Vec<&str> = scopes.iter().map(|s| s.name.as_str()).collect();
    let Some(sc) = pick_scope(&scopes, scope) else {
        return Err(format!("No scope named {scope:?} in frame {frame}. Scopes: {}", names.join(", ")));
    };
    let mut vars = c.variables(sc.variables_reference).await.map_err(|e| format!("{e:#}"))?;
    let segs = split_path(path);
    let mut walked: Vec<String> = Vec::new();
    let mut head = String::new();
    for seg in &segs {
        let found = find_child(&vars, seg).cloned();
        let Some(v) = found else {
            let at = if walked.is_empty() { format!("the {} scope", sc.name) } else { walked.join(".") };
            let kids: Vec<&str> = vars.iter().filter(|v| !is_group(v)).map(|v| v.name.as_str()).take(40).collect();
            return Err(format!("{seg:?} not found in {at}. Names there: {}", kids.join(", ")));
        };
        walked.push(seg.clone());
        if v.variables_reference == 0 {
            return Err(format!("{} has no members: {}", walked.join("."), fmt_var(&v, 300)));
        }
        head = fmt_var(&v, 200);
        vars = c.variables(v.variables_reference).await.map_err(|e| format!("{e:#}"))?;
    }
    let mut out = String::new();
    if segs.is_empty() {
        out.push_str(&format!("{} of frame {frame}, {} ({}):\n", sc.name, f.name, frame_loc(root, &f)));
    } else {
        out.push_str(&format!("{head}\nMembers:\n"));
    }
    // debugpy's "special variables" / "function variables" groups are noise.
    let shown: Vec<&Variable> = vars.iter().filter(|v| !is_group(v)).collect();
    const MAX: usize = 120;
    for v in shown.iter().take(MAX) {
        let more = if v.variables_reference > 0 { " [+]" } else { "" };
        out.push_str(&format!("  {}{more}\n", fmt_var(v, 300)));
    }
    if shown.is_empty() {
        out.push_str("  (empty)\n");
    }
    if shown.len() > MAX {
        out.push_str(&format!("  … and {} more\n", shown.len() - MAX));
    }
    if segs.is_empty() {
        out.push_str(&format!("Scopes: {}.", names.join(", ")));
        if let Some(v) = shown.iter().find(|v| v.variables_reference > 0) {
            out.push_str(&format!(" Expand a [+] value with path, e.g. path=\"{}\".", v.name));
        }
    }
    Ok(out.trim_end().to_string())
}

/// The answer for Claude, and the bare value (for the Debug Console).
async fn evaluate(c: &DapClient, thread_id: u32, frame: usize, expression: &str) -> Result<(String, String), String> {
    let f = frame_at(c, thread_id, frame).await?;
    let body = c
        .request_raw("evaluate", json!({"expression": expression, "frameId": f.id, "context": "repl"}))
        .await
        .map_err(|e| eval_error(&format!("{e:#}")))?;
    let result = body["result"].as_str().unwrap_or("");
    let ty = body["type"].as_str().filter(|t| !t.is_empty());
    let mut out = match ty {
        Some(t) => format!("{} = {}  ({t})", one_line(expression, 120), one_line(result, 2000)),
        None => format!("{} = {}", one_line(expression, 120), one_line(result, 2000)),
    };
    let r = body["variablesReference"].as_u64().unwrap_or(0) as u32;
    // Show what is inside when the value itself does not.
    let says_little = (result.starts_with('<') && result.contains(" at 0x")) || result.ends_with("…") || result.ends_with("...") || result == "Object";
    if r > 0 && says_little {
        if let Ok(kids) = c.variables(r).await {
            for v in kids.iter().filter(|v| !is_group(v)).take(25) {
                out.push_str(&format!("\n  {}", fmt_var(v, 200)));
            }
        }
    }
    Ok((out, one_line(result, 2000)))
}

/// An evaluation error without the adapter's wrapping: a Python
/// traceback comes down to its last line (`NameError: …`).
fn eval_error(e: &str) -> String {
    let e = e.trim_start_matches("DAP error (evaluate): ").trim();
    if e.contains("Traceback (most recent call last)") {
        if let Some(last) = e.lines().rev().find(|l| !l.trim().is_empty()) {
            return last.trim().to_string();
        }
    }
    e.to_string()
}

async fn stack_text(c: &DapClient, root: &Path, thread_id: u32, levels: usize) -> Result<String, String> {
    let frames = c.stack_trace(thread_id).await.map_err(|e| format!("{e:#}"))?;
    let mut out = String::new();
    let mut internal = 0;
    for (i, f) in frames.iter().take(levels).enumerate() {
        // Node's own frames below the program's: counted, not listed.
        if is_internal(f) && i > 0 {
            internal += 1;
            continue;
        }
        let code = f.source.as_ref().and_then(|s| s.path.as_deref()).and_then(|p| source_line(p, f.line)).map(|c| format!(": {c}")).unwrap_or_default();
        out.push_str(&format!("#{i} {} — {}{code}\n", f.name, frame_loc(root, f)));
    }
    if internal > 0 {
        out.push_str(&format!("(+{internal} runtime-internal frames not shown)\n"));
    }
    if frames.len() > levels {
        out.push_str(&format!("… {} more frames\n", frames.len() - levels));
    }
    if frames.is_empty() {
        out.push_str("(no frames)\n");
    }
    Ok(out.trim_end().to_string())
}

// ---------------------------------------------------------------- the App side

impl App {
    /// A `debug_*` tool call from Claude (or the harness).
    pub(crate) fn debug_tool_call(&mut self, request_id: String, rpc_id: Value, name: &str, args: &Value) {
        let call = Call { request_id, rpc_id };
        if self.claude_debug.taken_over {
            return self.cd_reply(&call, "The user took over the debugger. Leave it to them: don't call the debug_* tools again unless they ask you to debug again. Tell them what you found so far.".into(), true);
        }
        if !matches!(name, "debug_list" | "debug_output" | "debug_status") {
            self.cd_note(&tool_label(name, args));
        }
        match name {
            "debug_list" => {
                let text = self.cd_list_text();
                self.cd_reply(&call, text, false);
            }
            "debug_start" => self.cd_start(call, args),
            "debug_set_breakpoints" => self.cd_set_breakpoints(call, args),
            "debug_clear_breakpoints" => self.cd_clear_breakpoints(call, args),
            "debug_continue" => self.cd_continue(call, args),
            "debug_step" => self.cd_step(call, args),
            "debug_pause" => self.cd_pause(call),
            "debug_stop" => self.cd_stop(call),
            "debug_status" => self.cd_status(call),
            "debug_stack_trace" => {
                let levels = args["levels"].as_u64().unwrap_or(20).clamp(1, 200) as usize;
                let root = self.workspace_root.clone();
                self.cd_query(call, move |c, tid| async move { stack_text(&c, &root, tid, levels).await });
            }
            "debug_variables" => {
                let frame = args["frame"].as_u64().unwrap_or(0) as usize;
                let scope = args["scope"].as_str().unwrap_or("").to_string();
                let path = args["path"].as_str().unwrap_or("").to_string();
                let root = self.workspace_root.clone();
                self.cd_query(call, move |c, tid| async move { fetch_variables(&c, &root, tid, frame, &scope, &path).await });
            }
            "debug_evaluate" => self.cd_evaluate(call, args),
            "debug_output" => {
                let n = args["lines"].as_u64().unwrap_or(40).clamp(1, 400) as usize;
                let text = self.cd_output_text(n);
                self.cd_reply(&call, text, false);
            }
            other => self.cd_reply(&call, format!("Unknown debugger tool {other}. The debugger tools are: debug_list, debug_start, debug_set_breakpoints, debug_clear_breakpoints, debug_continue, debug_step, debug_pause, debug_stop, debug_status, debug_stack_trace, debug_variables, debug_evaluate, debug_output."), true),
        }
        self.request_redraw();
    }

    fn cd_reply(&self, call: &Call, text: String, is_error: bool) {
        self.claude.respond_ide_tool(&call.request_id, &call.rpc_id, vec![json!({"type": "text", "text": text})], is_error);
    }

    /// What Claude is doing, for the chip on the session.
    fn cd_note(&mut self, label: &str) {
        if let Some(d) = self.debug.as_mut() {
            d.claude = Some(label.to_string());
        }
    }

    fn cd_rel(&self, p: &Path) -> String {
        p.strip_prefix(&self.workspace_root).unwrap_or(p).display().to_string()
    }

    fn cd_resolve(&self, raw: &str) -> Result<PathBuf, String> {
        let raw = raw.trim().trim_start_matches("file://");
        if raw.is_empty() {
            return Err("Give a file path relative to the project root, e.g. app.py.".into());
        }
        let p = Path::new(raw);
        let p = if p.is_absolute() { p.to_path_buf() } else { self.workspace_root.join(p) };
        if p.is_file() {
            Ok(p)
        } else {
            Err(format!("{raw} does not exist (paths are relative to the project root {}). debug_list shows the project's files.", self.workspace_root.display()))
        }
    }

    // ---- breakpoints

    /// Every breakpoint, as `app.py: 12, 30 (if x > 1)`.
    fn cd_breakpoint_lines(&self) -> Vec<String> {
        let mut out = Vec::new();
        // Every breakpoint, also in files that are not open (`debug_ui.rs`).
        for (path, m) in &self.dbg.bps {
            let marks: Vec<String> = m
                .iter()
                .map(|(l, b)| match (&b.opts.condition, &b.opts.log) {
                    (Some(c), _) => format!("{} (if {c})", l + 1),
                    (None, Some(m)) => format!("{} (log {m:?})", l + 1),
                    _ if !b.enabled => format!("{} (disabled)", l + 1),
                    _ => (l + 1).to_string(),
                })
                .collect();
            out.push(format!("{}: {}", self.cd_rel(path), marks.join(", ")));
        }
        out
    }

    /// The breakpoint extras for the bridge, keeping only lines that still
    /// have a breakpoint.
    fn cd_bp_extras(&self) -> crate::dap::BpExtras {
        // One store for the user's and Claude's breakpoints (`debug_ui.rs`).
        self.dbg_bp_options()
    }

    /// Open `path` (so its gutter shows) and return its tab.
    fn cd_open(&mut self, path: &Path) -> Option<usize> {
        if let Some(i) = self.find_open_file_by_path(&path.to_string_lossy()) {
            if self.files[i].is_doc() {
                self.dbg_adopt(i);
                return Some(i);
            }
        }
        self.open_file(path.to_path_buf());
        let i = self.find_open_file_by_path(&path.to_string_lossy());
        if let Some(i) = i {
            self.dbg_adopt(i);
        }
        i
    }

    fn cd_set_breakpoints(&mut self, call: Call, args: &Value) {
        let path = match self.cd_resolve(args["file"].as_str().unwrap_or("")) {
            Ok(p) => p,
            Err(e) => return self.cd_reply(&call, e, true),
        };
        let mut lines: Vec<u32> = match &args["lines"] {
            Value::Array(a) => a.iter().filter_map(|l| l.as_u64().or_else(|| l.as_str().and_then(|s| s.trim().parse().ok()))).map(|l| l as u32).collect(),
            Value::Number(n) => n.as_u64().map(|l| vec![l as u32]).unwrap_or_default(),
            _ => args["line"].as_u64().map(|l| vec![l as u32]).unwrap_or_default(),
        };
        lines.sort_unstable();
        lines.dedup();
        if lines.is_empty() {
            return self.cd_reply(&call, "Give the 1-based line numbers to break on, e.g. {\"file\": \"app.py\", \"lines\": [12]}.".into(), true);
        }
        let Some(idx) = self.cd_open(&path) else {
            return self.cd_reply(&call, format!("Could not open {} in the editor.", self.cd_rel(&path)), true);
        };
        let total = self.files[idx].editor.buffer.line_count();
        if let Some(bad) = lines.iter().find(|&&l| l == 0 || l as usize > total) {
            return self.cd_reply(&call, format!("Line {bad} is outside {} (lines 1 to {total}).", self.cd_rel(&path)), true);
        }
        let condition = args["condition"].as_str().map(str::trim).filter(|c| !c.is_empty()).map(str::to_string);
        let log = args["log_message"].as_str().map(str::trim).filter(|c| !c.is_empty()).map(str::to_string);
        let uri = self.files[idx].uri.clone();
        if args["replace"].as_bool() == Some(true) {
            self.files[idx].breakpoints.clear();
        }
        for &l in &lines {
            self.files[idx].breakpoints.insert(l - 1);
        }
        // Into the shared store, with the condition / log message (they
        // show in the gutter and the Breakpoints list like the user's).
        let zero: Vec<u32> = lines.iter().map(|l| l - 1).collect();
        self.dbg_claude_set(idx, &zero, condition.clone(), log.clone());
        // Show the first one, without taking the keyboard from the user.
        let first = lines[0] - 1;
        if let Some(off) = self.files[idx].editor.buffer.line_col_to_offset(first as usize, 0) {
            if self.active_idx == idx {
                self.files[idx].editor.move_cursor_to(off);
                self.files[idx].editor.reveal_cursor();
            }
        }
        let rel = self.cd_rel(&path);
        let code: Vec<String> = lines
            .iter()
            .map(|&l| {
                let t = self.files[idx].editor.buffer.line((l - 1) as usize).unwrap_or_default();
                format!("  {l}: {}", one_line(t.trim(), 100))
            })
            .collect();
        let all: Vec<u32> = self.files[idx].breakpoints.iter().copied().collect();
        let what = match (&condition, &log) {
            (_, Some(m)) => format!(" (logpoint {m:?}{})", condition.as_ref().map(|c| format!(", if {c}")).unwrap_or_default()),
            (Some(c), None) => format!(" (if {c})"),
            _ => String::new(),
        };
        let summary = format!("Breakpoints in {rel}: {}", all.iter().map(|l| (l + 1).to_string()).collect::<Vec<_>>().join(", "));
        match (self.dap.as_ref(), self.debug.as_ref()) {
            (Some(dap), Some(_)) => {
                dap.set_breakpoint_extras(self.cd_bp_extras());
                let proxy = self.proxy.clone();
                let (rid, pid) = (call.request_id, call.rpc_id);
                let asked = lines.clone();
                let all2 = all.clone();
                dap.update_breakpoints_then(uri, all, move |res| {
                    let mut text = format!("Set{what}:\n{}\n", code.join("\n"));
                    match res {
                        Ok(bps) => {
                            // The answer lists the file's breakpoints in the order sent.
                            let mut notes = Vec::new();
                            for l in &asked {
                                let Some(i) = all2.iter().position(|x| *x + 1 == *l) else { continue };
                                match bps.get(i) {
                                    Some(b) if !b.verified => notes.push(format!("line {l} is not active yet{}", b.message.as_ref().map(|m| format!(": {m}")).unwrap_or_default())),
                                    Some(b) if b.line.is_some_and(|bl| bl != *l) => notes.push(format!("line {l} was moved by the debugger to line {}", b.line.unwrap_or(0))),
                                    _ => {}
                                }
                            }
                            if notes.is_empty() {
                                text.push_str("The debugger accepted them.\n");
                            } else {
                                text.push_str(&format!("Note: {}.\n", notes.join("; ")));
                            }
                        }
                        Err(e) => text.push_str(&format!("The debugger did not take them: {e}\n")),
                    }
                    text.push_str(&summary);
                    let _ = proxy.send_event(UserEvent::IdeToolDone { request_id: rid, rpc_id: pid, text, is_error: false });
                });
            }
            _ => {
                let text = format!("Set{what}:\n{}\n{summary}. They take effect when the program runs (debug_start).", code.join("\n"));
                self.cd_reply(&call, text, false);
            }
        }
        self.request_redraw();
    }

    fn cd_clear_breakpoints(&mut self, call: Call, args: &Value) {
        let file = args["file"].as_str().unwrap_or("").trim();
        let lines: Vec<u32> = args["lines"].as_array().map(|a| a.iter().filter_map(|l| l.as_u64()).map(|l| l as u32).collect()).unwrap_or_default();
        let mut removed = 0;
        let mut touched = Vec::new();
        if file.is_empty() {
            removed = self.dbg.bps.values().map(|m| m.len()).sum();
            for f in self.files.iter_mut() {
                f.breakpoints.clear();
            }
            self.dbg_remove_all();
        } else {
            let path = match self.cd_resolve(file) {
                Ok(p) => p,
                Err(e) => return self.cd_reply(&call, e, true),
            };
            if let Some(i) = self.find_open_file_by_path(&path.to_string_lossy()) {
                self.dbg_adopt(i);
                let f = &mut self.files[i];
                if lines.is_empty() {
                    removed = f.breakpoints.len();
                    f.breakpoints.clear();
                } else {
                    for l in &lines {
                        if l.checked_sub(1).is_some_and(|l0| f.breakpoints.remove(&l0)) {
                            removed += 1;
                        }
                    }
                }
                touched.push(i);
            }
        }
        if let Some(dap) = self.dap.as_ref() {
            dap.set_breakpoint_extras(self.cd_bp_extras());
        }
        for i in touched {
            self.sync_breakpoints(i);
        }
        let left = self.cd_breakpoint_lines();
        let text = format!(
            "Removed {removed} breakpoint{}. {}",
            if removed == 1 { "" } else { "s" },
            if left.is_empty() { "No breakpoints are left.".to_string() } else { format!("Still set: {}", left.join(" · ")) }
        );
        self.cd_reply(&call, text, false);
        self.request_redraw();
    }

    // ---- listing

    fn cd_list_text(&self) -> String {
        let skip = ["node_modules/", ".venv/", "venv/", "site-packages/", "dist/", "build/", ".git/", "target/", "__pycache__/", ".next/"];
        let mut files: Vec<String> = self
            .workspace_files
            .iter()
            .filter(|p| p.extension().and_then(|e| e.to_str()).is_some_and(|e| matches!(e, "py" | "js" | "mjs" | "cjs" | "ts" | "mts" | "cts")))
            .map(|p| self.cd_rel(p))
            .filter(|r| !skip.iter().any(|s| r.contains(s)) && !r.ends_with(".d.ts") && !r.contains(".config."))
            .collect();
        files.sort_by_key(|r| (r.matches('/').count(), r.clone()));
        let mut out = String::from("Debuggable with debug_start:\n");
        if files.is_empty() {
            out.push_str("  file: (no Python or JavaScript/TypeScript files found in the project)\n");
        } else {
            let more = files.len().saturating_sub(25);
            out.push_str(&format!("  file: {}{}\n", files.iter().take(25).cloned().collect::<Vec<_>>().join(", "), if more > 0 { format!(" (+{more} more)") } else { String::new() }));
        }
        let targets: Vec<String> = self
            .debug_targets()
            .into_iter()
            .filter(|t| matches!(t, DebugTarget::NpmScript { .. } | DebugTarget::Python { file: None, .. } | DebugTarget::Python { module: Some(_), .. } | DebugTarget::Dart { .. }))
            .map(|t| format!("{:?}", t.label()))
            .collect();
        if !targets.is_empty() {
            out.push_str(&format!("  target: {}\n", targets.join(", ")));
        }
        out.push_str("  module: any Python module, e.g. pytest with args [\"-x\", \"tests/test_app.py\"]\n");
        out.push_str(&format!("Session: {}\n", self.cd_session_line()));
        let bps = self.cd_breakpoint_lines();
        out.push_str(&format!("Breakpoints: {}", if bps.is_empty() { "none".to_string() } else { bps.join(" · ") }));
        out
    }

    fn cd_session_line(&self) -> String {
        match (&self.debug, &self.debug_target) {
            (None, _) => "none".into(),
            (Some(d), t) => {
                let label = t.as_ref().map(|t| t.label()).unwrap_or_else(|| self.cd_rel(&d.program));
                let state = match d.state {
                    DebugState::Stopped => match &d.stopped_at {
                        Some((uri, line)) => format!("paused at {}:{line}", crate::lsp::file_uri_to_path(uri).map(|p| self.cd_rel(&p)).unwrap_or_default()),
                        None => "paused".into(),
                    },
                    DebugState::Launching | DebugState::Running => "running".into(),
                    DebugState::Terminated => "ended".into(),
                };
                let who = if self.claude_debug.owns_session { "started by Claude" } else { "started by the user" };
                format!("{label} — {state} ({who})")
            }
        }
    }

    fn cd_output_text(&mut self, n: usize) -> String {
        let tail = self.claude_debug.out.tail(n);
        let mut out = if tail.is_empty() { "(no program output yet)".to_string() } else { tail.join("\n") };
        if self.debug.is_none() {
            out.push_str("\n(no debug session is running)");
        }
        self.claude_debug.out.reported = self.claude_debug.out.total();
        out
    }

    /// The program's output Claude has not seen, as a block for a report.
    fn cd_new_output(&mut self, max: usize, title: &str) -> String {
        let (lines, skipped) = self.claude_debug.out.take_new(max);
        if lines.is_empty() {
            return String::new();
        }
        let mut s = format!("{title}\n");
        if skipped > 0 {
            s.push_str(&format!("  … {skipped} earlier lines (debug_output shows them)\n"));
        }
        for l in lines {
            s.push_str(&format!("  {}\n", one_line(&l, 300)));
        }
        s
    }

    // ---- starting

    fn cd_pick_target(&self, args: &Value) -> Result<DebugTarget, String> {
        let root = self.workspace_root.clone();
        let argv: Vec<String> = args["args"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default();
        if let Some(m) = args["module"].as_str().map(str::trim).filter(|m| !m.is_empty()) {
            return Ok(DebugTarget::Python { file: None, module: Some(m.to_string()), args: argv, python: tools::project_python(&root, None), cwd: root.clone() });
        }
        if let Some(label) = args["target"].as_str().map(str::trim).filter(|t| !t.is_empty()) {
            let targets = self.debug_targets();
            let l = label.to_lowercase();
            let found = targets.iter().find(|t| t.label().to_lowercase() == l).or_else(|| targets.iter().find(|t| t.label().to_lowercase().contains(&l)));
            return match found {
                Some(t) => Ok(t.clone()),
                None => Err(format!(
                    "No debug target {label:?}. Targets: {}. Or pass file (e.g. app.py).",
                    targets.iter().map(|t| format!("{:?}", t.label())).collect::<Vec<_>>().join(", ")
                )),
            };
        }
        let Some(raw) = args["file"].as_str().filter(|f| !f.trim().is_empty()) else {
            return Err("Say what to run: file (e.g. app.py), module (Python, e.g. pytest) or target (from debug_list).".into());
        };
        let p = self.cd_resolve(raw)?;
        let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
        let pkg = tasks::find_up(&root, Some(&p), "package.json").unwrap_or_else(|| root.clone());
        match ext.as_str() {
            "py" => {
                let cwd = tasks::find_up(&root, Some(&p), "pyproject.toml").unwrap_or_else(|| root.clone());
                Ok(DebugTarget::Python { python: tools::project_python(&root, Some(&p)), file: Some(p), module: None, args: argv, cwd })
            }
            "js" | "mjs" | "cjs" | "jsx" => Ok(DebugTarget::Node { file: p, ts: false, cwd: pkg }),
            "ts" | "mts" | "cts" | "tsx" => Ok(DebugTarget::Node { file: p, ts: true, cwd: pkg }),
            "go" => Ok(self.go_target(&p)),
            "dart" => Ok(self.dart_target(&p)),
            e if crate::native::is_c_family(e) => {
                let b = crate::native::build_for(&root, &p);
                Ok(DebugTarget::NativeBuild { label: b.label, command: b.command, cwd: b.cwd, program: b.program, search: b.search })
            }
            _ => Err(format!("{} is not a program the debugger can run. It runs Python (.py) and JavaScript/TypeScript (.js, .ts) files; see debug_list.", self.cd_rel(&p))),
        }
    }

    /// The adapter for `target` is being installed (or the program built),
    /// so the session starts later.
    fn cd_starts_later(&self, target: &DebugTarget) -> bool {
        match target {
            DebugTarget::Python { .. } => tools::debugpy_python().is_none(),
            DebugTarget::Node { .. } | DebugTarget::NpmScript { .. } => tools::which("node").is_some() && tools::js_debug_server().is_none(),
            DebugTarget::NativeBuild { .. } => true,
            DebugTarget::Go { .. } => tools::dlv().is_none(),
            DebugTarget::Dart { .. } => self.pending_flutter.is_some(),
            DebugTarget::Native { .. } => false,
            DebugTarget::Config(r) => match r.kind {
                crate::launch::Kind::Python => tools::debugpy_python().is_none(),
                crate::launch::Kind::Node => tools::js_debug_server().is_none(),
                _ => false,
            },
        }
    }

    fn cd_start(&mut self, call: Call, args: &Value) {
        let target = match self.cd_pick_target(args) {
            Ok(t) => t,
            Err(e) => return self.cd_reply(&call, e, true),
        };
        // lldb and Delve make macOS ask for an administrator password when
        // Developer Mode is off: not something to spring on the user.
        if matches!(target, DebugTarget::Native { .. } | DebugTarget::NativeBuild { .. } | DebugTarget::Go { .. }) && tools::dev_tools_enabled() == Some(false) {
            return self.cd_reply(
                &call,
                "Debugging native or Go programs here makes macOS ask the user for an administrator password (Developer Mode is off), so Claude does not start it. Ask the user to press F5 themselves, or to run `sudo DevToolsSecurity -enable` once.".into(),
                true,
            );
        }
        // The user's own session is theirs: Claude may look at it and steer
        // it with the other tools, but not stop it to run something else.
        if self.debug.as_ref().is_some_and(|d| d.state != DebugState::Terminated) && !self.claude_debug.owns_session {
            return self.cd_reply(
                &call,
                format!(
                    "The user started this debug session themselves ({}), so debug_start won't stop it. You can inspect and control it with debug_status, debug_stack_trace, debug_variables, debug_evaluate, debug_continue, debug_step and debug_pause. If you need to run a different program, ask the user to stop their session first (Debug: Stop, ⇧F5).",
                    self.cd_session_line()
                ),
                true,
            );
        }
        let secs = args["timeout"].as_u64().unwrap_or(60).clamp(5, 300);
        let mut prefix = String::new();
        if self.debug.is_some() {
            prefix = format!("Stopped the session that was running ({}).\n", self.cd_session_line());
        }
        // Calls waiting on the old session are answered now.
        self.cd_finish_waits(None, "Superseded: debug_start replaced the session.".into(), false);
        let node_args: Option<Vec<String>> = args["args"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect());
        let label = tool_label("debug_start", args);
        self.claude_debug.launch = Some(Launch { label: label.clone(), stop_on_entry: args["stop_on_entry"].as_bool().unwrap_or(false), node_args });
        // The program in front, so the user sees what runs.
        match &target {
            DebugTarget::Python { file: Some(f), .. } | DebugTarget::Node { file: f, .. } => {
                let f = f.clone();
                self.cd_open(&f);
            }
            _ => {}
        }
        let token = self.cd_add_wait(call, WaitKind::Start, secs, None, prefix);
        let later = self.cd_starts_later(&target);
        self.start_debug_target(target);
        if self.debug.is_none() && !later && self.pending_flutter.is_none() {
            // It failed at once; the toast says why.
            let why = self.toasts.last().map(|t| t.text.clone()).unwrap_or_else(|| "the debugger did not start".into());
            self.claude_debug.launch = None;
            self.cd_finish_token(token, format!("Could not start debugging: {why}"), true);
        } else if let Some(d) = self.debug.as_mut() {
            d.claude = Some(label);
        }
    }

    /// Called from `start_debug_session` before the launch request goes
    /// out: a Claude launch shows its output in the Debug Console (where
    /// Claude can read it) and pauses on uncaught exceptions.
    pub(crate) fn claude_debug_patch_launch(&self, bridge: &DapBridge, cfg: &mut Value) {
        bridge.set_breakpoint_extras(self.cd_bp_extras());
        let Some(l) = self.claude_debug.launch.as_ref() else { return };
        bridge.set_exception_filters(vec!["uncaught".into()]);
        cfg["console"] = json!("internalConsole");
        if cfg["type"] == "python" {
            cfg["redirectOutput"] = json!(true);
        }
        if l.stop_on_entry {
            cfg["stopOnEntry"] = json!(true);
        }
        if let Some(a) = l.node_args.as_ref().filter(|_| cfg["type"] == "pwa-node" && cfg.get("program").is_some()) {
            cfg["args"] = json!(a);
        }
    }

    /// Called at the end of `start_debug_session`: a new session exists.
    pub(crate) fn claude_debug_session_started(&mut self) {
        let cd = &mut self.claude_debug;
        cd.out = OutputLog::default();
        cd.exit_code = None;
        cd.stopped_once = false;
        cd.stop_gen += 1;
        // Calls on the session it replaced.
        self.cd_finish_waits(Some(WaitKind::Run), "Superseded: a new debug session was started.".into(), false);
        self.claude_debug.owns_session = self.claude_debug.launch.is_some();
        if let Some(l) = self.claude_debug.launch.take() {
            if let Some(d) = self.debug.as_mut() {
                d.claude = Some(l.label);
            }
            self.show_debug_console(false);
        }
    }

    // ---- waiting

    fn cd_add_wait(&mut self, call: Call, kind: WaitKind, secs: u64, steps: Option<(u32, StepKind)>, prefix: String) -> u64 {
        self.claude_debug.next_token += 1;
        let token = self.claude_debug.next_token;
        self.claude_debug.waits.push(Wait { request_id: call.request_id, rpc_id: call.rpc_id, kind, token, secs, steps, prefix });
        let proxy = self.proxy.clone();
        let _ = std::thread::Builder::new().name("ide2-debug-wait".into()).spawn(move || {
            std::thread::sleep(Duration::from_secs(secs));
            let _ = proxy.send_event(UserEvent::ClaudeDebugTimeout { token });
        });
        token
    }

    fn cd_answer(&self, w: Wait, text: &str, is_error: bool) {
        let text = format!("{}{}", w.prefix, text.trim_end());
        self.claude.respond_ide_tool(&w.request_id, &w.rpc_id, vec![json!({"type": "text", "text": text})], is_error);
    }

    /// Answer every waiting call (of `kind`, or all).
    fn cd_finish_waits(&mut self, kind: Option<WaitKind>, text: String, is_error: bool) {
        let (done, keep): (Vec<Wait>, Vec<Wait>) = std::mem::take(&mut self.claude_debug.waits).into_iter().partition(|w| kind.map_or(true, |k| w.kind == k));
        self.claude_debug.waits = keep;
        for w in done {
            self.cd_answer(w, &text, is_error);
        }
    }

    fn cd_finish_token(&mut self, token: u64, text: String, is_error: bool) {
        if let Some(i) = self.claude_debug.waits.iter().position(|w| w.token == token) {
            let w = self.claude_debug.waits.remove(i);
            self.cd_answer(w, &text, is_error);
        }
    }

    pub(crate) fn claude_debug_timeout(&mut self, token: u64) {
        let Some((secs, kind)) = self.claude_debug.waits.iter().find(|w| w.token == token).map(|w| (w.secs, w.kind)) else { return };
        let text = if kind == WaitKind::Start && self.debug.is_none() {
            format!("The debugger is still starting after {secs} s (it may be installing debugpy or js-debug, or building). Call debug_status in a moment; it says when the session is live.")
        } else {
            let mut t = format!(
                "Still running after {secs} s: the program has not stopped (no breakpoint was hit). It keeps running — debug_pause stops it where it is, debug_continue waits again, debug_stop ends it.\n"
            );
            t.push_str(&self.cd_new_output(15, "Output so far:"));
            t
        };
        self.cd_finish_token(token, text, false);
    }

    /// The program stopped (`DebugStopped`).
    pub(crate) fn claude_debug_on_stopped(&mut self, thread_id: u32, reason: &str) {
        self.claude_debug.stop_gen += 1;
        self.claude_debug.stopped_once = true;
        self.claude_debug.last_reason = reason.to_string();
        if self.claude_debug.waits.is_empty() {
            return;
        }
        // A step with a count: take the next one instead of reporting.
        if reason == "step" {
            if let Some(w) = self.claude_debug.waits.iter_mut().find(|w| w.steps.is_some_and(|(n, _)| n > 1)) {
                let (n, kind) = w.steps.unwrap_or((1, StepKind::Over));
                w.steps = Some((n - 1, kind));
                self.cd_send_step(thread_id, kind);
                return;
            }
        }
        self.cd_fetch_stop(thread_id, reason.to_string(), None);
    }

    /// Read where the program stopped; the answer comes back as
    /// `ClaudeDebugStop` (to the waiting calls, or to `to` alone).
    fn cd_fetch_stop(&self, thread_id: u32, reason: String, to: Option<Call>) {
        let Some(dap) = self.dap.as_ref() else { return };
        let client = dap.client();
        let generation = self.claude_debug.stop_gen;
        let proxy = self.proxy.clone();
        let to = to.map(|c| (c.request_id, c.rpc_id));
        crate::rt::rt().spawn(async move {
            let info = fetch_stop(&client, thread_id, &reason).await;
            let _ = proxy.send_event(UserEvent::ClaudeDebugStop { generation, to, info });
        });
    }

    /// A stop report arrived (`ClaudeDebugStop`).
    pub(crate) fn claude_debug_stop_info(&mut self, generation: u64, to: Option<(String, Value)>, info: Result<StopInfo, String>) {
        let text = match &info {
            Ok(i) => {
                if to.is_none() && generation != self.claude_debug.stop_gen {
                    return; // the program moved on; a newer report is coming
                }
                if let (Some(e), None) = (&i.exception, &to) {
                    // The user sees why it paused.
                    self.debug_console.push(crate::dap::ConsoleKind::Err, &format!("Paused on exception: {e}\n"));
                }
                self.cd_follow(i);
                self.cd_format_stop(i)
            }
            Err(e) => format!("The program is paused but its state could not be read: {e}"),
        };
        match to {
            Some((rid, rpc)) => self.claude.respond_ide_tool(&rid, &rpc, vec![json!({"type": "text", "text": text})], info.is_err()),
            None => self.cd_finish_waits(None, text, info.is_err()),
        }
        self.request_redraw();
    }

    /// Bring the stopped line into view, opening its file if need be.
    fn cd_follow(&mut self, info: &StopInfo) {
        let Some(top) = info.frames.first() else { return };
        let Some(p) = top.source.as_ref().and_then(|s| s.path.clone()) else { return };
        if !Path::new(&p).is_file() {
            return;
        }
        let Some(idx) = self.cd_open(Path::new(&p)) else { return };
        if self.active_idx != idx {
            self.switch_tab(idx);
        }
        let line = top.line.saturating_sub(1) as usize;
        let ed = &mut self.files[idx].editor;
        if let Some(off) = ed.buffer.line_col_to_offset(line, 0) {
            ed.move_cursor_to(off);
            // Keep the line well inside the view, with context around it;
            // a line already in view stays put (no jumping while stepping).
            let (top_line, rows) = (ed.viewport.top_line as usize, ed.viewport.height_rows.max(1) as usize);
            if ed.folds.is_empty() && !ed.soft_wrap() && (line < top_line + 2 || line + 3 > top_line + rows) {
                ed.scroll_cursor(ide_editor::editor::ScrollTo::Center);
            } else {
                ed.reveal_cursor();
            }
        }
        if let Some(d) = self.debug.as_mut().filter(|d| d.state == DebugState::Stopped) {
            if d.stopped_at.is_none() {
                d.stopped_at = Some((crate::lsp::path_to_file_uri(Path::new(&p)), top.line));
            }
        }
    }

    fn cd_format_stop(&mut self, info: &StopInfo) -> String {
        let root = self.workspace_root.clone();
        let mut s = String::new();
        let why = match info.reason.as_str() {
            "breakpoint" | "function breakpoint" | "data breakpoint" | "instruction breakpoint" => "at a breakpoint".to_string(),
            "step" => "after the step".to_string(),
            "exception" => "on an uncaught exception".to_string(),
            "pause" => "on request".to_string(),
            "entry" => "on entry".to_string(),
            "goto" => "after the jump".to_string(),
            other if other.is_empty() => String::new(),
            other => format!("({other})"),
        };
        match info.frames.first() {
            Some(top) => s.push_str(&format!("Paused {why} in {} — {}\n", top.name, frame_loc(&root, top))),
            None => s.push_str(&format!("Paused {why} (no stack frames)\n")),
        }
        if let Some(e) = &info.exception {
            s.push_str(&format!("Exception: {e}\n"));
        }
        if let Some(top) = info.frames.first() {
            if let Some(text) = top.source.as_ref().and_then(|x| x.path.as_deref()).and_then(|p| std::fs::read_to_string(p).ok()) {
                for l in source_snippet(&text, top.line, 3, 2) {
                    s.push_str(&l);
                    s.push('\n');
                }
            }
        }
        // Locals, compactly.
        let members: HashMap<&str, &Vec<Variable>> = info.members.iter().map(|(n, v)| (n.as_str(), v)).collect();
        let several = info.scopes.len() > 1;
        let mut hidden = 0;
        let mut shown = 0;
        for (name, vars) in &info.scopes {
            let keep: Vec<&Variable> = vars.iter().filter(|v| !is_noise(v)).collect();
            hidden += vars.iter().filter(|v| is_noise(v) && !is_group(v)).count();
            if keep.is_empty() && several {
                continue;
            }
            s.push_str(&format!("{}:\n", if several { name.as_str() } else { "Locals" }));
            if keep.is_empty() {
                s.push_str("  (none)\n");
            }
            for v in keep.iter().take(25usize.saturating_sub(shown)) {
                match members.get(v.name.as_str()) {
                    Some(kids) => {
                        let inner: Vec<String> = kids.iter().filter(|k| !is_group(k)).take(10).map(|k| format!("{}={}", k.name, one_line(&k.value, 60))).collect();
                        let ty = v.var_type.as_deref().filter(|t| !t.is_empty()).map(|t| format!(": {t}")).unwrap_or_default();
                        s.push_str(&format!("  {}{ty} = {{{}}}\n", v.name, one_line(&inner.join(", "), 220)));
                    }
                    None => s.push_str(&format!("  {}\n", fmt_var(v, 160))),
                }
                shown += 1;
            }
            if keep.len() > 25 {
                s.push_str(&format!("  … {} more (debug_variables lists them all)\n", keep.len() - 25));
            }
        }
        if hidden > 0 && shown == 0 {
            s.push_str(&format!("  ({hidden} functions/modules/classes not shown)\n"));
        }
        let user: Vec<&StackFrame> = info.frames.iter().enumerate().filter(|(i, f)| *i == 0 || !is_internal(f)).map(|(_, f)| f).collect();
        if user.len() > 1 {
            let stack: Vec<String> = user.iter().take(6).map(|f| format!("{} ({})", f.name, frame_loc(&root, f))).collect();
            let more = if user.len() > 6 { format!(" ← … {} more", user.len() - 6) } else { String::new() };
            s.push_str(&format!("Call stack: {}{more}\n", stack.join(" ← ")));
        }
        s.push_str(&self.cd_new_output(12, "Output since the last stop:"));
        s
    }

    /// The session ended on its own (`DebugTerminated`).
    pub(crate) fn claude_debug_on_terminated(&mut self) {
        if self.claude_debug.waits.is_empty() {
            return;
        }
        let mut t = match self.claude_debug.exit_code {
            Some(c) => format!("The program exited with code {c}.\n"),
            None => "The program ended.\n".to_string(),
        };
        if !self.claude_debug.stopped_once {
            t.push_str("It never paused: no breakpoint was hit");
            let bps = self.cd_breakpoint_lines();
            t.push_str(&if bps.is_empty() { " (none are set — debug_set_breakpoints).\n".to_string() } else { format!(" (set: {}).\n", bps.join(" · ")) });
        }
        let out = self.cd_new_output(40, "Output:");
        t.push_str(if out.is_empty() { "(no output)" } else { &out });
        self.cd_finish_waits(None, t, false);
    }

    pub(crate) fn claude_debug_exit_code(&mut self, code: i64) {
        self.claude_debug.exit_code = Some(code);
    }

    /// The session was stopped (Stop button, Shift+F5, debug_stop).
    pub(crate) fn claude_debug_session_ended(&mut self) {
        if self.claude_debug.waits.is_empty() {
            return;
        }
        let out = self.cd_new_output(20, "Output:");
        self.cd_finish_waits(None, format!("The debug session was stopped before the program paused again.\n{out}"), false);
    }

    /// Starting the session failed (adapter refused, install failed).
    pub(crate) fn claude_debug_failed(&mut self, why: &str) {
        self.claude_debug.launch = None;
        self.cd_finish_waits(None, format!("Debugging failed: {why}"), true);
    }

    /// Claude's turn was stopped, or the conversation reset: answer what
    /// waits so nothing is left hanging. The program stays as it is.
    pub(crate) fn claude_debug_cancel(&mut self, why: &str) {
        self.cd_finish_waits(None, why.to_string(), true);
        // Its turn was stopped or its conversation reset: Claude is no
        // longer driving; the session (if any) is the user's now.
        self.claude_debug_turn_done();
    }

    /// Stop / start over in the conversation on screen: its own waiting
    /// calls are answered whoever drives the debugger now (another
    /// conversation may have called a debug tool since); the "Claude is
    /// driving" chips go only if it is the one driving.
    pub(crate) fn claude_debug_cancel_front(&mut self, why: &str) {
        // Not another conversation's call still waiting (it started the
        // session, then the user switched): it was not stopped.
        let front = self.threads.front;
        let (done, keep): (Vec<Wait>, Vec<Wait>) =
            std::mem::take(&mut self.claude_debug.waits).into_iter().partition(|w| crate::claude_cli::request_conv(&w.request_id).is_none_or(|(c, _)| c == front));
        self.claude_debug.waits = keep;
        for w in done {
            self.cd_answer(w, why, true);
        }
        // The chips go with the driver's turn, or once nothing of anyone's
        // waits any more (they never stay on for a call already answered).
        if self.threads_owns_debugger() || self.claude_debug.waits.is_empty() {
            self.claude_debug_turn_done();
        }
    }

    /// Claude's turn ended: a session it left running or paused is the
    /// user's from here, so the "Claude is driving" chips go.
    pub(crate) fn claude_debug_turn_done(&mut self) {
        // Another conversation's call still waits (it started the session,
        // then the user switched and this one asked something): it still
        // drives, the chips stay until it is answered (`threads.rs`).
        let front = self.threads.front;
        if self.claude_debug.waits.iter().any(|w| crate::claude_cli::request_conv(&w.request_id).is_some_and(|(c, _)| c != front)) {
            return;
        }
        self.claude_debug.taken_over = false;
        if let Some(d) = self.debug.as_mut().filter(|d| d.claude.is_some()) {
            d.claude = None;
            self.request_redraw();
        }
    }

    /// The CLI withdrew one call.
    pub(crate) fn claude_debug_cancel_request(&mut self, request_id: &str) {
        if let Some(i) = self.claude_debug.waits.iter().position(|w| w.request_id == request_id) {
            let w = self.claude_debug.waits.remove(i);
            self.cd_answer(w, "Cancelled.", true);
        }
    }

    /// Program output (`DebugOutput`).
    pub(crate) fn claude_debug_output(&mut self, category: &str, text: &str) {
        if category != "telemetry" {
            self.claude_debug.out.push(text);
        }
        // A program that prints is past launching (the adapters never say
        // so otherwise until it first stops).
        if matches!(category, "stdout" | "stderr") {
            if let Some(d) = self.debug.as_mut().filter(|d| d.state == DebugState::Launching) {
                d.state = DebugState::Running;
            }
        }
    }

    // ---- run control

    fn cd_send_step(&mut self, tid: u32, kind: StepKind) {
        if let Some(dap) = self.dap.as_ref() {
            match kind {
                StepKind::Over => dap.step_over(tid),
                StepKind::Into => dap.step_into(tid),
                StepKind::Out => dap.step_out(tid),
            }
        }
        if let Some(s) = self.debug.as_mut() {
            s.state = DebugState::Running;
            s.stopped_at = None;
        }
    }

    fn cd_continue(&mut self, call: Call, args: &Value) {
        let secs = args["timeout"].as_u64().unwrap_or(30).clamp(1, 300);
        let Some(state) = self.debug.as_ref().map(|d| d.state) else {
            return self.cd_reply(&call, NO_SESSION.into(), true);
        };
        match state {
            DebugState::Stopped => {
                self.cd_add_wait(call, WaitKind::Run, secs, None, String::new());
                self.debug_continue();
            }
            DebugState::Launching | DebugState::Running => {
                self.cd_add_wait(call, WaitKind::Run, secs, None, "(It was already running.) ".into());
            }
            DebugState::Terminated => self.cd_reply(&call, NO_SESSION.into(), true),
        }
    }

    fn cd_step(&mut self, call: Call, args: &Value) {
        let kind = match args["kind"].as_str().unwrap_or("over") {
            "into" | "in" => StepKind::Into,
            "out" => StepKind::Out,
            _ => StepKind::Over,
        };
        let count = args["count"].as_u64().unwrap_or(1).clamp(1, 50) as u32;
        let secs = args["timeout"].as_u64().unwrap_or(30).clamp(1, 300);
        let Some(d) = self.debug.as_ref() else {
            return self.cd_reply(&call, NO_SESSION.into(), true);
        };
        if d.state != DebugState::Stopped {
            return self.cd_reply(&call, format!("Can't step now. {}", not_paused(d.state)), true);
        }
        let Some(tid) = d.thread_id else {
            return self.cd_reply(&call, "The paused thread is not known yet; call debug_status.".into(), true);
        };
        self.cd_add_wait(call, WaitKind::Run, secs, Some((count, kind)), String::new());
        self.cd_send_step(tid, kind);
    }

    fn cd_pause(&mut self, call: Call) {
        let Some((state, known)) = self.debug.as_ref().map(|d| (d.state, d.thread_id)) else {
            return self.cd_reply(&call, NO_SESSION.into(), true);
        };
        if state == DebugState::Stopped {
            return self.cd_status(call);
        }
        let Some(dap) = self.dap.as_ref() else {
            return self.cd_reply(&call, NO_SESSION.into(), true);
        };
        let client = dap.client();
        self.cd_add_wait(call, WaitKind::Run, 10, None, String::new());
        crate::rt::rt().spawn(async move {
            let tid = match known {
                Some(t) => Some(t),
                None => client.threads().await.ok().and_then(|t| t.first().map(|t| t.id)),
            };
            if let Some(t) = tid {
                if let Err(e) = client.pause(t).await {
                    tracing::warn!("DAP pause failed: {e:#}");
                }
            }
        });
    }

    fn cd_stop(&mut self, call: Call) {
        if self.debug.is_none() {
            return self.cd_reply(&call, "No debug session is running (nothing to stop).".into(), false);
        }
        let line = self.cd_session_line();
        self.debug_terminate();
        let out = self.cd_new_output(20, "Output since the last stop:");
        self.cd_reply(&call, format!("Stopped the debug session ({line}).\n{out}"), false);
    }

    fn cd_status(&mut self, call: Call) {
        let Some(d) = self.debug.as_ref() else {
            let bps = self.cd_breakpoint_lines();
            let text = format!("{NO_SESSION}\nBreakpoints: {}", if bps.is_empty() { "none".to_string() } else { bps.join(" · ") });
            return self.cd_reply(&call, text, false);
        };
        match (d.state, d.thread_id) {
            (DebugState::Stopped, Some(tid)) => {
                let reason = self.claude_debug.last_reason.clone();
                self.cd_fetch_stop(tid, reason, Some(call));
            }
            _ => {
                let mut t = format!("Session: {}\n", self.cd_session_line());
                if !self.claude_debug.waits.is_empty() {
                    t.push_str("A debug_continue / debug_step is waiting for it to stop.\n");
                }
                t.push_str(&self.cd_new_output(15, "Output since the last report:"));
                self.cd_reply(&call, t, false);
            }
        }
    }

    /// Run an inspection against the paused program; its text answers `call`.
    fn cd_query<F, Fut>(&self, call: Call, f: F)
    where
        F: FnOnce(Arc<DapClient>, u32) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<String, String>> + Send + 'static,
    {
        let (dap, d) = match (self.dap.as_ref(), self.debug.as_ref()) {
            (Some(dap), Some(d)) => (dap, d),
            _ => return self.cd_reply(&call, NO_SESSION.into(), true),
        };
        let tid = match (d.state, d.thread_id) {
            (DebugState::Stopped, Some(t)) => t,
            (s, _) => return self.cd_reply(&call, not_paused(s), true),
        };
        let client = dap.client();
        let proxy = self.proxy.clone();
        crate::rt::rt().spawn(async move {
            let (text, is_error) = match f(client, tid).await {
                Ok(t) => (t, false),
                Err(e) => (e, true),
            };
            let _ = proxy.send_event(UserEvent::IdeToolDone { request_id: call.request_id, rpc_id: call.rpc_id, text, is_error });
        });
    }

    fn cd_evaluate(&mut self, call: Call, args: &Value) {
        let expression = args["expression"].as_str().unwrap_or("").trim().to_string();
        if expression.is_empty() {
            return self.cd_reply(&call, "Give an expression to evaluate, e.g. {\"expression\": \"len(items)\"}.".into(), true);
        }
        let frame = args["frame"].as_u64().unwrap_or(0) as usize;
        if self.debug.as_ref().is_some_and(|d| d.state == DebugState::Stopped) {
            // The user sees it in the Debug Console too.
            self.debug_console.push(crate::dap::ConsoleKind::Input, &format!("{expression}   (Claude)\n"));
        }
        let proxy = self.proxy.clone();
        self.cd_query(call, move |c, tid| async move {
            let r = evaluate(&c, tid, frame, &expression).await;
            let shown = r.as_ref().map(|(_, v)| v.clone()).map_err(|e| e.clone());
            let _ = proxy.send_event(UserEvent::DebugEvalResult { expression: expression.clone(), result: shown });
            // An error is an answer too (NameError …): Claude reads it.
            Ok(r.map(|(t, _)| t).unwrap_or_else(|e| format!("Error: {e}")))
        });
    }

    /// *Debug: Ask Claude to Debug…*: open the Claude panel with a prompt
    /// to finish ("… find out why ").
    /// The "Claude is debugging" controls (`OverlayHit::ClaudeDebug`):
    /// 0 the status-bar chip (opens Run and Debug), 1 continue, 2 step over,
    /// 3 stop, 4 take over.
    pub(crate) fn claude_debug_click(&mut self, k: u8) {
        use crate::commands::Command as C;
        match k {
            0 => self.run_command(C::FocusDebug),
            1 => self.run_command(C::DebugStart),
            2 => self.run_command(C::DebugStepOver),
            3 => self.run_command(C::DebugStop),
            4 => self.claude_debug_take_over(),
            _ => {}
        }
        self.request_redraw();
    }

    /// The user takes the debugger back: what Claude waits for is answered,
    /// its further debugger calls are refused until its turn ends, and the
    /// session stays as it is (running or paused) for the user.
    pub(crate) fn claude_debug_take_over(&mut self) {
        self.cd_finish_waits(None, "The user took over the debugger; the program was left as it is. Don't use the debug_* tools again unless they ask you to.".into(), true);
        self.claude_debug.taken_over = true;
        if let Some(d) = self.debug.as_mut() {
            d.claude = None;
        }
        self.toast(crate::ToastKind::Info, "You have the debugger — Claude won't use it again until you ask it to");
    }

    /// A permission request for a debugger tool that needs no prompt: a
    /// breakpoint without a condition or log message runs no code. Answers
    /// it (allow) and returns true.
    pub(crate) fn claude_debug_permission_auto(&mut self, request_id: &str, tool: &str, input: &Value) -> bool {
        let plain = debug_tool_of(tool) == Some("debug_set_breakpoints")
            && ["condition", "log_message"].iter().all(|k| input[*k].as_str().is_none_or(|v| v.trim().is_empty()));
        if plain {
            self.claude.respond_permission(request_id, true, input, None);
        }
        plain
    }

    /// The Allow prompt for a debugger tool, in plain words: what will run,
    /// with its arguments and folder; the expression; the breakpoint and its
    /// code. (`ask.tool` + `ask.summary` read as "Claude wants to use the
    /// debugger to run billing.py".)
    pub(crate) fn claude_debug_describe_ask(&self, ask: &mut crate::ai::PermissionAsk) {
        let Some(name) = debug_tool_of(&ask.tool) else { return };
        let input = ask.input.clone();
        let s = |k: &str| input[k].as_str().unwrap_or("").trim().to_string();
        let mut detail = Vec::new();
        let head = match name {
            "debug_start" => {
                let args: Vec<String> = input["args"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(shell_word)).collect()).unwrap_or_default();
                let what = match self.cd_pick_target(&input) {
                    Ok(t) => {
                        let (cmd, cwd, note) = self.cd_command_line(&t, &args);
                        // The interpreter by its name on the command line; its
                        // full path below.
                        let (cmd, exe) = match &t {
                            DebugTarget::Python { python, .. } => {
                                let full = python.display().to_string();
                                let short = python.file_name().and_then(|n| n.to_str()).unwrap_or(&full).to_string();
                                (cmd.replacen(&full, &short, 1), (short != full).then(|| format!("# {short} is {full}")))
                            }
                            _ => (cmd, None),
                        };
                        detail.extend(wrap_words(&format!("$ {cmd}"), 44));
                        detail.extend(exe);
                        if let Some(n) = note {
                            detail.extend(wrap_words(&format!("# {n}"), 44));
                        }
                        detail.push(if cwd == self.workspace_root { "# in the project folder".to_string() } else { format!("# in {}", self.cd_rel(&cwd)) });
                        match &t {
                            DebugTarget::Python { file: Some(f), .. } | DebugTarget::Node { file: f, .. } => self.cd_rel(f),
                            DebugTarget::Python { module: Some(m), args: own, .. } => {
                                let a = if args.is_empty() { own.join(" ") } else { args.join(" ") };
                                if a.is_empty() { format!("python -m {m}") } else { format!("python -m {m} {a}") }
                            }
                            DebugTarget::NpmScript { pm, script, .. } => format!("{pm} run {script}"),
                            other => other.label(),
                        }
                    }
                    Err(e) => {
                        detail.extend(wrap_words(&format!("# {e}"), 44));
                        [s("file"), s("module"), s("target")].into_iter().find(|w| !w.is_empty()).unwrap_or_else(|| "a program".into())
                    }
                };
                if input["stop_on_entry"].as_bool() == Some(true) {
                    detail.push("# pausing on its first line".into());
                }
                format!("Claude wants to debug {}", one_line(&what, 40))
            }
            "debug_evaluate" => {
                for l in s("expression").lines().take(12) {
                    detail.extend(wrap_words(&format!("> {l}"), 44));
                }
                if let Some((uri, line)) = self.debug.as_ref().and_then(|d| d.stopped_at.clone()) {
                    let at = crate::lsp::file_uri_to_path(&uri).map(|p| self.cd_rel(&p)).unwrap_or_default();
                    detail.push(format!("# paused at {at}:{line}{}", input["frame"].as_u64().filter(|f| *f > 0).map(|f| format!(", frame {f}")).unwrap_or_default()));
                }
                "Claude wants to run code in the program".to_string()
            }
            "debug_set_breakpoints" => {
                let log = s("log_message");
                let lines: Vec<String> = match &input["lines"] {
                    Value::Array(a) => a.iter().map(|l| l.to_string().trim_matches('"').to_string()).collect(),
                    v => vec![v.to_string()],
                };
                let what = if log.is_empty() { format!("if {}", s("condition")) } else { format!("log {log}") };
                detail.extend(wrap_words(&format!("{}:{}  {what}", s("file"), lines.join(", ")), 44));
                detail.push("# runs in the program at each hit".into());
                if log.is_empty() { "Claude wants a conditional breakpoint".to_string() } else { "Claude wants a logpoint".to_string() }
            }
            _ => return,
        };
        // "Always allow" lasts for this conversation, as the card says,
        // rather than the CLI's suggestion of a rule in the project's
        // .claude/settings.local.json.
        if let Some(sug) = ask.suggestion.as_mut().filter(|s| s["destination"].is_string()) {
            sug["destination"] = Value::String("session".into());
        }
        // Drawn as the prompt's heading (see the chat's permission card).
        ask.tool = "Debugger".into();
        ask.summary = head;
        ask.detail = detail;
    }

    /// The command a debug target runs, its folder, and what an npm script
    /// stands for.
    fn cd_command_line(&self, t: &DebugTarget, args: &[String]) -> (String, PathBuf, Option<String>) {
        let rel = |p: &Path| shell_word(&self.cd_rel(p));
        let tail = if args.is_empty() { String::new() } else { format!(" {}", args.join(" ")) };
        match t {
            DebugTarget::Python { file: Some(f), python, cwd, .. } => (format!("{} {}{tail}", python.display(), rel(f)), cwd.clone(), None),
            DebugTarget::Python { module: Some(m), python, cwd, args: own, .. } => {
                let tail = if args.is_empty() && !own.is_empty() { format!(" {}", own.join(" ")) } else { tail };
                (format!("{} -m {m}{tail}", python.display()), cwd.clone(), None)
            }
            DebugTarget::Node { file, ts, cwd } => (format!("{} {}{tail}", if *ts { "tsx" } else { "node" }, rel(file)), cwd.clone(), None),
            DebugTarget::NpmScript { pm, script, cwd } => {
                let body = std::fs::read_to_string(cwd.join("package.json")).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()).and_then(|v| v["scripts"][script.as_str()].as_str().map(str::to_string));
                (format!("{pm} run {script}"), cwd.clone(), body.map(|b| format!("runs: {b}")))
            }
            other => (other.label(), self.workspace_root.clone(), None),
        }
    }

    pub(crate) fn claude_debug_ask(&mut self) {
        if self.chat.provider != crate::ai::Provider::Claude {
            self.toast(crate::ToastKind::Info, "Switch the chat panel to Claude to let it drive the debugger");
        }
        let file = self
            .active_path()
            .filter(|p| p.extension().and_then(|e| e.to_str()).is_some_and(|e| matches!(e, "py" | "js" | "mjs" | "cjs" | "ts" | "mts" | "cts")))
            .map(|p| self.cd_rel(&p));
        let prompt = match file {
            Some(f) => format!("Run {f} under the debugger and find out why "),
            None => "Use the debugger to find out why ".to_string(),
        };
        // Asking again hands the debugger back to Claude after a take-over.
        self.claude_debug.taken_over = false;
        if !self.chat.visible {
            self.toggle_chat();
        }
        self.chat.focused = true;
        // A draft the user already typed becomes the "why" (not thrown away);
        // asking twice doesn't repeat the prompt.
        let draft = std::mem::take(&mut self.chat.input);
        self.chat.input = if draft.starts_with(prompt.trim_end()) { draft } else { format!("{prompt}{}", draft.trim_start()) };
        self.chat.input_field.to_end(&self.chat.input);
        self.request_redraw();
    }

    // ---- harness and state

    /// `cmd idetool:NAME:JSON` — call an editor tool exactly as Claude
    /// would; the answer prints as `IDETOOL` lines.
    pub(crate) fn claude_debug_harness_call(&mut self, spec: &str) {
        // `idetool:ask:NAME:JSON`: the permission request the CLI sends
        // before a call that needs approval (the prompt card, no CLI).
        if let Some(rest) = spec.strip_prefix("ask:") {
            let (name, json_text) = rest.split_once(':').unwrap_or((rest, "{}"));
            let input: Value = serde_json::from_str(json_text).unwrap_or_else(|_| json!({}));
            let tool = format!("mcp__ide2__{name}");
            let suggestion = Some(json!({"type": "addRules", "rules": [{"toolName": tool}], "behavior": "allow", "destination": "localSettings"}));
            static ASKS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
            let request_id = format!("harness-ask:{}", ASKS.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
            let _ = self.proxy.send_event(UserEvent::ClaudePermission { request_id, tool, tool_use_id: String::new(), input, suggestion });
            return;
        }
        let (name, json_text) = spec.split_once(':').unwrap_or((spec, ""));
        let args: Value = if json_text.trim().is_empty() {
            json!({})
        } else {
            match serde_json::from_str(json_text) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("IDETOOL ! bad JSON for {name}: {e}");
                    return;
                }
            }
        };
        self.claude_debug.harness_seq += 1;
        let seq = self.claude_debug.harness_seq;
        eprintln!("IDETOOL {seq} call {name} {args}");
        self.ide_tool_call(format!("harness:{seq}:{name}:{}", now_ms()), json!(seq), name, &args);
    }

    pub(crate) fn claude_debug_state_line(&self) -> String {
        let waits: Vec<String> = self
            .claude_debug
            .waits
            .iter()
            .map(|w| format!("{:?}#{}{}", w.kind, w.token, w.steps.map(|(n, _)| format!("(steps {n})")).unwrap_or_default()))
            .collect();
        let unanswered: Vec<String> = {
            let answered = harness_answered().lock().unwrap();
            (1..=self.claude_debug.harness_seq).map(|s| s.to_string()).filter(|s| !answered.contains(s)).collect()
        };
        format!(
            "driving={:?} waits={waits:?} output_lines={} exit={:?} conditions={} harness_unanswered={unanswered:?}",
            self.debug.as_ref().and_then(|d| d.claude.clone()),
            self.claude_debug.out.total(),
            self.claude_debug.exit_code,
            self.dbg.bps.values().flat_map(|m| m.values()).filter(|b| !b.opts.is_plain()).count(),
        )
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn permission_text_helpers() {
        assert_eq!(wrap_words("$ python3 billing.py --verbose 'two words'", 20), vec!["$ python3 billing.py", "    --verbose 'two", "    words'"]);
        assert_eq!(wrap_words("> x", 44), vec!["> x"]);
        assert_eq!(shell_word("two words"), "'two words'");
        assert_eq!(shell_word("--flag=1"), "--flag=1");
        assert_eq!(debug_tool_of("mcp__ide2__debug_set_breakpoints"), Some("debug_set_breakpoints"));
        assert_eq!(debug_tool_of("Bash"), None);
        assert!(PRE_APPROVED.iter().all(|t| !matches!(*t, "debug_start" | "debug_evaluate" | "debug_set_breakpoints")));
        assert!(tool_list().iter().filter_map(|t| t["name"].as_str()).all(|n| PRE_APPROVED.contains(&n) || matches!(n, "debug_start" | "debug_evaluate" | "debug_set_breakpoints")));
    }

    use super::*;

    #[test]
    fn output_lines_join_and_split() {
        let mut o = OutputLog::default();
        o.push("hello ");
        o.push("world\nsecond\n\nfourth");
        o.push(" more\n");
        assert_eq!(o.lines, vec!["hello world", "second", "", "fourth more"]);
        let (new, skipped) = o.take_new(2);
        assert_eq!((new, skipped), (vec!["".to_string(), "fourth more".to_string()], 2));
        assert!(o.take_new(10).0.is_empty());
        o.push("x\n");
        assert_eq!(o.take_new(10).0, vec!["x".to_string()]);
    }

    #[test]
    fn paths_split_into_segments() {
        assert_eq!(split_path("cart.items[0].name"), vec!["cart", "items", "0", "name"]);
        assert_eq!(split_path("config[\"db\"]['host']"), vec!["config", "db", "host"]);
        assert!(split_path("").is_empty());
    }

    #[test]
    fn children_match_by_quoted_or_indexed_name() {
        let v = |n: &str| Variable { name: n.into(), value: "1".into(), var_type: None, variables_reference: 0, named_variables: None, indexed_variables: None };
        let vars = vec![v("'db'"), v("[2]"), v("total")];
        assert_eq!(find_child(&vars, "db").map(|v| v.name.as_str()), Some("'db'"));
        assert_eq!(find_child(&vars, "2").map(|v| v.name.as_str()), Some("[2]"));
        assert_eq!(find_child(&vars, "total").map(|v| v.name.as_str()), Some("total"));
        assert!(find_child(&vars, "nope").is_none());
    }

    #[test]
    fn snippet_marks_the_current_line() {
        let text = "a\nb\nc\nd\ne\nf";
        assert_eq!(source_snippet(text, 3, 1, 1), vec!["  2 | b", "→ 3 | c", "  4 | d"]);
        assert_eq!(source_snippet(text, 1, 3, 0), vec!["→ 1 | a"]);
        assert!(source_snippet(text, 9, 1, 1).is_empty());
    }

    #[test]
    fn labels_read_well() {
        let l = |n: &str, v: Value| tool_label(&format!("mcp__ide2__{n}"), &v);
        assert_eq!(l("debug_set_breakpoints", json!({"file": "src/app.py", "lines": [12]})), "breakpoint app.py:12");
        assert_eq!(l("debug_set_breakpoints", json!({"file": "app.py", "lines": [12, 30], "condition": "x > 1"})), "breakpoints app.py:12, 30 if x > 1");
        assert_eq!(l("debug_step", json!({})), "step over");
        assert_eq!(l("debug_step", json!({"kind": "into", "count": 3})), "step into ×3");
        assert_eq!(l("debug_evaluate", json!({"expression": "len(items)"})), "evaluate len(items)");
        assert_eq!(l("debug_start", json!({"file": "app.py", "stop_on_entry": true})), "start app.py (stop on entry)");
        assert_eq!(l("debug_clear_breakpoints", json!({})), "clear all breakpoints");
        assert_eq!(l("debug_variables", json!({"path": "cart.items"})), "variables cart.items");
    }

    #[test]
    fn exceptions_read_as_one_line() {
        assert_eq!(format_exception(&json!({"exceptionId": "KeyError", "description": "'b'"})).as_deref(), Some("KeyError: 'b'"));
        assert_eq!(format_exception(&json!({"exceptionId": "Error", "description": "Error: boom\n    at f (a.js:1)"})).as_deref(), Some("Error: boom"));
        assert!(format_exception(&json!({})).is_none());
    }
}
