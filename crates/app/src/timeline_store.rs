//! The Timeline's history for one workspace, on disk under
//! `<config>/timeline/<workspace hash>/`:
//!
//! * `events.jsonl` — an append-only log. `{"t":"e",…}` lines create or
//!   update an event (later lines win field by field); `{"t":"c",…}` lines
//!   are file changes, each naming its event, the file (workspace-relative)
//!   and its content before and after as a snapshot hash (`-` = the file did
//!   not exist, `?` = nothing is known about it).
//! * `blobs/ab/cdef…` — content-addressed snapshots. The hash is git's blob
//!   id (SHA-1 of `blob <len>\0<bytes>`), so a file that is committed can be
//!   read back from the repository instead of being stored twice.
//! * `baseline.json` — what each workspace file held when the folder was
//!   last opened (size, mtime, hash): the "before" of a file's first change,
//!   even one never opened in the editor.
//!
//! Everything here is plain data and file IO; the worker thread that owns a
//! `Store` lives in `timeline.rs`. Change timestamps are strictly increasing,
//! so "the workspace at time T" is unambiguous: every change with
//! `ts <= T` has happened, none after it has.

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// What a file held at some moment.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum FileState {
    /// The file did not exist.
    Absent,
    /// Nothing is known (the change was recorded without a copy from before).
    Unknown,
    /// Its bytes, by snapshot hash.
    Blob(String),
}

impl FileState {
    pub fn code(&self) -> String {
        match self {
            FileState::Absent => "-".into(),
            FileState::Unknown => "?".into(),
            FileState::Blob(h) => h.clone(),
        }
    }
    pub fn parse(s: &str) -> FileState {
        match s {
            "-" => FileState::Absent,
            "?" | "" => FileState::Unknown,
            h => FileState::Blob(h.to_string()),
        }
    }
    pub fn hash(&self) -> Option<&str> {
        match self {
            FileState::Blob(h) => Some(h),
            _ => None,
        }
    }
}

/// What kind of moment an event is. Decides its lane, icon and colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Save,
    Claude,
    External,
    Terminal,
    Task,
    Test,
    Debug,
    Git,
    Restore,
}

impl Kind {
    pub fn code(self) -> &'static str {
        match self {
            Kind::Save => "save",
            Kind::Claude => "claude",
            Kind::External => "external",
            Kind::Terminal => "terminal",
            Kind::Task => "task",
            Kind::Test => "test",
            Kind::Debug => "debug",
            Kind::Git => "git",
            Kind::Restore => "restore",
        }
    }
    pub fn parse(s: &str) -> Kind {
        match s {
            "save" => Kind::Save,
            "claude" => Kind::Claude,
            "terminal" => Kind::Terminal,
            "task" => Kind::Task,
            "test" => Kind::Test,
            "debug" => Kind::Debug,
            "git" => Kind::Git,
            "restore" => Kind::Restore,
            _ => Kind::External,
        }
    }
    /// Lane on the strip: 0 files (saves, outside changes, restores),
    /// 1 Claude, 2 runs (terminal, tasks, tests, debugging), 3 git.
    pub fn lane(self) -> usize {
        match self {
            Kind::Save | Kind::External | Kind::Restore => 0,
            Kind::Claude => 1,
            Kind::Terminal | Kind::Task | Kind::Test | Kind::Debug => 2,
            Kind::Git => 3,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Kind::Save => "Save",
            Kind::Claude => "Claude",
            Kind::External => "Outside change",
            Kind::Terminal => "Terminal",
            Kind::Task => "Task",
            Kind::Test => "Tests",
            Kind::Debug => "Debug session",
            Kind::Git => "Git",
            Kind::Restore => "Restore",
        }
    }
}

/// How a command, task, test run or debug session went.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Status {
    #[default]
    None,
    Running,
    Ok,
    /// Exit status (or -1 when it failed without one).
    Failed(i32),
}

