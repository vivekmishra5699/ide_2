//! The Claude panel's History: every conversation the CLI has stored for
//! this project (or, with "All projects", for any), newest first, with its
//! date, project and first prompt; a search box that filters by title and
//! first prompt at once and by the conversations' whole text as a worker
//! reads them; open (resume as a live conversation) and delete (moved to
//! the Trash, after a confirmation in the row). Conversations started in a
//! terminal are listed too — they are the same files.

use std::collections::HashSet;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use serde_json::Value;
use winit::keyboard::{Key, NamedKey};

use crate::commands::KeyInput;
use crate::field::{FieldEvent, FieldState};
use crate::threads::ThreadsHit;
use crate::{claude_cli, App, ToastKind, UserEvent};

/// Conversations listed at most (newest first).
const MAX: usize = 400;
/// What is read of each end of a file for its title and first prompt.
const CHUNK: u64 = 96 * 1024;

/// One stored conversation.
#[derive(Clone, Debug)]
pub struct Entry {
    pub id: String,
    pub path: PathBuf,
    /// The CLI's own title, else the last or first prompt.
    pub title: String,
    pub first: String,
    /// Last written, ms since the epoch.
    pub modified: i64,
    /// The folder it ran in (from the file), and that folder's name.
    pub cwd: Option<PathBuf>,
    pub project: String,
    pub size: u64,
}

#[derive(Clone, Debug)]
pub enum HistoryEvent {
    Listed { seq: u64, entries: Vec<Entry> },
    /// Conversations whose text holds the query.
    Hits { seq: u64, ids: Vec<String>, done: bool },
}

/// The History view in the panel.
#[derive(Default)]
pub struct HistoryView {
    pub all: bool,
    pub query: String,
    pub field: FieldState,
    pub entries: Vec<Entry>,
    pub loading: bool,
    seq: u64,
    search_seq: u64,
    /// Found by the content search, and whether it is still reading.
    pub hits: HashSet<String>,
    pub searching: bool,
    /// Selected row (of `shown`).
    pub sel: usize,
    /// The row asking "Delete?": its conversation id.
    pub confirm: Option<String>,
    /// First row shown.
    pub scroll: usize,
    /// Conversations open in the panel now (said in their rows).
    pub open: HashSet<String>,
}

impl HistoryView {
    /// Indices of the entries the query keeps: title, first prompt and
    /// project at once, the text once the search has read it.
    pub fn shown(&self) -> Vec<usize> {
        let q = self.query.trim().to_lowercase();
        self.entries
            .iter()
            .enumerate()
            .filter(|(_, e)| q.is_empty() || e.title.to_lowercase().contains(&q) || e.first.to_lowercase().contains(&q) || (self.all && e.project.to_lowercase().contains(&q)) || self.hits.contains(&e.id))
            .map(|(i, _)| i)
            .collect()
    }

    /// Found in the text only (said in the row).
    pub fn text_only(&self, e: &Entry) -> bool {
        let q = self.query.trim().to_lowercase();
        !q.is_empty() && self.hits.contains(&e.id) && !e.title.to_lowercase().contains(&q) && !e.first.to_lowercase().contains(&q)
    }
}

// ---------------------------------------------------------------- reading

/// The folders to list: this project's, or every project's.
pub fn dirs_for(workspace: &Path, all: bool) -> Vec<PathBuf> {
    if !all {
        return claude_cli::session_dirs(workspace);
    }
    let Some(base) = claude_cli::projects_base() else { return Vec::new() };
    let Ok(rd) = std::fs::read_dir(&base) else { return Vec::new() };
    rd.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect()
}

/// The stored conversations in `dirs`, newest first.
pub fn scan(dirs: &[PathBuf], max: usize) -> Vec<Entry> {
    let mut files: Vec<(PathBuf, std::time::SystemTime, u64)> = Vec::new();
    for dir in dirs {
        let Ok(rd) = std::fs::read_dir(dir) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().and_then(|x| x.to_str()) != Some("jsonl") {
                continue;
            }
            if let Ok(m) = e.metadata() {
                files.push((p, m.modified().unwrap_or(std::time::UNIX_EPOCH), m.len()));
            }
        }
    }
    files.sort_by(|a, b| b.1.cmp(&a.1));
    let mut out = Vec::new();
    for (path, modified, size) in files.into_iter().take(max * 2) {
        if let Some(e) = read_entry(&path, modified, size) {
            out.push(e);
            if out.len() >= max {
                break;
            }
        }
    }
    out
}

