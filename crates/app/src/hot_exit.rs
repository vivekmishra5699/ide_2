//! Hot exit: unsaved and untitled buffers outlive quitting. Shortly after
//! each pause in editing, and at quit, every buffer with unsaved changes is
//! copied to `config_dir()/backups/<folder hash>/` (one text file each plus
//! `index.json`); the next launch on the same folder puts them back, still
//! unsaved (undo returns to what is on disk), and quitting no longer asks
//! about unsaved changes. Setting `hot_exit` (on by default).
//!
//! The copies are written on a worker thread from rope snapshots (a clone
//! of a rope shares its text), and only for buffers whose text changed
//! since their last copy.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::{App, OpenFile, ToastKind};

/// How long after the last edit the copies are brought up to date.
const DEBOUNCE: Duration = Duration::from_millis(1000);

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct Entry {
    /// The file the buffer belongs to; `None` for an untitled buffer.
    pub path: Option<PathBuf>,
    /// An untitled buffer's name (`untitled-2`).
    #[serde(default)]
    pub name: String,
    /// The copy, in the backup folder.
    pub file: String,
    /// The file on disk (size, modification time in ns) when the copy was
    /// made: a different one at the next launch means it changed meanwhile.
    #[serde(default)]
    pub disk: Option<(u64, u128)>,
    /// The line ending the buffer was to be saved with (`Change End of Line
    /// Sequence` is an unsaved change too): true for CRLF.
    #[serde(default)]
    pub crlf: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct Index {
    entries: Vec<Entry>,
}

/// What the app keeps between writes.
#[derive(Default)]
pub struct HotExitState {
    /// Fingerprint of the unsaved buffers (which, at which version) at the
    /// last look; a change schedules a write.
    sig: u64,
    due: Option<Instant>,
    /// Copy file → buffer version it holds.
    written: HashMap<String, u64>,
    /// The folder whose copies were put back (once per folder).
    restored_for: Option<PathBuf>,
}

pub fn dir(workspace: &Path) -> PathBuf {
    crate::settings::config_dir().join("backups").join(format!("{:016x}", fnv(workspace.to_string_lossy().as_bytes())))
}

/// FNV-1a: stable across builds (the folder name must not change when the
/// compiler does).
pub fn fnv(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in bytes {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

pub fn disk_stamp(path: &Path) -> Option<(u64, u128)> {
    let m = std::fs::metadata(path).ok()?;
    let t = m.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_nanos();
    Some((m.len(), t))
}

fn copy_name(path: Option<&Path>, name: &str) -> String {
    let key = match path {
        Some(p) => p.to_string_lossy().to_string(),
        None => format!("untitled:{name}"),
    };
    format!("{:016x}.txt", fnv(key.as_bytes()))
}

/// Read the copies kept for `workspace`.
pub fn read(workspace: &Path) -> Vec<(Entry, String)> {
    read_in(&dir(workspace))
}

fn read_in(d: &Path) -> Vec<(Entry, String)> {
    let Some(index) = std::fs::read_to_string(d.join("index.json")).ok().and_then(|s| serde_json::from_str::<Index>(&s).ok()) else {
        return Vec::new();
    };
    index.entries.into_iter().filter_map(|e| std::fs::read_to_string(d.join(&e.file)).ok().map(|t| (e, t))).collect()
}

pub fn clear(workspace: &Path) {
    let _ = std::fs::remove_dir_all(dir(workspace));
}

/// Writes are numbered; one that finishes after a newer one is dropped.
static NEXT_GEN: AtomicU64 = AtomicU64::new(1);
static WRITE_LOCK: std::sync::Mutex<u64> = std::sync::Mutex::new(0);

/// Make the backup folder hold exactly `entries`, writing the texts given
/// (copies not given are already up to date).
fn write(workspace: &Path, generation: u64, entries: &mut [Entry], texts: Vec<(String, ide_buffer::ropey::Rope)>) {
    let Ok(mut last) = WRITE_LOCK.lock() else { return };
    if generation < *last {
        return;
    }
    *last = generation;
    write_in(&dir(workspace), entries, texts);
}

fn write_in(d: &Path, entries: &mut [Entry], texts: Vec<(String, ide_buffer::ropey::Rope)>) {
    let d = d.to_path_buf();
    if entries.is_empty() {
        let _ = std::fs::remove_dir_all(&d);
        return;
    }
    if std::fs::create_dir_all(&d).is_err() {
        return;
    }
    for (file, rope) in texts {
        let tmp = d.join(format!("{file}.tmp"));
        let ok = std::fs::File::create(&tmp).map(std::io::BufWriter::new).and_then(|mut w| {
            rope.write_to(&mut w)?;
            std::io::Write::flush(&mut w)
        });
        if ok.is_ok() {
            let _ = std::fs::rename(&tmp, d.join(&file));
        }
    }
    for e in entries.iter_mut() {
        if let Some(p) = &e.path {
            e.disk = disk_stamp(p);
        }
    }
    if let Ok(json) = serde_json::to_string_pretty(&Index { entries: entries.to_vec() }) {
        let tmp = d.join("index.json.tmp");
        if std::fs::write(&tmp, json).is_ok() {
            let _ = std::fs::rename(&tmp, d.join("index.json"));
        }
    }
    // Copies of buffers saved or closed since.
    if let Ok(rd) = std::fs::read_dir(&d) {
        for f in rd.flatten() {
            let name = f.file_name().to_string_lossy().to_string();
            if name.ends_with(".txt") && !entries.iter().any(|e| e.file == name) {
                let _ = std::fs::remove_file(f.path());
            }
        }
    }
}

/// An untitled buffer for hot exit: one never saved, or the startup
/// placeholder (`<folder>/untitled`, not on disk) typed into.
fn is_untitled(f: &OpenFile, root: &Path) -> bool {
    f.untitled || (!f.path.exists() && f.path.parent() == Some(root) && f.path.file_name().is_some_and(|n| n.to_string_lossy().starts_with("untitled")))
}

impl App {
    /// The buffers hot exit keeps: text documents with unsaved changes,
    /// one view per file (the other views of a split copy it).
    fn hot_exit_buffers(&self) -> Vec<usize> {
        (0..self.files.len())
            .filter(|&i| {
                let f = &self.files[i];
                f.is_doc() && f.editor.buffer.is_modified() && !self.is_twin(i) && !(is_untitled(f, &self.workspace_root) && f.editor.buffer.len_chars() == 0)
            })
            .collect()
    }

    /// Called from `about_to_wait`: notice edits, write the copies once
    /// editing pauses. Returns when it wants to run next.
    pub(crate) fn hot_exit_tick(&mut self, now: Instant) -> Option<Instant> {
        if !self.user_settings.hot_exit {
            return None;
        }
        let mut sig: u64 = 0xcbf29ce484222325;
        for i in 0..self.files.len() {
            let f = &self.files[i];
            if f.is_doc() && f.editor.buffer.is_modified() {
                sig = sig.rotate_left(7) ^ f.editor.buffer.id.0.wrapping_mul(0x9e3779b97f4a7c15) ^ f.editor.buffer.version();
                // A rename or move in the explorer changes the copy's name.
                sig ^= fnv(f.path.as_os_str().as_encoded_bytes());
            }
        }
        if sig != self.tabs.hot.sig {
            self.tabs.hot.sig = sig;
            self.tabs.hot.due = Some(now + DEBOUNCE);
        }
        match self.tabs.hot.due {
            Some(d) if now >= d => {
                self.tabs.hot.due = None;
                self.hot_exit_write(false);
                None
            }
            d => d,
        }
    }

    /// Bring the copies up to date (on a worker unless `wait`).
    fn hot_exit_write(&mut self, wait: bool) {
        let root = self.workspace_root.clone();
        let mut entries = Vec::new();
        let mut texts = Vec::new();
        for i in self.hot_exit_buffers() {
            let f = &self.files[i];
            let untitled = is_untitled(f, &root);
            let name = f.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "untitled".into());
            let path = (!untitled).then(|| f.path.clone());
            // Two untitled buffers can share a name (the startup one and ⌘N's).
            let file = if untitled { copy_name(None, &format!("{name}#{}", f.editor.buffer.id.0)) } else { copy_name(path.as_deref(), &name) };
            let v = f.editor.buffer.version();
            if self.tabs.hot.written.get(&file) != Some(&v) || !dir(&root).join(&file).exists() {
                // An inline answer not accepted yet is not kept (`inline_assist.rs`).
                let rope = self.assist_unaccepted_text(i).map(|t| ide_buffer::ropey::Rope::from_str(&t)).unwrap_or_else(|| f.editor.buffer.rope().clone());
                texts.push((file.clone(), rope));
                self.tabs.hot.written.insert(file.clone(), v);
            }
            let crlf = Some(f.editor.buffer.line_ending() == ide_buffer::LineEnding::CrLf);
            entries.push(Entry { path, name, file, disk: None, crlf });
        }
        self.tabs.hot.written.retain(|k, _| entries.iter().any(|e| &e.file == k));
        let generation = NEXT_GEN.fetch_add(1, Ordering::SeqCst);
        if wait {
            write(&root, generation, &mut entries, texts);
        } else {
            let _ = std::thread::Builder::new().name("ide2-hot-exit".into()).spawn(move || write(&root, generation, &mut entries, texts));
        }
    }

    /// Quitting or leaving the folder: with hot exit on, the unsaved
    /// buffers are copied now and nobody is asked anything (returns true).
    pub(crate) fn hot_exit_takes_over(&mut self) -> bool {
        // An inline answer never accepted is not kept: the original text is.
        self.assist_closing(None);
        if !self.user_settings.hot_exit {
            return false;
        }
        self.hot_exit_write(true);
        let n = self.hot_exit_buffers().len();
        if n > 0 {
            tracing::info!("hot exit: kept {n} unsaved buffer(s) for the next launch");
            if crate::background_launch() {
                eprintln!("STATE hotexit: kept {n} unsaved buffer(s) for the next launch");
            }
        }
        true
    }

    /// Put back the copies kept for this folder (once per folder and
    /// launch), after the session's tabs are open.
    pub(crate) fn hot_exit_restore(&mut self) {
        let root = self.workspace_root.clone();
        if self.tabs.hot.restored_for.as_ref() == Some(&root) {
            return;
        }
        self.tabs.hot = HotExitState { restored_for: Some(root.clone()), ..Default::default() };
        if !self.user_settings.hot_exit {
            // Nothing may come back once the setting is off.
            clear(&root);
            return;
        }
        let items = read(&root);
        if items.is_empty() {
            return;
        }
        let active_id = self.active_file().editor.buffer.id.0;
        let mut restored = Vec::new();
        let mut changed = Vec::new();
        for (e, text) in items {
            match &e.path {
                None => {
                    let id = self.next_buffer_id;
                    self.next_buffer_id += 1;
                    let mut f = OpenFile::new(root.join(&e.name), String::new(), id);
                    f.untitled = true;
                    if e.crlf == Some(true) {
                        f.editor.buffer.set_line_ending(ide_buffer::LineEnding::CrLf);
                    }
                    f.editor.buffer.insert(0, &text);
                    f.editor.buffer.undo_boundary();
                    f.editor.move_cursor_to(0);
                    f.group = self.focused_group();
                    let n: u32 = e.name.strip_prefix("untitled-").and_then(|n| n.parse().ok()).unwrap_or(1);
                    self.untitled_counter = self.untitled_counter.max(n);
                    self.files.push(f);
                    restored.push(e.name.clone());
                }
                Some(p) => {
                    let name = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                    let find = |files: &[OpenFile]| files.iter().position(|f| f.path == *p && f.is_doc());
                    let idx = match find(&self.files) {
                        Some(i) => i,
                        None if p.is_file() => {
                            self.open_file(p.clone());
                            match find(&self.files) {
                                Some(i) => i,
                                None => continue,
                            }
                        }
                        None => {
                            // Deleted meanwhile: the unsaved text comes back
                            // under its name; saving writes it again.
                            let id = self.next_buffer_id;
                            self.next_buffer_id += 1;
                            let mut f = OpenFile::new(p.clone(), String::new(), id);
                            f.group = self.focused_group();
                            self.files.push(f);
                            changed.push(format!("{name} (deleted)"));
                            self.files.len() - 1
                        }
                    };
                    if e.disk.is_some() && p.exists() && disk_stamp(p) != e.disk {
                        changed.push(name.clone());
                    }
                    let f = &mut self.files[idx];
                    let head = f.editor.buffer.selections.primary().head;
                    if f.editor.buffer.text() != text {
                        // One undo step: undo returns to the file on disk.
                        let len = f.editor.buffer.len_chars();
                        f.editor.buffer.begin_transaction();
                        f.editor.buffer.delete(0, len);
                        f.editor.buffer.insert(0, &text);
                        f.editor.buffer.end_transaction();
                    }
                    // A line ending changed but not saved comes back too.
                    if let Some(crlf) = e.crlf {
                        f.editor.buffer.set_line_ending(if crlf { ide_buffer::LineEnding::CrLf } else { ide_buffer::LineEnding::Lf });
                    }
                    f.editor.move_cursor_to(head.min(f.editor.buffer.len_chars()));
                    // Saved breakpoints already belong to this text (`debug_ui.rs`).
                    self.dbg_text_restored(idx);
                    // So do the folds remembered with it (`tabs.rs`).
                    self.tabs_restore_folds(idx);
                    restored.push(name);
                }
            }
        }
        // The empty placeholder of a launch without a session goes once
        // something was put back.
        if self.files.len() > 1 {
            if let Some(i) = self.files.iter().position(|f| !f.untitled && f.is_doc() && !f.path.exists() && !f.editor.buffer.is_modified() && f.editor.buffer.len_chars() == 0 && f.path.parent() == Some(root.as_path())) {
                self.files.remove(i);
            }
        }
        self.active_idx = self.files.iter().position(|f| f.editor.buffer.id.0 == active_id).unwrap_or(self.active_idx.min(self.files.len() - 1));
        if restored.is_empty() {
            return;
        }
        tracing::info!("hot exit: restored {restored:?}, changed on disk {changed:?}");
        if crate::background_launch() {
            eprintln!("STATE hotexit: restored {restored:?} changed_on_disk={changed:?}");
        }
        let what = if restored.len() == 1 { restored[0].clone() } else { format!("{} files", restored.len()) };
        self.toast(ToastKind::Info, format!("Restored unsaved changes to {what} from the last session"));
        if !changed.is_empty() {
            self.toast(ToastKind::Info, format!("{} changed on disk since; your unsaved version is kept (Reload File from Disk to drop it)", changed.join(", ")));
        }
        self.on_active_file_changed();
    }

    /// `STATE hotexit …` for `dump`.
    pub(crate) fn hot_exit_state_line(&self) -> String {
        let kept: Vec<String> = read(&self.workspace_root).into_iter().map(|(e, t)| format!("{}={}B", e.path.as_deref().map(|p| p.file_name().unwrap_or_default().to_string_lossy().to_string()).unwrap_or(e.name), t.len())).collect();
        format!("STATE hotexit: on={} pending={} backups={kept:?}", self.user_settings.hot_exit, self.tabs.hot.due.is_some())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_then_read_round_trips_and_prunes() {
        let tmp = std::env::temp_dir().join(format!("ide2-hot-{}", std::process::id()));
        let d = tmp.join("backups");
        let a = tmp.join("a.txt");
        std::fs::create_dir_all(&tmp).unwrap();
        std::fs::write(&a, "on disk").unwrap();
        let fa = copy_name(Some(&a), "a.txt");
        assert_eq!(fa, copy_name(Some(&a), "other"), "named by path");
        let fu = copy_name(None, "untitled-2");
        assert_ne!(fa, fu);
        let mut entries = vec![
            Entry { path: Some(a.clone()), name: "a.txt".into(), file: fa.clone(), disk: None, crlf: None },
            Entry { path: None, name: "untitled-2".into(), file: fu.clone(), disk: None, crlf: None },
        ];
        let texts = vec![(fa.clone(), ide_buffer::ropey::Rope::from_str("unsaved a")), (fu.clone(), ide_buffer::ropey::Rope::from_str("scratch"))];
        write_in(&d, &mut entries, texts);
        let back = read_in(&d);
        assert_eq!(back.len(), 2);
        assert_eq!(back[0].1, "unsaved a");
        assert_eq!(back[0].0.disk, disk_stamp(&a), "disk stamp recorded");
        assert_eq!(back[1].0.path, None);
        assert_eq!(back[1].1, "scratch");
        // The untitled one was saved: its copy goes, the other stays as is.
        let mut entries = vec![back[0].0.clone()];
        write_in(&d, &mut entries, Vec::new());
        let back = read_in(&d);
        assert_eq!(back.len(), 1);
        assert_eq!(back[0].1, "unsaved a");
        assert!(!d.join(&fu).exists(), "pruned");
        // Nothing unsaved: the folder goes.
        write_in(&d, &mut [], Vec::new());
        assert!(!d.exists());
        assert_eq!(fnv(b"abc"), 0xe71fa2190541574b);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn untitled_placeholder_is_recognised() {
        let root = PathBuf::from("/nonexistent-ide2-root");
        let mut f = OpenFile::new(root.join("untitled"), "x".into(), 1);
        assert!(is_untitled(&f, &root));
        f.path = root.join("src/main.rs");
        assert!(!is_untitled(&f, &root));
        f.untitled = true;
        assert!(is_untitled(&f, &root));
    }
}
