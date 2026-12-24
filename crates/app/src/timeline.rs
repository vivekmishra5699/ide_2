//! The Timeline: one scrubber for everything that happened in the
//! workspace — saves, Claude's edits, changes made outside the editor,
//! terminal commands, tasks and test runs, debug sessions and git
//! operations — recorded in order, so the whole workspace (or one file) can
//! be previewed and restored as it was at any moment.
//!
//! * Recording: the app forwards facts (a save with its bytes, paths the
//!   file watcher reported, a Claude turn starting, a shell command ending)
//!   to a worker thread that owns the on-disk store (`timeline_store.rs`).
//!   The UI thread never hashes, reads or writes history files.
//! * Attribution happens on the UI thread, which knows what is going on: a
//!   change to a file Claude's `Edit`/`Write` tool named during a turn is
//!   Claude's; one made while a git operation finishes is git's; one made
//!   while a terminal command runs is that command's; anything else is an
//!   outside change.
//! * Pre-images: the "before" of a file's first change comes from the
//!   baseline (every text file of the workspace, hashed in the background
//!   when the folder opens; committed content is read back from git rather
//!   than copied), else from git's HEAD (marked approximate), else it is
//!   unknown and the UI says such a file can't be restored to that moment.
//! * Terminal commands and their exit status come from shell integration
//!   marks (OSC 633;E / 133;D) that a small zsh startup shim emits; see
//!   `shell_env`.

#[path = "timeline_store.rs"]
pub mod store;

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender};
use winit::event_loop::EventLoopProxy;

use crate::git::DiffDoc;
use crate::{App, BottomTab, DiffView, OpenFile, ToastKind, UserEvent};
pub use store::{EvMeta, Event, FileState, Kind, Status};
use store::{BaseEntry, Store};

/// Files bigger than this are not recorded.
const MAX_FILE_BYTES: u64 = 2 << 20;
/// The baseline reads at most this much per folder open (unchanged files
/// are recognised by size and mtime and not read again).
const BASELINE_MAX_BYTES: u64 = 256 << 20;
const BASELINE_MAX_FILES: usize = 50_000;
/// Saves this close together are one event ("Saved 3 files").
const SAVE_MERGE_MS: i64 = 2_000;
/// Outside changes this close together are one event.
const EXTERNAL_MERGE_MS: i64 = 3_000;
/// After a Claude turn ends, its tools' writes may still be arriving.
const CLAUDE_GRACE: Duration = Duration::from_secs(3);
/// File changes reported this soon after a git operation are its doing.
const GIT_GRACE: Duration = Duration::from_secs(2);
/// A terminal command running for longer than this (a dev server) no
/// longer claims the outside changes made while it runs.
const COMMAND_CLAIM: Duration = Duration::from_secs(120);
/// A command's last writes reach us this long after its end mark: the
/// watcher's 180 ms quiet period plus FSEvents (measured 184–216 ms idle,
/// up to 373 ms with the CPU busy). Longer, and another program's write
/// just after a command was filed under it.
const COMMAND_GRACE: Duration = Duration::from_millis(600);

pub const DIFF_URI: &str = "ide2-timeline://";
pub const PREVIEW_URI: &str = "ide2-timeline-preview://";

/// Shell integration for new terminals (Settings → Timeline).
pub static SHELL_INTEGRATION: AtomicBool = AtomicBool::new(true);

pub fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// A new event id: unique across threads and restarts, increasing with time.
pub fn new_id() -> u64 {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let cand = now_ms().max(0) as u64 * 1000;
    let mut last = LAST.load(Ordering::Relaxed);
    loop {
        let next = cand.max(last + 1);
        match LAST.compare_exchange(last, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return next,
            Err(v) => last = v,
        }
    }
}

// ---------------------------------------------------------------- messages

/// Who made a change the watcher reported.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Attr {
    /// An event the UI already created (a Claude turn, a git operation, a
    /// terminal command).
    Event(u64),
    External,
}

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub max_age_ms: i64,
    pub max_bytes: u64,
}

enum Msg {
    Saved { path: PathBuf, bytes: Vec<u8>, ts: i64, id: u64 },
    Observe { paths: Vec<(PathBuf, Attr)>, ts: i64 },
    Upsert(Event),
    Opened(PathBuf),
    Baseline(std::sync::Arc<Vec<PathBuf>>),
    BaselineDone(HashMap<String, BaseEntry>),
    Preview { ts: i64, focus: Option<PathBuf>, seq: u64, open_tab: bool },
    FileDiff { path: PathBuf, ts: i64 },
    Plan { ts: i64, only: Option<Vec<PathBuf>> },
    Restore { ts: i64, only: Option<Vec<PathBuf>>, id: u64 },
    /// The Claude panel's edited-files bar: how each file differs now from
    /// its state at its own moment (`chat_extras`).
    Compare { items: Vec<(PathBuf, i64)>, seq: u64 },
    Stop,
}

/// How a file differs between a moment and now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum What {
    Modified,
    /// Existed then, gone now (a restore re-creates it).
    DeletedSince,
    /// Did not exist then (a restore deletes it).
    CreatedSince,
    /// No copy from then: can't be shown or restored.
    Unknown,
}

#[derive(Clone, Debug)]
pub struct Row {
    pub path: String,
    pub what: What,
    /// Then → now.
    pub added: u32,
    pub removed: u32,
    /// The copy from then is git's HEAD (approximate).
    pub approx: bool,
}

#[derive(Clone, Debug)]
pub struct FocusDoc {
    pub path: PathBuf,
    pub doc: DiffDoc,
    pub note: String,
    /// The file was the same then as now (no tab is opened just for that).
    pub same: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Preview {
    pub seq: u64,
    pub ts: i64,
    pub rows: Vec<Row>,
    pub focus: Option<FocusDoc>,
    pub open_tab: bool,
}

#[derive(Clone, Debug)]
pub struct RestorePlan {
    pub ts: i64,
    pub only: Option<Vec<PathBuf>>,
    pub rows: Vec<Row>,
    /// Open files with unsaved edits that the restore will replace.
    pub dirty: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Restored {
    pub ts: i64,
    pub written: Vec<PathBuf>,
    pub deleted: Vec<PathBuf>,
    pub skipped: Vec<String>,
    pub failed: Vec<String>,
}

/// A shell integration mark from a terminal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Mark {
    /// A command line is about to run.
    Exec(String),
    /// The prompt is back: the last command's exit status.
    Done(Option<i32>),
}

/// What the worker (and the terminals' reader threads) tell the app.
#[derive(Clone, Debug)]
pub enum TlEvent {
    Loaded { events: Vec<EvMeta> },
    Upsert(Vec<EvMeta>),
    Removed(Vec<u64>),
    Preview(Box<Preview>),
    FileDiff { path: PathBuf, label: String, doc: DiffDoc },
    Plan(Box<RestorePlan>),
    Restored(Box<Restored>),
    Baseline { files: usize, skipped: usize },
    Shell { term: u32, mark: Mark },
    Message(String),
    /// Answer to `Msg::Compare`: per file, how it differs now (`None`: it
    /// is back as it was).
    Compared { seq: u64, rows: Vec<(PathBuf, Option<Row>)> },
}

/// Click targets on the strip (`OverlayHit::Timeline`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TlHit {
    /// The time axis: press to put the playhead there and drag it.
    Axis,
    /// An event marker (index into `Timeline::events`).
    Marker(u32),
    /// Several events too close to tell apart: zoom in on them.
    Cluster(u32, u32),
    ZoomIn,
    ZoomOut,
    Fit,
    Now,
    /// A file the selected event changed: diff then ↔ now.
    EventFile(u32),
    /// A file that differs at the playhead: diff then ↔ now.
    PreviewFile(u32),
    /// Put this one file back as it was at the playhead.
    RestoreFile(u32),
    /// Put the whole workspace back (asks first).
    RestoreAll,
    /// Move the playhead just before / after the selected event.
    Before,
    After,
    ConfirmYes,
    ConfirmNo,
    /// The status bar chip.
    Chip,
}

// ---------------------------------------------------------------- local time

#[cfg(unix)]
mod ctime {
    #[repr(C)]
    pub struct Tm {
        pub sec: i32,
        pub min: i32,
        pub hour: i32,
        pub mday: i32,
        pub mon: i32,
        pub year: i32,
        pub wday: i32,
        pub yday: i32,
        pub isdst: i32,
        pub gmtoff: std::ffi::c_long,
        pub zone: *const std::ffi::c_char,
    }
    unsafe extern "C" {
        pub fn localtime_r(t: *const i64, out: *mut Tm) -> *mut Tm;
    }
}

/// Local calendar time of a Unix-ms instant.
#[derive(Clone, Copy, Debug)]
pub struct Local {
    pub mon: u32,
    pub day: u32,
    pub wday: u32,
    pub hour: u32,
    pub min: u32,
    pub sec: u32,
    /// Seconds east of UTC.
    pub offset: i64,
}

pub fn local(ms: i64) -> Local {
    let secs = ms.div_euclid(1000);
    #[cfg(unix)]
    {
        let mut tm: ctime::Tm = unsafe { std::mem::zeroed() };
        let ok = unsafe { !ctime::localtime_r(&secs, &mut tm).is_null() };
        if ok {
            return Local { mon: tm.mon as u32, day: tm.mday as u32, wday: tm.wday as u32, hour: tm.hour as u32, min: tm.min as u32, sec: tm.sec as u32, offset: tm.gmtoff as i64 };
        }
    }
    let s = secs.rem_euclid(86_400);
    Local { mon: 0, day: 1, wday: 4, hour: (s / 3600) as u32, min: (s / 60 % 60) as u32, sec: (s % 60) as u32, offset: 0 }
}

/// Local day number (days since the epoch, in local time).
pub fn day_of(ms: i64) -> i64 {
    (ms.div_euclid(1000) + local(ms).offset).div_euclid(86_400)
}

/// Unix ms of local midnight starting the day of `ms`.
pub fn midnight(ms: i64) -> i64 {
    let off = local(ms).offset;
    (day_of(ms) * 86_400 - off) * 1000
}

const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];

pub fn fmt_clock(ms: i64, secs: bool) -> String {
    let l = local(ms);
    if secs { format!("{:02}:{:02}:{:02}", l.hour, l.min, l.sec) } else { format!("{:02}:{:02}", l.hour, l.min) }
}

/// "Today", "Yesterday", "Mon", "Nov 21".
pub fn fmt_day(ms: i64, now: i64) -> String {
    let (d, n) = (day_of(ms), day_of(now));
    let l = local(ms);
    match n - d {
        0 => "Today".into(),
        1 => "Yesterday".into(),
        2..=6 => DAYS[l.wday as usize % 7].into(),
        _ => format!("{} {}", MONTHS[l.mon as usize % 12], l.day),
    }
}

/// "14:02:31" today, "Yesterday 14:02", "Mon 14:02", "Nov 21 14:02".
pub fn fmt_when(ms: i64, now: i64) -> String {
    if day_of(ms) == day_of(now) {
        fmt_clock(ms, true)
    } else {
        format!("{} {}", fmt_day(ms, now), fmt_clock(ms, false))
    }
}