impl Status {
    fn code(self) -> String {
        match self {
            Status::None => String::new(),
            Status::Running => "run".into(),
            Status::Ok => "ok".into(),
            Status::Failed(c) => format!("fail:{c}"),
        }
    }
    fn parse(s: &str) -> Status {
        match s {
            "run" => Status::Running,
            "ok" => Status::Ok,
            "" => Status::None,
            s => Status::Failed(s.strip_prefix("fail:").and_then(|c| c.parse().ok()).unwrap_or(-1)),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Event {
    pub id: u64,
    /// Unix milliseconds.
    pub ts: i64,
    /// When a span (Claude turn, task, debug session) ended.
    pub end: Option<i64>,
    pub kind: Kind,
    pub label: String,
    pub detail: String,
    pub status: Status,
}

#[derive(Clone, Debug)]
pub struct Change {
    pub ev: u64,
    pub seq: u64,
    pub ts: i64,
    /// Workspace-relative, `/`-separated.
    pub path: String,
    pub before: FileState,
    pub after: FileState,
    /// Lines added / removed by this change.
    pub added: u32,
    pub removed: u32,
    /// `before` came from git's HEAD, not from a copy taken at the time:
    /// edits made before this change that were never committed are not in it.
    pub approx: bool,
}

/// An event with its file changes (what the UI draws).
#[derive(Clone, Debug)]
pub struct EvMeta {
    pub ev: Event,
    pub changes: Vec<Change>,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "t")]
enum Rec {
    #[serde(rename = "e")]
    Ev {
        id: u64,
        ts: i64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        end: Option<i64>,
        k: String,
        l: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        d: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        s: String,
    },
    #[serde(rename = "c")]
    Ch {
        ev: u64,
        q: u64,
        ts: i64,
        p: String,
        b: String,
        a: String,
        #[serde(default)]
        ad: u32,
        #[serde(default)]
        rm: u32,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        ap: bool,
    },
}

/// Git's blob id for `bytes`, as hex.
pub fn hash_bytes(bytes: &[u8]) -> String {
    git2::Oid::hash_object(git2::ObjectType::Blob, bytes).map(|o| o.to_string()).unwrap_or_default()
}

/// Text, as far as the timeline is concerned: no NUL in the first 8 KB.
pub fn is_text(bytes: &[u8]) -> bool {
    !bytes[..bytes.len().min(8000)].contains(&0)
}

/// Lines added and removed going from `old` to `new`.
pub fn line_counts(old: &[u8], new: &[u8]) -> (u32, u32) {
    if old == new {
        return (0, 0);
    }
    let mut opts = git2::DiffOptions::new();
    opts.context_lines(0);
    match git2::Patch::from_buffers(old, None, new, None, Some(&mut opts)) {
        Ok(p) => p.line_stats().map(|(_, a, d)| (a as u32, d as u32)).unwrap_or((0, 0)),
        Err(_) => (0, 0),
    }
}

/// A file whose state at the target moment differs from now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanItem {
    pub path: String,
    pub target: FileState,
    pub current: FileState,
    /// `target` is git's HEAD, standing in for a copy never taken.
    pub approx: bool,
}

pub struct Store {
    pub dir: PathBuf,
    /// In creation order.
    pub events: Vec<Event>,
    /// In `seq` (and therefore `ts`) order.
    pub changes: Vec<Change>,
    next_seq: u64,
    last_ts: i64,
    log: Option<std::fs::File>,
}

impl Store {
    /// Open (creating it if needed) the store in `dir` and read its log.
    /// A damaged last line (the app died mid-write) is skipped.
    pub fn open(dir: &Path) -> Store {
        let _ = std::fs::create_dir_all(dir.join("blobs"));
        let mut s = Store { dir: dir.to_path_buf(), events: Vec::new(), changes: Vec::new(), next_seq: 1, last_ts: 0, log: None };
        if let Ok(text) = std::fs::read_to_string(dir.join("events.jsonl")) {
            for line in text.lines() {
                if let Ok(rec) = serde_json::from_str::<Rec>(line) {
                    s.apply(rec);
                }
            }
        }
        s.changes.sort_by_key(|c| c.seq);
        s.log = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("events.jsonl")).ok();
        s
    }

