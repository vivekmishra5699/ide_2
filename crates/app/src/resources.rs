//! The Resource Meter: what the editor and everything it started cost —
//! memory (physical footprint, as Activity Monitor counts it), CPU now, a
//! short history, how long each part has been idle — with Sleep, Restart
//! and Stop on each row, and auto-sleep for idle language servers.
//!
//! Numbers come straight from the kernel (`resources_proc.rs`) on a worker
//! thread that blocks on a channel until it is asked: every 2 s while the
//! meter is on screen, every 30 s otherwise (for the status bar chip and
//! auto-sleep). A sample takes a few dozen system calls.
//!
//! A sleeping language server is simply not running: its process is shut
//! down and it is listed in `ResourceMeter::sleeping`, which the status bar
//! and the meter show as "asleep" (never as a failure). The next time a
//! file it serves is focused, edited or hovered — or a code command needs
//! it — it is started again the normal way (`ensure_lsp_for`), which
//! re-announces every open file to it (`on_lsp_started`); the request that
//! woke it is repeated once it is up.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::{exthost, App, BottomTab, Handoff, ToastKind, UserEvent};

#[path = "resources_proc.rs"]
pub mod procinfo;

/// Sampling cadence while the meter is visible, and otherwise.
const FAST: Duration = Duration::from_secs(2);
const SLOW: Duration = Duration::from_secs(30);
/// The first sample after start (the status chip appears early).
const FIRST: Duration = Duration::from_secs(3);
/// Samples of CPU history kept per row (the sparkline).
pub const HISTORY: usize = 40;
/// Above this a row counts as busy (its idle clock restarts).
const BUSY_PCT: f32 = 1.0;
/// How long a request that woke a server waits for it.
const RETRY_FOR: Duration = Duration::from_secs(40);
/// The bottom panel's height when the meter opens in a smaller one.
const MIN_PANEL_H: f32 = 340.0;

// ------------------------------------------------------------------ sampling

/// A group of processes the IDE is responsible for, by the pids it knows.
#[derive(Clone, Debug, PartialEq)]
pub struct GroupSpec {
    pub key: String,
    pub roots: Vec<i32>,
    /// Count the roots' descendants too (everything but the editor itself).
    pub descend: bool,
}

/// One process in a sample.
#[derive(Clone, Debug, Default)]
pub struct ProcSample {
    pub pid: i32,
    pub ppid: i32,
    /// Below its group's root (0 = the root).
    pub depth: u8,
    pub name: String,
    /// Its command line, shortened for display.
    pub cmd: String,
    pub usage: procinfo::Usage,
    /// CPU % since the previous sample (`None` on its first).
    pub cpu: Option<f32>,
}

#[derive(Clone, Debug, Default)]
pub struct GroupSample {
    pub key: String,
    /// Root first, then its descendants depth-first.
    pub procs: Vec<ProcSample>,
}

impl GroupSample {
    pub fn footprint(&self) -> u64 {
        self.procs.iter().map(|p| p.usage.footprint).sum()
    }
    pub fn cpu(&self) -> Option<f32> {
        let mut any = false;
        let mut sum = 0.0;
        for p in &self.procs {
            if let Some(c) = p.cpu {
                any = true;
                sum += c;
            }
        }
        any.then_some(sum)
    }
}

#[derive(Debug, Default)]
pub struct Sample {
    pub groups: Vec<GroupSample>,
    /// The kernel's memory pressure level and available-memory share (see
    /// `procinfo::memory_pressure`), read with the sample.
    pub pressure: Option<(i32, i32)>,
    /// How long the worker took (it is meant to be cheap).
    pub took: Duration,
    pub at: Option<Instant>,
}

impl Sample {
    pub fn group(&self, key: &str) -> Option<&GroupSample> {
        self.groups.iter().find(|g| g.key == key)
    }
}

/// Worker → UI thread.
#[derive(Debug, Clone)]
pub enum ResEvent {
    Sample(Handoff<Sample>),
    /// The extension host's `ide2/costs` answer.
    Costs(Option<Value>),
}

struct Job {
    own: i32,
    specs: Vec<GroupSpec>,
}

/// CPU % from two readings of a process's CPU time `wall` apart.
pub fn cpu_percent(prev_ns: u64, now_ns: u64, wall: Duration) -> Option<f32> {
    let w = wall.as_nanos() as f64;
    if w < 1e6 {
        return None;
    }
    Some((now_ns.saturating_sub(prev_ns) as f64 / w * 100.0) as f32)
}

/// Split the IDE's process tree into groups. `kids` maps a pid to its
/// children. Each spec claims its roots (and, with `descend`, everything
/// under them) unless an earlier group already did; the editor's own pid
/// is only ever its own. Children of the editor nobody claimed become
/// groups of their own (`other:<pid>`), so nothing it started goes
/// uncounted.
pub fn assign(own: i32, kids: &HashMap<i32, Vec<i32>>, specs: &[GroupSpec]) -> Vec<(String, Vec<(i32, u8)>)> {
    fn walk(p: i32, depth: u8, kids: &HashMap<i32, Vec<i32>>, claimed: &mut HashSet<i32>, out: &mut Vec<(i32, u8)>, descend: bool) {
        if depth > 24 || !claimed.insert(p) {
            return;
        }
        out.push((p, depth));
        if descend {
            for &k in kids.get(&p).into_iter().flatten() {
                walk(k, depth + 1, kids, claimed, out, descend);
            }
        }
    }
    let mut claimed: HashSet<i32> = HashSet::new();
    let mut out = Vec::new();
    for s in specs {
        let mut members = Vec::new();
        for &r in &s.roots {
            if r == own {
                if claimed.insert(own) {
                    members.push((own, 0));
                }
                continue;
            }
            walk(r, 0, kids, &mut claimed, &mut members, s.descend);
        }
        if !members.is_empty() {
            out.push((s.key.clone(), members));
        }
    }
    claimed.insert(own);
    for &c in kids.get(&own).into_iter().flatten() {
        if !claimed.contains(&c) {
            let mut members = Vec::new();
            walk(c, 0, kids, &mut claimed, &mut members, true);
            out.push((format!("other:{c}"), members));
        }
    }
    out
}

/// A command line as a short label: the program's name and its arguments,
/// with paths cut down to what says the most (`node typescript-language-server
/// --stdio`, `python3 -m http.server 8000`).
pub fn short_cmd(name: &str, argv: &[String]) -> String {
    let Some(first) = argv.first() else { return name.to_string() };
    // Node / npm rewrite their title into one string with spaces.
    let prog = if first.contains(' ') && !first.starts_with('/') { first.clone() } else { base(first) };
    let mut parts = vec![if prog.is_empty() { name.to_string() } else { prog }];
    for a in &argv[1..] {
        parts.push(if a.contains('/') && !a.starts_with('-') { short_path(a) } else { a.clone() });
    }
    let mut s = parts.join(" ");
    if s.chars().count() > 90 {
        s = s.chars().take(89).collect::<String>() + "…";
    }
    s
}

fn base(p: &str) -> String {
    p.rsplit('/').next().unwrap_or(p).to_string()
}

/// `/x/node_modules/typescript/lib/tsserver.js` → `typescript/tsserver`;
/// other paths → their file name.
fn short_path(p: &str) -> String {
    if let Some(i) = p.rfind("node_modules/") {
        let rest = &p[i + "node_modules/".len()..];
        let mut it = rest.split('/');
        let mut pkg = it.next().unwrap_or("").to_string();
        if pkg.starts_with('@') {
            if let Some(n) = it.next() {
                pkg = format!("{pkg}/{n}");
            }
        }
        let file = base(p);
        let stem = file.split('.').next().unwrap_or("").to_string();
        let last = pkg.rsplit('/').next().unwrap_or("").to_string();
        let generic = matches!(stem.as_str(), "index" | "cli" | "main" | "server" | "bin" | "run" | "start" | "") || stem.contains(&last) || last.contains(&stem);
        return if generic { pkg } else { format!("{pkg}/{stem}") };
    }
    let b = base(p);
    if b.is_empty() {
        p.to_string()
    } else {
        b
    }
}

struct Worker {
    /// `(pid, start)` → CPU time and when it was read.
    prev: HashMap<(i32, u64), (u64, Instant)>,
    /// `(pid, start)` → (name, short command line).
    names: HashMap<(i32, u64), (String, String)>,
}

impl Worker {
    fn run(&mut self, job: Job) -> Sample {
        let t0 = Instant::now();
        let own = job.own;
        // The IDE's whole process tree.
        let mut kids: HashMap<i32, Vec<i32>> = HashMap::new();
        let mut seen: HashSet<i32> = HashSet::from([own]);
        let mut stack = vec![own];
        let walk = |stack: &mut Vec<i32>, seen: &mut HashSet<i32>, kids: &mut HashMap<i32, Vec<i32>>| {
            while let Some(p) = stack.pop() {
                if seen.len() > 4000 {
                    break;
                }
                let c = procinfo::children(p);
                for &k in &c {
                    if seen.insert(k) {
                        stack.push(k);
                    }
                }
                kids.insert(p, c);
            }
        };
        walk(&mut stack, &mut seen, &mut kids);
        let specs = job.specs;
        // Roots outside the tree (the browser panel's page process).
        for s in &specs {
            for &r in &s.roots {
                if seen.insert(r) {
                    stack.push(r);
                }
            }
        }
        walk(&mut stack, &mut seen, &mut kids);
        let now = Instant::now();
        let mut live: HashSet<(i32, u64)> = HashSet::new();
        let mut groups = Vec::new();
        for (key, members) in assign(own, &kids, &specs) {
            let mut procs = Vec::new();
            for (pid, depth) in members {
                let Some(info) = procinfo::info(pid) else { continue };
                // What the web view names as its helpers must be WebKit's.
                if key == "webkit" && !info.name.starts_with("com.apple.WebKit") {
                    continue;
                }
                let Some(usage) = procinfo::usage(pid) else { continue };
                let id = (pid, info.start_us);
                live.insert(id);
                let cpu = self.prev.get(&id).and_then(|(ns, at)| cpu_percent(*ns, usage.cpu_ns, now.duration_since(*at)));
                self.prev.insert(id, (usage.cpu_ns, now));
                let (name, cmd) = self
                    .names
                    .entry(id)
                    .or_insert_with(|| {
                        let argv = procinfo::argv(pid).unwrap_or_default();
                        (info.name.clone(), short_cmd(&info.name, &argv))
                    })
                    .clone();
                procs.push(ProcSample { pid, ppid: info.ppid, depth, name, cmd, usage, cpu });
            }
            if !procs.is_empty() {
                groups.push(GroupSample { key, procs });
            }
        }
        self.prev.retain(|k, _| live.contains(k));
        self.names.retain(|k, _| live.contains(k));
        Sample { groups, pressure: procinfo::memory_pressure(), took: t0.elapsed(), at: Some(now) }
    }
}

fn start_worker(proxy: winit::event_loop::EventLoopProxy<UserEvent>) -> Option<crossbeam_channel::Sender<Job>> {
    let (tx, rx) = crossbeam_channel::unbounded::<Job>();
    std::thread::Builder::new()
        .name("ide2-resources".into())
        .spawn(move || {
            let mut w = Worker { prev: HashMap::new(), names: HashMap::new() };
            // Blocks until asked: no wake-ups of its own.
            while let Ok(job) = rx.recv() {
                let s = w.run(job);
                if proxy.send_event(UserEvent::Resources(ResEvent::Sample(Handoff::new(s)))).is_err() {
                    return;
                }
            }
        })
        .ok()?;
    Some(tx)
}

/// Memory of `pid` and everything under it, measured now (the amount a
/// Sleep or Stop is about to free).
pub fn subtree_footprint(pid: i32) -> u64 {
    let mut total = 0;
    let mut stack = vec![pid];
    let mut n = 0;
    while let Some(p) = stack.pop() {
        n += 1;
        if n > 500 {
            break;
        }
        total += procinfo::usage(p).map(|u| u.footprint).unwrap_or(0);
        stack.extend(procinfo::children(p));
    }
    total
}

/// Whether `pid` is (still) a descendant of the IDE: checked right before
/// it is sent a signal, so a recycled pid is never hit.
fn still_ours(pid: i32) -> bool {
    let own = procinfo::own_pid();
    let mut p = pid;
    for _ in 0..32 {
        let Some(i) = procinfo::info(p) else { return false };
        if i.ppid == own {
            return true;
        }
        if i.ppid <= 1 {
            return false;
        }
        p = i.ppid;
    }
    false
}

// ----------------------------------------------------------------- idleness

/// What decides whether a language server may be put to sleep.
#[derive(Clone, Copy, Debug)]
pub struct IdleInputs {
    /// Requests it has not answered yet.
    pub in_flight: usize,
    /// Since anything went to or came from it (requests, edits, progress,
    /// diagnostics).
    pub quiet_for: Duration,
    /// A file it serves is showing in an editor group.
    pub visible: bool,
    /// Still starting (installing, `initialize`). Progress it reports
    /// (indexing) arrives as messages, which `quiet_for` already counts; a
    /// progress text that never ended does not keep it awake forever.
    pub busy: bool,
    /// Since a file it serves was last edited (`None`: not this session).
    pub since_edit: Option<Duration>,
}

/// Auto-sleep: idle for at least `after` by every measure, and nothing on
/// screen needs it. `after` zero means auto-sleep is off.
pub fn should_hibernate(i: &IdleInputs, after: Duration) -> bool {
    !after.is_zero() && i.in_flight == 0 && !i.visible && !i.busy && i.quiet_for >= after && i.since_edit.is_none_or(|d| d >= after)
}