pub fn fmt_duration(ms: i64) -> String {
    let s = ms / 1000;
    if ms < 1000 {
        format!("{ms} ms")
    } else if s < 60 {
        format!("{:.1} s", ms as f64 / 1000.0)
    } else if s < 3600 {
        format!("{}m {:02}s", s / 60, s % 60)
    } else {
        format!("{}h {:02}m", s / 3600, s / 60 % 60)
    }
}

// ---------------------------------------------------------------- shell marks

/// Finds shell integration marks in a terminal's output stream (they may be
/// split across reads). Runs on the terminal's reader thread.
#[derive(Default)]
pub struct ShellMarks {
    osc: Option<Vec<u8>>,
    esc: bool,
}

impl ShellMarks {
    pub fn feed(&mut self, data: &[u8]) -> Vec<Mark> {
        let mut out = Vec::new();
        for &b in data {
            if let Some(buf) = self.osc.as_mut() {
                if b == 0x07 || (self.esc && b == b'\\') {
                    let payload = std::mem::take(buf);
                    self.osc = None;
                    self.esc = false;
                    if let Some(m) = parse_mark(&payload) {
                        out.push(m);
                    }
                } else if self.esc {
                    // ESC then something else: the sequence was abandoned.
                    self.osc = None;
                    self.esc = b == 0x1b;
                } else if b == 0x1b {
                    self.esc = true;
                } else if buf.len() < 4096 {
                    buf.push(b);
                }
            } else if self.esc {
                self.esc = b == 0x1b;
                if b == b']' {
                    self.osc = Some(Vec::new());
                }
            } else if b == 0x1b {
                self.esc = true;
            }
        }
        out
    }
}

fn parse_mark(p: &[u8]) -> Option<Mark> {
    if let Some(cmd) = p.strip_prefix(b"633;E;") {
        let s = String::from_utf8_lossy(cmd).trim().to_string();
        return (!s.is_empty()).then_some(Mark::Exec(s));
    }
    if let Some(rest) = p.strip_prefix(b"133;D") {
        let code = std::str::from_utf8(rest.strip_prefix(b";").unwrap_or(rest)).ok().and_then(|s| s.split(';').next()?.trim().parse::<i32>().ok());
        return Some(Mark::Done(code));
    }
    None
}

const ZSHENV: &str = r#"# ide2 shell integration (Timeline). Loads your own startup files, then
# tells the editor which command runs and how it ended. Turn it off in
# Settings → Files → "Timeline: terminal shell integration".
__ide2_zd="${IDE2_USER_ZDOTDIR:-$HOME}"
if [[ -f "$__ide2_zd/.zshenv" && "$__ide2_zd" != "$ZDOTDIR" ]]; then
  __ide2_ours="$ZDOTDIR"
  ZDOTDIR="$__ide2_zd"
  source "$__ide2_zd/.zshenv"
  [[ "$ZDOTDIR" != "$__ide2_zd" ]] && IDE2_USER_ZDOTDIR="$ZDOTDIR"
  ZDOTDIR="$__ide2_ours"
fi
unset __ide2_zd __ide2_ours
"#;

const ZSHRC: &str = r#"# ide2 shell integration (Timeline): see .zshenv next to this file.
__ide2_ours="$ZDOTDIR"
__ide2_zd="${IDE2_USER_ZDOTDIR:-$HOME}"
[[ "$HISTFILE" == "$__ide2_ours/.zsh_history" ]] && HISTFILE="$__ide2_zd/.zsh_history"
ZDOTDIR="$__ide2_zd"
[[ -f "$ZDOTDIR/.zshrc" ]] && source "$ZDOTDIR/.zshrc"
if [[ -n "$IDE2_USER_ZDOTDIR" ]]; then export ZDOTDIR="$IDE2_USER_ZDOTDIR"; else unset ZDOTDIR; fi
unset IDE2_USER_ZDOTDIR __ide2_zd __ide2_ours
# The project's Python environment (`term_shell.rs`), after your .zshrc.
if [[ -n "$IDE2_ACTIVATE" ]]; then eval "$IDE2_ACTIVATE"; fi
unset IDE2_ACTIVATE
if [[ -z "$IDE2_NO_TIMELINE" ]]; then
__ide2_preexec() { local c="${1//$'\n'/ }"; printf '\e]633;E;%s\a' "${c//$'\a'/}"; }
__ide2_precmd() { local s=$?; printf '\e]133;D;%s\a' "$s"; }
typeset -ga precmd_functions preexec_functions
precmd_functions=(__ide2_precmd ${precmd_functions[@]})
preexec_functions+=(__ide2_preexec)
fi
unset IDE2_NO_TIMELINE
"#;

/// Called when a terminal's shell is spawned: for zsh, start it with the
/// integration shim (which runs the user's own `.zshenv` / `.zshrc` first).
/// `activate`: a command the shim runs after `.zshrc` (the project's Python
/// environment, `term_shell.rs`); the shim is used for it even with the
/// Timeline's hooks turned off.
pub fn shell_env(cmd: &mut portable_pty::CommandBuilder, shell: &str, activate: Option<&str>) {
    let hooks = SHELL_INTEGRATION.load(Ordering::Relaxed);
    if !(hooks || activate.is_some()) || Path::new(shell).file_name().and_then(|n| n.to_str()) != Some("zsh") {
        return;
    }
    let dir = crate::settings::config_dir().join("shell-integration").join("zsh");
    let write = |name: &str, text: &str| -> bool {
        let p = dir.join(name);
        std::fs::read_to_string(&p).is_ok_and(|t| t == text) || (std::fs::create_dir_all(&dir).is_ok() && std::fs::write(&p, text).is_ok())
    };
    if !(write(".zshenv", ZSHENV) && write(".zshrc", ZSHRC)) {
        return;
    }
    if let Some(user) = std::env::var_os("ZDOTDIR").filter(|v| !v.is_empty()) {
        cmd.env("IDE2_USER_ZDOTDIR", user);
    }
    cmd.env("ZDOTDIR", &dir);
    if !hooks {
        cmd.env("IDE2_NO_TIMELINE", "1");
    }
    if let Some(a) = activate {
        cmd.env("IDE2_ACTIVATE", a);
    }
}

// ---------------------------------------------------------------- worker

fn rel_of(root: &Path, alt: Option<&Path>, p: &Path) -> Option<String> {
    let r = p.strip_prefix(root).ok().or_else(|| alt.and_then(|a| p.strip_prefix(a).ok()))?;
    let s = r.to_string_lossy().replace('\\', "/");
    (!s.is_empty()).then_some(s)
}

fn mtime_ns(m: &std::fs::Metadata) -> u128 {
    m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_nanos()).unwrap_or(0)
}

/// Hash every text file of the workspace (what `scan.rs` lists), reusing
/// the last baseline's hash for files whose size and mtime are unchanged.
/// Content git already holds is not copied.
fn baseline_scan(root: PathBuf, files: std::sync::Arc<Vec<PathBuf>>, old: HashMap<String, BaseEntry>, store_dir: PathBuf, me: Sender<Msg>) {
    let alt = std::fs::canonicalize(&root).ok();
    let repo = git2::Repository::discover(&root).ok();
    let odb = repo.as_ref().and_then(|r| r.odb().ok());
    let blobs = Store::blobs_only(&store_dir);
    let mut out: HashMap<String, BaseEntry> = HashMap::new();
    let mut read = 0u64;
    for p in files.iter() {
        let Some(rel) = rel_of(&root, alt.as_deref(), p) else { continue };
        let Ok(m) = std::fs::metadata(&p) else { continue };
        if !m.is_file() {
            continue;
        }
        let (size, mt) = (m.len(), mtime_ns(&m));
        if let Some(e) = old.get(&rel) {
            if e.s == size && e.m == mt && (e.h.is_empty() || e.g || blobs.has_blob(&e.h)) {
                out.insert(rel, e.clone());
                continue;
            }
        }
        let skipped = BaseEntry { s: size, m: mt, h: String::new(), g: false };
        if size > MAX_FILE_BYTES || read > BASELINE_MAX_BYTES || out.len() >= BASELINE_MAX_FILES {
            out.insert(rel, skipped);
            continue;
        }
        let Ok(bytes) = std::fs::read(&p) else { continue };
        read += bytes.len() as u64;
        if !store::is_text(&bytes) {
            out.insert(rel, skipped);
            continue;
        }
        let h = store::hash_bytes(&bytes);
        let g = odb.as_ref().is_some_and(|o| git2::Oid::from_str(&h).is_ok_and(|oid| o.exists(oid)));
        if !g {
            blobs.put_blob_as(&h, &bytes);
        }
        out.insert(rel, BaseEntry { s: size, m: mt, h, g });
    }
    let _ = me.send(Msg::BaselineDone(out));
}

struct Worker {
    root: PathBuf,
    alt_root: Option<PathBuf>,
    config: PathBuf,
    store: Store,
    repo: Option<git2::Repository>,
    /// What each file holds now, as far as the history knows.
    known: HashMap<String, FileState>,
    /// Files changed since this worker started.
    touched: HashSet<String>,
    baseline: HashMap<String, BaseEntry>,
    baseline_started: bool,
    baseline_done: bool,
    ignore: crate::scan::IgnoreCache,
    ignored: HashMap<String, bool>,
    proxy: EventLoopProxy<UserEvent>,
    me: Sender<Msg>,
    limits: Limits,
    since_prune: usize,
    counts: HashMap<(String, String), (u32, u32)>,
}

impl Worker {
    fn send(&self, ev: TlEvent) {
        let _ = self.proxy.send_event(UserEvent::Timeline(ev));
    }

    fn rel(&self, p: &Path) -> Option<String> {
        if p.starts_with(&self.config) {
            return None;
        }
        rel_of(&self.root, self.alt_root.as_deref(), p)
    }

    fn is_ignored(&mut self, rel: &str) -> bool {
        if let Some(&v) = self.ignored.get(rel) {
            return v;
        }
        let parts: Vec<&str> = rel.split('/').collect();
        let mut p = self.root.clone();
        let mut ign = false;
        for (i, part) in parts.iter().enumerate() {
            p.push(part);
            let last = i + 1 == parts.len();
            if self.ignore.is_ignored(&p, !last) {
                ign = true;
                break;
            }
        }
        if self.ignored.len() > 50_000 {
            self.ignored.clear();
        }
        self.ignored.insert(rel.to_string(), ign);
        ign
    }

    /// Bytes for a snapshot: our store, else the repository.
    fn bytes_of(&self, st: &FileState) -> Option<Vec<u8>> {
        let h = st.hash()?;
        self.store.get_blob(h).or_else(|| {
            let repo = self.repo.as_ref()?;
            let blob = repo.find_blob(git2::Oid::from_str(h).ok()?).ok()?;
            Some(blob.content().to_vec())
        })
    }

    /// A snapshot that only git holds gets a copy of our own once the
    /// history depends on it (git may garbage-collect it later).
    fn keep_copy(&self, st: &FileState) {
        if let Some(h) = st.hash() {
            if !self.store.has_blob(h) {
                if let Some(b) = self.bytes_of(st) {
                    self.store.put_blob_as(h, &b);
                }
            }
        }
    }

    /// HEAD's version of a file, if git tracks it.
    fn head_state(&self, rel: &str) -> Option<FileState> {
        let repo = self.repo.as_ref()?;
        let wd = repo.workdir()?;
        let abs = self.root.join(rel);
        let in_repo = abs.strip_prefix(wd).ok().map(Path::to_path_buf).or_else(|| {
            let canon = std::fs::canonicalize(wd).ok()?;
            let alt = self.alt_root.as_ref()?.join(rel);
            alt.strip_prefix(&canon).ok().map(Path::to_path_buf)
        })?;
        let tree = repo.head().ok()?.peel_to_tree().ok()?;
        let entry = tree.get_path(&in_repo).ok()?;
        Some(FileState::Blob(entry.id().to_string()))
    }