    /// A handle that only reads and writes snapshots (for the baseline
    /// thread): no log is read or appended to.
    pub fn blobs_only(dir: &Path) -> Store {
        Store { dir: dir.to_path_buf(), events: Vec::new(), changes: Vec::new(), next_seq: 1, last_ts: 0, log: None }
    }

    fn apply(&mut self, rec: Rec) {
        match rec {
            Rec::Ev { id, ts, end, k, l, d, s } => {
                let (kind, status) = (Kind::parse(&k), Status::parse(&s));
                match self.events.iter_mut().find(|e| e.id == id) {
                    Some(e) => {
                        e.ts = ts;
                        e.end = end.or(e.end);
                        e.kind = kind;
                        e.label = l;
                        e.detail = d;
                        e.status = status;
                    }
                    None => self.events.push(Event { id, ts, end, kind, label: l, detail: d, status }),
                }
            }
            Rec::Ch { ev, q, ts, p, b, a, ad, rm, ap } => {
                self.next_seq = self.next_seq.max(q + 1);
                self.last_ts = self.last_ts.max(ts);
                self.changes.push(Change { ev, seq: q, ts, path: p, before: FileState::parse(&b), after: FileState::parse(&a), added: ad, removed: rm, approx: ap });
            }
        }
    }

    fn append(&mut self, rec: &Rec) {
        if let (Some(f), Ok(line)) = (self.log.as_mut(), serde_json::to_string(rec)) {
            let _ = f.write_all(format!("{line}\n").as_bytes());
        }
    }

    fn ev_rec(e: &Event) -> Rec {
        Rec::Ev { id: e.id, ts: e.ts, end: e.end, k: e.kind.code().into(), l: e.label.clone(), d: e.detail.clone(), s: e.status.code() }
    }

    fn ch_rec(c: &Change) -> Rec {
        Rec::Ch { ev: c.ev, q: c.seq, ts: c.ts, p: c.path.clone(), b: c.before.code(), a: c.after.code(), ad: c.added, rm: c.removed, ap: c.approx }
    }

    pub fn event(&self, id: u64) -> Option<&Event> {
        self.events.iter().find(|e| e.id == id)
    }

    /// Create or replace an event (and log it).
    pub fn upsert_event(&mut self, ev: Event) {
        self.append(&Self::ev_rec(&ev));
        match self.events.iter_mut().find(|e| e.id == ev.id) {
            Some(e) => *e = ev,
            None => self.events.push(ev),
        }
    }

    /// Record a change. Its time is moved just past the previous change's
    /// when they would tie, so every change has a moment of its own.
    pub fn add_change(&mut self, ev: u64, ts: i64, path: &str, before: FileState, after: FileState, counts: (u32, u32), approx: bool) -> Change {
        let ts = ts.max(self.last_ts + 1);
        self.last_ts = ts;
        let c = Change { ev, seq: self.next_seq, ts, path: path.to_string(), before, after, added: counts.0, removed: counts.1, approx };
        self.next_seq += 1;
        self.append(&Self::ch_rec(&c));
        self.changes.push(c.clone());
        c
    }

    pub fn meta(&self, id: u64) -> Option<EvMeta> {
        let ev = self.event(id)?.clone();
        let changes = self.changes.iter().filter(|c| c.ev == id).cloned().collect();
        Some(EvMeta { ev, changes })
    }

    pub fn all_meta(&self) -> Vec<EvMeta> {
        let mut by_ev: HashMap<u64, Vec<Change>> = HashMap::new();
        for c in &self.changes {
            by_ev.entry(c.ev).or_default().push(c.clone());
        }
        let mut out: Vec<EvMeta> = self.events.iter().map(|e| EvMeta { ev: e.clone(), changes: by_ev.remove(&e.id).unwrap_or_default() }).collect();
        out.sort_by_key(|m| (m.ev.ts, m.ev.id));
        out
    }

    /// The latest recorded state of every file the history mentions.
    pub fn latest(&self) -> HashMap<String, FileState> {
        let mut m = HashMap::new();
        for c in &self.changes {
            m.insert(c.path.clone(), c.after.clone());
        }
        m
    }