/// Under memory pressure a hidden server sleeps after this much quiet…
pub const PRESSURE_IDLE: Duration = Duration::from_secs(60);
/// …unless it came up (started or woken) less than this long ago: waking
/// tsserver or rust-analyzer costs seconds, so one just woken stays.
pub const WAKE_COOLDOWN: Duration = Duration::from_secs(300);
/// A server woken again sooner than its threshold after it fell asleep
/// was needed: each time, its threshold doubles, up to this many times.
pub const MAX_BACKOFF: u32 = 3;

/// The machine is short of memory: the kernel says so (warning or
/// critical), or less than 15 % of memory is available.
pub fn under_pressure(p: Option<(i32, i32)>) -> bool {
    p.is_some_and(|(level, avail)| level >= 2 || avail < 15)
}

/// One server's auto-sleep threshold: the setting, doubled per backoff.
pub fn threshold(base: Duration, backoff: u32) -> Duration {
    base * (1u32 << backoff.min(MAX_BACKOFF))
}

/// Under memory pressure: which idle hidden server to put to sleep first —
/// the largest that has been quiet for `idle` (`PRESSURE_IDLE`) and up for
/// at least `cooldown` (`WAKE_COOLDOWN`). `cands` are (key, inputs, up
/// for, footprint).
pub fn pressure_pick(cands: &[(&'static str, IdleInputs, Duration, u64)], idle: Duration, cooldown: Duration) -> Option<&'static str> {
    cands
        .iter()
        .filter(|(_, i, up, _)| *up >= cooldown && should_hibernate(i, idle))
        .max_by_key(|(k, _, _, mem)| (*mem, std::cmp::Reverse(*k)))
        .map(|(k, ..)| *k)
}

// ------------------------------------------------------------ start policy

/// Why a server the open files need has not been started.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Held {
    /// None of its files has been on screen yet (tabs restored from the
    /// last session): it starts when one is shown, edited or used.
    Hidden,
    /// A helper that only matters when asked (Markdown links, Emmet
    /// abbreviations): it starts the first time one of its files is edited
    /// or a code command (completion, hover, go to…) is used in one.
    FirstUse,
}

/// Servers that start on first use under the default policy: small value
/// for their memory (marksman, a .NET program, ~70 MB for a README tab;
/// Emmet ~25 MB next to every TSX file). Emmet's use is typing (it only
/// completes abbreviations); marksman's is typing or any code command.
pub fn first_use_server(key: &str) -> bool {
    matches!(key, "markdown" | "emmet")
}

/// Setting `lsp_start`: `lazy` (default: when shown; first-use servers on
/// first use), `shown`, `open` (every open file, the old behaviour).
pub fn hold_reason(policy: &str, key: &str, shown: bool, released: bool) -> Option<Held> {
    if released || policy == "open" || key == exthost::KEY {
        return None;
    }
    if policy != "shown" && first_use_server(key) {
        return Some(Held::FirstUse);
    }
    (!shown).then_some(Held::Hidden)
}

/// A server held back (see `Held`).
#[derive(Clone, Debug)]
pub struct Deferred {
    pub why: Held,
    pub since: Instant,
    /// The server's name (`marksman`), for the status bar and the meter.
    pub name: String,
}

// ------------------------------------------------------------------ the model

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Editor,
    Lsp,
    Host,
    Extension,
    /// The extension host's runtime and the work no extension is billed for.
    Runtime,
    Terminal,
    /// A process inside a group (a dev server in a terminal, tsserver).
    Process,
    Debug,
    Claude,
    Web,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Act {
    Sleep,
    Wake,
    /// Start a server the start policy held back.
    Start,
    Restart,
    Stop,
    Close,
    Disable,
    Enable,
}

impl Act {
    pub fn label(self) -> &'static str {
        match self {
            Act::Sleep => "Sleep",
            Act::Wake => "Wake",
            Act::Start => "Start",
            Act::Restart => "Restart",
            Act::Stop => "Stop",
            Act::Close => "Close",
            Act::Disable => "Disable",
            Act::Enable => "Enable",
        }
    }
}

/// A row named in a click zone: its index when drawn and its key (checked
/// on click: rows can move between a frame and the click). Printed by key
/// so scripts can `clickzone Resource(Act(lsp:typescript, Sleep))`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct RowRef {
    pub idx: u16,
    len: u8,
    key: [u8; 40],
}

impl RowRef {
    pub fn new(idx: usize, key: &str) -> Self {
        let mut k = [0u8; 40];
        let b = key.as_bytes();
        let n = b.len().min(40);
        k[..n].copy_from_slice(&b[..n]);
        RowRef { idx: idx.min(u16::MAX as usize) as u16, len: n as u8, key: k }
    }
    pub fn key(&self) -> &str {
        std::str::from_utf8(&self.key[..self.len as usize]).unwrap_or("")
    }
    /// Whether this names row `key` (a cut key matches by its start).
    pub fn matches(&self, key: &str) -> bool {
        if (self.len as usize) < self.key.len() {
            key == self.key()
        } else {
            key.starts_with(self.key())
        }
    }
}

impl std::fmt::Debug for RowRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.key())
    }
}

/// Click targets in the meter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResHit {
    /// Expand / collapse a group.
    Toggle(RowRef),
    Act(RowRef, Act),
    /// "Sleep idle servers" in the header.
    SleepIdle,
    /// The auto-sleep chip in the header: next setting.
    AutoSleep,
    /// "Got it" on the first-run explanation.
    DismissIntro,
}

#[derive(Clone, Debug, PartialEq)]
pub enum RowState {
    Running,
    /// Starting or busy (indexing): not idle.
    Busy(String),
    /// Asleep, with the memory its sleep freed and since when.
    Asleep { freed: u64, since: Instant, auto: bool },
    /// An extension that has not started (or failed, or is disabled).
    Inactive(String),
}

#[derive(Clone, Debug)]
pub struct Row {
    pub key: String,
    pub kind: Kind,
    pub depth: u8,
    pub title: String,
    pub detail: String,
    /// Measured footprint, or an estimate when `estimate`.
    pub mem: Option<u64>,
    pub estimate: bool,
    pub cpu: Option<f32>,
    pub idle: Option<Duration>,
    pub state: RowState,
    pub actions: Vec<Act>,
    pub expandable: bool,
    pub expanded: bool,
    pub pid: Option<i32>,
    /// Its CPU history (newest last), for the sparkline.
    pub history: Vec<f32>,
}