    /// What a file held before its first recorded change.
    fn pre_image(&mut self, rel: &str) -> (FileState, bool) {
        if let Some(e) = self.baseline.get(rel).filter(|e| !e.h.is_empty()) {
            return (FileState::Blob(e.h.clone()), false);
        }
        // The baseline listed every (not ignored) text file: one it never
        // saw did not exist yet.
        if self.baseline_done && !self.baseline.contains_key(rel) && !self.is_ignored(rel) {
            return (FileState::Absent, false);
        }
        match self.head_state(rel) {
            Some(st) => (st, true),
            None => (FileState::Unknown, false),
        }
    }

    /// The file as it is on disk now (stored as a snapshot). `None` for
    /// what the timeline doesn't track (folders, binaries, huge files).
    fn disk_state(&self, rel: &str) -> Option<(FileState, Option<Vec<u8>>)> {
        let abs = self.root.join(rel);
        match std::fs::symlink_metadata(&abs) {
            Err(_) => Some((FileState::Absent, None)),
            Ok(m) if !m.is_file() || m.len() > MAX_FILE_BYTES => None,
            Ok(_) => {
                let b = std::fs::read(&abs).ok()?;
                if !store::is_text(&b) {
                    return None;
                }
                let h = self.store.put_blob(&b);
                Some((FileState::Blob(h), Some(b)))
            }
        }
    }

    fn last_activity(&self, id: u64) -> i64 {
        let ev = self.store.event(id).map(|e| e.ts.max(e.end.unwrap_or(0))).unwrap_or(0);
        let ch = self.store.changes.iter().rev().take(200).find(|c| c.ev == id).map(|c| c.ts).unwrap_or(0);
        ev.max(ch)
    }

    /// The event a change of kind Save / External goes into: the latest
    /// event when it is the same kind and recent, else a new one.
    fn merge_target(&mut self, kind: Kind, ts: i64, id: u64, window: i64) -> u64 {
        if let Some(last) = self.store.events.iter().max_by_key(|e| (e.ts, e.id)) {
            if last.kind == kind && ts - self.last_activity(last.id) < window {
                return last.id;
            }
        }
        let label = if kind == Kind::Save { "Saved" } else { "Changed outside the editor" };
        self.store.upsert_event(Event { id, ts, end: None, kind, label: label.into(), detail: String::new(), status: Status::None });
        id
    }

    /// "Saved a.py", "Saved a.py, b.py", "Saved 4 files".
    fn relabel(&mut self, id: u64) {
        let Some(mut ev) = self.store.event(id).cloned() else { return };
        let mut names: Vec<String> = Vec::new();
        for c in self.store.changes.iter().filter(|c| c.ev == id) {
            let n = c.path.rsplit('/').next().unwrap_or(&c.path).to_string();
            if !names.contains(&n) {
                names.push(n);
            }
        }
        let files = match names.len() {
            0 => return,
            1 | 2 => names.join(", "),
            n => format!("{n} files"),
        };
        let label = match ev.kind {
            Kind::Save => format!("Saved {files}"),
            Kind::External => format!("{files} changed outside the editor"),
            _ => return,
        };
        ev.end = Some(self.last_activity(id));
        if ev.label != label || ev.end != self.store.event(id).and_then(|e| e.end) {
            ev.label = label;
            self.store.upsert_event(ev);
        }
    }

    /// Record `rel` now holding `new` (with its bytes when known). Returns
    /// the event the change went into.
    fn record(&mut self, rel: &str, new: FileState, new_bytes: Option<&[u8]>, ts: i64, target: impl FnOnce(&mut Worker) -> u64) -> Option<u64> {
        let (before, approx) = match self.known.get(rel) {
            Some(s) => (s.clone(), false),
            None => self.pre_image(rel),
        };
        if before == new {
            self.known.insert(rel.to_string(), new);
            return None;
        }
        self.keep_copy(&before);
        let old_bytes = self.bytes_of(&before).unwrap_or_default();
        let counts = store::line_counts(&old_bytes, new_bytes.unwrap_or(&[]));
        let ev = target(self);
        self.store.add_change(ev, ts, rel, before, new.clone(), counts, approx);
        self.known.insert(rel.to_string(), new);
        self.touched.insert(rel.to_string());
        self.since_prune += 1;
        Some(ev)
    }

    fn notify(&self, ids: &HashSet<u64>) {
        let metas: Vec<EvMeta> = ids.iter().filter_map(|&id| self.store.meta(id)).collect();
        if !metas.is_empty() {
            self.send(TlEvent::Upsert(metas));
        }
    }

    fn run(mut self, rx: Receiver<Msg>) {
        self.prune();
        self.send(TlEvent::Loaded { events: self.store.all_meta() });
        let mut pending: VecDeque<Msg> = VecDeque::new();
        loop {
            let msg = match pending.pop_front() {
                Some(m) => m,
                None => match rx.recv() {
                    Ok(m) => m,
                    Err(_) => break,
                },
            };
            // While the playhead is dragged only the newest preview matters.
            if matches!(msg, Msg::Preview { .. }) {
                while let Ok(m) = rx.try_recv() {
                    pending.push_back(m);
                }
                if pending.iter().any(|m| matches!(m, Msg::Preview { .. })) {
                    continue;
                }
            }
            if matches!(msg, Msg::Stop) {
                break;
            }
            self.handle(msg);
            if self.since_prune > 500 {
                self.prune();
            }
        }
    }

    fn handle(&mut self, msg: Msg) {
        match msg {
            Msg::Stop => {}
            Msg::Upsert(ev) => {
                let id = ev.id;
                self.store.upsert_event(ev);
                self.notify(&[id].into_iter().collect());
            }
            Msg::Saved { path, bytes, ts, id } => {
                let Some(rel) = self.rel(&path) else { return };
                if bytes.len() as u64 > MAX_FILE_BYTES || !store::is_text(&bytes) {
                    return;
                }
                let h = self.store.put_blob(&bytes);
                let mut ids = HashSet::new();
                if let Some(ev) = self.record(&rel, FileState::Blob(h), Some(&bytes), ts, |w| w.merge_target(Kind::Save, ts, id, SAVE_MERGE_MS)) {
                    self.relabel(ev);
                    ids.insert(ev);
                }
                self.notify(&ids);
            }
            Msg::Observe { paths, ts } => {
                let mut ids = HashSet::new();
                let mut seen = HashSet::new();
                for (p, attr) in paths {
                    let Some(rel) = self.rel(&p) else { continue };
                    if !seen.insert(rel.clone()) || self.is_ignored(&rel) {
                        continue;
                    }
                    let Some((st, bytes)) = self.disk_state(&rel) else { continue };
                    if st == FileState::Absent && !self.known.contains_key(&rel) && !self.baseline.contains_key(&rel) {
                        // Something that came and went (an editor's temp file).
                        continue;
                    }
                    let ev = self.record(&rel, st, bytes.as_deref(), ts, |w| match attr {
                        Attr::Event(id) => {
                            if w.store.event(id).is_none() {
                                w.store.upsert_event(Event { id, ts, end: None, kind: Kind::External, label: "Change".into(), detail: String::new(), status: Status::None });
                            }
                            id
                        }
                        Attr::External => w.merge_target(Kind::External, ts, new_id(), EXTERNAL_MERGE_MS),
                    });
                    if let Some(ev) = ev {
                        self.relabel(ev);
                        ids.insert(ev);
                    }
                }
                self.notify(&ids);
            }
            Msg::Opened(path) => {
                let Some(rel) = self.rel(&path) else { return };
                if !self.known.contains_key(&rel) {
                    if let Some((st, _)) = self.disk_state(&rel) {
                        self.known.insert(rel, st);
                    }
                }
            }
            Msg::Baseline(files) => {
                if self.baseline_started {
                    return;
                }
                self.baseline_started = true;
                let (root, old, dir, me) = (self.root.clone(), self.baseline.clone(), self.store.dir.clone(), self.me.clone());
                let _ = std::thread::Builder::new().name("ide2-timeline-base".into()).spawn(move || baseline_scan(root, files, old, dir, me));
            }
            Msg::BaselineDone(entries) => self.baseline_done(entries),
            Msg::Preview { ts, focus, seq, open_tab } => {
                let p = self.preview(ts, focus, seq, open_tab);
                self.send(TlEvent::Preview(Box::new(p)));
            }
            Msg::FileDiff { path, ts } => {
                let Some(rel) = self.rel(&path) else { return };
                let name = rel.rsplit('/').next().unwrap_or(&rel).to_string();
                let then = self.store.state_at(&rel, ts).unwrap_or_else(|| self.known.get(&rel).cloned().unwrap_or(FileState::Unknown));
                let old = match &then {
                    FileState::Unknown => {
                        self.send(TlEvent::Message(format!("No copy of {name} from {} was recorded, so it can't be compared.", fmt_when(ts, now_ms()))));
                        return;
                    }
                    FileState::Absent => Vec::new(),
                    st => self.bytes_of(st).unwrap_or_default(),
                };
                let new = std::fs::read(self.root.join(&rel)).unwrap_or_default();
                let doc = crate::git::diff_doc_for_texts(&String::from_utf8_lossy(&old), &String::from_utf8_lossy(&new));
                let mut label = format!("Timeline: {name} at {} ↔ now", fmt_when(ts, now_ms()));
                if then == FileState::Absent {
                    label.push_str(" (did not exist then)");
                } else if self.store.approx_at(&rel, ts) {
                    label.push_str(" (from the last commit)");
                }
                self.send(TlEvent::FileDiff { path: self.root.join(&rel), label, doc });
            }
            Msg::Plan { ts, only } => {
                let only: Option<Vec<String>> = only.map(|v| v.iter().filter_map(|p| self.rel(p)).collect());
                let rows = self.rows(ts, only.as_deref(), true);
                let only = only.map(|v| v.iter().map(|r| self.root.join(r)).collect());
                self.send(TlEvent::Plan(Box::new(RestorePlan { ts, only, rows, dirty: Vec::new() })));
            }
            Msg::Restore { ts, only, id } => self.restore(ts, only, id),
            Msg::Compare { items, seq } => {
                let mut rows = Vec::new();
                for (path, ts) in items {
                    let Some(rel) = self.rel(&path) else { continue };
                    let row = self.rows(ts, Some(std::slice::from_ref(&rel)), false).into_iter().next();
                    rows.push((path, row));
                }
                self.send(TlEvent::Compared { seq, rows });
            }
        }
    }