    /// What `path` held at time `ts`: the result of its last change at or
    /// before `ts`, else what its first later change started from. `None`
    /// when the history never saw the file change.
    pub fn state_at(&self, path: &str, ts: i64) -> Option<FileState> {
        let mut first_after: Option<&Change> = None;
        let mut last_before: Option<&Change> = None;
        for c in self.changes.iter().filter(|c| c.path == path) {
            if c.ts <= ts {
                last_before = Some(c);
            } else if first_after.is_none() {
                first_after = Some(c);
            }
        }
        match (last_before, first_after) {
            (Some(c), _) => Some(c.after.clone()),
            (None, Some(c)) => Some(c.before.clone()),
            (None, None) => None,
        }
    }

    /// Whether the pre-image `state_at(path, ts)` relies on came from git's
    /// HEAD rather than a copy taken at the time.
    pub fn approx_at(&self, path: &str, ts: i64) -> bool {
        let mut cs = self.changes.iter().filter(|c| c.path == path);
        !cs.clone().any(|c| c.ts <= ts) && cs.find(|c| c.ts > ts).is_some_and(|c| c.approx)
    }

    /// Every file that would change if the workspace went back to `ts`
    /// (`only`: just these files). `current` is what each file holds now.
    /// One pass over the history, then a binary search per file: cheap
    /// enough to redo on every move of the playhead.
    pub fn plan(&self, ts: i64, only: Option<&[String]>, current: &mut dyn FnMut(&str) -> FileState) -> Vec<PlanItem> {
        let mut by_path: HashMap<&str, Vec<&Change>> = HashMap::new();
        for c in &self.changes {
            if only.is_some_and(|o| !o.iter().any(|p| p == &c.path)) {
                continue;
            }
            by_path.entry(c.path.as_str()).or_default().push(c);
        }
        let mut paths: Vec<&str> = by_path.keys().copied().collect();
        paths.sort_unstable();
        let mut out = Vec::new();
        for p in paths {
            let cs = &by_path[p];
            // `changes` is in time order, so each file's list is too.
            let i = cs.partition_point(|c| c.ts <= ts);
            let (target, approx) = if i > 0 { (cs[i - 1].after.clone(), false) } else { (cs[0].before.clone(), cs[0].approx) };
            let cur = current(p);
            if target != cur {
                out.push(PlanItem { path: p.to_string(), target, current: cur, approx });
            }
        }
        out
    }

    // ---- snapshots ----

    pub fn blob_path(&self, hash: &str) -> PathBuf {
        let (a, b) = hash.split_at(2.min(hash.len()));
        self.dir.join("blobs").join(a).join(b)
    }

    pub fn has_blob(&self, hash: &str) -> bool {
        hash.len() > 2 && self.blob_path(hash).exists()
    }

    /// Store `bytes` (once per content); returns their hash.
    pub fn put_blob(&self, bytes: &[u8]) -> String {
        let h = hash_bytes(bytes);
        self.put_blob_as(&h, bytes);
        h
    }

    pub fn put_blob_as(&self, hash: &str, bytes: &[u8]) {
        if hash.len() <= 2 || self.has_blob(hash) {
            return;
        }
        let p = self.blob_path(hash);
        if let Some(d) = p.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        // Written aside and renamed: a crash never leaves half a snapshot
        // under its hash.
        let tmp = p.with_extension("tmp");
        if std::fs::write(&tmp, bytes).is_ok() {
            let _ = std::fs::rename(&tmp, &p);
        }
    }

    pub fn get_blob(&self, hash: &str) -> Option<Vec<u8>> {
        if hash.len() <= 2 {
            return None;
        }
        std::fs::read(self.blob_path(hash)).ok()
    }

    fn blobs(&self) -> Vec<(String, u64)> {
        let mut out = Vec::new();
        let Ok(rd) = std::fs::read_dir(self.dir.join("blobs")) else { return out };
        for d in rd.flatten() {
            let a = d.file_name().to_string_lossy().to_string();
            let Ok(inner) = std::fs::read_dir(d.path()) else { continue };
            for f in inner.flatten() {
                let b = f.file_name().to_string_lossy().to_string();
                if b.ends_with(".tmp") {
                    continue;
                }
                out.push((format!("{a}{b}"), f.metadata().map(|m| m.len()).unwrap_or(0)));
            }
        }
        out
    }