impl Row {
    fn new(key: impl Into<String>, kind: Kind, title: impl Into<String>) -> Row {
        Row {
            key: key.into(),
            kind,
            depth: 0,
            title: title.into(),
            detail: String::new(),
            mem: None,
            estimate: false,
            cpu: None,
            idle: None,
            state: RowState::Running,
            actions: Vec::new(),
            expandable: false,
            expanded: false,
            pid: None,
            history: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Summary {
    /// Everything measured, in bytes.
    pub total: u64,
    pub biggest: Option<(String, u64)>,
    pub asleep: usize,
    /// Memory freed by what is asleep now.
    pub saved: u64,
    /// The groups' shares, largest first: (kind, bytes, title).
    pub shares: Vec<(Kind, u64, String)>,
    /// "after 10 min" / "off".
    pub auto: String,
    pub processes: usize,
    pub measured: bool,
    /// What the meter itself costs: the last sample's time on the worker.
    pub sample_us: u64,
    /// The machine is short of memory and idle hidden servers sleep sooner.
    pub pressure: bool,
    /// Servers the open files need that have not been started.
    pub held: usize,
}

/// A language server (or the Claude CLI) put to sleep.
#[derive(Clone, Debug)]
pub struct Sleeper {
    pub since: Instant,
    pub freed: u64,
    pub auto: bool,
    pub name: String,
}

/// What to do again once a woken server is up.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Retry {
    None,
    Hover,
    Command(crate::commands::Command),
    /// Completion typed while the server was waking: asked again once it
    /// is up, if the caret is still in a word or after a `.`.
    Completion,
}

/// A server that came up less than this long ago may still be loading its
/// project: a definition it answers with the asking file's own import line
/// (or with nothing) is asked again.
const FRESH_FOR: Duration = Duration::from_secs(15);
/// When to ask again (after the weak answer), then act on what there is.
const LOOKUP_RETRY_MS: [u64; 4] = [300, 700, 1500, 3000];

/// A definition lookup sent to a server that has only just come up (woken,
/// restarted, first start): how to tell the user has moved on, and how to
/// ask again.
pub struct Lookup {
    key: &'static str,
    tries: usize,
    /// When to ask again; `None` while an answer is awaited.
    due: Option<Instant>,
    still_wanted: Box<dyn Fn(&App) -> bool>,
    again: Box<dyn Fn(&mut App)>,
}

/// The line is part of an import (`import … from`, `require(…)`,
/// `from x import y`, or a line of a multi-line `import { … }` list).
pub fn inside_import(line_at: &dyn Fn(usize) -> Option<String>, line: usize) -> bool {
    fn opens(t: &str) -> bool {
        let t = t.trim_start();
        t.starts_with("import ") || t.starts_with("import{") || t.starts_with("import\t") || t.contains("require(") || (t.starts_with("from ") && t.contains(" import")) || ((t.starts_with("export ") || t.starts_with('}')) && t.contains(" from "))
    }
    for back in 0..30 {
        let Some(l) = line.checked_sub(back) else { break };
        let Some(t) = line_at(l) else { break };
        if opens(&t) {
            return true;
        }
        // Above the line: only a statement still open continues it.
        if back > 0 && (t.trim().is_empty() || t.contains(';') || t.trim_end().ends_with('}')) {
            break;
        }
        if back == 0 && (t.contains(';') || t.trim().is_empty()) {
            break;
        }
    }
    false
}

#[derive(Default)]
pub struct ResourceMeter {
    tx: Option<crossbeam_channel::Sender<Job>>,
    pub sample: Option<Sample>,
    pending: bool,
    due: Option<Instant>,
    started: Option<Instant>,
    /// CPU % per row key, newest last.
    history: HashMap<String, VecDeque<f32>>,
    /// When each row was last seen busy.
    busy_at: HashMap<String, Instant>,
    /// First seen (for "idle since start").
    seen_at: HashMap<String, Instant>,
    pub sleeping: BTreeMap<&'static str, Sleeper>,
    pub claude_asleep: Option<Sleeper>,
    /// Groups flipped from their default (terminals and the extension host
    /// start expanded, language servers collapsed).
    toggled: HashSet<String>,
    pub scroll: usize,
    pub rows: Vec<Row>,
    pub summary: Summary,
    /// The status bar chip's text.
    pub chip: String,
    sig: u64,
    costs: Option<(Instant, Value)>,
    prev_costs: Option<(Instant, Value)>,
    retry: Option<(&'static str, Retry, Instant)>,
    /// When a file each server serves was last edited.
    edited: HashMap<&'static str, Instant>,
    /// Samples taken (for tests: "a sample arrived").
    pub samples: u64,
    /// The first-run explanation was dismissed (`None`: not read yet from
    /// `resource-meter.json` in the config folder).
    intro_seen: Option<bool>,
    /// When each running language server came up, by pid (a restart or a
    /// wake is a new pid).
    ready_at: HashMap<&'static str, (u32, Instant)>,
    /// A definition lookup that may need asking again (see `Lookup`).
    lookup: Option<Lookup>,
    /// Set while a `Lookup` asks again (its own request is not a new one).
    lookup_resend: bool,
    /// Servers the open files need that have not been started (see `Held`).
    pub deferred: BTreeMap<&'static str, Deferred>,
    /// Servers allowed to start this session: once one of their files was
    /// shown or used, they start like any other (restarts included).
    released: HashSet<&'static str>,
    /// Set while the last session's tabs are being reopened: none of them
    /// is on screen yet.
    pub restoring: bool,
    /// Per server, how many times its auto-sleep threshold doubled (woken
    /// again soon after falling asleep).
    backoff: HashMap<&'static str, u32>,
    /// Latest memory pressure reading (see `under_pressure`).
    pub pressure: Option<(i32, i32)>,
    /// Set by the test hook `res:pressure:LEVEL,AVAIL`: replaces the reading.
    pressure_forced: Option<(i32, i32)>,
}

impl ResourceMeter {
    /// Show the first-run explanation above the list.
    pub fn show_intro(&self) -> bool {
        self.intro_seen == Some(false)
    }
}

fn meter_state_file() -> PathBuf {
    crate::settings::config_dir().join("resource-meter.json")
}

pub fn fmt_mem(bytes: u64) -> String {
    let mb = bytes as f64 / (1024.0 * 1024.0);
    if mb >= 1024.0 {
        format!("{:.2} GB", mb / 1024.0)
    } else if mb >= 10.0 {
        format!("{:.0} MB", mb)
    } else {
        format!("{:.1} MB", mb)
    }
}

pub fn fmt_cpu(p: Option<f32>) -> String {
    match p {
        None => "—".into(),
        Some(p) if p < 0.05 => "0%".into(),
        Some(p) if p < 10.0 => format!("{p:.1}%"),
        Some(p) => format!("{p:.0}%"),
    }
}

/// How long something has been idle, as the meter shows it: by the
/// minute (a display that ticked every second would redraw every sample).
pub fn fmt_idle(d: Duration) -> String {
    if d < Duration::from_secs(3) {
        "active".into()
    } else if d < Duration::from_secs(60) {
        "<1m".into()
    } else {
        fmt_dur(Duration::from_secs(d.as_secs() / 60 * 60))
    }
}

pub fn fmt_dur(d: Duration) -> String {
    let s = d.as_secs();
    if s < 60 {
        format!("{s}s")
    } else if s < 3600 {
        format!("{}m", s / 60)
    } else if s < 86400 {
        format!("{}h {}m", s / 3600, (s % 3600) / 60)
    } else {
        format!("{}d", s / 86400)
    }
}

/// A language id as people name it.
fn language_name(id: &str) -> String {
    match id {
        "typescript" => "TypeScript".into(),
        "typescriptreact" => "TypeScript React".into(),
        "javascript" => "JavaScript".into(),
        "javascriptreact" => "JavaScript React".into(),
        "python" => "Python".into(),
        "rust" => "Rust".into(),
        "go" => "Go".into(),
        "c" => "C".into(),
        "cpp" => "C++".into(),
        "json" | "jsonc" => "JSON".into(),
        "css" | "scss" | "less" => id.to_uppercase(),
        "html" => "HTML".into(),
        "markdown" => "Markdown".into(),
        "yaml" => "YAML".into(),
        "toml" => "TOML".into(),
        "shellscript" | "bash" => "Shell".into(),
        "dart" => "Dart".into(),
        "vue" => "Vue".into(),
        "svelte" => "Svelte".into(),
        "astro" => "Astro".into(),
        "lua" => "Lua".into(),
        "eslint" => "ESLint".into(),
        "tailwindcss" => "Tailwind CSS".into(),
        "emmet" => "Emmet".into(),
        other => {
            let mut c = other.chars();
            c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
        }
    }
}

fn hash_str(h: &mut u64, s: &str) {
    for b in s.bytes() {
        *h = (*h ^ b as u64).wrapping_mul(0x0000_0100_0000_01b3);
    }
    *h = (*h ^ 0xff).wrapping_mul(0x0000_0100_0000_01b3);
}

// ------------------------------------------------------------------ the App

impl App {
    /// The meter is on screen.
    pub(crate) fn res_visible(&self) -> bool {
        self.terminal_visible && self.bottom_tab == BottomTab::Resources
    }

    /// Show the meter (bottom panel tab), or hide the panel when it is
    /// already the one showing.
    pub(crate) fn res_toggle(&mut self) {
        if self.res_visible() {
            self.terminal_visible = false;
        } else {
            self.res_show();
        }
        self.request_redraw();
    }

    pub(crate) fn res_show(&mut self) {
        if self.res.intro_seen.is_none() {
            let seen = std::fs::read_to_string(meter_state_file()).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()).is_some_and(|v| v["introSeen"] == true);
            self.res.intro_seen = Some(seen);
        }
        self.terminal_visible = true;
        self.bottom_tab = BottomTab::Resources;
        self.terminal_focused = false;
        // Room for the header and a useful number of rows (the panel keeps
        // whatever height the user dragged it to beyond that).
        if let Some(r) = self.renderer.as_mut() {
            if r.terminal_panel_h < MIN_PANEL_H {
                r.set_terminal_h(MIN_PANEL_H);
            }
        }
        // Fresh numbers right away, then every 2 s.
        self.res.due = Some(Instant::now());
        self.res_rebuild(true);
        self.request_redraw();
    }

    /// Auto-sleep threshold (zero: off). `IDE2_HIBERNATE_SECS` overrides
    /// the setting in seconds, for tests.
    pub(crate) fn res_hibernate_after(&self) -> Duration {
        if let Some(s) = std::env::var("IDE2_HIBERNATE_SECS").ok().and_then(|v| v.parse::<u64>().ok()) {
            return Duration::from_secs(s);
        }
        Duration::from_secs(self.user_settings.lsp_sleep_minutes as u64 * 60)
    }

    /// The slow cadence: the status chip, and often enough for auto-sleep
    /// to act within a third of its threshold.
    fn res_slow(&self) -> Duration {
        let after = self.res_hibernate_after();
        if after.is_zero() || self.lsps.keys().all(|k| *k == exthost::KEY) {
            return SLOW;
        }
        SLOW.min((after / 3).max(Duration::from_secs(1)))
    }

    /// Called from `about_to_wait`: take a sample when one is due; returns
    /// when to be woken next.
    pub(crate) fn res_tick(&mut self, now: Instant) -> Option<Instant> {
        let started = *self.res.started.get_or_insert(now);
        let due = *self.res.due.get_or_insert(started + FIRST);
        if now >= due && !self.res.pending {
            self.res_sample_now();
        }
        // While a sample is on its way its arrival wakes the loop; a due
        // time already past must not make it spin meanwhile.
        let mut next = if self.res.pending { None } else { self.res.due };
        if let Some(due) = self.res.lookup.as_ref().and_then(|l| l.due) {
            if now >= due {
                self.res_lookup_again();
            } else {
                next = Some(next.map_or(due, |n| n.min(due)));
            }
        }
        if let Some((_, _, deadline)) = self.res.retry {
            if now >= deadline {
                self.res.retry = None;
            } else {
                next = Some(next.map_or(deadline, |n| n.min(deadline)));
            }
        }
        next
    }

    /// What to measure: every process the editor knows it started.
    fn res_specs(&self) -> Vec<GroupSpec> {
        let own = procinfo::own_pid();
        let spec = |key: String, pid: u32| GroupSpec { key, roots: vec![pid as i32], descend: true };
        let mut v = vec![GroupSpec { key: "editor".into(), roots: vec![own], descend: false }];
        let mut keys: Vec<&&'static str> = self.lsps.keys().collect();
        keys.sort();
        for k in keys {
            if let Some(p) = self.lsps[*k].pid() {
                v.push(spec(if **k == *exthost::KEY { "exthost".into() } else { format!("lsp:{k}") }, p));
            }
        }
        if let Some(d) = &self.dap {
            let pids = d.pids();
            if !pids.is_empty() {
                v.push(GroupSpec { key: "debug".into(), roots: pids.into_iter().map(|p| p as i32).collect(), descend: true });
            }
        }
        for t in &self.terminals {
            if let Some(p) = t.session.pid() {
                v.push(spec(format!("term:{}", t.session.id), p));
            }
        }
        if let Some(p) = self.claude.pid() {
            v.push(spec("claude".into(), p));
        }
        // The other conversations' CLIs (`threads.rs`).
        for (id, p, _) in self.threads_pids() {
            v.push(spec(format!("claude:{id}"), p));
        }
        if let Some(p) = self.web.content_pid() {
            v.push(GroupSpec { key: "web".into(), roots: vec![p], descend: true });
            // Its GPU and networking processes (shared by the app's web
            // views, started for this app alone).
            let helpers = self.web.helper_pids();
            if !helpers.is_empty() {
                v.push(GroupSpec { key: "webkit".into(), roots: helpers, descend: false });
            }
        }
        v
    }

    /// Ask the worker for a sample now (and the extension host for its
    /// per-extension costs, while the meter is visible).
    pub(crate) fn res_sample_now(&mut self) {
        let now = Instant::now();
        let visible = self.res_visible();
        self.res.due = Some(now + if visible { FAST } else { self.res_slow() });
        if self.res.tx.is_none() {
            self.res.tx = start_worker(self.proxy.clone());
        }
        let job = Job { own: procinfo::own_pid(), specs: self.res_specs() };
        if let Some(tx) = &self.res.tx {
            if tx.send(job).is_ok() {
                self.res.pending = true;
            }
        }
        if visible {
            if let Some(b) = self.lsps.get(exthost::KEY) {
                let proxy = self.proxy.clone();
                b.request_raw("ide2/costs", json!({}), move |v| {
                    let _ = proxy.send_event(UserEvent::Resources(ResEvent::Costs(v)));
                });
            }
        }
    }

    pub(crate) fn res_event(&mut self, ev: ResEvent) {
        match ev {
            ResEvent::Sample(h) => {
                let Some(s) = h.take() else { return };
                self.res.pending = false;
                self.res.samples += 1;
                let now = Instant::now();
                for g in &s.groups {
                    let cpu = g.cpu().unwrap_or(0.0);
                    let h = self.res.history.entry(g.key.clone()).or_default();
                    h.push_back(cpu);
                    while h.len() > HISTORY {
                        h.pop_front();
                    }
                    self.res.seen_at.entry(g.key.clone()).or_insert(now);
                    if cpu >= BUSY_PCT {
                        self.res.busy_at.insert(g.key.clone(), now);
                    }
                    for p in g.procs.iter().skip(1) {
                        let key = format!("pid:{}", p.pid);
                        let h = self.res.history.entry(key.clone()).or_default();
                        h.push_back(p.cpu.unwrap_or(0.0));
                        while h.len() > HISTORY {
                            h.pop_front();
                        }
                        self.res.seen_at.entry(key.clone()).or_insert(now);
                        if p.cpu.unwrap_or(0.0) >= BUSY_PCT {
                            self.res.busy_at.insert(key, now);
                        }
                    }
                }
                let live: HashSet<String> = s.groups.iter().flat_map(|g| std::iter::once(g.key.clone()).chain(g.procs.iter().skip(1).map(|p| format!("pid:{}", p.pid)))).collect();
                self.res.history.retain(|k, _| live.contains(k) || k.starts_with("ext:") || k == "runtime");
                self.res.busy_at.retain(|k, _| live.contains(k) || k.starts_with("ext:"));
                self.res.seen_at.retain(|k, _| live.contains(k) || k.starts_with("ext:"));
                let worker_us = s.took.as_micros();
                self.res.pressure = self.res.pressure_forced.or(s.pressure);
                self.res.sample = Some(s);
                self.res_hibernate_check(now);
                self.res_rebuild(false);
                tracing::debug!("resources: sample taken in {worker_us} µs on the worker, handled in {} µs on the UI thread (meter {})", now.elapsed().as_micros(), if self.res_visible() { "open" } else { "closed" });
            }
            ResEvent::Costs(v) => {
                let Some(v) = v else { return };
                let now = Instant::now();
                self.res.prev_costs = self.res.costs.take();
                // Per-extension CPU history from the deltas.
                if let Some((t0, prev)) = &self.res.prev_costs {
                    let wall = now.duration_since(*t0);
                    let ms_of = |v: &Value, id: &str| v["extensions"].as_array().and_then(|a| a.iter().find(|e| e["id"] == id)).and_then(|e| e["cpuMs"].as_f64());
                    let mut attributed = 0.0;
                    let mut attributed_prev = 0.0;
                    for e in v["extensions"].as_array().into_iter().flatten() {
                        let id = e["id"].as_str().unwrap_or("");
                        let now_ms = e["cpuMs"].as_f64().unwrap_or(0.0);
                        let was = ms_of(prev, id).unwrap_or(now_ms);
                        attributed += now_ms;
                        attributed_prev += was;
                        let pct = ((now_ms - was).max(0.0) / wall.as_secs_f64().max(0.001) / 10.0) as f32;
                        let key = format!("ext:{id}");
                        let h = self.res.history.entry(key.clone()).or_default();
                        h.push_back(pct);
                        while h.len() > HISTORY {
                            h.pop_front();
                        }
                        if pct >= BUSY_PCT {
                            self.res.busy_at.insert(key, now);
                        }
                    }
                    let thread = v["threadCpuMs"].as_f64().unwrap_or(0.0) - attributed;
                    let thread_prev = prev["threadCpuMs"].as_f64().unwrap_or(0.0) - attributed_prev;
                    let pct = ((thread - thread_prev).max(0.0) / wall.as_secs_f64().max(0.001) / 10.0) as f32;
                    let h = self.res.history.entry("runtime".into()).or_default();
                    h.push_back(pct);
                    while h.len() > HISTORY {
                        h.pop_front();
                    }
                }
                for e in v["extensions"].as_array().into_iter().flatten() {
                    if let Some(id) = e["id"].as_str() {
                        self.res.seen_at.entry(format!("ext:{id}")).or_insert(now);
                    }
                }
                self.res.costs = Some((now, v));
                self.res_rebuild(false);
            }
        }
    }

    /// Servers listed as asleep that are running (or starting) again are
    /// awake: whatever started them (a file opened, Restart Language
    /// Servers) woke them.
    fn res_reconcile(&mut self) {
        // Held-back servers no open file needs any more are forgotten.
        if !self.res.deferred.is_empty() {
            let needed: HashSet<&'static str> = self.files.iter().filter(|f| !f.untitled && f.is_doc()).flat_map(|f| self.lsp_keys_for(&f.path)).collect();
            self.res.deferred.retain(|k, _| needed.contains(k));
        }
        let lsps = &self.lsps;
        let starting = &self.lsp_starting;
        self.res.deferred.retain(|k, _| !lsps.contains_key(k) && !starting.contains(k));
        self.res.sleeping.retain(|k, _| !lsps.contains_key(k) && !starting.contains(k));
        if self.claude.pid().is_some() {
            self.res.claude_asleep = None;
        }
        self.threads_res_reconcile();
    }

    // ---- sleep / wake

    /// Put language server `key` to sleep. `auto`: by auto-sleep (quietly).
    pub(crate) fn res_sleep_lsp(&mut self, key: &'static str, auto: bool) -> bool {
        if key == exthost::KEY {
            return false;
        }
        let Some(b) = self.lsps.get(key) else { return false };
        let name = Self::server_label(b);
        let freed = b.pid().map(|p| subtree_footprint(p as i32)).unwrap_or(0);
        // Dropping the bridge shuts the server down (`shutdown`, `exit`,
        // then a kill); its exit is not reported, as it is no longer listed.
        self.lsps.remove(key);
        self.lsp_progress.remove(key);
        self.res.sleeping.insert(key, Sleeper { since: Instant::now(), freed, auto, name: name.clone() });
        if self.res.retry.is_some_and(|(k, ..)| k == key) {
            self.res.retry = None;
        }
        self.res_soon();
        tracing::info!("resources: {name} asleep ({}, freed {})", if auto { "auto" } else { "by hand" }, fmt_mem(freed));
        if !auto {
            self.toast(ToastKind::Info, format!("{name} is asleep: {} freed. It wakes by itself when a file needs it.", fmt_mem(freed)));
        }
        self.res_rebuild(true);
        self.request_redraw();
        true
    }

    /// Wake the sleeping servers `path` needs (they start in the
    /// background; `retry` is repeated once the first is up). True when
    /// one was asleep.
    ///
    /// Servers the start policy held back start too: those waiting for one
    /// of their files to be shown always, first-use ones (Markdown, Emmet)
    /// for a code command or completion. True when the request should wait
    /// for them: no server of `path` was running.
    #[track_caller]
    pub(crate) fn res_wake_for(&mut self, path: &Path, retry: Retry) -> bool {
        let use_ = matches!(retry, Retry::Command(_) | Retry::Completion);
        self.res_wake_or_start(path, retry, use_)
    }

    /// `res_wake_for` for an explicit use of `path` that is not on screen
    /// (Code Canvas ⌘-click on a card): its servers may start even if none
    /// of its files is shown.
    #[track_caller]
    pub(crate) fn res_wake_for_use(&mut self, path: &Path) -> bool {
        self.res_wake_or_start(path, Retry::None, true)
    }

    #[track_caller]
    fn res_wake_or_start(&mut self, path: &Path, retry: Retry, use_: bool) -> bool {
        // Each reopened tab passes through the front while the last session
        // is restored: only the ones left on screen count (`res_after_restore`).
        if self.res.restoring {
            return false;
        }
        let command = matches!(retry, Retry::Command(_));
        // (Called on every keystroke through `res_note_edit`: one lookup of
        // the file's servers, and nothing more once they are all released.)
        let keys = self.lsp_keys_for(path);
        if use_ {
            // Used: may start from now on, even before it was ever held.
            for &k in &keys {
                if !(command && k == "emmet") && !self.res.released.contains(k) {
                    self.res.released.insert(k);
                }
            }
        }
        if self.res.sleeping.is_empty() && self.res.deferred.is_empty() {
            return false;
        }
        let woke: Vec<&'static str> = keys.iter().copied().filter(|k| self.res.sleeping.contains_key(k)).collect();
        // (Emmet only completes abbreviations: typing starts it, a code
        // command such as hover or go-to doesn't.)
        let started: Vec<&'static str> = keys.iter().copied().filter(|k| self.res.deferred.get(k).is_some_and(|d| d.why == Held::Hidden || (use_ && !(command && *k == "emmet")))).collect();
        if woke.is_empty() && started.is_empty() {
            return false;
        }
        let base = self.res_hibernate_after();
        for k in &woke {
            if let Some(s) = self.res.sleeping.remove(k) {
                tracing::info!("resources: waking {} (asleep {}, {retry:?}, from {})", s.name, fmt_dur(s.since.elapsed()), std::panic::Location::caller());
                // Needed again soon after auto-sleep: give it longer next
                // time, so a file looked at every few minutes doesn't keep
                // paying for a restart.
                let b = self.res.backoff.get(k).copied().unwrap_or(0);
                if s.auto && b < MAX_BACKOFF && s.since.elapsed() < threshold(base, b) {
                    self.res.backoff.insert(k, b + 1);
                    tracing::info!("resources: {} woken {} after falling asleep: it now sleeps after {} idle", s.name, fmt_dur(s.since.elapsed()), fmt_dur(threshold(base, b + 1)));
                }
            }
        }
        for k in &started {
            if let Some(d) = self.res.deferred.remove(k) {
                tracing::info!("resources: starting {k} (held {:?} for {}, {retry:?}, from {})", d.why, fmt_dur(d.since.elapsed()), std::panic::Location::caller());
            }
            self.res.released.insert(k);
        }
        // A server of the file still running answers now; the others join.
        let wait = !keys.iter().any(|k| *k != exthost::KEY && self.lsps.contains_key(k));
        self.ensure_lsp_for(path);
        if retry != Retry::None && wait {
            self.res.retry = Some((woke.first().or(started.first()).copied().unwrap_or(""), retry, Instant::now() + RETRY_FOR));
        }
        self.res_rebuild(true);
        self.request_redraw();
        wait
    }

    /// `res_wake_for` the active file.
    #[track_caller]
    pub(crate) fn res_wake_for_active(&mut self, retry: Retry) -> bool {
        if self.res.sleeping.is_empty() && self.res.deferred.is_empty() {
            return false;
        }
        let f = self.active_file();
        if f.untitled || !f.is_doc() {
            return false;
        }
        let path = f.path.clone();
        self.res_wake_for(&path, retry)
    }

    /// A code command (go to definition, rename, format…) for a file whose
    /// server is asleep: wake it and run the command once it is up.
    pub(crate) fn res_wake_for_command(&mut self, cmd: crate::commands::Command) -> bool {
        use crate::commands::Command as C;
        let needs_server = matches!(
            cmd,
            C::FormatDocument | C::RenameSymbol | C::CodeActions | C::GoToDefinition | C::FindReferences | C::ShowHover | C::TriggerCompletion | C::GoToSymbol | C::OrganizeImports | C::FixAll
        );
        if !needs_server {
            return false;
        }
        if (!self.res.sleeping.is_empty() || !self.res.deferred.is_empty()) && self.res_wake_for_active(Retry::Command(cmd)) {
            return true;
        }
        // Still starting (woken a moment ago by the pointer's hover, or by
        // the edit): run it once it is up rather than finding no server.
        let f = self.active_file();
        if f.untitled || !f.is_doc() {
            return false;
        }
        let path = f.path.clone();
        let keys: Vec<&'static str> = self.lsp_keys_for(&path).into_iter().filter(|k| *k != exthost::KEY).collect();
        if keys.iter().any(|k| self.lsps.contains_key(k)) {
            return false;
        }
        self.res_retry_when_up(cmd)
    }

    /// The active file has a language server asleep (its context menu
    /// still offers the code actions; choosing one wakes it).
    pub(crate) fn res_active_asleep(&self) -> bool {
        if self.res.sleeping.is_empty() && self.res.deferred.is_empty() {
            return false;
        }
        let f = self.active_file();
        !f.untitled && f.is_doc() && self.lsp_keys_for(&f.path).iter().any(|k| self.res.sleeping.contains_key(k) || self.res.deferred.contains_key(k))
    }

    /// Server `key` came up less than `FRESH_FOR` ago (or this very moment:
    /// a lookup waiting for it goes out before its start is noted).
    pub(crate) fn res_server_fresh(&self, key: &str) -> bool {
        let Some(b) = self.lsps.get(key) else { return false };
        match self.res.ready_at.get(key) {
            Some((pid, at)) if Some(*pid) == b.pid() => at.elapsed() < FRESH_FOR,
            _ => true,
        }
    }

    /// A definition lookup was just sent to `key`. When that server has
    /// only just come up, remember how to ask again: until its project is
    /// loaded it answers from the file alone (the import line, or nothing).
    pub(crate) fn res_lookup_sent(&mut self, key: &'static str, still_wanted: impl Fn(&App) -> bool + 'static, again: impl Fn(&mut App) + 'static) {
        if self.res.lookup_resend {
            return;
        }
        self.res.lookup = if self.res_server_fresh(key) {
            Some(Lookup { key, tries: 0, due: None, still_wanted: Box::new(still_wanted), again: Box::new(again) })
        } else {
            None
        };
    }

    /// The answer to that lookup. `weak`: nothing, or the asking file's own
    /// import line. True when it will be asked again (don't act on it yet);
    /// after the last try, whatever came is acted on.
    pub(crate) fn res_lookup_answer(&mut self, weak: bool) -> bool {
        let Some(l) = self.res.lookup.as_mut().filter(|l| l.due.is_none()) else { return false };
        if !weak || l.tries >= LOOKUP_RETRY_MS.len() {
            tracing::info!("resources: definition lookup answered ({} after {} retries)", if weak { "still weak" } else { "found" }, l.tries);
            self.res.lookup = None;
            return false;
        }
        l.due = Some(Instant::now() + Duration::from_millis(LOOKUP_RETRY_MS[l.tries]));
        l.tries += 1;
        let (tries, key) = (l.tries, l.key);
        tracing::info!("resources: definition lookup answered weakly, asking again ({tries})");
        if tries == 1 {
            let name = self.lsps.get(key).map(Self::server_label).unwrap_or_else(|| language_name(key));
            self.toast(ToastKind::Info, format!("{name} is still loading the project… looking up the definition again"));
        }
        self.request_redraw();
        true
    }

    /// Ask a pending lookup again, unless the user has moved on.
    fn res_lookup_again(&mut self) {
        let Some(l) = self.res.lookup.take() else { return };
        if !self.lsps.contains_key(l.key) || !(l.still_wanted)(self) {
            tracing::info!("resources: definition lookup dropped (moved on)");
            return;
        }
        self.res.lookup_resend = true;
        (l.again)(self);
        self.res.lookup_resend = false;
        self.res.lookup = Some(Lookup { due: None, ..l });
    }

    /// Line `line` of `path`: the open buffer's, else the file's on disk.
    pub(crate) fn res_line_of(&self, path: &Path, line: usize) -> Option<String> {
        if let Some(f) = self.files.iter().find(|f| f.is_doc() && f.path == path) {
            return f.editor.buffer.line(line);
        }
        std::fs::read_to_string(path).ok()?.lines().nth(line).map(str::to_string)
    }

    /// A file was edited: remember when, per server that serves it, and
    /// wake its servers if they sleep.
    #[track_caller]
    pub(crate) fn res_note_edit(&mut self) {
        let f = self.active_file();
        if f.untitled || !f.is_doc() {
            return;
        }
        let path = f.path.clone();
        let now = Instant::now();
        for k in self.lsp_keys_for(&path) {
            self.res.edited.insert(k, now);
        }
        // An edit is a use: first-use servers start too.
        self.res_wake_or_start(&path, Retry::None, true);
    }

    /// A code command found no running server for the active file while one
    /// is starting (woken a moment ago, e.g. by the hover of the pointer
    /// that then ⌘-clicked): run it once that server is up.
    pub(crate) fn res_retry_when_up(&mut self, cmd: crate::commands::Command) -> bool {
        let f = self.active_file();
        if f.untitled || !f.is_doc() {
            return false;
        }
        let path = f.path.clone();
        match self.lsp_keys_for(&path).into_iter().find(|k| *k != exthost::KEY && self.lsp_starting.contains(k)) {
            Some(k) => {
                self.res.retry = Some((k, Retry::Command(cmd), Instant::now() + RETRY_FOR));
                true
            }
            None => false,
        }
    }

    /// A character that asks for completion was typed while a server of the
    /// active file is starting (woken by that edit): ask again once it is
    /// up, instead of leaving the user with no list until the next key.
    pub(crate) fn res_retry_completion(&mut self, ch: char) {
        if !(ch.is_alphanumeric() || ch == '_' || ch == '$' || ch == '.') || self.res.retry.is_some() {
            return;
        }
        let f = self.active_file();
        if f.untitled || !f.is_doc() {
            return;
        }
        let path = f.path.clone();
        if let Some(k) = self.lsp_keys_for(&path).into_iter().find(|k| *k != exthost::KEY && self.lsp_starting.contains(k)) {
            self.res.retry = Some((k, Retry::Completion, Instant::now() + RETRY_FOR));
        }
    }

    /// Wake server `key` from the meter: for the open files it serves (with
    /// none open, it just stops being listed; the next such file starts it).
    fn res_wake_key(&mut self, key: &'static str) {
        let path = self.files.iter().find(|f| !f.untitled && f.is_doc() && self.lsp_keys_for(&f.path).contains(&key)).map(|f| f.path.clone());
        match path {
            Some(p) => {
                self.res_wake_for(&p, Retry::None);
            }
            None => {
                self.res.sleeping.remove(key);
                self.res_rebuild(true);
                self.request_redraw();
            }
        }
    }

    // ---- start policy

    /// `path` is on screen: the active tab of an editor group (nothing is
    /// while the last session's tabs are being reopened).
    pub(crate) fn res_path_shown(&self, path: &Path) -> bool {
        if self.res.restoring {
            return false;
        }
        if self.active_file().path == path {
            return true;
        }
        (0..self.group_count.max(1)).any(|g| self.group_active_idx(g).and_then(|i| self.files.get(i)).is_some_and(|f| f.path == path))
    }

    /// Asked by `ensure_lsp_for` before it starts `key` for `path`: true
    /// when the start policy (setting `lsp_start`) holds it back; it is
    /// then listed as not started, and `res_wake_for` starts it.
    pub(crate) fn res_hold_start(&mut self, key: &'static str, path: &Path) -> bool {
        let shown = self.res_path_shown(path);
        match hold_reason(&self.user_settings.lsp_start, key, shown, self.res.released.contains(key)) {
            Some(why) => {
                let d = self.res.deferred.entry(key).or_insert_with(|| Deferred {
                    why,
                    since: Instant::now(),
                    name: ide_lsp_client::LspRegistry::new().get(key).map(|c| c.server_name.clone()).unwrap_or_else(|| language_name(key)),
                });
                d.why = why;
                true
            }
            None => {
                self.res.released.insert(key);
                self.res.deferred.remove(key);
                false
            }
        }
    }

    /// The last session's tabs are open: start what the files on screen
    /// need (the others wait until they are shown).
    pub(crate) fn res_after_restore(&mut self) {
        self.res.restoring = false;
        let mut shown: Vec<PathBuf> = Vec::new();
        for g in 0..self.group_count.max(1) {
            let idx = self.group_active_idx(g).or(if g == 0 { Some(self.active_idx) } else { None });
            if let Some(f) = idx.and_then(|i| self.files.get(i)).filter(|f| !f.untitled && f.is_doc()) {
                shown.push(f.path.clone());
            }
        }
        if let Some(f) = self.files.get(self.active_idx).filter(|f| !f.untitled && f.is_doc()) {
            shown.push(f.path.clone());
        }
        shown.dedup();
        for p in shown {
            self.res_wake_or_start(&p, Retry::None, false);
            self.ensure_lsp_for(&p);
        }
        if !self.res.deferred.is_empty() {
            tracing::info!("resources: held until shown or used: {:?}", self.res.deferred.iter().map(|(k, d)| format!("{k}:{:?}", d.why)).collect::<Vec<_>>());
        }
        self.res_rebuild(true);
    }

    /// Another folder: nothing held, nothing released.
    pub(crate) fn res_forget_starts(&mut self) {
        self.res.deferred.clear();
        self.res.released.clear();
        self.res.backoff.clear();
    }

    /// The status bar's language server item was clicked: wake or start
    /// what the active file needs (true), else the caller restarts.
    pub(crate) fn res_start_active_now(&mut self) -> bool {
        let f = self.active_file();
        if f.untitled || !f.is_doc() {
            return false;
        }
        let path = f.path.clone();
        let keys = self.lsp_keys_for(&path);
        if !keys.iter().any(|k| self.res.sleeping.contains_key(k) || self.res.deferred.contains_key(k)) {
            return false;
        }
        self.res_wake_or_start(&path, Retry::None, true);
        true
    }

    /// Status bar text for a held-back main server of the active file.
    pub(crate) fn res_held_status(&self, key: &str) -> Option<String> {
        let d = self.res.deferred.get(key)?;
        Some(match d.why {
            Held::FirstUse => format!("{} · starts on first use", d.name),
            Held::Hidden => format!("{} · not started", d.name),
        })
    }

    /// Start held-back server `key` from the meter, for the open files it
    /// serves.
    fn res_start_key(&mut self, key: &'static str) {
        let path = self.files.iter().find(|f| !f.untitled && f.is_doc() && self.lsp_keys_for(&f.path).contains(&key)).map(|f| f.path.clone());
        self.res.deferred.remove(key);
        self.res.released.insert(key);
        if let Some(p) = path {
            tracing::info!("resources: starting {key} (from the meter)");
            self.ensure_lsp_for(&p);
        }
        self.res_soon();
        self.res_rebuild(true);
        self.request_redraw();
    }

    /// A server finished starting (`UserEvent::LspStarted`): repeat the
    /// request that woke it.
    pub(crate) fn res_after_lsp_started(&mut self) {
        self.res_reconcile();
        // When each server came up (for `res_server_fresh`).
        let now = Instant::now();
        for (k, b) in self.lsps.iter() {
            if let Some(pid) = b.pid() {
                if self.res.ready_at.get(k).map(|r| r.0) != Some(pid) {
                    self.res.ready_at.insert(k, (pid, now));
                }
            }
        }
        let lsps = &self.lsps;
        self.res.ready_at.retain(|k, _| lsps.contains_key(k));
        if let Some((key, retry, deadline)) = self.res.retry {
            if self.lsps.contains_key(key) {
                self.res.retry = None;
                match retry {
                    Retry::Hover => self.hover_due = Some(Instant::now()),
                    Retry::Command(c) => self.run_command(c),
                    Retry::Completion => {
                        let f = self.active_file();
                        let buf = &f.editor.buffer;
                        let (line, col) = buf.offset_to_line_col(buf.selections.primary().head);
                        let before = buf.line(line).unwrap_or_default().chars().take(col).last();
                        let serves = !f.untitled && f.is_doc() && self.lsp_keys_for(&f.path).contains(&key);
                        // (A popup of words only — word completions while the
                        // server slept — is what the server's answer replaces.)
                        let words_only = self.completion.as_ref().is_none_or(|c| c.all.iter().all(|i| i.server == crate::word_complete::WORDS));
                        if serves && words_only && before.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '$' || c == '.') {
                            self.run_command(crate::commands::Command::TriggerCompletion);
                        }
                    }
                    Retry::None => {}
                }
            } else if Instant::now() >= deadline || (!self.lsp_starting.contains(key) && !self.res.sleeping.contains_key(key)) {
                // It could not start: nothing to repeat.
                self.res.retry = None;
            }
        }
        self.res_rebuild(false);
    }

    /// Restart one language server (the meter's Restart).
    fn res_restart_lsp(&mut self, key: &'static str) {
        self.res.sleeping.remove(key);
        if key == exthost::KEY {
            self.run_command(crate::commands::Command::RestartExtensionHost);
            return;
        }
        self.lsps.remove(key);
        self.lsp_progress.remove(key);
        self.lsp_unavailable.remove(key);
        for f in self.files.iter_mut() {
            f.diagnostics.retain(|d| d.server != key);
        }
        let paths: Vec<PathBuf> = self.files.iter().filter(|f| !f.untitled && f.is_doc()).map(|f| f.path.clone()).filter(|p| self.lsp_keys_for(p).contains(&key)).collect();
        if let Some(p) = paths.first() {
            self.ensure_lsp_for(p);
        }
        self.toast(ToastKind::Info, format!("Restarting {}…", language_name(key)));
        self.res_soon();
        self.res_rebuild(true);
    }

    /// Auto-sleep: put every language server to sleep that has been idle
    /// for the configured time (see `should_hibernate`).
    pub(crate) fn res_hibernate_check(&mut self, now: Instant) {
        let after = self.res_hibernate_after();
        if after.is_zero() {
            return;
        }
        let picked = self.res_idle_servers(now, after);
        for k in picked {
            self.res_sleep_lsp(k, true);
        }
        // Idle Claude conversations too (`threads.rs`).
        self.threads_auto_sleep(after);
        // Short of memory: the largest idle hidden server goes now (one per
        // sample, so the next sample sees whether that was enough).
        if self.user_settings.lsp_sleep_on_pressure && under_pressure(self.res.pressure) {
            if let Some(k) = self.res_pressure_pick(now) {
                tracing::info!("resources: memory is short ({:?}): putting {k} to sleep", self.res.pressure);
                self.res_sleep_lsp(k, true);
            }
        }
    }

    /// The inputs `should_hibernate` judges server `key` by.
    fn res_idle_inputs(&self, key: &'static str, b: &crate::lsp::LspBridge, visible: &HashSet<&'static str>, now: Instant) -> IdleInputs {
        IdleInputs {
            in_flight: b.in_flight(),
            quiet_for: b.idle_for(),
            visible: visible.contains(key),
            busy: self.lsp_starting.contains(key),
            since_edit: self.res.edited.get(key).map(|t| now.saturating_duration_since(*t)),
        }
    }

    /// Servers with a file on screen.
    fn res_visible_servers(&self) -> HashSet<&'static str> {
        let mut visible: HashSet<&'static str> = HashSet::new();
        for g in 0..self.group_count.max(1) {
            let idx = self.group_active_idx(g).or(if g == 0 { Some(self.active_idx) } else { None });
            if let Some(f) = idx.and_then(|i| self.files.get(i)) {
                if !f.untitled && f.is_doc() {
                    visible.extend(self.lsp_keys_for(&f.path));
                }
            }
        }
        visible
    }