    fn baseline_done(&mut self, entries: HashMap<String, BaseEntry>) {
        let history: HashMap<String, FileState> = self.store.latest();
        let ts = now_ms();
        let mut closed: Option<u64> = None;
        let mut ids = HashSet::new();
        let (files, skipped) = (entries.len(), entries.values().filter(|e| e.h.is_empty()).count());
        // Files the history knows that changed while the app was closed:
        // record that, or the next change would claim the wrong "before".
        let mut changed: Vec<(String, FileState)> = Vec::new();
        for (rel, e) in &entries {
            if e.h.is_empty() {
                continue;
            }
            let st = FileState::Blob(e.h.clone());
            match self.known.get(rel) {
                None => {
                    self.known.insert(rel.clone(), st);
                }
                Some(k) if *k != st && history.contains_key(rel) && !self.touched.contains(rel) => changed.push((rel.clone(), st)),
                _ => {}
            }
        }
        for (rel, st) in &history {
            if *st != FileState::Absent && !entries.contains_key(rel) && !self.touched.contains(rel) && !self.root.join(rel).exists() {
                changed.push((rel.clone(), FileState::Absent));
            }
        }
        changed.sort_by(|a, b| a.0.cmp(&b.0));
        self.baseline = entries;
        self.baseline_done = true;
        for (rel, st) in changed {
            let bytes = self.bytes_of(&st);
            let target = |w: &mut Worker| -> u64 {
                *closed.get_or_insert_with(|| {
                    let id = new_id();
                    w.store.upsert_event(Event { id, ts, end: None, kind: Kind::External, label: "Changed while ide2 was closed".into(), detail: "Found when the folder was opened".into(), status: Status::None });
                    id
                })
            };
            if let Some(ev) = self.record(&rel, st, bytes.as_deref(), ts, target) {
                ids.insert(ev);
            }
        }
        store::save_baseline(&self.store.dir, &self.baseline);
        self.notify(&ids);
        self.prune();
        self.send(TlEvent::Baseline { files, skipped });
    }

    fn prune(&mut self) {
        self.since_prune = 0;
        let keep: HashSet<String> = self.baseline.values().filter(|e| !e.h.is_empty() && !e.g).map(|e| e.h.clone()).collect();
        let dropped = self.store.prune(now_ms(), self.limits.max_age_ms, self.limits.max_bytes, &keep);
        if !dropped.is_empty() {
            self.send(TlEvent::Removed(dropped));
        }
    }

    fn counts(&mut self, a: &FileState, b: &FileState) -> (u32, u32) {
        let key = (a.code(), b.code());
        if let Some(&c) = self.counts.get(&key) {
            return c;
        }
        let x = self.bytes_of(a).unwrap_or_default();
        let y = self.bytes_of(b).unwrap_or_default();
        let c = store::line_counts(&x, &y);
        if self.counts.len() > 4096 {
            self.counts.clear();
        }
        self.counts.insert(key, c);
        c
    }

    /// Files that differ between `ts` and now. `exact`: compare with the
    /// files on disk (for a restore) rather than with the last recorded
    /// state (fast enough to redo while the playhead is dragged).
    fn rows(&mut self, ts: i64, only: Option<&[String]>, exact: bool) -> Vec<Row> {
        let plan = if exact {
            let mut cur = |p: &str| -> FileState {
                match self.disk_state_ro(p) {
                    Some(s) => s,
                    None => FileState::Unknown,
                }
            };
            self.store.plan(ts, only, &mut cur)
        } else {
            let known = &self.known;
            let mut cur = |p: &str| known.get(p).cloned().unwrap_or(FileState::Absent);
            self.store.plan(ts, only, &mut cur)
        };
        let mut rows = Vec::new();
        for it in plan {
            let what = match (&it.target, &it.current) {
                (FileState::Unknown, _) => What::Unknown,
                (FileState::Absent, _) => What::CreatedSince,
                (_, FileState::Absent) => What::DeletedSince,
                _ => What::Modified,
            };
            let (added, removed) = if what == What::Unknown { (0, 0) } else { self.counts(&it.target, &it.current) };
            rows.push(Row { path: it.path, what, added, removed, approx: it.approx });
        }
        rows
    }

    /// Like `disk_state` but only hashes (the snapshot is taken when the
    /// restore actually overwrites the file).
    fn disk_state_ro(&self, rel: &str) -> Option<FileState> {
        let abs = self.root.join(rel);
        match std::fs::symlink_metadata(&abs) {
            Err(_) => Some(FileState::Absent),
            Ok(m) if !m.is_file() => None,
            Ok(_) => std::fs::read(&abs).ok().map(|b| FileState::Blob(store::hash_bytes(&b))),
        }
    }

    fn preview(&mut self, ts: i64, focus: Option<PathBuf>, seq: u64, open_tab: bool) -> Preview {
        let rows = self.rows(ts, None, false);
        let focus = focus.and_then(|p| {
            let rel = self.rel(&p)?;
            let name = rel.rsplit('/').next().unwrap_or(&rel).to_string();
            let when = fmt_when(ts, now_ms());
            let then = self.store.state_at(&rel, ts);
            let now = self.known.get(&rel).cloned();
            let (doc, note, same) = match then {
                // The history never saw it change: it was as it is now.
                None => {
                    let cur = std::fs::read(self.root.join(&rel)).unwrap_or_default();
                    let t = String::from_utf8_lossy(&cur).to_string();
                    (crate::git::diff_doc_for_texts(&t, &t), format!("Preview of {name} as of {when} — unchanged since then (read-only)"), true)
                }
                Some(FileState::Unknown) => {
                    let text = format!("No copy of {name} from {when} was recorded.\n\nThe Timeline saw it change but had no earlier snapshot (the file was too big, binary, ignored, or changed before the workspace snapshot finished).\n");
                    (crate::git::diff_doc_for_texts(&text, &text), format!("Preview of {name} as of {when} — not available"), false)
                }
                Some(FileState::Absent) => {
                    let text = format!("{name} did not exist at {when}.\n");
                    (crate::git::diff_doc_for_texts(&text, &text), format!("Preview of {name} as of {when} — did not exist then"), false)
                }
                Some(st) => {
                    let old = String::from_utf8_lossy(&self.bytes_of(&st).unwrap_or_default()).to_string();
                    let cur = now.as_ref().and_then(|n| self.bytes_of(n)).map(|b| String::from_utf8_lossy(&b).to_string()).unwrap_or_default();
                    let same = now.as_ref() == Some(&st);
                    let full = crate::git::diff_doc_for_texts(&old, &cur);
                    // The past version only: lines added since are left
                    // out, lines changed or removed since are marked.
                    let mut doc = DiffDoc::default();
                    for (i, line) in full.text.lines().enumerate() {
                        if full.kinds.get(i) == Some(&1) {
                            continue;
                        }
                        doc.text.push_str(line);
                        doc.text.push('\n');
                        doc.kinds.push(full.kinds.get(i).copied().unwrap_or(0));
                        doc.old_no.push(full.old_no.get(i).copied().unwrap_or(0));
                        doc.new_no.push(full.new_no.get(i).copied().unwrap_or(0));
                    }
                    let note = if same {
                        format!("Preview of {name} as of {when} — same as now (read-only)")
                    } else {
                        format!("Preview of {name} as of {when} (read-only) · red: changed since")
                    };
                    (doc, note, same)
                }
            };
            Some(FocusDoc { path: self.root.join(&rel), doc, note, same })
        });
        Preview { seq, ts, rows, focus, open_tab }
    }

    fn restore(&mut self, ts: i64, only: Option<Vec<PathBuf>>, id: u64) {
        let only: Option<Vec<String>> = only.map(|v| v.iter().filter_map(|p| self.rel(p)).collect());
        let plan = {
            let mut cur = |p: &str| self.disk_state_ro(p).unwrap_or(FileState::Unknown);
            self.store.plan(ts, only.as_deref(), &mut cur)
        };
        let now = now_ms();
        let mut out = Restored { ts, ..Default::default() };
        let label = match only.as_deref() {
            Some([one]) => format!("Restored {} to {}", one.rsplit('/').next().unwrap_or(one), fmt_when(ts, now)),
            _ => format!("Restored workspace to {}", fmt_when(ts, now)),
        };
        let mut created = false;
        for it in plan {
            let abs = self.root.join(&it.path);
            if it.target == FileState::Unknown {
                out.skipped.push(it.path.clone());
                continue;
            }
            // Snapshot what is there now, so the restore can be undone.
            let Some((cur, cur_bytes)) = self.disk_state(&it.path) else {
                out.failed.push(format!("{} (not a text file of at most 2 MB)", it.path));
                continue;
            };
            let result = match &it.target {
                FileState::Absent => std::fs::remove_file(&abs).map(|_| None),
                st => match self.bytes_of(st) {
                    Some(b) => abs.parent().map(std::fs::create_dir_all).unwrap_or(Ok(())).and_then(|_| std::fs::write(&abs, &b)).map(|_| Some(b)),
                    None => Err(std::io::Error::other("its snapshot is missing")),
                },
            };
            match result {
                Ok(new_bytes) => {
                    if !created {
                        created = true;
                        self.store.upsert_event(Event { id, ts: now, end: None, kind: Kind::Restore, label: label.clone(), detail: format!("Back to {}", fmt_when(ts, now)), status: Status::Ok });
                    }
                    let counts = store::line_counts(cur_bytes.as_deref().unwrap_or(&[]), new_bytes.as_deref().unwrap_or(&[]));
                    self.store.add_change(id, now, &it.path, cur, it.target.clone(), counts, false);
                    self.known.insert(it.path.clone(), it.target.clone());
                    self.touched.insert(it.path.clone());
                    if it.target == FileState::Absent {
                        out.deleted.push(abs);
                    } else {
                        out.written.push(abs);
                    }
                }
                Err(e) => out.failed.push(format!("{}: {e}", it.path)),
            }
        }
        if created {
            self.notify(&[id].into_iter().collect());
        }
        self.send(TlEvent::Restored(Box::new(out)));
    }
}

// ---------------------------------------------------------------- UI state

struct Turn {
    id: u64,
    ev: Event,
    paths: HashSet<PathBuf>,
    tools: HashMap<String, PathBuf>,
    bash: bool,
    ended: Option<Instant>,
}

struct Running {
    id: u64,
    started: Instant,
    /// Its end finishes the event (not so for the program a debug
    /// session runs in a terminal: the session ends it).
    finish: bool,
}

/// The Timeline's state on the UI thread: the event list (a mirror of the
/// store's), the view, the playhead, and what is going on right now for
/// attribution.
pub struct Timeline {
    tx: Option<Sender<Msg>>,
    pub disabled: bool,
    pub events: Vec<EvMeta>,
    pub loaded: bool,
    /// `(files, skipped)` once the workspace snapshot is done.
    pub baseline: Option<(usize, usize)>,
    baseline_sent: bool,
    /// Visible time range: its length, and its right edge unless it
    /// follows "now".
    pub span: i64,
    pub view_end: i64,
    pub follow: bool,
    /// `None`: now.
    pub playhead: Option<i64>,
    pub dragging: bool,
    pub selected: Option<u64>,
    pub preview: Option<Preview>,
    preview_seq: u64,
    pub confirm: Option<RestorePlan>,
    pub busy: Option<String>,
    claude: Option<Turn>,
    /// The Claude turns of conversations not in front (`threads.rs`), by
    /// conversation: still attributed and finished as their own.
    claude_parked: HashMap<u64, Turn>,
    git: Option<(u64, Instant)>,
    running: HashMap<u32, Running>,
    just_done: Option<(u64, Instant)>,
    tasks: HashMap<u32, (u64, bool)>,
    debug: Option<Event>,
    /// Events this side created and still updates (commands, tasks…).
    owned: HashMap<u64, Event>,
    pub shell_seen: HashSet<u32>,
}