    /// Drop events older than `max_age_ms` and, while the store is bigger
    /// than `max_bytes`, the oldest remaining ones; then delete snapshots
    /// nothing refers to (`keep`: also referenced, by the baseline). The
    /// log is rewritten when anything went. Returns the ids dropped.
    pub fn prune(&mut self, now_ms: i64, max_age_ms: i64, max_bytes: u64, keep: &HashSet<String>) -> Vec<u64> {
        let mut dropped: Vec<u64> = self.events.iter().filter(|e| e.ts.max(e.end.unwrap_or(0)) < now_ms - max_age_ms).map(|e| e.id).collect();
        let blob_sizes: HashMap<String, u64> = self.blobs().into_iter().collect();
        let log_bytes = std::fs::metadata(self.dir.join("events.jsonl")).map(|m| m.len()).unwrap_or(0);
        let referenced = |changes: &[Change], skip: &HashSet<u64>| -> HashSet<String> {
            let mut r: HashSet<String> = keep.clone();
            for c in changes.iter().filter(|c| !skip.contains(&c.ev)) {
                for s in [&c.before, &c.after] {
                    if let FileState::Blob(h) = s {
                        r.insert(h.clone());
                    }
                }
            }
            r
        };
        let mut gone: HashSet<u64> = dropped.iter().copied().collect();
        // The history's own size: snapshots the workspace baseline keeps
        // (`keep`) stay whatever is dropped, so they don't count — counted,
        // a workspace with more untracked text than the limit had all its
        // history but the newest event deleted at every prune, for nothing.
        let size_of = |refs: &HashSet<String>| -> u64 { refs.iter().filter(|h| !keep.contains(*h)).filter_map(|h| blob_sizes.get(h)).sum::<u64>() + log_bytes };
        let mut refs = referenced(&self.changes, &gone);
        if size_of(&refs) > max_bytes {
            // Oldest first, until it fits (keeping at least the newest event).
            let mut order: Vec<&Event> = self.events.iter().filter(|e| !gone.contains(&e.id)).collect();
            order.sort_by_key(|e| e.ts);
            let n = order.len();
            for e in order.into_iter().take(n.saturating_sub(1)) {
                gone.insert(e.id);
                dropped.push(e.id);
                refs = referenced(&self.changes, &gone);
                if size_of(&refs) <= max_bytes {
                    break;
                }
            }
        }
        if !dropped.is_empty() {
            self.events.retain(|e| !gone.contains(&e.id));
            self.changes.retain(|c| !gone.contains(&c.ev));
            self.rewrite_log();
        }
        for (h, _) in blob_sizes {
            if !refs.contains(&h) {
                let _ = std::fs::remove_file(self.blob_path(&h));
            }
        }
        dropped
    }

    /// Write the log afresh from memory (after pruning).
    fn rewrite_log(&mut self) {
        let mut text = String::new();
        for e in &self.events {
            if let Ok(l) = serde_json::to_string(&Self::ev_rec(e)) {
                text.push_str(&l);
                text.push('\n');
            }
        }
        for c in &self.changes {
            if let Ok(l) = serde_json::to_string(&Self::ch_rec(c)) {
                text.push_str(&l);
                text.push('\n');
            }
        }
        let path = self.dir.join("events.jsonl");
        let tmp = self.dir.join("events.jsonl.tmp");
        self.log = None;
        if std::fs::write(&tmp, text).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        }
        self.log = std::fs::OpenOptions::new().create(true).append(true).open(&path).ok();
    }
}

/// One baseline entry: a workspace file as it was when the folder opened.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct BaseEntry {
    /// Size in bytes and modification time (ns), to skip re-reading files
    /// that have not changed since the last time.
    pub s: u64,
    pub m: u128,
    /// Snapshot hash; empty when the file was skipped (too big, binary).
    pub h: String,
    /// The repository holds this content (no copy of our own needed).
    #[serde(default)]
    pub g: bool,
}