    /// Under memory pressure: the server to put to sleep first.
    fn res_pressure_pick(&self, now: Instant) -> Option<&'static str> {
        let visible = self.res_visible_servers();
        let cands: Vec<(&'static str, IdleInputs, Duration, u64)> = self
            .lsps
            .iter()
            .filter(|(k, _)| **k != exthost::KEY)
            .map(|(k, b)| {
                let up = self.res.ready_at.get(k).filter(|(pid, _)| Some(*pid) == b.pid()).map(|(_, at)| now.saturating_duration_since(*at)).unwrap_or(Duration::ZERO);
                let mem = self.res.sample.as_ref().and_then(|s| s.group(&format!("lsp:{k}"))).map(|g| g.footprint()).unwrap_or(0);
                (*k, self.res_idle_inputs(k, b, &visible, now), up, mem)
            })
            .collect();
        // `IDE2_PRESSURE_SECS=IDLE,COOLDOWN` shortens both, for tests.
        let (idle, cooldown) = std::env::var("IDE2_PRESSURE_SECS")
            .ok()
            .and_then(|v| v.split_once(',').and_then(|(a, b)| Some((Duration::from_secs(a.parse().ok()?), Duration::from_secs(b.parse().ok()?)))))
            .unwrap_or((PRESSURE_IDLE, WAKE_COOLDOWN));
        pressure_pick(&cands, idle, cooldown)
    }