impl Default for Timeline {
    fn default() -> Self {
        Timeline {
            tx: None,
            disabled: false,
            events: Vec::new(),
            loaded: false,
            baseline: None,
            baseline_sent: false,
            span: 30 * 60_000,
            view_end: 0,
            follow: true,
            playhead: None,
            dragging: false,
            selected: None,
            preview: None,
            preview_seq: 0,
            confirm: None,
            busy: None,
            claude: None,
            claude_parked: HashMap::new(),
            git: None,
            running: HashMap::new(),
            just_done: None,
            tasks: HashMap::new(),
            debug: None,
            owned: HashMap::new(),
            shell_seen: HashSet::new(),
        }
    }
}

impl Drop for Timeline {
    fn drop(&mut self) {
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(Msg::Stop);
        }
    }
}

impl Timeline {
    fn send(&self, m: Msg) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(m);
        }
    }

    /// The visible range `(start, end)` in Unix ms.
    pub fn view(&self, now: i64) -> (i64, i64) {
        let end = if self.follow { now + self.span / 25 } else { self.view_end };
        (end - self.span, end)
    }

    pub fn index_of(&self, id: u64) -> Option<usize> {
        self.events.iter().position(|m| m.ev.id == id)
    }

    pub fn selected_meta(&self) -> Option<&EvMeta> {
        self.selected.and_then(|id| self.index_of(id)).map(|i| &self.events[i])
    }

    /// Where the playhead goes to show the workspace just after `m`.
    pub fn after_ts(m: &EvMeta) -> i64 {
        m.changes.iter().map(|c| c.ts).max().unwrap_or(m.ev.ts).max(m.ev.ts)
    }

    /// ... and just before it.
    pub fn before_ts(m: &EvMeta) -> i64 {
        m.changes.iter().map(|c| c.ts).min().unwrap_or(m.ev.ts).min(m.ev.ts) - 1
    }

    /// Files an event changed, once each, with its total line counts.
    pub fn event_files(m: &EvMeta) -> Vec<(String, u32, u32)> {
        let mut out: Vec<(String, u32, u32)> = Vec::new();
        for c in &m.changes {
            match out.iter_mut().find(|(p, _, _)| *p == c.path) {
                Some(e) => {
                    e.1 += c.added;
                    e.2 += c.removed;
                }
                None => out.push((c.path.clone(), c.added, c.removed)),
            }
        }
        out
    }

    fn upsert(&mut self, m: EvMeta) {
        match self.events.iter_mut().find(|e| e.ev.id == m.ev.id) {
            Some(e) => *e = m,
            None => {
                let at = self.events.partition_point(|e| (e.ev.ts, e.ev.id) < (m.ev.ts, m.ev.id));
                self.events.insert(at, m);
            }
        }
    }

    /// Who made a change the watcher reported.
    fn attribute(&self, p: &Path, now: Instant) -> Attr {
        for t in self.claude.iter().chain(self.claude_parked.values()) {
            let live = t.ended.is_none_or(|e| now.duration_since(e) < CLAUDE_GRACE);
            if live && (t.paths.contains(p) || t.bash) {
                return Attr::Event(t.id);
            }
        }
        if let Some((id, until)) = self.git {
            if now < until {
                return Attr::Event(id);
            }
        }
        if let Some(r) = self.running.values().filter(|r| now.duration_since(r.started) < COMMAND_CLAIM).max_by_key(|r| r.started) {
            return Attr::Event(r.id);
        }
        if let Some((id, at)) = self.just_done {
            if now.duration_since(at) < COMMAND_GRACE {
                return Attr::Event(id);
            }
        }
        Attr::External
    }
}

fn first_line(s: &str, max: usize) -> String {
    let l = s.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("").to_string();
    if l.chars().count() > max {
        format!("{}…", l.chars().take(max - 1).collect::<String>())
    } else {
        l
    }
}

// ---------------------------------------------------------------- App glue

impl App {
    fn timeline_limits(&self) -> Limits {
        Limits { max_age_ms: self.user_settings.timeline_retention_days.max(1) as i64 * 86_400_000, max_bytes: self.user_settings.timeline_max_mb.max(16) << 20 }
    }

    /// Start recording for the current workspace (at startup and when
    /// another folder is opened).
    pub(crate) fn timeline_start(&mut self) {
        self.tl = Timeline::default();
        SHELL_INTEGRATION.store(self.user_settings.timeline_shell_integration, Ordering::Relaxed);
        if !self.user_settings.timeline_enabled {
            self.tl.disabled = true;
            return;
        }
        let config = crate::settings::config_dir();
        let dir = store::workspace_dir(&config, &self.workspace_root);
        let (tx, rx) = crossbeam_channel::unbounded();
        let (root, proxy, me, limits) = (self.workspace_root.clone(), self.proxy.clone(), tx.clone(), self.timeline_limits());
        let spawned = std::thread::Builder::new().name("ide2-timeline".into()).spawn(move || {
            let store = Store::open(&dir);
            let known = store.latest();
            let baseline = store::load_baseline(&dir);
            let alt_root = std::fs::canonicalize(&root).ok().filter(|c| *c != root);
            let repo = git2::Repository::discover(&root).ok();
            let ignore = crate::scan::IgnoreCache::new(&root);
            let w = Worker {
                root,
                alt_root,
                config,
                store,
                repo,
                known,
                touched: HashSet::new(),
                baseline,
                baseline_started: false,
                baseline_done: false,
                ignore,
                ignored: HashMap::new(),
                proxy,
                me,
                limits,
                since_prune: 0,
                counts: HashMap::new(),
            };
            w.run(rx);
        });
        if spawned.is_ok() {
            self.tl.tx = Some(tx);
        }
        // The file list may already be there (another folder was opened).
        if !self.workspace_files.is_empty() {
            let files = self.workspace_files.clone();
            self.timeline_scanned(&files);
        }
    }

    /// A Timeline setting changed on the settings page: it applies now
    /// (shell integration to the next terminal; on / off and the limits by
    /// restarting the recorder, which prunes to the new limits at once).
    pub(crate) fn timeline_setting_changed(&mut self, id: &str) {
        if id == "timeline_shell_integration" {
            SHELL_INTEGRATION.store(self.user_settings.timeline_shell_integration, Ordering::Relaxed);
            return;
        }
        let visible = self.timeline_visible();
        self.timeline_go_now();
        self.timeline_start();
        if visible {
            self.timeline_shown();
        }
        self.request_redraw();
    }

    pub(crate) fn timeline_visible(&self) -> bool {
        self.terminal_visible && self.bottom_tab == BottomTab::Timeline
    }

    pub(crate) fn toggle_timeline(&mut self) {
        if self.timeline_visible() {
            self.terminal_visible = false;
            self.timeline_go_now();
        } else {
            self.terminal_visible = true;
            self.bottom_tab = BottomTab::Timeline;
            self.terminal_focused = false;
            self.timeline_shown();
        }
        self.request_redraw();
    }

    /// The strip was brought up: give it room for its lanes and lists (the
    /// panel only grows, and only in a window tall enough to spare it).
    pub(crate) fn timeline_shown(&mut self) {
        if let Some(r) = self.renderer.as_mut() {
            if r.terminal_panel_h < 300.0 && r.window_dims().1 >= 760.0 {
                r.set_terminal_h(300.0);
            }
        }
    }

    // ---- recording ----

    /// A file was written by the editor (save, autosave): its exact bytes.
    pub(crate) fn timeline_saved(&mut self, path: &Path, bytes: &[u8]) {
        if self.tl.tx.is_some() && bytes.len() as u64 <= MAX_FILE_BYTES {
            self.tl.send(Msg::Saved { path: path.to_path_buf(), bytes: bytes.to_vec(), ts: now_ms(), id: new_id() });
        }
    }

    /// The file watcher reported changes.
    pub(crate) fn timeline_fs_changed(&mut self, paths: &[PathBuf]) {
        if self.tl.tx.is_none() || paths.is_empty() {
            return;
        }
        let now = Instant::now();
        let paths: Vec<(PathBuf, Attr)> = paths.iter().map(|p| (p.clone(), self.tl.attribute(p, now))).collect();
        tracing::debug!("timeline: {} changed path(s), {:?} after the last command ended, attributed {:?}", paths.len(), self.tl.just_done.map(|(_, at)| now.duration_since(at)), paths.first().map(|p| p.1));
        self.tl.send(Msg::Observe { paths, ts: now_ms() });
    }

    /// The workspace file list is in: snapshot it (once per folder open).
    pub(crate) fn timeline_scanned(&mut self, files: &std::sync::Arc<Vec<PathBuf>>) {
        if self.tl.tx.is_some() && !self.tl.baseline_sent {
            self.tl.baseline_sent = true;
            self.tl.send(Msg::Baseline(files.clone()));
        }
    }

    /// The editor itself rewrote files on disk (a structural Replace All in
    /// files that are not open): record them now as one save event, with
    /// `what` as its detail, rather than letting the watcher report them
    /// as changed outside the editor.
    pub(crate) fn timeline_ide_wrote(&mut self, what: &str, paths: &[PathBuf]) {
        if self.tl.tx.is_none() || paths.is_empty() {
            return;
        }
        let (id, ts) = (new_id(), now_ms());
        self.tl.send(Msg::Upsert(Event { id, ts, end: None, kind: Kind::Save, label: "Saved".into(), detail: first_line(what, 120), status: Status::None }));
        self.tl.send(Msg::Observe { paths: paths.iter().map(|p| (p.clone(), Attr::Event(id))).collect(), ts });
    }

    /// A file was opened in the editor: its content is a pre-image.
    pub(crate) fn timeline_opened(&mut self, path: &Path) {
        self.tl.send(Msg::Opened(path.to_path_buf()));
    }

    fn timeline_upsert_owned(&mut self, ev: Event) {
        self.tl.owned.insert(ev.id, ev.clone());
        self.tl.send(Msg::Upsert(ev));
    }

    fn timeline_finish(&mut self, id: u64, status: Status, detail: Option<String>) {
        if let Some(mut ev) = self.tl.owned.remove(&id) {
            ev.status = status;
            ev.end = Some(now_ms());
            if let Some(d) = detail {
                ev.detail = d;
            }
            self.tl.send(Msg::Upsert(ev));
        }
    }

    /// A prompt went to Claude: its turn is one event, and the files its
    /// tools write are attributed to it.
    pub(crate) fn timeline_claude_turn(&mut self, prompt: &str) {
        if self.tl.tx.is_none() || prompt.trim_start().starts_with('/') {
            return;
        }
        if let Some(t) = self.tl.claude.take() {
            if t.ended.is_none() {
                self.timeline_finish(t.id, Status::None, None);
            }
        }
        let id = new_id();
        let ev = Event { id, ts: now_ms(), end: None, kind: Kind::Claude, label: first_line(prompt, 90), detail: "Claude Code".into(), status: Status::Running };
        self.timeline_upsert_owned(ev.clone());
        self.tl.claude = Some(Turn { id, ev, paths: HashSet::new(), tools: HashMap::new(), bash: false, ended: None });
    }

    /// Conversation `out` leaves the front and `into` comes to it: each
    /// keeps its own Claude turn (`threads.rs`).
    pub(crate) fn timeline_claude_switch(&mut self, out: u64, into: u64) {
        if let Some(t) = self.tl.claude.take() {
            self.tl.claude_parked.insert(out, t);
        }
        self.tl.claude = self.tl.claude_parked.remove(&into);
    }