fn read_entry(path: &Path, modified: std::time::SystemTime, size: u64) -> Option<Entry> {
    let id = path.file_stem()?.to_str()?.to_string();
    let mut f = std::fs::File::open(path).ok()?;
    let mut head = Vec::new();
    let _ = std::io::Read::by_ref(&mut f).take(CHUNK).read_to_end(&mut head);
    let mut first = String::new();
    let mut cwd: Option<PathBuf> = None;
    for line in String::from_utf8_lossy(&head).lines() {
        if cwd.is_none() && line.contains("\"cwd\"") {
            if let Ok(v) = serde_json::from_str::<Value>(line) {
                cwd = v["cwd"].as_str().filter(|c| !c.is_empty()).map(PathBuf::from);
            }
        }
        if first.is_empty() && line.contains("\"type\":\"user\"") {
            if let Ok(v) = serde_json::from_str::<Value>(line) {
                if v["type"] == "user" && v["isSidechain"] != true && v["isMeta"] != true {
                    let t = claude_cli::typed_text(&v["message"]["content"]);
                    first = claude_cli::strip_ide_context(&t).trim().to_string();
                }
            }
        }
        if !first.is_empty() && cwd.is_some() {
            break;
        }
    }
    let mut title = String::new();
    if size > CHUNK {
        let mut tail = Vec::new();
        if f.seek(SeekFrom::Start(size.saturating_sub(CHUNK))).is_ok() {
            let _ = std::io::Read::by_ref(&mut f).take(CHUNK).read_to_end(&mut tail);
        }
        title = title_in(&String::from_utf8_lossy(&tail));
    }
    if title.is_empty() {
        title = title_in(&String::from_utf8_lossy(&head));
    }
    if title.is_empty() {
        title = first.clone();
    }
    if title.is_empty() {
        return None; // nothing was ever said in it
    }
    let one_line = |s: &str, n: usize| -> String { s.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("").chars().take(n).collect() };
    let project = match &cwd {
        Some(c) => c.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| c.to_string_lossy().into_owned()),
        None => path.parent().and_then(|d| d.file_name()).map(|n| n.to_string_lossy().trim_start_matches('-').to_string()).unwrap_or_default(),
    };
    Some(Entry {
        id,
        path: path.to_path_buf(),
        title: one_line(&title, 120),
        first: one_line(&first, 200),
        modified: modified.duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0),
        cwd,
        project,
        size,
    })
}