    /// Running servers idle for `after` by every measure.
    fn res_idle_servers(&self, now: Instant, after: Duration) -> Vec<&'static str> {
        let visible = self.res_visible_servers();
        let mut out: Vec<&'static str> = self
            .lsps
            .iter()
            .filter(|(k, _)| **k != exthost::KEY)
            .filter(|(k, b)| {
                let i = self.res_idle_inputs(k, b, &visible, now);
                // A server woken soon after sleeping waits longer.
                should_hibernate(&i, threshold(after, self.res.backoff.get(*k).copied().unwrap_or(0)))
            })
            .map(|(k, _)| *k)
            .collect();
        out.sort();
        out
    }

    /// "Sleep idle servers": every server not needed on screen right now,
    /// however briefly it has been idle (nothing in flight, not busy).
    fn res_sleep_idle_now(&mut self) {
        let picked = self.res_idle_servers(Instant::now(), Duration::from_millis(1));
        if picked.is_empty() {
            self.toast(ToastKind::Info, "No idle language servers: the ones running serve the files on screen.");
            return;
        }
        let mut freed = 0;
        let n = picked.len();
        for k in picked {
            let before = self.res.sleeping.len();
            if self.res_sleep_lsp(k, true) && self.res.sleeping.len() > before {
                freed += self.res.sleeping.get(k).map(|s| s.freed).unwrap_or(0);
            }
        }
        self.toast(ToastKind::Info, format!("{n} idle language server{} asleep: {} freed.", if n == 1 { "" } else { "s" }, fmt_mem(freed)));
    }

    /// Status bar text for a sleeping main server of the active file.
    pub(crate) fn res_sleep_status(&self, key: &str) -> Option<String> {
        self.res.sleeping.get(key).map(|s| format!("{} · asleep", s.name))
    }

    // ---- other actions

    fn res_confirm(&self, title: &str, text: &str, ok: &str) -> bool {
        if !crate::dialogs_enabled() {
            return true;
        }
        match rfd::MessageDialog::new()
            .set_title(title)
            .set_description(text)
            .set_level(rfd::MessageLevel::Warning)
            .set_buttons(rfd::MessageButtons::OkCancelCustom(ok.into(), "Cancel".into()))
            .show()
        {
            rfd::MessageDialogResult::Ok => true,
            rfd::MessageDialogResult::Custom(label) => label == ok,
            _ => false,
        }
    }

    /// Measure again shortly (after an action changed what runs).
    fn res_soon(&mut self) {
        let soon = Instant::now() + Duration::from_millis(400);
        if self.res.due.is_none_or(|d| d > soon) {
            self.res.due = Some(soon);
        }
    }

    /// Stop process `pid` (a program running in a terminal, or something
    /// else the editor started), after asking.
    fn res_stop_pid(&mut self, pid: i32) {
        let Some(s) = self.res.sample.as_ref() else { return };
        let Some((group, p)) = s.groups.iter().find_map(|g| g.procs.iter().find(|p| p.pid == pid).map(|p| (g.key.clone(), p.clone()))) else { return };
        let place = match group.strip_prefix("term:").and_then(|id| id.parse::<u32>().ok()) {
            Some(id) => self.terminals.iter().find(|t| t.session.id == id).map(|t| format!(" It runs in the terminal “{}”.", t.label())).unwrap_or_default(),
            None => String::new(),
        };
        if !self.res_confirm("Stop process", &format!("Stop “{}” (pid {pid})?{place} Anything it has not saved is lost.", p.cmd), "Stop") {
            return;
        }
        if !still_ours(pid) || !procinfo::terminate(pid) {
            self.toast(ToastKind::Info, format!("“{}” had already ended.", p.cmd));
        } else {
            self.toast(ToastKind::Info, format!("Stopped “{}”.", p.cmd));
        }
        self.res_soon();
    }

    /// Close terminal `id`, asking first when a program runs in it.
    fn res_close_terminal(&mut self, id: u32) {
        let Some(idx) = self.terminals.iter().position(|t| t.session.id == id) else { return };
        let running: Vec<String> = self.res.sample.as_ref().and_then(|s| s.group(&format!("term:{id}"))).map(|g| g.procs.iter().skip(1).filter(|p| p.depth == 1).map(|p| p.cmd.clone()).collect()).unwrap_or_default();
        if !running.is_empty() {
            let label = self.terminals[idx].label();
            if !self.res_confirm("Close terminal", &format!("“{}” is still running in the terminal “{label}”. Closing the terminal stops it.", running.join("”, “")), "Close") {
                return;
            }
        }
        // Closing the last terminal hides the panel; the meter it was
        // closed from stays.
        let meter = self.res_visible();
        self.kill_terminal(idx);
        if meter {
            self.terminal_visible = true;
            self.bottom_tab = BottomTab::Resources;
        }
        self.res_soon();
    }

    fn res_sleep_claude(&mut self) {
        if self.chat.streaming {
            self.toast(ToastKind::Info, "Claude is answering; it can sleep once the reply is done.");
            return;
        }
        let freed = self.claude.pid().map(|p| subtree_footprint(p as i32)).unwrap_or(0);
        if self.claude.sleep() {
            self.res.claude_asleep = Some(Sleeper { since: Instant::now(), freed, auto: false, name: "Claude Code CLI".into() });
            self.res_soon();
            self.toast(ToastKind::Info, format!("Claude Code CLI is asleep: {} freed. Your next message wakes it, in the same conversation.", fmt_mem(freed)));
            self.res_rebuild(true);
        }
    }

    /// The registry id of extension `id` (as the host reports it).
    fn res_ext_id(&self, id: &str) -> Option<String> {
        self.ext_registry.installed.iter().find(|e| e.manifest.id.eq_ignore_ascii_case(id)).map(|e| e.manifest.id.clone())
    }

    /// A row's button.
    pub(crate) fn res_act(&mut self, key: &str, act: Act) {
        tracing::info!("resources: {act:?} {key}");
        let lsp_key = |s: &App, name: &str| -> Option<&'static str> {
            s.lsps.keys().copied().find(|k| *k == name).or_else(|| s.res.sleeping.keys().copied().find(|k| *k == name)).or_else(|| s.res.deferred.keys().copied().find(|k| *k == name))
        };
        match (act, key) {
            (Act::Sleep, "claude") => self.res_sleep_claude(),
            (Act::Sleep, k) if k.starts_with("claude:") => {
                let id = k[7..].parse::<u64>().unwrap_or(0);
                if self.threads_sleep(id, false) {
                    self.res_soon();
                    self.res_rebuild(true);
                } else {
                    self.toast(ToastKind::Info, "That conversation is working or waiting for you; it can sleep once it is idle.");
                }
            }
            (Act::Restart, "exthost") => self.run_command(crate::commands::Command::RestartExtensionHost),
            (Act::Stop, "debug") => self.run_command(crate::commands::Command::DebugStop),
            (_, k) if k.starts_with("lsp:") => {
                let Some(name) = lsp_key(self, &k[4..]) else { return };
                match act {
                    Act::Sleep => {
                        self.res_sleep_lsp(name, false);
                    }
                    Act::Wake => self.res_wake_key(name),
                    Act::Start => self.res_start_key(name),
                    Act::Restart => self.res_restart_lsp(name),
                    _ => {}
                }
            }
            (Act::Close, k) if k.starts_with("term:") => {
                if let Ok(id) = k[5..].parse() {
                    self.res_close_terminal(id);
                }
            }
            (Act::Stop, k) if k.starts_with("pid:") || k.starts_with("other:") => {
                if let Ok(pid) = k.split(':').nth(1).unwrap_or("").parse() {
                    self.res_stop_pid(pid);
                }
            }
            (Act::Disable | Act::Enable, k) if k.starts_with("ext:") => {
                let Some(id) = self.res_ext_id(&k[4..]) else { return };
                let name = self.ext_registry.get(&id).map(|e| e.manifest.display_name.clone()).unwrap_or_else(|| id.clone());
                self.ext_act(&id, if act == Act::Enable { crate::ext_ui::ExtAct::Enable } else { crate::ext_ui::ExtAct::Disable });
                self.toast(ToastKind::Info, format!("{name} {}", if act == Act::Enable { "enabled" } else { "disabled" }));
                self.res_soon();
            }
            _ => {}
        }
        self.res_rebuild(true);
        self.request_redraw();
    }

    /// A click in the meter.
    pub(crate) fn res_click(&mut self, hit: ResHit) {
        let resolve = |s: &App, r: &RowRef| -> Option<String> {
            let is = |row: &Row| r.matches(&row.key);
            match s.res.rows.get(r.idx as usize) {
                Some(row) if is(row) => Some(row.key.clone()),
                _ => s.res.rows.iter().find(|row| is(row)).map(|row| row.key.clone()),
            }
        };
        match hit {
            ResHit::Toggle(r) => {
                if let Some(k) = resolve(self, &r) {
                    if !self.res.toggled.remove(&k) {
                        self.res.toggled.insert(k);
                    }
                    self.res_rebuild(true);
                }
            }
            ResHit::Act(r, act) => {
                if let Some(k) = resolve(self, &r) {
                    self.res_act(&k, act);
                }
            }
            ResHit::SleepIdle => self.res_sleep_idle_now(),
            ResHit::DismissIntro => {
                self.res.intro_seen = Some(true);
                let _ = std::fs::create_dir_all(crate::settings::config_dir());
                let _ = std::fs::write(meter_state_file(), json!({ "introSeen": true }).to_string());
                self.res_rebuild(true);
            }
            ResHit::AutoSleep => {
                const STEPS: [u32; 7] = [0, 1, 5, 10, 15, 30, 60];
                let cur = self.user_settings.lsp_sleep_minutes;
                let i = STEPS.iter().position(|&s| s == cur).map(|i| (i + 1) % STEPS.len()).unwrap_or(3);
                self.user_settings.lsp_sleep_minutes = STEPS[i];
                self.persist_settings();
                self.res_rebuild(true);
            }
        }
        self.request_redraw();
    }

    /// Scroll the meter's list by `rows`.
    pub(crate) fn res_scroll(&mut self, rows: i32) {
        let max = self.res.rows.len().saturating_sub(1) as i64;
        self.res.scroll = (self.res.scroll as i64 + rows as i64).clamp(0, max) as usize;
        self.request_redraw();
    }

    // ---- rows

    /// Whether a sampled group still exists as sampled (a server put to
    /// sleep or a terminal closed since is not shown with stale numbers).
    fn res_group_current(&self, g: &GroupSample) -> bool {
        let root = g.procs.first().map(|p| p.pid).unwrap_or(0);
        let pid_is = |p: Option<u32>| p.is_some_and(|p| p as i32 == root);
        if let Some(k) = g.key.strip_prefix("lsp:") {
            return self.lsps.iter().any(|(kk, b)| *kk == k && pid_is(b.pid()));
        }
        match g.key.as_str() {
            "exthost" => self.lsps.get(exthost::KEY).is_some_and(|b| pid_is(b.pid())),
            "claude" => pid_is(self.claude.pid()),
            k if k.starts_with("claude:") => self.threads_pids().iter().any(|(id, p, _)| k[7..] == id.to_string() && *p as i32 == root),
            "debug" => self.dap.is_some(),
            k => match k.strip_prefix("term:").and_then(|i| i.parse::<u32>().ok()) {
                Some(id) => self.terminals.iter().any(|t| t.session.id == id),
                None => true,
            },
        }
    }

    fn res_default_expanded(key: &str) -> bool {
        key.starts_with("term:") || key == "exthost"
    }

    /// Rebuild rows, header and chip from the latest numbers. Redraws only
    /// when something shown changed (`force`: a user action).
    pub(crate) fn res_rebuild(&mut self, force: bool) {
        self.res_reconcile();
        let now = Instant::now();
        let mut groups: Vec<Row> = Vec::new();
        let mut children: HashMap<String, Vec<Row>> = HashMap::new();
        let hist = |m: &ResourceMeter, key: &str| -> Vec<f32> { m.history.get(key).map(|h| h.iter().copied().collect()).unwrap_or_default() };
        let idle_of = |m: &ResourceMeter, key: &str| -> Option<Duration> {
            let since = m.busy_at.get(key).or(m.seen_at.get(key))?;
            Some(now.saturating_duration_since(*since))
        };
        let mut processes = 0usize;
        let visible_servers = self.res_visible_servers();
        if let Some(s) = self.res.sample.as_ref() {
            for g in s.groups.iter().filter(|g| self.res_group_current(g)) {
                processes += g.procs.len();
                let root = &g.procs[0];
                let mut row = Row::new(g.key.clone(), Kind::Other, root.cmd.clone());
                row.mem = Some(g.footprint());
                row.cpu = g.cpu();
                row.pid = Some(root.pid);
                row.history = hist(&self.res, &g.key);
                row.idle = idle_of(&self.res, &g.key);
                let n_children = g.procs.len().saturating_sub(1);
                if g.key == "editor" {
                    row.kind = Kind::Editor;
                    row.title = "ide_2".into();
                    let docs = self.files.iter().filter(|f| f.is_doc()).count();
                    row.detail = format!("the editor itself: window, {docs} open file{}, syntax, git", if docs == 1 { "" } else { "s" });
                    // The live preview server runs inside the editor.
                    if let Some(p) = &self.preview {
                        row.detail.push_str(&format!(", live preview server on :{}", p.port));
                    }
                } else if let Some(k) = g.key.strip_prefix("lsp:") {
                    row.kind = Kind::Lsp;
                    row.title = format!("{} language server", language_name(k));
                    let files: Vec<String> = self.files.iter().filter(|f| !f.untitled && f.is_doc() && self.lsp_keys_for(&f.path).iter().any(|x| *x == k)).filter_map(|f| f.path.file_name().map(|n| n.to_string_lossy().into_owned())).collect();
                    let server = self.lsps.iter().find(|(kk, _)| **kk == k).map(|(_, b)| b.server_name().to_string()).unwrap_or_default();
                    let mut langs: Vec<String> = self.files.iter().filter(|f| !f.untitled && f.is_doc() && self.lsp_keys_for(&f.path).iter().any(|x| *x == k)).map(|f| language_name(ide_lsp_client::registry::document_language_id_for_path(&f.path))).collect();
                    langs.sort();
                    langs.dedup();
                    row.detail = match files.len() {
                        0 => format!("{server} · no open files"),
                        1..=3 => format!("{server} · {} · {}", langs.join(", "), files.join(", ")),
                        n => format!("{server} · {} · {n} open files", langs.join(", ")),
                    };
                    if let Some(b) = self.lsps.iter().find(|(kk, _)| **kk == k).map(|(_, b)| b) {
                        row.idle = Some(b.idle_for());
                    }
                    // What it last said it was doing (indexing…); its idle
                    // clock is its traffic, which such reports reset.
                    if let Some(p) = self.lsp_progress.iter().find(|(kk, _)| **kk == k).map(|(_, p)| p.clone()) {
                        row.detail = format!("{p} · {}", row.detail);
                    }
                    // When it sleeps by itself (none of its files on screen).
                    let after = self.res_hibernate_after();
                    if !after.is_zero() && !visible_servers.contains(k) {
                        let b = self.res.backoff.get(k).copied().unwrap_or(0);
                        let when = if self.user_settings.lsp_sleep_on_pressure && under_pressure(self.res.pressure) { PRESSURE_IDLE } else { threshold(after, b) };
                        row.detail.push_str(&format!(" · not on screen: sleeps after {} idle", fmt_dur(when)));
                    }
                    row.actions = vec![Act::Sleep, Act::Restart];
                } else if g.key == "exthost" {
                    row.kind = Kind::Host;
                    row.title = "Extension host".into();
                    let active = self.host.statuses.values().filter(|s| s.state == "active").count();
                    let with_code = self.ext_registry.installed.iter().filter(|e| e.enabled && e.manifest.main.is_some()).count();
                    row.detail = format!("QuickJS · {active} of {with_code} extension{} running", if with_code == 1 { "" } else { "s" });
                    if let Some(b) = self.lsps.get(exthost::KEY) {
                        row.idle = Some(b.idle_for());
                    }
                    row.actions = vec![Act::Restart];
                    row.expandable = true;
                } else if let Some(id) = g.key.strip_prefix("term:").and_then(|i| i.parse::<u32>().ok()) {
                    row.kind = Kind::Terminal;
                    let label = self.terminals.iter().find(|t| t.session.id == id).map(|t| t.label()).unwrap_or_else(|| "terminal".into());
                    row.title = format!("Terminal · {label}");
                    let running: Vec<&str> = g.procs.iter().filter(|p| p.depth == 1).map(|p| p.cmd.as_str()).collect();
                    row.detail = if running.is_empty() { format!("{} · idle shell", root.cmd) } else { format!("running {}", running.join(", ")) };
                    row.actions = vec![Act::Close];
                } else if g.key == "debug" {
                    row.kind = Kind::Debug;
                    row.title = format!("Debugger · {}", self.dap.as_ref().map(|d| d.adapter_name().to_string()).unwrap_or_default());
                    row.detail = format!("{}{}", root.cmd, if n_children > 0 { " · and the program being debugged" } else { "" });
                    row.actions = vec![Act::Stop];
                } else if g.key == "claude" {
                    row.kind = Kind::Claude;
                    row.title = "Claude Code CLI".into();
                    row.detail = if self.chat.streaming { "answering".into() } else { "the Claude panel's agent · sleeps without losing the conversation".into() };
                    row.actions = vec![Act::Sleep];
                    self.res_thread_row(&mut row, None);
                } else if let Some(id) = g.key.strip_prefix("claude:").and_then(|i| i.parse::<u64>().ok()) {
                    row.kind = Kind::Claude;
                    row.actions = vec![Act::Sleep];
                    self.res_thread_row(&mut row, Some(id));
                } else if g.key == "web" || g.key == "webkit" {
                    row.kind = Kind::Web;
                    if g.key == "web" {
                        row.title = "Browser panel page".into();
                        row.detail = format!("WebKit content process · {}", self.browser.url_input);
                    } else {
                        row.title = "WebKit helpers".into();
                        row.detail = g.procs.iter().map(|p| p.name.trim_start_matches("com.apple.WebKit.").to_string()).collect::<Vec<_>>().join(", ") + " · shared by the app's web views";
                    }
                } else if g.key.starts_with("other:") {
                    row.kind = Kind::Other;
                    row.title = root.cmd.clone();
                    row.detail = format!("started by the editor · pid {}", root.pid);
                    row.actions = vec![Act::Stop];
                }
                if row.kind == Kind::Terminal || row.kind == Kind::Lsp || row.kind == Kind::Claude || row.kind == Kind::Other || row.kind == Kind::Debug || row.kind == Kind::Host {
                    row.expandable |= n_children > 0;
                }
                // Processes under the group's root.
                let mut kids = Vec::new();
                for p in g.procs.iter().skip(1) {
                    let pkey = format!("pid:{}", p.pid);
                    let mut c = Row::new(pkey.clone(), Kind::Process, p.cmd.clone());
                    c.depth = p.depth.min(4);
                    c.mem = Some(p.usage.footprint);
                    c.cpu = p.cpu;
                    c.pid = Some(p.pid);
                    c.history = hist(&self.res, &pkey);
                    c.idle = idle_of(&self.res, &pkey);
                    c.detail = format!("pid {}", p.pid);
                    if row.kind == Kind::Terminal || row.kind == Kind::Other {
                        c.actions = vec![Act::Stop];
                    }
                    kids.push(c);
                }
                if !kids.is_empty() {
                    children.insert(g.key.clone(), kids);
                }
                groups.push(row);
            }
        }
        // The extensions inside the host.
        let mut ext_rows = Vec::new();
        let host_mem = groups.iter().find(|r| r.key == "exthost").and_then(|r| r.mem);
        let mut load_total = 0u64;
        let mut seen_ids: HashSet<String> = HashSet::new();
        if let Some((_, costs)) = self.res.costs.as_ref().filter(|_| self.lsps.contains_key(exthost::KEY)) {
            for e in costs["extensions"].as_array().into_iter().flatten() {
                let id = e["id"].as_str().unwrap_or("").to_string();
                seen_ids.insert(id.clone());
                let key = format!("ext:{id}");
                let name = self.ext_registry.installed.iter().find(|x| x.manifest.id.eq_ignore_ascii_case(&id)).map(|x| x.manifest.display_name.clone()).unwrap_or_else(|| id.clone());
                let mut r = Row::new(key.clone(), Kind::Extension, name);
                r.depth = 1;
                let state = e["state"].as_str().unwrap_or("");
                let cpu_ms = e["cpuMs"].as_f64().unwrap_or(0.0);
                let calls = ["commands", "requests", "events", "timers"].iter().map(|k| e[*k].as_u64().unwrap_or(0)).sum::<u64>();
                if state == "active" {
                    let load = e["loadBytes"].as_f64().map(|b| b as u64);
                    r.mem = load;
                    r.estimate = true;
                    load_total += load.unwrap_or(0);
                    r.history = hist(&self.res, &key);
                    r.cpu = r.history.last().copied();
                    r.idle = idle_of(&self.res, &key);
                    r.detail = format!(
                        "activated in {} ms · {:.0} ms CPU in its code · {} call{} ({} requests, {} events, {} commands, {} timers)",
                        e["activationMs"].as_u64().unwrap_or(0),
                        cpu_ms,
                        calls,
                        if calls == 1 { "" } else { "s" },
                        e["requests"].as_u64().unwrap_or(0),
                        e["events"].as_u64().unwrap_or(0),
                        e["commands"].as_u64().unwrap_or(0),
                        e["timers"].as_u64().unwrap_or(0),
                    );
                } else {
                    r.state = RowState::Inactive(match state {
                        "idle" => "not started: waits for its activation event".into(),
                        "activating" => "starting…".into(),
                        "failed" => "failed to start".into(),
                        other => other.to_string(),
                    });
                }
                r.actions = vec![Act::Disable];
                ext_rows.push(r);
            }
        }
        for e in self.ext_registry.installed.iter().filter(|e| e.manifest.main.is_some()) {
            if seen_ids.contains(&e.manifest.id) {
                continue;
            }
            let mut r = Row::new(format!("ext:{}", e.manifest.id), Kind::Extension, e.manifest.display_name.clone());
            r.depth = 1;
            if e.enabled {
                r.state = RowState::Inactive(if self.lsps.contains_key(exthost::KEY) { "not loaded yet".into() } else { "waits for the extension host".into() });
                r.actions = vec![Act::Disable];
            } else {
                r.state = RowState::Inactive("disabled".into());
                r.actions = vec![Act::Enable];
            }
            ext_rows.push(r);
        }
        if !ext_rows.is_empty() && groups.iter().any(|g| g.key == "exthost") {
            ext_rows.sort_by(|a, b| b.mem.unwrap_or(0).cmp(&a.mem.unwrap_or(0)).then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase())));
            if self.res.costs.is_some() {
                let mut rt = Row::new("runtime", Kind::Runtime, "Shared runtime and unattributed work");
                rt.depth = 1;
                rt.mem = host_mem.map(|m| m.saturating_sub(load_total));
                rt.estimate = true;
                rt.history = hist(&self.res, "runtime");
                rt.cpu = rt.history.last().copied();
                rt.detail = "QuickJS and the Node layer, data made after loading, and work after an await (not billed to one extension)".into();
                ext_rows.push(rt);
            }
            let host_children = children.remove("exthost").unwrap_or_default();
            let mut all = ext_rows;
            all.extend(host_children);
            children.insert("exthost".into(), all);
            if let Some(h) = groups.iter_mut().find(|g| g.key == "exthost") {
                h.expandable = true;
            }
        }
        // Servers starting (woken, or a file just opened): no process to
        // measure yet.
        let mut starting: Vec<&&'static str> = self.lsp_starting.iter().filter(|k| **k != exthost::KEY && !self.lsps.contains_key(**k)).collect();
        starting.sort();
        for k in starting {
            let mut r = Row::new(format!("lsp:{k}"), Kind::Lsp, format!("{} language server", language_name(k)));
            r.state = RowState::Busy("starting…".into());
            r.detail = self.lsp_progress.get(*k).cloned().unwrap_or_else(|| "starting…".into());
            groups.push(r);
        }
        // Servers held back by the start policy.
        for (k, d) in &self.res.deferred {
            let mut r = Row::new(format!("lsp:{k}"), Kind::Lsp, format!("{} language server", language_name(k)));
            let name = &d.name;
            r.detail = match d.why {
                Held::FirstUse => format!("{name} · not started: starts on first use (an edit, completion, hover or go-to in its files)"),
                Held::Hidden => format!("{name} · not started: starts when one of its files is shown"),
            };
            r.state = RowState::Inactive("not started".into());
            r.actions = vec![Act::Start];
            groups.push(r);
        }
        // Sleeping servers and Claude.
        for (k, s) in &self.res.sleeping {
            let mut r = Row::new(format!("lsp:{k}"), Kind::Lsp, format!("{} language server", language_name(k)));
            r.detail = format!("{} · wakes when one of its files is opened, edited or hovered", s.name);
            r.state = RowState::Asleep { freed: s.freed, since: s.since, auto: s.auto };
            r.actions = vec![Act::Wake];
            groups.push(r);
        }
        if let Some(s) = &self.res.claude_asleep {
            let mut r = Row::new("claude", Kind::Claude, "Claude Code CLI");
            r.detail = "asleep · your next message wakes it, in the same conversation".to_string();
            r.state = RowState::Asleep { freed: s.freed, since: s.since, auto: false };
            groups.push(r);
        }
        groups.extend(self.res_threads_asleep());
        // Largest first; the asleep ones after the running ones.
        groups.sort_by(|a, b| {
            let asleep = |r: &Row| matches!(r.state, RowState::Asleep { .. });
            asleep(a).cmp(&asleep(b)).then_with(|| b.mem.unwrap_or(0).cmp(&a.mem.unwrap_or(0)))
        });
        let mut rows = Vec::new();
        for mut g in groups {
            let kids = children.remove(&g.key).unwrap_or_default();
            g.expandable |= !kids.is_empty();
            g.expanded = g.expandable && (Self::res_default_expanded(&g.key) != self.res.toggled.contains(&g.key));
            let expanded = g.expanded;
            rows.push(g);
            if expanded {
                let mut kids = kids;
                kids.sort_by_key(|k| (k.kind != Kind::Extension && k.kind != Kind::Runtime) as u8);
                rows.extend(kids);
            }
        }
        // Header.
        let total: u64 = rows.iter().filter(|r| r.depth == 0).filter_map(|r| r.mem).sum();
        let mut shares: Vec<(Kind, u64, String)> = rows.iter().filter(|r| r.depth == 0 && r.mem.is_some()).map(|r| (r.kind, r.mem.unwrap_or(0), r.title.clone())).collect();
        shares.sort_by(|a, b| b.1.cmp(&a.1));
        let asleep: Vec<&Sleeper> = self.res.sleeping.values().chain(self.res.claude_asleep.iter()).collect();
        // Background conversations asleep count too (their rows are listed).
        let parked: Vec<u64> = self.threads.list.iter().filter(|t| t.parked.is_some()).filter_map(|t| t.meta.asleep.map(|a| a.1)).collect();
        let after = self.res_hibernate_after();
        let summary = Summary {
            total,
            biggest: shares.first().map(|(_, m, t)| (t.clone(), *m)),
            asleep: asleep.len() + parked.len(),
            saved: asleep.iter().map(|s| s.freed).sum::<u64>() + parked.iter().sum::<u64>(),
            shares,
            auto: if after.is_zero() {
                "off".into()
            } else if after.as_secs() % 60 == 0 {
                format!("after {} min idle", after.as_secs() / 60)
            } else {
                format!("after {} s idle", after.as_secs())
            },
            processes,
            measured: self.res.sample.is_some(),
            sample_us: self.res.sample.as_ref().map(|s| s.took.as_micros() as u64).unwrap_or(0),
            pressure: !after.is_zero() && self.user_settings.lsp_sleep_on_pressure && under_pressure(self.res.pressure),
            held: self.res.deferred.len(),
        };
        let chip = if summary.measured {
            if summary.asleep > 0 {
                format!("{} · {} asleep", fmt_mem(total), summary.asleep)
            } else {
                fmt_mem(total)
            }
        } else {
            String::new()
        };
        // Only what is drawn decides whether to redraw.
        let visible = self.res_visible();
        let mut sig: u64 = 0xcbf2_9ce4_8422_2325;
        hash_str(&mut sig, &chip);
        if visible {
            hash_str(&mut sig, &fmt_mem(summary.total));
            hash_str(&mut sig, &summary.auto);
            hash_str(&mut sig, if summary.pressure { "p" } else { "-" });
            for r in &rows {
                hash_str(&mut sig, &r.key);
                hash_str(&mut sig, &r.title);
                hash_str(&mut sig, &r.detail);
                hash_str(&mut sig, &r.mem.map(fmt_mem).unwrap_or_default());
                hash_str(&mut sig, &fmt_cpu(r.cpu));
                hash_str(&mut sig, &r.idle.map(fmt_idle).unwrap_or_default());
                if let RowState::Asleep { since, .. } = &r.state {
                    hash_str(&mut sig, &fmt_idle(since.elapsed()));
                }
                hash_str(&mut sig, &format!("{:?}{}", std::mem::discriminant(&r.state), r.expanded));
                // The sparkline, at the resolution it is drawn.
                for v in &r.history {
                    hash_str(&mut sig, &format!("{}", (v * 4.0).round() as i32));
                }
            }
        }
        self.res.rows = rows;
        self.res.summary = summary;
        self.res.chip = chip;
        if force || sig != self.res.sig {
            self.res.sig = sig;
            // The status-bar chip alone is not worth a frame while nobody
            // is at the keyboard: one frame makes the graphics driver hold
            // tens of megabytes for the next second. The chip is current
            // again with the next frame drawn for any other reason.
            if force || visible || self.user_present() {
                self.request_redraw();
            }
        }
    }

    // ---- test harness

    /// `STATE resources…` lines for `dump`.
    pub(crate) fn res_state_lines(&self) -> Vec<String> {
        let s = &self.res.summary;
        let mut out = vec![format!(
            "STATE resources: visible={} samples={} chip={:?} total={} processes={} asleep={} saved={} auto={:?} sample_us={} sleeping={:?} retry={:?} held={:?} pressure={:?}{} backoff={:?}",
            self.res_visible(),
            self.res.samples,
            self.res.chip,
            fmt_mem(s.total),
            s.processes,
            s.asleep,
            fmt_mem(s.saved),
            s.auto,
            s.sample_us,
            self.res.sleeping.keys().collect::<Vec<_>>(),
            self.res.retry.map(|(k, r, _)| format!("{k}:{r:?}")),
            self.res.deferred.iter().map(|(k, d)| format!("{k}:{:?}", d.why)).collect::<Vec<_>>(),
            self.res.pressure,
            if s.pressure { "(short)" } else { "" },
            self.res.backoff,
        )];
        for r in &self.res.rows {
            let state = match &r.state {
                RowState::Running => "running".to_string(),
                RowState::Busy(t) => format!("busy({t})"),
                RowState::Asleep { freed, auto, .. } => format!("asleep(freed {}{})", fmt_mem(*freed), if *auto { ", auto" } else { "" }),
                RowState::Inactive(t) => format!("inactive({t})"),
            };
            out.push(format!(
                "STATE res-row {}{} key={} title={:?} mem={}{} cpu={} idle={} state={} pid={:?} actions={:?} detail={:?}",
                "  ".repeat(r.depth as usize),
                if r.expandable { if r.expanded { "▾" } else { "▸" } } else { "·" },
                r.key,
                r.title,
                if r.estimate { "≈" } else { "" },
                r.mem.map(fmt_mem).unwrap_or("—".into()),
                fmt_cpu(r.cpu),
                r.idle.map(fmt_idle).unwrap_or("—".into()),
                state,
                r.pid,
                r.actions,
                r.detail,
            ));
        }
        if let Some(s) = &self.res.sample {
            for g in &s.groups {
                let pids: Vec<String> = g.procs.iter().map(|p| format!("{}:{}:{}", p.pid, p.name, p.usage.footprint / 1024)).collect();
                out.push(format!("STATE res-group {} pids={}", g.key, pids.join(",")));
            }
        }
        out
    }

    /// `cmd res:…` hooks: `res:show`, `res:sample`, `res:hibernate`,
    /// `res:sleep:typescript`, `res:wake:python`, `res:restart:python`,
    /// `res:act:KEY:Sleep` (any row action by row key), `res:toggle:KEY`,
    /// `res:sleep-idle`, `res:auto:MINUTES`.
    pub(crate) fn res_test_hook(&mut self, rest: &str) {
        let (verb, arg) = rest.split_once(':').unwrap_or((rest, ""));
        match verb {
            "show" => self.res_show(),
            "sample" => self.res_sample_now(),
            "hibernate" => self.res_hibernate_check(Instant::now()),
            "sleep-idle" => self.res_sleep_idle_now(),
            "sleep" | "wake" | "restart" => {
                let act = match verb {
                    "sleep" => Act::Sleep,
                    "wake" => Act::Wake,
                    _ => Act::Restart,
                };
                let key = if arg == "claude" || arg == "exthost" { arg.to_string() } else { format!("lsp:{arg}") };
                self.res_act(&key, act);
            }
            "act" => {
                let Some((key, act)) = arg.rsplit_once(':') else { return };
                let act = [Act::Sleep, Act::Wake, Act::Start, Act::Restart, Act::Stop, Act::Close, Act::Disable, Act::Enable].into_iter().find(|a| format!("{a:?}") == act);
                if let Some(a) = act {
                    self.res_act(key, a);
                }
            }
            "toggle" => {
                if !self.res.toggled.remove(arg) {
                    self.res.toggled.insert(arg.to_string());
                }
                self.res_rebuild(true);
            }
            "auto" => {
                self.user_settings.lsp_sleep_minutes = arg.parse().unwrap_or(0);
                self.res_rebuild(true);
            }
            // `res:pressure:2,40` (level, available %): pretend the
            // machine is short of memory; `res:pressure:` goes back.
            "pressure" => {
                self.res.pressure_forced = arg.split_once(',').and_then(|(l, a)| Some((l.parse().ok()?, a.parse().ok()?)));
                self.res.pressure = self.res.pressure_forced.or(self.res.sample.as_ref().and_then(|s| s.pressure));
                self.res_rebuild(true);
            }
            "start" => {
                let key = format!("lsp:{arg}");
                self.res_act(&key, Act::Start);
            }
            _ => eprintln!("SCRIPT ! unknown res hook {rest:?}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_percent_comes_from_deltas() {
        // 50 ms of CPU over 100 ms of wall time: half a core.
        assert_eq!(cpu_percent(1_000_000_000, 1_050_000_000, Duration::from_millis(100)), Some(50.0));
        // Two cores busy: 200 %.
        assert_eq!(cpu_percent(0, 4_000_000_000, Duration::from_secs(2)), Some(200.0));
        // Time going backwards (a recycled pid) is not negative.
        assert_eq!(cpu_percent(5, 3, Duration::from_secs(1)), Some(0.0));
        // No interval yet: no number.
        assert_eq!(cpu_percent(0, 10, Duration::ZERO), None);
    }

    #[test]
    fn the_tree_splits_into_groups() {
        // editor 1 → tsserver wrapper 10 → tsserver 11, 12; shell 20 → npm 21 → node 22;
        // stray 30 → 31; page 40 (outside the tree).
        let kids: HashMap<i32, Vec<i32>> = [(1, vec![10, 20, 30]), (10, vec![11, 12]), (20, vec![21]), (21, vec![22]), (30, vec![31])].into_iter().collect();
        let specs = vec![
            GroupSpec { key: "editor".into(), roots: vec![1], descend: false },
            GroupSpec { key: "lsp:typescript".into(), roots: vec![10], descend: true },
            GroupSpec { key: "term:1".into(), roots: vec![20], descend: true },
            GroupSpec { key: "web".into(), roots: vec![40], descend: true },
            // Already claimed by the terminal: not counted twice.
            GroupSpec { key: "debug".into(), roots: vec![22], descend: true },
        ];
        let got = assign(1, &kids, &specs);
        let map: HashMap<String, Vec<(i32, u8)>> = got.into_iter().collect();
        assert_eq!(map["editor"], vec![(1, 0)]);
        assert_eq!(map["lsp:typescript"], vec![(10, 0), (11, 1), (12, 1)]);
        assert_eq!(map["term:1"], vec![(20, 0), (21, 1), (22, 2)]);
        assert_eq!(map["web"], vec![(40, 0)]);
        assert!(!map.contains_key("debug"));
        // Nothing the editor started goes uncounted.
        assert_eq!(map["other:30"], vec![(30, 0), (31, 1)]);
        // Every pid counted once.
        let all: Vec<i32> = map.values().flatten().map(|(p, _)| *p).collect();
        let uniq: HashSet<i32> = all.iter().copied().collect();
        assert_eq!(all.len(), uniq.len());
    }

    #[test]
    fn group_totals_add_up() {
        let p = |pid, fp, cpu| ProcSample { pid, usage: procinfo::Usage { footprint: fp, ..Default::default() }, cpu, ..Default::default() };
        let g = GroupSample { key: "lsp:typescript".into(), procs: vec![p(1, 100, Some(1.5)), p(2, 300, Some(2.0)), p(3, 50, None)] };
        assert_eq!(g.footprint(), 450);
        assert_eq!(g.cpu(), Some(3.5));
        let fresh = GroupSample { key: "x".into(), procs: vec![p(1, 10, None)] };
        assert_eq!(fresh.cpu(), None);
    }

    #[test]
    fn idle_means_idle_by_every_measure() {
        let after = Duration::from_secs(600);
        let idle = IdleInputs { in_flight: 0, quiet_for: Duration::from_secs(900), visible: false, busy: false, since_edit: None };
        assert!(should_hibernate(&idle, after));
        // Off.
        assert!(!should_hibernate(&idle, Duration::ZERO));
        // A request in flight, a file of its language on screen, indexing,
        // a recent message or edit: each keeps it awake.
        assert!(!should_hibernate(&IdleInputs { in_flight: 1, ..idle }, after));
        assert!(!should_hibernate(&IdleInputs { visible: true, ..idle }, after));
        assert!(!should_hibernate(&IdleInputs { busy: true, ..idle }, after));
        assert!(!should_hibernate(&IdleInputs { quiet_for: Duration::from_secs(599), ..idle }, after));
        assert!(!should_hibernate(&IdleInputs { since_edit: Some(Duration::from_secs(60)), ..idle }, after));
        assert!(should_hibernate(&IdleInputs { since_edit: Some(Duration::from_secs(601)), ..idle }, after));
    }

    #[test]
    fn servers_start_when_shown_or_used() {
        // Default policy: a restored background tab holds its server; a
        // shown file starts it; Markdown and Emmet wait for a use.
        assert_eq!(hold_reason("lazy", "typescript", false, false), Some(Held::Hidden));
        assert_eq!(hold_reason("lazy", "typescript", true, false), None);
        assert_eq!(hold_reason("lazy", "markdown", true, false), Some(Held::FirstUse));
        assert_eq!(hold_reason("lazy", "emmet", true, false), Some(Held::FirstUse));
        // Once released (shown or used once), never held again.
        assert_eq!(hold_reason("lazy", "markdown", false, true), None);
        // "shown": Markdown like any other; "open": nothing is held.
        assert_eq!(hold_reason("shown", "markdown", true, false), None);
        assert_eq!(hold_reason("shown", "markdown", false, false), Some(Held::Hidden));
        assert_eq!(hold_reason("open", "python", false, false), None);
        assert_eq!(hold_reason("open", "emmet", false, false), None);
        // The extension host is never held.
        assert_eq!(hold_reason("lazy", exthost::KEY, false, false), None);
    }

    #[test]
    fn sleep_backs_off_and_pressure_takes_the_largest() {
        let five = Duration::from_secs(300);
        assert_eq!(threshold(five, 0), five);
        assert_eq!(threshold(five, 1), five * 2);
        assert_eq!(threshold(five, 9), five * 8);
        assert!(!under_pressure(None));
        assert!(!under_pressure(Some((1, 72))));
        assert!(under_pressure(Some((2, 40))));
        assert!(under_pressure(Some((4, 5))));
        assert!(under_pressure(Some((1, 10))));
        let idle = IdleInputs { in_flight: 0, quiet_for: Duration::from_secs(90), visible: false, busy: false, since_edit: None };
        let long = Duration::from_secs(600);
        let mb = 1024 * 1024;
        // The largest idle, hidden one that has been up for a while.
        let c = [("python", idle, long, 120 * mb), ("typescript", idle, long, 480 * mb), ("rust", idle, Duration::from_secs(30), 3000 * mb)];
        assert_eq!(pressure_pick(&c, PRESSURE_IDLE, WAKE_COOLDOWN), Some("typescript"));
        // On screen, busy, or quiet for less than a minute: not picked.
        let c = [("typescript", IdleInputs { visible: true, ..idle }, long, 480 * mb), ("python", IdleInputs { quiet_for: Duration::from_secs(20), ..idle }, long, 120 * mb)];
        assert_eq!(pressure_pick(&c, PRESSURE_IDLE, WAKE_COOLDOWN), None);
    }

    #[test]
    fn command_lines_read_well() {
        let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(short_cmd("node", &v(&["/opt/node/bin/node", "/x/lsp-servers/npm/node_modules/typescript-language-server/lib/cli.mjs", "--stdio"])), "node typescript-language-server --stdio");
        assert_eq!(short_cmd("node", &v(&["node", "/x/node_modules/typescript/lib/tsserver.js", "--serverMode", "partialSemantic"])), "node typescript/tsserver --serverMode partialSemantic");
        assert_eq!(short_cmd("node", &v(&["npm exec vite --port 5173"])), "npm exec vite --port 5173");
        assert_eq!(short_cmd("Python", &v(&["/usr/bin/python3", "-m", "http.server", "8000"])), "python3 -m http.server 8000");
        assert_eq!(short_cmd("zsh", &v(&["-zsh"])), "-zsh");
        assert_eq!(short_cmd("node", &v(&["node", "server.js"])), "node server.js");
        assert_eq!(short_cmd("node", &v(&["node", "/Users/me/proj/server.js"])), "node server.js");
        assert_eq!(short_cmd("x", &[]), "x");
        assert_eq!(short_cmd("node", &v(&["node", "/a/node_modules/@vue/language-server/bin/vue-language-server.js"])), "node @vue/language-server");
    }

    #[test]
    fn row_refs_print_their_key() {
        let r = RowRef::new(3, "lsp:typescript");
        assert_eq!(format!("{:?}", ResHit::Act(r, Act::Sleep)), "Act(lsp:typescript, Sleep)");
        assert_eq!(r.key(), "lsp:typescript");
        assert_eq!(r.idx, 3);
        // A pid's key never names another pid that starts the same.
        assert!(RowRef::new(0, "pid:123").matches("pid:123"));
        assert!(!RowRef::new(0, "pid:123").matches("pid:1234"));
        // Long keys are cut, not refused.
        let long = RowRef::new(0, &"x".repeat(60));
        assert_eq!(long.key().len(), 40);
        assert!(long.matches(&"x".repeat(60)));
    }

    #[test]
    fn import_lines_are_recognised() {
        let src = "import { area, perimeter } from \"./shapes\";\nimport {\n  formatMeasure,\n  pad,\n} from \"./format\";\nconst x = require(\"fs\");\n\nexport function report() {\n  return area(1);\n}\nfrom os import (\n    path,\n)\n";
        let lines: Vec<&str> = src.lines().collect();
        let at = |n: usize| lines.get(n).map(|s| s.to_string());
        for (n, want) in [(0, true), (1, true), (2, true), (3, true), (4, true), (5, true), (6, false), (7, false), (8, false), (10, true), (11, true)] {
            assert_eq!(inside_import(&at, n), want, "line {n}: {:?}", lines[n]);
        }
    }

    #[test]
    fn numbers_format_like_activity_monitor() {
        assert_eq!(fmt_mem(612 * 1024 * 1024), "612 MB");
        assert_eq!(fmt_mem(3 * 1024 * 1024 / 2), "1.5 MB");
        assert_eq!(fmt_mem(1536 * 1024 * 1024), "1.50 GB");
        assert_eq!(fmt_cpu(None), "—");
        assert_eq!(fmt_cpu(Some(0.01)), "0%");
        assert_eq!(fmt_cpu(Some(3.25)), "3.2%");
        assert_eq!(fmt_cpu(Some(140.0)), "140%");
        assert_eq!(fmt_dur(Duration::from_secs(42)), "42s");
        assert_eq!(fmt_dur(Duration::from_secs(600)), "10m");
        assert_eq!(fmt_dur(Duration::from_secs(3 * 3600 + 120)), "3h 2m");
        // Idle time moves by the minute, so an idle meter doesn't redraw.
        assert_eq!(fmt_idle(Duration::from_secs(1)), "active");
        assert_eq!(fmt_idle(Duration::from_secs(14)), "<1m");
        assert_eq!(fmt_idle(Duration::from_secs(59)), "<1m");
        assert_eq!(fmt_idle(Duration::from_secs(61)), "1m");
        assert_eq!(fmt_idle(Duration::from_secs(119)), "1m");
    }
}

// ---- Claude conversations (`threads.rs`) ----

impl App {
    /// A conversation's CLI row: which conversation it is, once there are
    /// several (`id` `None`: the one in front).
    fn res_thread_row(&self, row: &mut Row, id: Option<u64>) {
        let id = id.unwrap_or(self.threads.front);
        if self.threads.list.len() > 1 || id != self.threads.front {
            row.title = format!("Claude Code CLI \u{b7} {}", self.threads.title(id));
        }
        if id != self.threads.front {
            row.detail = "a conversation in the background \u{b7} sleeps without losing the conversation".into();
        }
    }

    /// Background conversations put to sleep.
    fn res_threads_asleep(&self) -> Vec<Row> {
        self.threads
            .list
            .iter()
            .filter(|t| t.parked.is_some())
            .filter_map(|t| {
                let (since, freed, auto) = t.meta.asleep?;
                let mut r = Row::new(format!("claude:{}", t.meta.id), Kind::Claude, format!("Claude Code CLI \u{b7} {}", t.meta.title));
                r.detail = "asleep \u{b7} its next message wakes it, in the same conversation".to_string();
                r.state = RowState::Asleep { freed, since, auto };
                Some(r)
            })
            .collect()
    }

    /// A conversation whose CLI runs again is not asleep.
    fn threads_res_reconcile(&mut self) {
        let front = self.threads.front;
        let front_up = self.claude.pid().is_some();
        for t in self.threads.list.iter_mut() {
            let up = match &t.parked {
                Some(p) => p.session.pid().is_some(),
                None => front_up,
            };
            if up {
                t.meta.asleep = None;
            }
            // The front one's sleep is the meter's own (`claude_asleep`).
            if t.meta.id == front && t.parked.is_none() {
                t.meta.asleep = t.meta.asleep.filter(|_| !front_up);
            }
        }
    }
}