    /// Conversation `conv` was closed while in the background: its turn
    /// ends as it stands.
    pub(crate) fn timeline_claude_forget(&mut self, conv: u64) {
        if let Some(t) = self.tl.claude_parked.remove(&conv) {
            if t.ended.is_none() {
                self.timeline_finish(t.id, Status::None, None);
            }
        }
    }

    /// The Timeline event of the Claude turn in progress (the edited-files
    /// bar collects the changes recorded under it).
    pub(crate) fn timeline_claude_turn_id(&self) -> Option<u64> {
        self.tl.claude.as_ref().filter(|t| t.ended.is_none()).map(|t| t.id)
    }

    /// Edited-files bar: how each `(file, moment)` differs now (answered
    /// as `TlEvent::Compared`). False when the Timeline is off.
    pub(crate) fn timeline_compare(&mut self, items: Vec<(PathBuf, i64)>, seq: u64) -> bool {
        if self.tl.tx.is_none() {
            return false;
        }
        self.tl.send(Msg::Compare { items, seq });
        true
    }

    /// Put one file back as it was at `ts`, without the confirmation (the
    /// edited-files bar's Reject); a Timeline event of its own, so it can be
    /// undone.
    pub(crate) fn timeline_restore_file(&mut self, path: PathBuf, ts: i64) {
        self.tl.send(Msg::Restore { ts, only: Some(vec![path]), id: new_id() });
    }

    /// Open a then ↔ now diff tab of one file.
    pub(crate) fn timeline_file_diff(&mut self, path: PathBuf, ts: i64) {
        self.tl.send(Msg::FileDiff { path, ts });
    }

    pub(crate) fn timeline_claude_tool(&mut self, tool_id: &str, name: &str, input: &serde_json::Value) {
        let root = self.workspace_root.clone();
        let Some(t) = self.tl.claude.as_mut().filter(|t| t.ended.is_none()) else { return };
        match name {
            "Edit" | "Write" | "MultiEdit" | "NotebookEdit" => {
                let Some(p) = input["file_path"].as_str().or_else(|| input["notebook_path"].as_str()) else { return };
                let p = if Path::new(p).is_absolute() { PathBuf::from(p) } else { root.join(p) };
                t.paths.insert(p.clone());
                t.tools.insert(tool_id.to_string(), p);
            }
            "Bash" => t.bash = true,
            _ => {}
        }
    }

    pub(crate) fn timeline_claude_tool_result(&mut self, tool_id: &str, is_error: bool) {
        let Some(t) = self.tl.claude.as_ref() else { return };
        if let (Some(p), false) = (t.tools.get(tool_id), is_error) {
            // Don't wait for the watcher: the file is written by now.
            let m = Msg::Observe { paths: vec![(p.clone(), Attr::Event(t.id))], ts: now_ms() };
            self.tl.send(m);
        }
    }

    pub(crate) fn timeline_claude_done(&mut self, error: Option<&str>) {
        let Some(t) = self.tl.claude.as_mut().filter(|t| t.ended.is_none()) else { return };
        t.ended = Some(Instant::now());
        let mut ev = t.ev.clone();
        ev.status = if error.is_some() { Status::Failed(-1) } else { Status::Ok };
        ev.end = Some(now_ms());
        if let Some(e) = error {
            ev.detail = first_line(e, 120);
        }
        self.tl.owned.remove(&ev.id);
        self.tl.send(Msg::Upsert(ev));
    }

    /// A git operation done through the IDE. `files`: it changes the work
    /// tree (checkout, pull, stash, discard), so the changes the watcher
    /// reports next are its doing.
    pub(crate) fn timeline_git(&mut self, label: String, files: bool) {
        if self.tl.tx.is_none() {
            return;
        }
        let id = new_id();
        self.tl.send(Msg::Upsert(Event { id, ts: now_ms(), end: None, kind: Kind::Git, label, detail: String::new(), status: Status::Ok }));
        if files {
            self.tl.git = Some((id, Instant::now() + GIT_GRACE));
        }
    }

    /// A task (or test run) started in its own terminal.
    pub(crate) fn timeline_task(&mut self, label: &str, line: &str) {
        if self.tl.tx.is_none() {
            return;
        }
        let Some(term) = self.terminals.iter().rev().find(|t| t.task.as_deref() == Some(label)).map(|t| t.session.id) else { return };
        let is_test = label.contains("test") || line.contains(" test") || line.contains("pytest");
        let id = new_id();
        let kind = if is_test { Kind::Test } else { Kind::Task };
        let ev = Event { id, ts: now_ms(), end: None, kind, label: label.to_string(), detail: line.to_string(), status: Status::Running };
        self.timeline_upsert_owned(ev);
        self.tl.tasks.insert(term, (id, false));
    }

    /// A shell integration mark from terminal `term`.
    pub(crate) fn timeline_shell_mark(&mut self, term: u32, mark: Mark) {
        self.tl.shell_seen.insert(term);
        if self.tl.tx.is_none() {
            return;
        }
        match mark {
            Mark::Exec(cmd) => {
                if let Some((id, started)) = self.tl.tasks.get_mut(&term).filter(|(_, s)| !*s) {
                    *started = true;
                    let id = *id;
                    self.tl.running.insert(term, Running { id, started: Instant::now(), finish: true });
                    return;
                }
                // The debugger started the program in a terminal: part of
                // the debug session, not a command of its own.
                let debug_term = self.terminals.iter().find(|t| t.session.id == term).and_then(|t| t.task.as_deref()).is_some_and(|l| l.starts_with("Debug: "));
                if let (true, Some(ev)) = (debug_term, self.tl.debug.as_ref()) {
                    let id = ev.id;
                    self.tl.running.insert(term, Running { id, started: Instant::now(), finish: false });
                    return;
                }
                let shell = self.terminals.iter().find(|t| t.session.id == term).map(|t| t.label()).unwrap_or_default();
                let id = new_id();
                let ev = Event { id, ts: now_ms(), end: None, kind: Kind::Terminal, label: first_line(&cmd, 120), detail: shell, status: Status::Running };
                self.timeline_upsert_owned(ev);
                self.tl.running.insert(term, Running { id, started: Instant::now(), finish: true });
            }
            Mark::Done(code) => {
                if let Some(r) = self.tl.running.remove(&term).filter(|r| r.finish) {
                    let st = match code {
                        Some(0) => Status::Ok,
                        Some(c) => Status::Failed(c),
                        None => Status::None,
                    };
                    self.tl.just_done = Some((r.id, Instant::now()));
                    self.timeline_finish(r.id, st, None);
                }
            }
        }
    }

    /// A terminal's shell exited: whatever it ran has ended.
    pub(crate) fn timeline_term_exited(&mut self, term: u32) {
        if let Some(r) = self.tl.running.remove(&term).filter(|r| r.finish) {
            self.timeline_finish(r.id, Status::None, Some("The terminal closed before it finished".into()));
        }
        if let Some((id, _)) = self.tl.tasks.remove(&term) {
            if self.tl.owned.contains_key(&id) {
                self.timeline_finish(id, Status::None, Some("Exit status unknown (no shell integration)".into()));
            }
        }
    }

    pub(crate) fn timeline_debug_started(&mut self, label: String) {
        if self.tl.tx.is_none() {
            return;
        }
        if let Some(ev) = self.tl.debug.take() {
            self.timeline_finish(ev.id, Status::Ok, None);
        }
        let ev = Event { id: new_id(), ts: now_ms(), end: None, kind: Kind::Debug, label: format!("Debug {label}"), detail: String::new(), status: Status::Running };
        self.tl.debug = Some(ev.clone());
        self.timeline_upsert_owned(ev);
    }

    pub(crate) fn timeline_debug_ended(&mut self, failed: Option<&str>) {
        if let Some(ev) = self.tl.debug.take() {
            match failed {
                Some(m) => self.timeline_finish(ev.id, Status::Failed(-1), Some(first_line(m, 120))),
                None => self.timeline_finish(ev.id, Status::Ok, None),
            }
        }
    }

    // ---- worker results ----

    pub(crate) fn timeline_on_event(&mut self, ev: TlEvent) {
        match ev {
            TlEvent::Loaded { events } => {
                let now = now_ms();
                // Show today's session: from the first event of the last
                // day (at least 10 minutes, at most a day).
                let first = events.iter().map(|m| m.ev.ts).filter(|&t| t > now - 86_400_000).min();
                if let Some(f) = first {
                    self.tl.span = (((now - f) as f64 * 1.15) as i64).clamp(10 * 60_000, 86_400_000);
                }
                self.tl.events = events;
                self.tl.loaded = true;
            }
            TlEvent::Upsert(metas) => {
                for m in metas {
                    self.tl.upsert(m);
                }
                if self.tl.playhead.is_some() && !self.tl.dragging {
                    self.timeline_request_preview(false);
                }
            }
            TlEvent::Removed(ids) => {
                self.tl.events.retain(|m| !ids.contains(&m.ev.id));
            }
            TlEvent::Preview(p) => {
                if p.seq == self.tl.preview_seq && self.tl.playhead.is_some() {
                    self.timeline_show_preview_tab(&p);
                    self.tl.preview = Some(*p);
                }
            }
            TlEvent::FileDiff { path, label, doc } => self.timeline_open_tab(path, label, doc, false, true),
            TlEvent::Plan(mut plan) => {
                if plan.rows.is_empty() {
                    self.toast(ToastKind::Info, format!("Nothing to restore: the workspace already matches {}", fmt_when(plan.ts, now_ms())));
                    return;
                }
                let root = self.workspace_root.clone();
                plan.dirty = plan
                    .rows
                    .iter()
                    .filter(|r| self.files.iter().any(|f| f.is_doc() && !f.untitled && f.editor.buffer.is_modified() && f.path == root.join(&r.path)))
                    .map(|r| r.path.clone())
                    .collect();
                self.tl.confirm = Some(*plan);
            }
            TlEvent::Restored(r) => self.timeline_restored(*r),
            TlEvent::Baseline { files, skipped } => self.tl.baseline = Some((files, skipped)),
            TlEvent::Shell { term, mark } => self.timeline_shell_mark(term, mark),
            TlEvent::Message(m) => self.toast(ToastKind::Info, m),
            TlEvent::Compared { seq, rows } => self.chat_edits_compared(seq, rows),
        }
        self.request_redraw();
    }

    fn timeline_restored(&mut self, r: Restored) {
        self.tl.busy = None;
        for p in &r.written {
            for i in 0..self.files.len() {
                let f = &self.files[i];
                if f.untitled || !f.is_doc() || &f.path != p {
                    continue;
                }
                let Ok((disk, _)) = crate::encoding::read_text_file(&f.path, Some(f.encoding)) else { continue };
                let f = &mut self.files[i];
                if !f.editor.buffer.matches_disk(&disk) {
                    let head = f.editor.buffer.selections.primary().head;
                    f.editor.buffer.reload_from_disk(&disk);
                    f.editor.move_cursor_to(head.min(f.editor.buffer.len_chars()));
                }
                f.editor.buffer.mark_saved();
            }
        }
        for p in &r.deleted {
            while let Some(i) = self.files.iter().position(|f| f.is_doc() && !f.untitled && &f.path == p) {
                self.files[i].editor.buffer.mark_saved();
                self.close_tab(i);
            }
        }
        self.sync_lsp_after_edit();
        self.sync_background_files();
        self.refresh_git_diff();
        self.refresh_workspace();
        if let Some(g) = self.git.as_ref() {
            g.refresh();
        }
        let n = r.written.len() + r.deleted.len();
        let when = fmt_when(r.ts, now_ms());
        let mut msg = if n == 0 { format!("Nothing was restored to {when}") } else { format!("Restored {n} file{} to {when}. Drag past the restore marker to undo it.", if n == 1 { "" } else { "s" }) };
        if !r.skipped.is_empty() {
            msg.push_str(&format!(" Not restored (no copy from then): {}.", r.skipped.join(", ")));
        }
        if !r.failed.is_empty() {
            msg.push_str(&format!(" Failed: {}.", r.failed.join("; ")));
        }
        self.toast(if r.failed.is_empty() && r.skipped.is_empty() { ToastKind::Success } else { ToastKind::Error }, msg);
        self.timeline_go_now();
    }