pub fn load_baseline(dir: &Path) -> HashMap<String, BaseEntry> {
    std::fs::read_to_string(dir.join("baseline.json")).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

pub fn save_baseline(dir: &Path, b: &HashMap<String, BaseEntry>) {
    if let Ok(t) = serde_json::to_string(b) {
        let tmp = dir.join("baseline.json.tmp");
        if std::fs::write(&tmp, t).is_ok() {
            let _ = std::fs::rename(&tmp, dir.join("baseline.json"));
        }
    }
}

/// Where a workspace's history lives: a folder named after a hash of its
/// path (and the path's last component, for people looking in there).
pub fn workspace_dir(config: &Path, root: &Path) -> PathBuf {
    let key = hash_bytes(root.to_string_lossy().as_bytes());
    let name = root.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let safe: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).take(32).collect();
    config.join("timeline").join(format!("{}-{}", safe, &key[..12.min(key.len())]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("ide2-tl-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    fn ev(id: u64, ts: i64, kind: Kind) -> Event {
        Event { id, ts, end: None, kind, label: format!("e{id}"), detail: String::new(), status: Status::None }
    }

    #[test]
    fn changes_are_ordered_and_survive_reopening() {
        let d = tmp("order");
        let mut s = Store::open(&d);
        let h1 = s.put_blob(b"one\n");
        let h2 = s.put_blob(b"two\n");
        s.upsert_event(ev(1, 1000, Kind::Save));
        let a = s.add_change(1, 1000, "a.txt", FileState::Absent, FileState::Blob(h1.clone()), (1, 0), false);
        // Same millisecond: pushed just after.
        let b = s.add_change(1, 1000, "a.txt", FileState::Blob(h1.clone()), FileState::Blob(h2.clone()), (1, 1), false);
        assert!(b.ts > a.ts && b.seq > a.seq);
        s.upsert_event(Event { status: Status::Ok, label: "renamed".into(), ..ev(1, 1000, Kind::Save) });
        drop(s);
        let s = Store::open(&d);
        assert_eq!(s.events.len(), 1);
        assert_eq!(s.events[0].label, "renamed");
        assert_eq!(s.events[0].status, Status::Ok);
        assert_eq!(s.changes.len(), 2);
        assert_eq!(s.state_at("a.txt", 999), Some(FileState::Absent));
        assert_eq!(s.state_at("a.txt", a.ts), Some(FileState::Blob(h1.clone())));
        assert_eq!(s.state_at("a.txt", b.ts), Some(FileState::Blob(h2.clone())));
        assert_eq!(s.state_at("b.txt", b.ts), None);
        assert_eq!(s.get_blob(&h1).as_deref(), Some(&b"one\n"[..]));
        // Later changes continue the sequence.
        let mut s = s;
        let c = s.add_change(1, 10, "a.txt", FileState::Blob(h2), FileState::Absent, (0, 1), false);
        assert!(c.ts > b.ts && c.seq == b.seq + 1);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn snapshots_are_deduplicated_by_content() {
        let d = tmp("dedup");
        let s = Store::open(&d);
        let a = s.put_blob(b"same text\n");
        let b = s.put_blob(b"same text\n");
        assert_eq!(a, b);
        assert_eq!(a, hash_bytes(b"same text\n"));
        // Git's own id for the content.
        assert_eq!(hash_bytes(b""), "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391");
        assert_eq!(s.blobs().len(), 1);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_damaged_last_line_is_skipped() {
        let d = tmp("damaged");
        let mut s = Store::open(&d);
        s.upsert_event(ev(7, 5, Kind::External));
        drop(s);
        let mut f = std::fs::OpenOptions::new().append(true).open(d.join("events.jsonl")).unwrap();
        f.write_all(b"{\"t\":\"c\",\"ev\":7,\"q\":").unwrap();
        drop(f);
        let s = Store::open(&d);
        assert_eq!(s.events.len(), 1);
        assert!(s.changes.is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn restore_plan_lists_what_differs_and_unknowns() {
        let d = tmp("plan");
        let mut s = Store::open(&d);
        let (v1, v2, v3) = (s.put_blob(b"v1\n"), s.put_blob(b"v2\n"), s.put_blob(b"v3\n"));
        s.upsert_event(ev(1, 100, Kind::Save));
        let c1 = s.add_change(1, 100, "a", FileState::Blob(v1.clone()), FileState::Blob(v2.clone()), (1, 1), false);
        s.upsert_event(ev(2, 200, Kind::Claude));
        let c2 = s.add_change(2, 200, "a", FileState::Blob(v2.clone()), FileState::Blob(v3.clone()), (1, 1), false);
        s.add_change(2, 201, "new.txt", FileState::Absent, FileState::Blob(v1.clone()), (1, 0), false);
        s.upsert_event(ev(3, 300, Kind::External));
        s.add_change(3, 300, "mystery", FileState::Unknown, FileState::Blob(v2.clone()), (0, 0), false);
        let now: HashMap<String, FileState> = s.latest();
        let mut cur = |p: &str| now.get(p).cloned().unwrap_or(FileState::Absent);
        // Back to before Claude's turn: `a` goes to v2, `new.txt` goes away,
        // `mystery` can't be put back.
        let plan = s.plan(c2.ts - 1, None, &mut cur);
        assert_eq!(plan.len(), 3);
        assert_eq!(plan[0], PlanItem { path: "a".into(), target: FileState::Blob(v2.clone()), current: FileState::Blob(v3.clone()), approx: false });
        assert_eq!(plan[1].path, "mystery");
        assert_eq!(plan[1].target, FileState::Unknown);
        assert_eq!(plan[2], PlanItem { path: "new.txt".into(), target: FileState::Absent, current: FileState::Blob(v1.clone()), approx: false });
        // Before everything: `a` back to v1 (its pre-image).
        let plan = s.plan(c1.ts - 1, Some(&["a".to_string()]), &mut cur);
        assert_eq!(plan, vec![PlanItem { path: "a".into(), target: FileState::Blob(v1.clone()), current: FileState::Blob(v3.clone()), approx: false }]);
        // Now: nothing differs.
        assert!(s.plan(i64::MAX, None, &mut cur).is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_pre_image_from_git_head_is_marked_approximate() {
        let d = tmp("approx");
        let mut s = Store::open(&d);
        let (head, v2) = (s.put_blob(b"committed\n"), s.put_blob(b"changed\n"));
        s.upsert_event(ev(1, 100, Kind::External));
        let c = s.add_change(1, 100, "a", FileState::Blob(head.clone()), FileState::Blob(v2), (1, 1), true);
        let now = s.latest();
        let mut cur = |p: &str| now.get(p).cloned().unwrap_or(FileState::Absent);
        let plan = s.plan(c.ts - 1, None, &mut cur);
        assert_eq!(plan.len(), 1);
        assert!(plan[0].approx && plan[0].target == FileState::Blob(head));
        assert!(s.approx_at("a", c.ts - 1) && !s.approx_at("a", c.ts));
        assert!(s.plan(c.ts, None, &mut cur).is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_restore_can_be_undone_by_going_forward() {
        let d = tmp("undo");
        let mut s = Store::open(&d);
        let (v1, v2) = (s.put_blob(b"v1\n"), s.put_blob(b"v2\n"));
        s.upsert_event(ev(1, 100, Kind::Claude));
        let c = s.add_change(1, 100, "a", FileState::Blob(v1.clone()), FileState::Blob(v2.clone()), (1, 1), false);
        // Restore to before Claude: recorded as a change of its own.
        s.upsert_event(ev(2, 500, Kind::Restore));
        let r = s.add_change(2, 500, "a", FileState::Blob(v2.clone()), FileState::Blob(v1.clone()), (1, 1), false);
        let now = s.latest();
        assert_eq!(now["a"], FileState::Blob(v1.clone()));
        let mut cur = |p: &str| now.get(p).cloned().unwrap_or(FileState::Absent);
        // Just before the restore, the workspace had Claude's version.
        let plan = s.plan(r.ts - 1, None, &mut cur);
        assert_eq!(plan, vec![PlanItem { path: "a".into(), target: FileState::Blob(v2), current: FileState::Blob(v1.clone()), approx: false }]);
        assert!(c.ts < r.ts);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn pruning_drops_old_events_and_unreferenced_snapshots() {
        let d = tmp("prune");
        let mut s = Store::open(&d);
        let day = 86_400_000;
        let now = 100 * day;
        let old = s.put_blob(&vec![b'o'; 5000]);
        let mid = s.put_blob(&vec![b'm'; 5000]);
        let new = s.put_blob(&vec![b'n'; 5000]);
        let stray = s.put_blob(b"nobody refers to this");
        let kept = s.put_blob(b"the baseline does");
        s.upsert_event(ev(1, now - 40 * day, Kind::Save));
        s.add_change(1, now - 40 * day, "a", FileState::Absent, FileState::Blob(old.clone()), (1, 0), false);
        s.upsert_event(ev(2, now - 2 * day, Kind::Save));
        s.add_change(2, now - 2 * day, "b", FileState::Absent, FileState::Blob(mid.clone()), (1, 0), false);
        s.upsert_event(ev(3, now - day, Kind::Save));
        s.add_change(3, now - day, "c", FileState::Absent, FileState::Blob(new.clone()), (1, 0), false);
        let keep: HashSet<String> = [kept.clone()].into_iter().collect();
        // By age: the 40-day-old event goes, with its snapshot.
        let dropped = s.prune(now, 30 * day, u64::MAX, &keep);
        assert_eq!(dropped, vec![1]);
        assert!(!s.has_blob(&old) && !s.has_blob(&stray));
        assert!(s.has_blob(&mid) && s.has_blob(&new) && s.has_blob(&kept));
        // By size: the oldest remaining goes until it fits.
        let dropped = s.prune(now, 30 * day, 8000, &keep);
        assert_eq!(dropped, vec![2]);
        assert!(!s.has_blob(&mid) && s.has_blob(&new));
        // The rewritten log reads back the same.
        let s2 = Store::open(&d);
        assert_eq!(s2.events.iter().map(|e| e.id).collect::<Vec<_>>(), vec![3]);
        assert_eq!(s2.changes.len(), 1);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_big_baseline_does_not_count_against_the_history_limit() {
        let d = tmp("prune-baseline");
        let mut s = Store::open(&d);
        let day = 86_400_000;
        let now = 100 * day;
        // The workspace snapshot alone is over the limit.
        let base = s.put_blob(&vec![b'w'; 20_000]);
        let a = s.put_blob(b"v1");
        let b = s.put_blob(b"v2");
        s.upsert_event(ev(1, now - 3000, Kind::Save));
        s.add_change(1, now - 3000, "small", FileState::Blob(base.clone()), FileState::Blob(a.clone()), (1, 1), false);
        s.upsert_event(ev(2, now - 1000, Kind::Save));
        s.add_change(2, now - 1000, "small", FileState::Blob(a.clone()), FileState::Blob(b.clone()), (1, 1), false);
        let keep: HashSet<String> = [base.clone()].into_iter().collect();
        let dropped = s.prune(now, 30 * day, 10_000, &keep);
        assert!(dropped.is_empty(), "history dropped although only the baseline is big: {dropped:?}");
        assert!(s.has_blob(&base) && s.has_blob(&a) && s.has_blob(&b));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn line_counts_and_text_detection() {
        assert_eq!(line_counts(b"a\nb\nc\n", b"a\nB\nc\nd\n"), (2, 1));
        assert_eq!(line_counts(b"x\n", b"x\n"), (0, 0));
        assert!(is_text(b"hello"));
        assert!(!is_text(b"PNG\0\x01"));
        let p = workspace_dir(Path::new("/cfg"), Path::new("/Users/me/my proj"));
        assert!(p.starts_with("/cfg/timeline"));
        assert!(p.file_name().unwrap().to_string_lossy().starts_with("my_proj-"));
    }
}