/// The CLI's title for a conversation (generated title, summary, else the
/// last prompt), from the end of its file.
fn title_in(text: &str) -> String {
    let mut last_prompt = String::new();
    for line in text.lines().rev() {
        if !(line.contains("\"ai-title\"") || line.contains("\"last-prompt\"") || line.contains("\"summary\"")) {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        match v["type"].as_str() {
            Some("ai-title") => {
                if let Some(t) = v["aiTitle"].as_str().filter(|t| !t.trim().is_empty()) {
                    return t.trim().to_string();
                }
            }
            Some("summary") => {
                if let Some(t) = v["summary"].as_str().filter(|t| !t.trim().is_empty()) {
                    return t.trim().to_string();
                }
            }
            Some("last-prompt") if last_prompt.is_empty() => {
                last_prompt = v["lastPrompt"].as_str().map(|t| claude_cli::strip_ide_context(t).trim().to_string()).unwrap_or_default();
            }
            _ => {}
        }
    }
    last_prompt
}

/// Whether `path` holds `query` (ASCII case folded), read in pieces.
pub fn file_contains(path: &Path, query: &[u8]) -> bool {
    if query.is_empty() {
        return true;
    }
    let Ok(mut f) = std::fs::File::open(path) else { return false };
    let mut buf = vec![0u8; 256 * 1024];
    let keep = query.len() - 1;
    let mut carry: Vec<u8> = Vec::new();
    loop {
        let n = match f.read(&mut buf) {
            Ok(0) | Err(_) => return false,
            Ok(n) => n,
        };
        let mut hay = std::mem::take(&mut carry);
        hay.extend(buf[..n].iter().map(|b| b.to_ascii_lowercase()));
        if hay.windows(query.len()).any(|w| w == query) {
            return true;
        }
        let from = hay.len().saturating_sub(keep);
        carry = hay[from..].to_vec();
    }
}

// ---------------------------------------------------------------- App glue

impl App {
    /// Open History (the clock in the panel's header, `/resume`).
    pub(crate) fn history_open(&mut self) {
        self.chat.menu = None;
        self.chat.threads_ui.find = None;
        self.chat.threads_ui.rename = None;
        let mut v = HistoryView::default();
        if let Some(old) = &self.chat.threads_ui.history {
            v.all = old.all;
        }
        self.chat.threads_ui.history = Some(v);
        self.chat.visible = true;
        self.chat.focused = true;
        self.sync_right_layout();
        self.history_list();
    }

    fn history_list(&mut self) {
        let Some(v) = self.chat.threads_ui.history.as_mut() else { return };
        v.seq = SEARCH_GEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        v.loading = true;
        v.hits.clear();
        let (seq, all) = (v.seq, v.all);
        let dirs = dirs_for(&self.workspace_root, all);
        let proxy = self.proxy.clone();
        let _ = std::thread::Builder::new().name("ide2-claude-history".into()).spawn(move || {
            let entries = scan(&dirs, MAX);
            let _ = proxy.send_event(UserEvent::ThreadsHistory(HistoryEvent::Listed { seq, entries }));
        });
        self.request_redraw();
    }

    /// Read the listed conversations' text for the query (3 characters or
    /// more), newest first; matches arrive in batches.
    fn history_search(&mut self) {
        let Some(v) = self.chat.threads_ui.history.as_mut() else { return };
        v.search_seq = SEARCH_GEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        v.hits.clear();
        v.sel = 0;
        v.scroll = 0;
        let q = v.query.trim().to_ascii_lowercase();
        if q.chars().count() < 3 || v.entries.is_empty() {
            v.searching = false;
            return;
        }
        v.searching = true;
        let seq = v.search_seq;
        let files: Vec<(String, PathBuf)> = v.entries.iter().map(|e| (e.id.clone(), e.path.clone())).collect();
        let proxy = self.proxy.clone();
        let _ = std::thread::Builder::new().name("ide2-claude-history-search".into()).spawn(move || {
            let mut batch = Vec::new();
            let mut last = std::time::Instant::now();
            for (id, path) in files {
                // A newer query took over.
                if SEARCH_GEN.load(std::sync::atomic::Ordering::Relaxed) != seq {
                    return;
                }
                if file_contains(&path, q.as_bytes()) {
                    batch.push(id);
                }
                if !batch.is_empty() && last.elapsed() > std::time::Duration::from_millis(150) {
                    let _ = proxy.send_event(UserEvent::ThreadsHistory(HistoryEvent::Hits { seq, ids: std::mem::take(&mut batch), done: false }));
                    last = std::time::Instant::now();
                }
            }
            let _ = proxy.send_event(UserEvent::ThreadsHistory(HistoryEvent::Hits { seq, ids: batch, done: true }));
        });
    }

    pub(crate) fn history_event(&mut self, ev: HistoryEvent) {
        let Some(v) = self.chat.threads_ui.history.as_mut() else { return };
        match ev {
            HistoryEvent::Listed { seq, entries } if seq == v.seq => {
                v.entries = entries;
                v.loading = false;
                v.sel = 0;
                v.scroll = 0;
                if !v.query.trim().is_empty() {
                    self.history_search();
                }
            }
            HistoryEvent::Hits { seq, ids, done } if seq == v.search_seq => {
                v.hits.extend(ids);
                if done {
                    v.searching = false;
                }
            }
            _ => {}
        }
        self.request_redraw();
    }

    fn history_close(&mut self) {
        self.chat.threads_ui.history = None;
        SEARCH_GEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.chat.focused = true;
        self.request_redraw();
    }

    /// Resume the `i`th shown conversation as a live one.
    fn history_pick(&mut self, i: usize) {
        let Some(v) = self.chat.threads_ui.history.as_ref() else { return };
        let shown = v.shown();
        let Some(e) = shown.get(i).and_then(|&k| v.entries.get(k)).cloned() else { return };
        self.history_close();
        self.threads_resume(e.id, e.title, e.cwd);
    }

    fn history_delete(&mut self, i: usize, confirmed: bool) {
        let Some(v) = self.chat.threads_ui.history.as_mut() else { return };
        let shown = v.shown();
        let Some(e) = shown.get(i).and_then(|&k| v.entries.get(k)).cloned() else { return };
        if !confirmed {
            v.confirm = Some(e.id.clone());
            v.sel = i;
            self.request_redraw();
            return;
        }
        v.confirm = None;
        // An open conversation keeps its file.
        let open = self.threads.list.iter().any(|t| match &t.parked {
            Some(p) => p.session.session_id().as_deref() == Some(e.id.as_str()),
            None => self.claude.session_id().as_deref() == Some(e.id.as_str()),
        });
        if open {
            self.toast(ToastKind::Info, "That conversation is open — close it first, then delete it");
            return;
        }
        let mut result = crate::tree::move_to_trash(&e.path);
        // Its subagents' transcripts sit in a folder of the same name.
        let side = e.path.with_extension("");
        if result.is_ok() && side.is_dir() {
            result = crate::tree::move_to_trash(&side);
        }
        match result {
            Ok(()) => {
                if let Some(v) = self.chat.threads_ui.history.as_mut() {
                    v.entries.retain(|x| x.id != e.id);
                    v.sel = v.sel.min(v.shown().len().saturating_sub(1));
                }
                self.toast(ToastKind::Info, format!("Moved \u{201c}{}\u{201d} to the Trash", e.title.chars().take(60).collect::<String>()));
            }
            Err(err) => self.toast(ToastKind::Error, format!("Could not delete the conversation: {err}")),
        }
        self.request_redraw();
    }

    pub(crate) fn history_click(&mut self, hit: ThreadsHit) {
        match hit {
            ThreadsHit::HistoryClose => self.history_close(),
            ThreadsHit::HistoryField | ThreadsHit::HistoryBody => self.chat.focused = true,
            ThreadsHit::HistoryScope(all) => {
                if let Some(v) = self.chat.threads_ui.history.as_mut() {
                    if v.all != all {
                        v.all = all;
                        v.entries.clear();
                        self.history_list();
                    }
                }
            }
            ThreadsHit::HistoryOpen(i) => self.history_pick(i),
            ThreadsHit::HistoryDelete(i) => self.history_delete(i, false),
            ThreadsHit::HistoryConfirm(i) => self.history_delete(i, true),
            ThreadsHit::HistoryCancel => {
                if let Some(v) = self.chat.threads_ui.history.as_mut() {
                    v.confirm = None;
                }
            }
            _ => {}
        }
        self.request_redraw();
    }

    /// Keys while History is open: typing searches, ↑ / ↓ pick, Enter
    /// opens, Esc closes (or cancels a delete).
    pub(crate) fn history_key(&mut self, ev: &KeyInput) -> bool {
        let mods = self.modifiers;
        let Some(v) = self.chat.threads_ui.history.as_mut() else { return false };
        let n = v.shown().len();
        match &ev.logical_key {
            Key::Named(NamedKey::ArrowDown) if n > 0 => {
                v.sel = (v.sel + 1).min(n - 1);
                v.confirm = None;
            }
            Key::Named(NamedKey::ArrowUp) => {
                v.sel = v.sel.saturating_sub(1);
                v.confirm = None;
            }
            Key::Named(NamedKey::Escape) if v.confirm.is_some() => v.confirm = None,
            Key::Named(NamedKey::Escape) => self.history_close(),
            Key::Named(NamedKey::Enter) if v.confirm.is_some() => {
                let sel = v.sel;
                self.history_delete(sel, true);
            }
            Key::Named(NamedKey::Enter) => {
                let sel = v.sel;
                self.history_pick(sel);
            }
            // ⌘⌫ asks to delete the selected one.
            Key::Named(NamedKey::Backspace) if mods.super_key() && n > 0 => {
                let sel = v.sel;
                self.history_delete(sel, false);
            }
            _ => {
                let mut q = std::mem::take(&mut v.query);
                let out = v.field.key(&mut q, ev, mods, false);
                let changed = q != v.query;
                v.query = q;
                if out == FieldEvent::Ignored {
                    self.field_fallthrough(ev);
                    return true;
                }
                if changed {
                    v.confirm = None;
                    self.history_search();
                }
            }
        }
        // Keep the selected row in view.
        if let Some(v) = self.chat.threads_ui.history.as_mut() {
            if v.sel < v.scroll {
                v.scroll = v.sel;
            }
        }
        self.request_redraw();
        true
    }

    /// The wheel over the panel while History is open scrolls its list
    /// (the top row shown is the one selected). True when History is open.
    pub(crate) fn history_wheel(&mut self, lines: i64) -> bool {
        let fit = self.renderer.as_ref().map(|r| r.threads_draw.hist_fit).unwrap_or(1).max(1) as i64;
        let Some(v) = self.chat.threads_ui.history.as_mut() else { return false };
        let n = v.shown().len() as i64;
        let top = (v.scroll as i64 + lines.signum() * (lines.abs() / 2).max(1)).clamp(0, (n - fit).max(0));
        v.scroll = top as usize;
        v.sel = v.scroll;
        v.confirm = None;
        self.request_redraw();
        true
    }

    /// `cmd threads:history…`: open (`history`, `history:all`), `query:TEXT`,
    /// `open:I`, `delete:I`, `confirm:I`, `close`.
    pub(crate) fn history_hook(&mut self, arg: &str) {
        let (verb, rest) = arg.split_once(':').unwrap_or((arg, ""));
        match verb {
            "" => self.history_open(),
            "all" | "project" => {
                if self.chat.threads_ui.history.is_none() {
                    self.history_open();
                }
                self.history_click(ThreadsHit::HistoryScope(verb == "all"));
            }
            "query" => {
                if let Some(v) = self.chat.threads_ui.history.as_mut() {
                    v.query = rest.to_string();
                    v.field = FieldState::at_end(rest);
                }
                self.history_search();
            }
            "open" => self.history_pick(rest.parse().unwrap_or(0)),
            "delete" => self.history_delete(rest.parse().unwrap_or(0), false),
            "confirm" => self.history_delete(rest.parse().unwrap_or(0), true),
            "close" => self.history_close(),
            _ => eprintln!("SCRIPT ! unknown history hook {arg:?}"),
        }
    }

    pub(crate) fn history_state_lines(&self) -> Vec<String> {
        let Some(v) = &self.chat.threads_ui.history else { return Vec::new() };
        let shown = v.shown();
        let mut out = vec![format!("STATE history: all={} query={:?} loading={} searching={} entries={} shown={} hits={} sel={} confirm={:?}", v.all, v.query, v.loading, v.searching, v.entries.len(), shown.len(), v.hits.len(), v.sel, v.confirm)];
        for (i, &k) in shown.iter().enumerate().take(12) {
            let e = &v.entries[k];
            out.push(format!("STATE history[{i}] id={} project={} title={:?} first={:?} text_only={}", e.id, e.project, e.title, e.first.chars().take(60).collect::<String>(), v.text_only(e)));
        }
        out
    }
}

/// The newest listing or content search (a worker stops when it is no
/// longer the newest).
static SEARCH_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("ide2-hist-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn entries_have_a_title_a_first_prompt_and_a_project() {
        let d = tmp("scan");
        std::fs::write(
            d.join("aaa.jsonl"),
            [
                r#"{"type":"user","cwd":"/work/shop","message":{"role":"user","content":"Context: I'm editing `a.py` (cursor at line 1).\n\nWhy does checkout fail?"}}"#,
                r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Because the cart is empty."}]}}"#,
                r#"{"type":"ai-title","aiTitle":"Checkout failure"}"#,
            ]
            .join("\n"),
        )
        .unwrap();
        // Started in a terminal: a plain string prompt, no title yet.
        std::fs::write(d.join("bbb.jsonl"), r#"{"type":"user","cwd":"/work/shop","message":{"role":"user","content":[{"type":"text","text":"list the routes"}]}}"#).unwrap();
        // Nothing said: not listed.
        std::fs::write(d.join("ccc.jsonl"), r#"{"type":"summary","leafUuid":"x"}"#).unwrap();
        let mut got = scan(&[d.clone()], 10);
        got.sort_by(|a, b| a.id.cmp(&b.id));
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].title, "Checkout failure");
        assert_eq!(got[0].first, "Why does checkout fail?");
        assert_eq!(got[0].project, "shop");
        assert_eq!(got[1].title, "list the routes");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn content_search_folds_case_and_spans_pieces() {
        let d = tmp("search");
        let p = d.join("x.jsonl");
        let mut big = "a".repeat(256 * 1024 - 3);
        big.push_str("NeedleInHay");
        std::fs::write(&p, &big).unwrap();
        assert!(file_contains(&p, b"needleinhay"));
        assert!(!file_contains(&p, b"needleinhax"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_query_filters_by_title_prompt_and_text() {
        let e = |id: &str, title: &str, first: &str| Entry { id: id.into(), path: PathBuf::new(), title: title.into(), first: first.into(), modified: 0, cwd: None, project: "p".into(), size: 0 };
        let mut v = HistoryView { entries: vec![e("1", "Fix login", "the login form"), e("2", "Parser", "write tests"), e("3", "Other", "x")], ..Default::default() };
        assert_eq!(v.shown(), vec![0, 1, 2]);
        v.query = "LOGIN".into();
        assert_eq!(v.shown(), vec![0]);
        v.hits.insert("3".into());
        assert_eq!(v.shown(), vec![0, 2]);
        assert!(v.text_only(&v.entries[2].clone()));
        assert!(!v.text_only(&v.entries[0].clone()));
    }
}