    // ---- tabs ----

    /// Open (or refresh) a read-only timeline tab: a then ↔ now diff, or
    /// the preview of the past.
    fn timeline_open_tab(&mut self, path: PathBuf, label: String, doc: DiffDoc, preview: bool, switch: bool) {
        let rel = path.strip_prefix(&self.workspace_root).unwrap_or(&path).to_string_lossy().to_string();
        let uri = format!("{}{}", if preview { PREVIEW_URI } else { DIFF_URI }, rel);
        let existing = if preview { self.files.iter().position(|f| f.uri.starts_with(PREVIEW_URI)) } else { self.files.iter().position(|f| f.uri == uri) };
        if let Some(i) = existing {
            let f = &mut self.files[i];
            let same = f.diff.as_ref().is_some_and(|d| d.doc.text == doc.text && d.doc.kinds == doc.kinds) && f.uri == uri;
            if !same {
                let head = f.editor.buffer.selections.primary().head;
                let top = f.editor.viewport;
                let mut buffer = ide_buffer::Buffer::from_text(f.editor.buffer.id, &doc.text);
                buffer.mark_saved();
                f.editor = ide_editor::Editor::new(buffer);
                f.editor.viewport = top;
                f.editor.move_cursor_to(head.min(f.editor.buffer.len_chars()));
            }
            f.path = path;
            f.uri = uri;
            f.diff = Some(DiffView { doc, staged: false, review: None, commit: Some(label) });
            // Drawn by `diff_tab.rs`: taken over again with the new texts.
            if !same {
                self.diff_tab_forget(i);
            }
            if switch {
                self.switch_tab(i);
                if !preview {
                    self.jump_to_first_change();
                }
            }
            self.request_redraw();
            return;
        }
        let id = self.next_buffer_id;
        self.next_buffer_id += 1;
        let mut f = OpenFile::new(path, doc.text.clone(), id);
        f.uri = uri;
        f.diff = Some(DiffView { doc, staged: false, review: None, commit: Some(label) });
        f.group = self.focused_group();
        self.files.push(f);
        self.active_idx = self.files.len() - 1;
        self.dismiss_overlays();
        self.on_active_file_changed();
        self.jump_to_first_change();
        self.request_redraw();
    }

    fn timeline_close_preview_tab(&mut self) {
        if let Some(i) = self.files.iter().position(|f| f.uri.starts_with(PREVIEW_URI)) {
            self.close_tab(i);
        }
    }

    fn timeline_show_preview_tab(&mut self, p: &Preview) {
        let Some(fd) = p.focus.as_ref() else { return };
        let exists = self.files.iter().any(|f| f.uri.starts_with(PREVIEW_URI));
        if exists || (p.open_tab && !fd.same) {
            self.timeline_open_tab(fd.path.clone(), fd.note.clone(), fd.doc.clone(), true, p.open_tab);
        }
    }

    /// The file the preview follows: the active document (or the file the
    /// preview tab already shows).
    fn timeline_focus(&self) -> Option<PathBuf> {
        let f = self.files.get(self.active_idx)?;
        if f.uri.starts_with(PREVIEW_URI) || f.uri.starts_with(DIFF_URI) || (f.is_doc() && !f.untitled) {
            return Some(f.path.clone());
        }
        None
    }

    fn timeline_request_preview(&mut self, open_tab: bool) {
        let Some(ts) = self.tl.playhead else { return };
        self.tl.preview_seq += 1;
        let m = Msg::Preview { ts, focus: self.timeline_focus(), seq: self.tl.preview_seq, open_tab };
        self.tl.send(m);
    }

    /// Back to the present: no playhead, no preview.
    pub(crate) fn timeline_go_now(&mut self) {
        self.tl.playhead = None;
        self.tl.preview = None;
        self.tl.preview_seq += 1;
        self.timeline_close_preview_tab();
        self.request_redraw();
    }

    pub(crate) fn timeline_set_playhead(&mut self, ts: i64, open_tab: bool) {
        let now = now_ms();
        if ts >= now {
            self.timeline_go_now();
            return;
        }
        self.tl.playhead = Some(ts);
        self.timeline_request_preview(open_tab);
        self.request_redraw();
    }

    // ---- input ----

    /// Time under window x on the axis drawn last frame.
    fn timeline_ts_at(&self, x: f32) -> Option<i64> {
        let (x0, x1) = self.renderer.as_ref()?.timeline_axis()?;
        let (start, end) = self.tl.view(now_ms());
        let t = ((x - x0) / (x1 - x0).max(1.0)).clamp(0.0, 1.0) as f64;
        Some(start + ((end - start) as f64 * t) as i64)
    }

    pub(crate) fn timeline_click(&mut self, hit: TlHit) {
        let now = now_ms();
        match hit {
            TlHit::Chip => self.toggle_timeline(),
            TlHit::Axis => {
                if let Some(ts) = self.mouse_pos.and_then(|(x, _)| self.timeline_ts_at(x)) {
                    self.tl.dragging = true;
                    self.timeline_set_playhead(ts, true);
                }
            }
            TlHit::Marker(i) => {
                if let Some(m) = self.tl.events.get(i as usize) {
                    let (id, ts) = (m.ev.id, Timeline::after_ts(m));
                    self.tl.selected = Some(id);
                    self.timeline_set_playhead(ts, false);
                }
            }
            TlHit::Cluster(a, b) => {
                let (a, b) = (a as usize, b as usize);
                if let (Some(x), Some(y)) = (self.tl.events.get(a), self.tl.events.get(b)) {
                    let (t0, t1) = (x.ev.ts, Timeline::after_ts(y).max(y.ev.end.unwrap_or(0)));
                    let span = ((t1 - t0) as f64 * 1.6) as i64;
                    self.tl.span = span.max(20_000);
                    self.tl.follow = false;
                    self.tl.view_end = (t0 + t1) / 2 + self.tl.span / 2;
                    if self.tl.view_end >= now {
                        self.tl.follow = true;
                    }
                }
            }
            TlHit::ZoomIn | TlHit::ZoomOut => {
                let f = if hit == TlHit::ZoomIn { 0.5 } else { 2.0 };
                let center = self.tl.playhead.unwrap_or(now);
                self.timeline_zoom(f, center);
            }
            TlHit::Fit => {
                // Every event in view, with a margin on both sides.
                let first = self.tl.events.first().map(|m| m.ev.ts).unwrap_or(now - 30 * 60_000);
                let last = self.tl.events.iter().map(|m| Timeline::after_ts(m).max(m.ev.end.unwrap_or(0))).max().unwrap_or(now).min(now);
                let range = (last - first).max(10_000);
                self.tl.span = (range as f64 * 1.16) as i64;
                self.tl.view_end = last + (range as f64 * 0.08) as i64;
                self.tl.follow = self.tl.view_end >= now;
            }
            TlHit::Now => {
                self.tl.follow = true;
                self.tl.dragging = false;
                self.timeline_go_now();
            }
            TlHit::Before | TlHit::After => {
                if let Some(m) = self.tl.selected_meta() {
                    let ts = if hit == TlHit::Before { Timeline::before_ts(m) } else { Timeline::after_ts(m) };
                    self.timeline_set_playhead(ts, true);
                }
            }
            TlHit::EventFile(i) => {
                let Some(m) = self.tl.selected_meta() else { return };
                let ts = Timeline::after_ts(m);
                if let Some((p, _, _)) = Timeline::event_files(m).get(i as usize) {
                    let path = self.workspace_root.join(p);
                    self.tl.send(Msg::FileDiff { path, ts });
                }
            }
            TlHit::PreviewFile(i) => {
                let (Some(ts), Some(p)) = (self.tl.playhead, self.tl.preview.as_ref()) else { return };
                if let Some(r) = p.rows.get(i as usize) {
                    let path = self.workspace_root.join(&r.path);
                    self.tl.send(Msg::FileDiff { path, ts });
                }
            }
            TlHit::RestoreFile(i) => {
                let (Some(ts), Some(p)) = (self.tl.playhead, self.tl.preview.as_ref()) else { return };
                if let Some(r) = p.rows.get(i as usize) {
                    let path = self.workspace_root.join(&r.path);
                    self.tl.send(Msg::Plan { ts, only: Some(vec![path]) });
                }
            }
            TlHit::RestoreAll => {
                if let Some(ts) = self.tl.playhead {
                    self.tl.send(Msg::Plan { ts, only: None });
                }
            }
            TlHit::ConfirmYes => self.timeline_confirm(true),
            TlHit::ConfirmNo => self.timeline_confirm(false),
        }
        self.request_redraw();
    }

    fn timeline_confirm(&mut self, yes: bool) {
        let Some(plan) = self.tl.confirm.take() else { return };
        if yes {
            self.tl.busy = Some("Restoring…".into());
            self.tl.send(Msg::Restore { ts: plan.ts, only: plan.only, id: new_id() });
        }
        self.request_redraw();
    }

    /// Keys while the restore confirmation is open: Enter restores, Esc
    /// cancels; everything else is swallowed.
    pub(crate) fn timeline_key(&mut self, ev: &crate::commands::KeyInput) -> bool {
        if self.tl.confirm.is_none() {
            return false;
        }
        if ev.state == winit::event::ElementState::Pressed {
            match &ev.logical_key {
                winit::keyboard::Key::Named(winit::keyboard::NamedKey::Enter) => self.timeline_confirm(true),
                winit::keyboard::Key::Named(winit::keyboard::NamedKey::Escape) => self.timeline_confirm(false),
                _ => {}
            }
        }
        true
    }

    pub(crate) fn timeline_drag_to(&mut self, x: f32) {
        if let Some(ts) = self.timeline_ts_at(x) {
            self.timeline_set_playhead(ts, true);
        }
    }

    pub(crate) fn timeline_release(&mut self) {
        self.tl.dragging = false;
    }

    fn timeline_zoom(&mut self, factor: f64, anchor: i64) {
        let now = now_ms();
        let (start, end) = self.tl.view(now);
        let span = ((self.tl.span as f64 * factor) as i64).clamp(10_000, 90 * 86_400_000);
        if self.tl.follow && factor < 1.0 && anchor >= now - (end - start) / 20 {
            self.tl.span = span;
            return;
        }
        // Keep `anchor` where it is on screen.
        let frac = ((anchor - start) as f64 / (end - start).max(1) as f64).clamp(0.0, 1.0);
        let new_start = anchor - (span as f64 * frac) as i64;
        self.tl.span = span;
        self.tl.view_end = new_start + span;
        self.tl.follow = self.tl.view_end >= now;
    }

    /// Wheel over the strip: zoom around the pointer; sideways (or with
    /// Shift) pans.
    pub(crate) fn timeline_wheel(&mut self, delta: winit::event::MouseScrollDelta) -> bool {
        if !self.timeline_visible() {
            return false;
        }
        let Some((mx, my)) = self.mouse_pos else { return false };
        if !self.renderer.as_ref().is_some_and(|r| r.timeline_over_axis(mx, my)) {
            return false;
        }
        let (dx, dy) = match delta {
            winit::event::MouseScrollDelta::LineDelta(x, y) => (x * 40.0, y * 40.0),
            winit::event::MouseScrollDelta::PixelDelta(p) => (p.x as f32, p.y as f32),
        };
        let (dx, dy) = if self.modifiers.shift_key() { (dy, 0.0) } else { (dx, dy) };
        let now = now_ms();
        if dx.abs() > dy.abs() {
            let (x0, x1) = self.renderer.as_ref().and_then(|r| r.timeline_axis()).unwrap_or((0.0, 1.0));
            let (start, end) = self.tl.view(now);
            let shift = ((end - start) as f64 * (dx as f64 / (x1 - x0).max(1.0) as f64)) as i64;
            self.tl.view_end = end - shift;
            self.tl.follow = self.tl.view_end >= now;
        } else if dy.abs() >= 1.0 {
            let anchor = self.timeline_ts_at(mx).unwrap_or(now);
            self.timeline_zoom(if dy > 0.0 { 0.8 } else { 1.25 }, anchor);
        }
        self.request_redraw();
        true
    }

    // ---- harness ----

    /// `cmd timeline:…` hooks: `claude:FILE` (a simulated Claude turn that
    /// appends a line to FILE), `before:N` / `after:N` / `select:N` (event N,
    /// 1-based from the oldest, negative from the newest), `diff:N:FILE`,
    /// `restore` / `restorefile:FILE` (to the playhead, confirmation
    /// included), `now`, `span:SECONDS`, `fit`, `cat:FILE` (print a file
    /// as it is on disk).
    pub(crate) fn timeline_test_hook(&mut self, rest: &str) {
        let (verb, arg) = rest.split_once(':').unwrap_or((rest, ""));
        let pick = |tl: &Timeline, s: &str| -> Option<usize> {
            let n: i64 = s.split(':').next()?.parse().ok()?;
            let len = tl.events.len() as i64;
            let i = if n < 0 { len + n } else { n - 1 };
            (0..len).contains(&i).then_some(i as usize)
        };
        match verb {
            "claude" => {
                let path = self.workspace_root.join(arg);
                let prompt = format!("Add a note to {arg} (simulated turn)");
                self.timeline_claude_turn(&prompt);
                self.chat.messages.push(crate::ai::ChatMessage { role: crate::ai::ChatRole::User, content: prompt });
                let proxy = self.proxy.clone();
                std::thread::spawn(move || {
                    let id = format!("sim-{}", new_id());
                    let input = serde_json::json!({"file_path": path.to_string_lossy(), "old_string": "", "new_string": "# note added by Claude\n"});
                    let _ = proxy.send_event(UserEvent::ClaudeTool { id: id.clone(), name: "Edit".into(), input });
                    std::thread::sleep(Duration::from_millis(150));
                    // As the CLI does: it writes the file itself.
                    let mut text = std::fs::read_to_string(&path).unwrap_or_default();
                    text.push_str("# note added by Claude\n");
                    let _ = std::fs::write(&path, text);
                    std::thread::sleep(Duration::from_millis(60));
                    let _ = proxy.send_event(UserEvent::ClaudeToolResult { id, output: "The file has been updated.".into(), is_error: false });
                    std::thread::sleep(Duration::from_millis(300));
                    let _ = proxy.send_event(UserEvent::ClaudeTurnDone { turns: 1, duration_ms: 510, cost_usd: 0.0, error: None });
                });
            }
            "before" | "after" | "select" => {
                if let Some(i) = pick(&self.tl, arg) {
                    let m = &self.tl.events[i];
                    let (id, b, a) = (m.ev.id, Timeline::before_ts(m), Timeline::after_ts(m));
                    self.tl.selected = Some(id);
                    match verb {
                        "before" => self.timeline_set_playhead(b, true),
                        "after" => self.timeline_set_playhead(a, true),
                        _ => {}
                    }
                }
            }
            "diff" => {
                if let (Some(i), Some((_, file))) = (pick(&self.tl, arg), arg.split_once(':')) {
                    let ts = Timeline::after_ts(&self.tl.events[i]);
                    let path = self.workspace_root.join(file);
                    self.tl.send(Msg::FileDiff { path, ts });
                }
            }
            "restore" => self.timeline_click(TlHit::RestoreAll),
            "restorefile" => {
                if let Some(ts) = self.tl.playhead {
                    let path = self.workspace_root.join(arg);
                    self.tl.send(Msg::Plan { ts, only: Some(vec![path]) });
                }
            }
            "hover" => {
                // Put the pointer on a strip zone (`hover:Marker(2)`).
                let hit = self.renderer.as_ref().and_then(|r| r.debug_zones().into_iter().rev().find(|z| z.4.contains(arg) && z.4.starts_with("Timeline(")));
                match hit {
                    Some((x, y, w, h, _)) => self.on_cursor_moved(x + w * 0.5, y + h * 0.5),
                    None => eprintln!("SCRIPT ! no timeline zone {arg:?}"),
                }
            }
            "cat" => {
                let p = self.workspace_root.join(arg);
                match std::fs::read_to_string(&p) {
                    Ok(t) => eprintln!("STATE timeline cat {arg}: {t:?}"),
                    Err(_) => eprintln!("STATE timeline cat {arg}: <missing>"),
                }
            }
            "now" => self.timeline_click(TlHit::Now),
            "fit" => self.timeline_click(TlHit::Fit),
            "span" => {
                if let Ok(s) = arg.parse::<i64>() {
                    self.tl.span = s * 1000;
                    self.tl.follow = true;
                }
            }
            _ => eprintln!("SCRIPT ! unknown timeline hook {rest:?}"),
        }
        self.request_redraw();
    }

    /// `STATE timeline…` lines for `dump`.
    pub(crate) fn timeline_state_lines(&self) -> Vec<String> {
        let t = &self.tl;
        let now = now_ms();
        let mut out = Vec::new();
        let mut kinds: Vec<(Kind, usize)> = Vec::new();
        for m in &t.events {
            match kinds.iter_mut().find(|(k, _)| *k == m.ev.kind) {
                Some(e) => e.1 += 1,
                None => kinds.push((m.ev.kind, 1)),
            }
        }
        let rows: Vec<String> = t
            .preview
            .as_ref()
            .map(|p| p.rows.iter().map(|r| format!("{} {:?} +{} -{}{}", r.path, r.what, r.added, r.removed, if r.approx { " approx" } else { "" })).collect())
            .unwrap_or_default();
        out.push(format!(
            "STATE timeline: on={} visible={} loaded={} events={} kinds=[{}] baseline={:?} playhead={} selected={:?} dragging={} differ=[{}] preview_tab={:?} confirm={:?} busy={:?} shell_marks={:?} span_s={} follow={}",
            !t.disabled && t.tx.is_some(),
            self.timeline_visible(),
            t.loaded,
            t.events.len(),
            kinds.iter().map(|(k, n)| format!("{}:{n}", k.code())).collect::<Vec<_>>().join(","),
            t.baseline,
            t.playhead.map(|p| fmt_when(p, now)).unwrap_or_else(|| "now".into()),
            t.selected_meta().map(|m| m.ev.label.clone()),
            t.dragging,
            rows.join(", "),
            self.files.iter().find(|f| f.uri.starts_with(PREVIEW_URI)).map(|f| (f.path.file_name().map(|n| n.to_string_lossy().to_string()), f.diff.as_ref().and_then(|d| d.commit.clone()))),
            t.confirm.as_ref().map(|c| (c.rows.iter().map(|r| format!("{} {:?}", r.path, r.what)).collect::<Vec<_>>(), c.dirty.clone())),
            t.busy,
            t.shell_seen,
            t.span / 1000,
            t.follow,
        ));
        let n = t.events.len();
        for (i, m) in t.events.iter().enumerate().skip(n.saturating_sub(14)) {
            let files: Vec<String> = Timeline::event_files(m).iter().map(|(p, a, r)| format!("{p} +{a} -{r}")).collect();
            out.push(format!(
                "STATE timeline ev[{}]: {} {} {:?} status={:?}{} files=[{}]",
                i + 1,
                m.ev.kind.code(),
                fmt_when(m.ev.ts, now),
                m.ev.label,
                m.ev.status,
                m.ev.end.map(|e| format!(" took={}", fmt_duration(e - m.ev.ts))).unwrap_or_default(),
                files.join(", ")
            ));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_marks_survive_split_reads_and_ignore_other_sequences() {
        let mut m = ShellMarks::default();
        let mut got = Vec::new();
        got.extend(m.feed(b"\x1b]0;title\x07hello \x1b]633;E;cargo te"));
        got.extend(m.feed(b"st -p app\x07output\r\n\x1b[1;31mred\x1b[0m"));
        got.extend(m.feed(b"\x1b]133;D;101\x1b\\$ \x1b]133;D\x07"));
        assert_eq!(got, vec![Mark::Exec("cargo test -p app".into()), Mark::Done(Some(101)), Mark::Done(None)]);
    }

    #[test]
    fn attribution_prefers_claude_paths_then_git_then_commands() {
        let mut t = Timeline::default();
        let now = Instant::now();
        let p = PathBuf::from("/w/a.py");
        let q = PathBuf::from("/w/b.py");
        assert_eq!(t.attribute(&p, now), Attr::External);
        t.claude = Some(Turn { id: 7, ev: Event { id: 7, ts: 0, end: None, kind: Kind::Claude, label: String::new(), detail: String::new(), status: Status::Running }, paths: [p.clone()].into_iter().collect(), tools: HashMap::new(), bash: false, ended: None });
        t.running.insert(1, Running { id: 9, started: now, finish: true });
        assert_eq!(t.attribute(&p, now), Attr::Event(7));
        // Not a file Claude's tools named: the running command's.
        assert_eq!(t.attribute(&q, now), Attr::Event(9));
        t.git = Some((8, now + Duration::from_secs(1)));
        assert_eq!(t.attribute(&q, now), Attr::Event(8));
        // After the grace periods, it's an outside change.
        t.claude.as_mut().unwrap().ended = Some(now);
        let later = now + Duration::from_secs(200);
        assert_eq!(t.attribute(&p, later), Attr::External);
    }

    #[test]
    fn local_time_labels() {
        let now = now_ms();
        assert_eq!(fmt_day(now, now), "Today");
        assert_eq!(fmt_day(now - 86_400_000, now), "Yesterday");
        assert_eq!(fmt_clock(midnight(now), false), "00:00");
        assert!(midnight(now) <= now && now - midnight(now) < 86_400_000 + 3_600_000);
        assert_eq!(fmt_duration(1500), "1.5 s");
        assert_eq!(fmt_duration(125_000), "2m 05s");
        let a = new_id();
        let b = new_id();
        assert!(b > a);
    }
}
