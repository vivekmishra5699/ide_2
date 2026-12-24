//! The explorer's file operations and mouse handling: multi-selection
//! (⌘-click, ⇧-click, ⇧↑↓, ⌘A), copy / cut / paste / duplicate (⌘C ⌘X ⌘V
//! ⌘D and the context menu; file URLs on the pasteboard, so Finder and the
//! explorer paste each other's files), drag and drop (move, ⌥ copies,
//! folders open while hovered, drops from Finder, onto the editor opens),
//! undo of moves and copies (⌘Z, or the toast's Undo), diagnostics marks
//! on rows, and the context menu's entries.
//!
//! Every rename or move goes through `App::rename_path`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use winit::keyboard::{Key, NamedKey};

use crate::explorer_ops::{self, MoveCheck};
use crate::{renderer, tree, App, CtxAction, KeyInput, SidebarView, Toast, ToastKind, UserEvent};

/// Tree geometry (as drawn by the renderer): rows start under the
/// sidebar's header, 22 px each.
const TREE_TOP: f32 = 28.0 + 28.0;
const ROW_H: f32 = 22.0;
/// A collapsed folder hovered this long during a drag opens.
const SPRING_OPEN: Duration = Duration::from_millis(600);
/// Pointer travel before a press on a row becomes a drag.
const DRAG_SLOP: f32 = 4.0;
/// Copies of more entries than this run with a progress toast.
const BIG_COPY: usize = 200;

/// Where `p` is after `old` was renamed / moved to `new` (`p` is `old` or
/// inside it). Not `new.join("")`: that ends the path in a slash, and a
/// tab with such a path can't be saved ("Not a directory").
pub(crate) fn moved_path(p: &Path, old: &Path, new: &Path) -> PathBuf {
    match p.strip_prefix(old) {
        Ok(rest) if !rest.as_os_str().is_empty() => new.join(rest),
        _ => new.to_path_buf(),
    }
}

/// Files on the explorer's clipboard (⌘C / ⌘X).
pub struct Clip {
    pub paths: Vec<PathBuf>,
    /// Cut: pasting moves them (and they are drawn dimmed until then).
    pub cut: bool,
    /// The pasteboard's change count when they were put there: anything
    /// copied since (in Finder, say) wins over them.
    pub change_count: isize,
}

/// A press on a tree row, not yet a click or a drag.
pub struct Press {
    pub path: PathBuf,
    pub x: f32,
    pub y: f32,
    /// The row was part of a multi-selection: a click (no drag) selects it
    /// alone on release, a drag takes the whole selection.
    pub in_multi: bool,
    /// ⌘ / ⇧ held: the press only changed the selection.
    pub modified: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum DropTarget {
    None,
    /// Into this folder.
    Folder(PathBuf),
    /// A folder onto itself or into something inside it.
    Refused(PathBuf),
    /// Over the editor: open the files.
    Editor,
}

/// Entries being dragged.
pub struct TreeDrag {
    pub paths: Vec<PathBuf>,
    pub target: DropTarget,
    pub x: f32,
    pub y: f32,
    /// A collapsed folder under the pointer, and since when.
    pub hover: Option<(PathBuf, Instant)>,
}

/// What ⌘Z / a toast's Undo reverses.
#[derive(Clone, Debug)]
pub enum FileOp {
    /// (from, to) pairs.
    Moved(Vec<(PathBuf, PathBuf)>),
    /// New copies.
    Created(Vec<PathBuf>),
}

pub struct UndoEntry {
    pub id: u64,
    pub op: FileOp,
}

/// Error / warning counts from the project's diagnostics.
#[derive(Default)]
pub struct DiagMarks {
    /// (errors, warnings) per file.
    pub files: HashMap<PathBuf, (u32, u32)>,
    /// Folders holding a file with problems: the worst severity (1 error,
    /// 2 warning).
    pub dirs: HashMap<PathBuf, u32>,
}

/// A copy running off the UI thread.
pub struct CopyJob {
    pub id: u64,
    pub started: Instant,
    /// The progress toast's text, once shown.
    pub toast: Option<String>,
    /// Entries to copy, files and folders (from the progress reports).
    pub total: usize,
    pub offer_undo: bool,
    pub rename_single: bool,
}

#[derive(Debug, Clone)]
pub enum ExplorerEvent {
    CopyProgress { id: u64, done: usize, total: usize },
    CopyDone { id: u64, created: Vec<PathBuf>, error: Option<String> },
}

#[derive(Default)]
pub struct ExplorerState {
    pub clip: Option<Clip>,
    pub press: Option<Press>,
    pub drag: Option<TreeDrag>,
    pub undo: Vec<UndoEntry>,
    pub job: Option<CopyJob>,
    /// Type-to-filter: what was typed in the tree.
    pub filter: String,
    next_id: u64,
    marks: RefCell<Option<(u64, Rc<DiagMarks>)>>,
}

impl ExplorerState {
    fn next_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }
}

/// What the renderer needs to draw the explorer's extras (built per frame;
/// cheap: the marks are shared).
pub struct ExplorerView {
    pub marks: Rc<DiagMarks>,
    /// Cut entries, drawn dimmed.
    pub cut: Vec<PathBuf>,
    /// The folder a drop would go into (highlighted), or `None`.
    pub drop: Option<PathBuf>,
    /// The label following the pointer during a drag, and whether the drop
    /// copies.
    pub ghost: Option<(String, f32, f32, bool)>,
    /// Type-to-filter: the text and how many rows match.
    pub filter: Option<(String, usize)>,
}

impl ExplorerView {
    pub fn is_cut(&self, path: &Path) -> bool {
        self.cut.iter().any(|c| path.starts_with(c))
    }
}

fn hash_str(s: &str) -> u64 {
    s.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ b as u64).wrapping_mul(0x100_0000_01b3))
}

fn plural(n: usize, one: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{n} {one}s")
    }
}

impl App {
    // ---- Shared ---------------------------------------------------------

    /// The one place every rename and move made in the explorer goes
    /// through (F2 rename, cut and paste, drag and drop, undo): the file
    /// system first, then open tabs, expanded folders, recent files and
    /// the language servers follow (`after_path_moved`).
    pub(crate) fn rename_path(&mut self, from: &Path, to: &Path) -> Result<(), String> {
        if let Some(p) = to.parent() {
            let _ = std::fs::create_dir_all(p);
        }
        // Language servers: the imports that follow the file (`lsp_ui.rs`);
        // asked before the move, told after it.
        self.lsp_will_rename_files(from, to);
        std::fs::rename(from, to).map_err(|e| e.to_string())?;
        self.lsp_did_rename_files(from, to);
        // Tabs, expanded folders, recent files and breakpoints follow.
        self.after_path_moved(from, to);
        // The selection follows too.
        let follow = |p: &mut PathBuf| {
            if p.starts_with(from) {
                *p = moved_path(p, from, to);
            }
        };
        if let Some(s) = self.tree.selected.as_mut() {
            follow(s);
        }
        if let Some(a) = self.tree.anchor.as_mut() {
            follow(a);
        }
        self.tree.marked.iter_mut().for_each(follow);
        Ok(())
    }

    /// The renderer's view of the explorer extras.
    pub(crate) fn explorer_view(&self) -> ExplorerView {
        let drag = self.explorer.drag.as_ref();
        let shown = self.sidebar_visible && self.sidebar_view == SidebarView::Explorer;
        ExplorerView {
            // Only looked at (and rebuilt) while the tree is on screen.
            marks: if shown { self.explorer_marks() } else { Rc::default() },
            cut: self.explorer.clip.as_ref().filter(|c| c.cut).map(|c| c.paths.clone()).unwrap_or_default(),
            drop: drag.and_then(|d| match &d.target {
                DropTarget::Folder(f) => Some(f.clone()),
                _ => None,
            }),
            ghost: drag.map(|d| {
                let label = match d.paths.as_slice() {
                    [one] => one.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(),
                    many => format!("{} items", many.len()),
                };
                (label, d.x, d.y, self.modifiers.alt_key())
            }),
            filter: (!self.explorer.filter.is_empty()).then(|| {
                let q = self.explorer.filter.to_lowercase();
                (self.explorer.filter.clone(), self.tree.rows.iter().filter(|r| r.name.to_lowercase().contains(&q)).count())
            }),
        }
    }

    /// Error / warning counts per file and the worst severity per folder,
    /// from the project's diagnostics; rebuilt only when they change.
    pub(crate) fn explorer_marks(&self) -> Rc<DiagMarks> {
        let mut key = self.diag_gen.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ hash_str(&self.workspace_root.to_string_lossy());
        let mut sum: u64 = self.project_diags.len() as u64;
        for (uri, (_, d)) in &self.project_diags {
            sum = sum.wrapping_add(hash_str(uri).rotate_left(7) ^ d.len() as u64);
        }
        key ^= sum.wrapping_mul(0x517c_c1b7_2722_0a95);
        if let Some((k, m)) = &*self.explorer.marks.borrow() {
            if *k == key {
                return m.clone();
            }
        }
        let mut marks = DiagMarks::default();
        for (path, diags) in self.project_diags.values() {
            let e = diags.iter().filter(|d| d.severity == 1).count() as u32;
            let w = diags.iter().filter(|d| d.severity == 2).count() as u32;
            if e + w == 0 {
                continue;
            }
            let c = marks.files.entry(path.clone()).or_insert((0, 0));
            c.0 += e;
            c.1 += w;
            let worst = if e > 0 { 1 } else { 2 };
            for dir in path.ancestors().skip(1) {
                if !dir.starts_with(&self.workspace_root) || dir == self.workspace_root {
                    break;
                }
                let s = marks.dirs.entry(dir.to_path_buf()).or_insert(worst);
                *s = (*s).min(worst);
            }
        }
        let marks = Rc::new(marks);
        *self.explorer.marks.borrow_mut() = Some((key, marks.clone()));
        marks
    }

    fn toast_with_button(&mut self, kind: ToastKind, text: String, label: &'static str, id: u64) {
        let until = Instant::now() + Duration::from_secs(8);
        self.toasts.retain(|t| t.text != text);
        self.toasts.push(Toast { text, kind, until, button: Some((label, id)) });
        while self.toasts.len() > 4 {
            self.toasts.remove(0);
        }
        self.request_redraw();
    }

    /// A toast's button was clicked.
    pub(crate) fn toast_button(&mut self, id: u64) {
        self.toasts.retain(|t| t.button.map(|b| b.1) != Some(id));
        if self.host_toast_button(id) || self.onb_toast_button(id) {
            self.request_redraw();
            return;
        }
        if self.explorer.undo.iter().any(|u| u.id == id) {
            self.explorer_undo(Some(id));
        }
        self.request_redraw();
    }

    fn explorer_push_undo(&mut self, op: FileOp) -> u64 {
        let id = self.explorer.next_id();
        self.explorer.undo.push(UndoEntry { id, op });
        if self.explorer.undo.len() > 50 {
            self.explorer.undo.remove(0);
        }
        id
    }

    /// A rename made in place (F2): undoable with ⌘Z.
    pub(crate) fn explorer_record_move(&mut self, pairs: Vec<(PathBuf, PathBuf)>) {
        self.explorer_push_undo(FileOp::Moved(pairs));
    }

    /// Select exactly `paths` (revealed), the last one keyboard-selected.
    fn explorer_select_paths(&mut self, paths: &[PathBuf]) {
        for p in paths {
            self.tree.reveal(p);
        }
        self.tree.rebuild();
        if let Some(last) = paths.last() {
            self.tree.select_only(last.clone());
            if paths.len() > 1 {
                self.tree.marked = paths.to_vec();
            }
            if let Some(i) = self.tree.selected_index() {
                self.scroll_tree_to_index(i);
            }
        }
    }

    /// The folder a paste goes into: the selected folder, the selected
    /// file's folder, or the workspace root.
    fn explorer_paste_dir(&self, at: Option<&Path>) -> PathBuf {
        let p = at.map(Path::to_path_buf).or_else(|| self.tree.selected.clone());
        let dir = p.map(|p| if p.is_dir() { p } else { p.parent().map(Path::to_path_buf).unwrap_or_default() });
        dir.filter(|d| d.is_dir() && d.starts_with(&self.workspace_root)).unwrap_or_else(|| self.workspace_root.clone())
    }

    // ---- Clipboard ------------------------------------------------------

    /// ⌘C / ⌘X: the selection onto the clipboard (and the pasteboard, as
    /// file URLs).
    pub(crate) fn explorer_copy(&mut self, cut: bool) {
        let paths: Vec<PathBuf> = self.tree.selection().into_iter().filter(|p| *p != self.workspace_root && p.exists()).collect();
        if paths.is_empty() {
            return;
        }
        let change_count = explorer_ops::pasteboard_set_files(&paths).unwrap_or_else(explorer_ops::pasteboard_change_count);
        self.explorer.clip = Some(Clip { paths, cut, change_count });
        self.request_redraw();
    }

    /// ⌘V: what was copied or cut here, or files copied in Finder, into
    /// the selected folder.
    pub(crate) fn explorer_paste(&mut self, at: Option<&Path>) {
        let dest = self.explorer_paste_dir(at);
        let now = explorer_ops::pasteboard_change_count();
        let ours = self.explorer.clip.as_ref().filter(|c| c.change_count == now).map(|c| (c.paths.clone(), c.cut));
        let (paths, cut) = match ours {
            Some(x) => x,
            None => {
                let files = explorer_ops::pasteboard_files();
                if files.is_empty() {
                    // Our own clipboard still holds files the pasteboard
                    // could not take.
                    match self.explorer.clip.as_ref() {
                        Some(c) => (c.paths.clone(), c.cut),
                        None => {
                            self.toast(ToastKind::Info, "Nothing to paste: copy files first");
                            return;
                        }
                    }
                } else {
                    (files, false)
                }
            }
        };
        let paths: Vec<PathBuf> = paths.into_iter().filter(|p| p.exists()).collect();
        if paths.is_empty() {
            self.toast(ToastKind::Info, "The copied files no longer exist");
            self.explorer.clip = None;
            return;
        }
        if cut {
            self.explorer_move_into(&paths, &dest, false);
            self.explorer.clip = None;
        } else {
            let pairs = explorer_ops::plan_copies(&paths, &dest);
            self.explorer_start_copy(pairs, false, false);
        }
    }

    /// ⌘D: a copy of each selected entry beside it (`name copy.ext`); a
    /// single file's copy is then renamed in place.
    pub(crate) fn explorer_duplicate(&mut self) {
        let paths: Vec<PathBuf> = self.tree.selection().into_iter().filter(|p| *p != self.workspace_root && p.exists()).collect();
        let mut pairs = Vec::new();
        for p in explorer_ops::top_level(&paths) {
            let Some(dir) = p.parent() else { continue };
            pairs.extend(explorer_ops::plan_copies(std::slice::from_ref(&p), dir));
        }
        if !pairs.is_empty() {
            let single = pairs.len() == 1;
            self.explorer_start_copy(pairs, false, single);
        }
    }

    /// Copy (source, destination) pairs: small file copies at once, the
    /// rest on a worker thread with a progress toast when it is big.
    fn explorer_start_copy(&mut self, pairs: Vec<(PathBuf, PathBuf)>, offer_undo: bool, rename_single: bool) {
        if pairs.is_empty() {
            return;
        }
        let small = pairs.iter().all(|(s, _)| std::fs::symlink_metadata(s).is_ok_and(|m| !m.is_dir() && m.len() < 4 << 20));
        if small {
            let done = AtomicUsize::new(0);
            let mut created = Vec::new();
            let mut error = None;
            for (s, d) in &pairs {
                match explorer_ops::copy_entry(s, d, &done) {
                    Ok(()) => created.push(d.clone()),
                    Err(e) => error = Some(format!("{}: {e}", s.display())),
                }
            }
            self.explorer_copies_done(created, error, offer_undo, rename_single);
            return;
        }
        let id = self.explorer.next_id();
        self.explorer.job = Some(CopyJob { id, started: Instant::now(), toast: None, total: 0, offer_undo, rename_single });
        let proxy = self.proxy.clone();
        let _ = std::thread::Builder::new().name("ide2-copy".into()).spawn(move || {
            let total: usize = pairs.iter().map(|(s, _)| explorer_ops::count_entries(s, 2_000_000)).sum();
            let done = Arc::new(AtomicUsize::new(0));
            let finished = Arc::new(AtomicBool::new(false));
            {
                let (done, finished, proxy) = (done.clone(), finished.clone(), proxy.clone());
                let _ = std::thread::Builder::new().name("ide2-copy-progress".into()).spawn(move || {
                    while !finished.load(Ordering::Relaxed) {
                        let _ = proxy.send_event(UserEvent::Explorer(ExplorerEvent::CopyProgress { id, done: done.load(Ordering::Relaxed), total }));
                        std::thread::sleep(Duration::from_millis(150));
                    }
                });
            }
            let mut created = Vec::new();
            let mut error = None;
            for (s, d) in &pairs {
                match explorer_ops::copy_entry(s, d, &done) {
                    Ok(()) => created.push(d.clone()),
                    Err(e) => {
                        error = Some(format!("{}: {e}", s.display()));
                        // A partial copy is left for the user to see.
                        if d.exists() {
                            created.push(d.clone());
                        }
                    }
                }
            }
            finished.store(true, Ordering::Relaxed);
            let _ = proxy.send_event(UserEvent::Explorer(ExplorerEvent::CopyDone { id, created, error }));
        });
        self.request_redraw();
    }

    pub(crate) fn explorer_event(&mut self, ev: ExplorerEvent) {
        match ev {
            ExplorerEvent::CopyProgress { id, done, total } => {
                let Some(job) = self.explorer.job.as_mut().filter(|j| j.id == id) else { return };
                job.total = total;
                if total < BIG_COPY && job.started.elapsed() < Duration::from_millis(500) {
                    return;
                }
                let text = format!("Copying… {done} of {total} items");
                let old = job.toast.replace(text.clone());
                let until = Instant::now() + Duration::from_secs(30);
                match old.and_then(|o| self.toasts.iter_mut().find(|t| t.text == o)) {
                    Some(t) => {
                        t.text = text;
                        t.until = until;
                    }
                    None => self.toasts.push(Toast { text, kind: ToastKind::Info, until, button: None }),
                }
                self.request_redraw();
            }
            ExplorerEvent::CopyDone { id, created, error } => {
                let Some(job) = self.explorer.job.take_if(|j| j.id == id) else { return };
                if let Some(t) = job.toast.as_ref() {
                    self.toasts.retain(|x| &x.text != t);
                }
                if job.toast.is_some() && error.is_none() && !job.offer_undo {
                    let what = match created.as_slice() {
                        [one] => one.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(),
                        many => plural(many.len(), "item"),
                    };
                    self.toast(ToastKind::Success, format!("Copied {what} ({} files and folders)", job.total));
                }
                self.explorer_copies_done(created, error, job.offer_undo, job.rename_single);
            }
        }
    }

    fn explorer_copies_done(&mut self, created: Vec<PathBuf>, error: Option<String>, offer_undo: bool, rename_single: bool) {
        if let Some(e) = error {
            self.toast(ToastKind::Error, format!("Couldn't copy {e}"));
        }
        if created.is_empty() {
            return;
        }
        let id = self.explorer_push_undo(FileOp::Created(created.clone()));
        self.explorer_select_paths(&created);
        self.spawn_workspace_scan();
        if offer_undo {
            let to = created[0].parent().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            self.toast_with_button(ToastKind::Success, format!("Copied {} into {to}", plural(created.len(), "item")), "Undo", id);
        }
        if rename_single && created.len() == 1 && created[0].is_file() {
            self.explorer_start_rename(created[0].clone());
        }
        self.request_redraw();
    }

    /// Move `paths` into `dest`; `offer_undo` shows a toast with Undo.
    fn explorer_move_into(&mut self, paths: &[PathBuf], dest: &Path, offer_undo: bool) {
        let mut pairs = Vec::new();
        let mut problems = Vec::new();
        for p in explorer_ops::top_level(paths) {
            let name = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            match explorer_ops::check_move(&p, dest) {
                MoveCheck::To(to) => match self.rename_path(&p, &to) {
                    Ok(()) => pairs.push((p, to)),
                    Err(e) => problems.push(format!("Couldn't move {name}: {e}")),
                },
                MoveCheck::Same => {}
                MoveCheck::IntoItself => problems.push(format!("Can't move {name} into itself")),
                MoveCheck::Exists(_) => problems.push(format!("{name} already exists in {}", dest.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default())),
            }
        }
        if let Some(p) = problems.first() {
            let more = if problems.len() > 1 { format!(" (and {} more)", problems.len() - 1) } else { String::new() };
            self.toast(ToastKind::Error, format!("{p}{more}"));
        }
        if pairs.is_empty() {
            self.tree.rebuild();
            return;
        }
        let moved: Vec<PathBuf> = pairs.iter().map(|(_, t)| t.clone()).collect();
        let n = pairs.len();
        let id = self.explorer_push_undo(FileOp::Moved(pairs));
        self.explorer_select_paths(&moved);
        self.spawn_workspace_scan();
        if offer_undo {
            let to = dest.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            self.toast_with_button(ToastKind::Success, format!("Moved {} into {to}", plural(n, "item")), "Undo", id);
        }
        self.request_redraw();
    }

    /// ⌘Z in the explorer (`None`: the last operation), or a toast's Undo.
    pub(crate) fn explorer_undo(&mut self, id: Option<u64>) {
        let idx = match id {
            Some(id) => self.explorer.undo.iter().position(|u| u.id == id),
            None => self.explorer.undo.len().checked_sub(1),
        };
        let Some(entry) = idx.map(|i| self.explorer.undo.remove(i)) else {
            self.toast(ToastKind::Info, "Nothing to undo in the explorer");
            return;
        };
        self.toasts.retain(|t| t.button.map(|b| b.1) != Some(entry.id));
        let mut restored = Vec::new();
        let mut failed = None;
        match entry.op {
            FileOp::Moved(pairs) => {
                for (from, to) in pairs.into_iter().rev() {
                    if from.exists() || !to.exists() {
                        failed = Some(format!("{} has changed since", to.display()));
                        continue;
                    }
                    match self.rename_path(&to, &from) {
                        Ok(()) => restored.push(from),
                        Err(e) => failed = Some(e),
                    }
                }
                restored.reverse();
            }
            FileOp::Created(paths) => {
                for p in paths {
                    if !p.exists() {
                        continue;
                    }
                    match tree::move_to_trash(&p) {
                        Ok(()) => {
                            self.explorer_close_tabs_under(&p);
                            // The selection moves out of what went away.
                            if self.tree.selected.as_ref().is_some_and(|s| s.starts_with(&p)) {
                                self.tree.selected = p.parent().filter(|d| *d != self.workspace_root).map(Path::to_path_buf);
                            }
                        }
                        Err(e) => failed = Some(e),
                    }
                }
            }
        }
        if let Some(e) = failed {
            self.toast(ToastKind::Error, format!("Couldn't undo everything: {e}"));
        }
        if restored.is_empty() {
            self.tree.rebuild();
        } else {
            self.explorer_select_paths(&restored);
        }
        self.spawn_workspace_scan();
        self.request_redraw();
    }

    fn explorer_close_tabs_under(&mut self, path: &Path) {
        while let Some(i) = self.files.iter().position(|f| f.path.starts_with(path) && f.diff.is_none()) {
            self.files[i].editor.buffer.mark_saved();
            self.close_tab(i);
        }
    }

    /// Delete key / ⌘⌫ / the menu: the whole selection to the Trash.
    pub(crate) fn explorer_trash_selection(&mut self, at: Option<PathBuf>) {
        let mut paths = self.tree.selection();
        if let Some(p) = at.filter(|p| !paths.contains(p)) {
            paths = vec![p];
        }
        let paths: Vec<PathBuf> = explorer_ops::top_level(&paths).into_iter().filter(|p| *p != self.workspace_root && p.exists()).collect();
        match paths.as_slice() {
            [] => {}
            [one] => self.explorer_trash(one.clone()),
            many => {
                if crate::dialogs_enabled() && !crate::background_launch() {
                    let dirty = self.files.iter().any(|f| many.iter().any(|p| f.path.starts_with(p)) && f.editor.buffer.is_modified());
                    let mut desc = format!("Move {} items to the Trash?\nYou can restore them from the Trash.", many.len());
                    if dirty {
                        desc.push_str("\nUnsaved changes in their open tabs will be lost.");
                    }
                    let ok = rfd::MessageDialog::new().set_title("Move to Trash").set_description(desc).set_buttons(rfd::MessageButtons::OkCancelCustom("Move to Trash".into(), "Cancel".into())).show();
                    if !matches!(ok, rfd::MessageDialogResult::Custom(ref s) if s == "Move to Trash") && ok != rfd::MessageDialogResult::Ok {
                        return;
                    }
                }
                // Next selection: the row after the last one, else before the first.
                let idx: Vec<usize> = many.iter().filter_map(|p| self.tree.rows.iter().position(|r| &r.path == p)).collect();
                let next = idx.iter().max().and_then(|&last| {
                    let after = (last + 1..self.tree.rows.len()).find(|&j| !many.iter().any(|p| self.tree.rows[j].path.starts_with(p)));
                    after.or_else(|| idx.iter().min().and_then(|&f| f.checked_sub(1))).map(|j| self.tree.rows[j].path.clone())
                });
                let mut moved = 0;
                let mut err = None;
                for p in many {
                    match tree::move_to_trash(p) {
                        Ok(()) => {
                            moved += 1;
                            self.explorer_close_tabs_under(p);
                        }
                        Err(e) => err = Some(e),
                    }
                }
                if let Some(e) = err {
                    self.toast(ToastKind::Error, format!("Couldn't move everything to the Trash: {e}"));
                }
                self.tree.marked.clear();
                self.tree.selected = next;
                self.tree.rebuild();
                self.spawn_workspace_scan();
                self.toast(ToastKind::Info, format!("Moved {} to the Trash", plural(moved, "item")));
                self.request_redraw();
            }
        }
    }

    // ---- Keyboard -------------------------------------------------------

    /// Keys the explorer adds to `handle_explorer_key`: ⇧↑↓, Delete on the
    /// selection, typing to filter, Esc (its ⌘ keys are context bindings).
    /// `None`: not ours.
    pub(crate) fn explorer_key(&mut self, ev: &KeyInput) -> Option<bool> {
        let m = self.modifiers;
        let cmd = m.super_key() || m.control_key();
        if self.explorer.drag.is_some() && matches!(ev.logical_key, Key::Named(NamedKey::Escape)) {
            self.explorer.drag = None;
            self.explorer.press = None;
            self.request_redraw();
            return Some(true);
        }
        // ⌘C ⌘X ⌘V ⌘D ⌘A ⌘Z, ⌥⌘C / ⌥⇧⌘C (the selection's path, not the
        // open file's), ⌘⌫ and ⌘↓ are context bindings (`explorerFocus`,
        // `keymap.rs`), run before this.
        if cmd && !m.alt_key() {
            if let Key::Character(c) = &ev.logical_key {
                // Redo (⇧⌘Z, ⌘Y): file operations have none, and the
                // editor behind the tree must not be redone instead.
                if matches!(c.to_lowercase().as_str(), "z" | "y") && m.super_key() {
                    return Some(true);
                }
            }
            // Nor any other editing key (⌘/ would comment the open file's
            // line while the tree has the keyboard): `keymap::edits_editor`.
            if crate::commands::lookup(ev, m).is_some_and(crate::keymap::edits_editor) {
                return Some(true);
            }
            return None;
        }
        match &ev.logical_key {
            Key::Named(k @ (NamedKey::ArrowUp | NamedKey::ArrowDown)) if m.shift_key() => {
                let n = self.tree.rows.len();
                if n == 0 {
                    return Some(true);
                }
                let cur = self.tree.selected_index();
                let next = match (cur, k) {
                    (Some(i), NamedKey::ArrowDown) => (i + 1).min(n - 1),
                    (Some(i), _) => i.saturating_sub(1),
                    (None, _) => 0,
                };
                // Skip the placeholder row of an in-place New File.
                if let Some(row) = self.tree.rows.get(next).filter(|r| !r.placeholder) {
                    if self.tree.anchor.is_none() || !self.tree.multi() && self.tree.anchor != self.tree.selected {
                        self.tree.anchor = self.tree.selected.clone();
                    }
                    let p = row.path.clone();
                    self.tree.select_range(p);
                    self.scroll_tree_to_index(next);
                }
                self.request_redraw();
                Some(true)
            }
            // Plain movement ends a multi-selection (and moves the anchor).
            Key::Named(NamedKey::ArrowUp | NamedKey::ArrowDown | NamedKey::PageUp | NamedKey::PageDown | NamedKey::Home | NamedKey::End) => {
                self.tree.marked.clear();
                self.tree.anchor = None;
                None
            }
            Key::Named(NamedKey::Delete) => {
                self.explorer_trash_selection(None);
                Some(true)
            }
            // Type-to-filter: letters narrow the tree to matching entries
            // (across the project); Backspace and Esc undo it.
            Key::Character(c) if !m.alt_key() && !c.chars().any(char::is_control) => {
                self.explorer.filter.push_str(c);
                self.explorer_apply_filter();
                Some(true)
            }
            Key::Named(NamedKey::Backspace) if !self.explorer.filter.is_empty() => {
                self.explorer.filter.pop();
                self.explorer_apply_filter();
                Some(true)
            }
            Key::Named(NamedKey::Enter) if !self.explorer.filter.is_empty() => {
                // Open the file and show it in the whole tree again.
                let sel = self.tree.selected.clone();
                self.explorer.filter.clear();
                self.explorer_apply_filter();
                if let Some(p) = sel {
                    if p.is_file() {
                        self.tree.reveal(&p);
                        self.tree.select_only(p.clone());
                        if let Some(i) = self.tree.selected_index() {
                            self.scroll_tree_to_index(i);
                        }
                        self.open_file_bg(p);
                        self.focus_editor();
                    } else if p.is_dir() {
                        self.tree.reveal(&p.join("x"));
                        self.tree.expanded.insert(p.clone());
                        self.tree.rebuild();
                        self.tree.select_only(p);
                    }
                }
                self.request_redraw();
                Some(true)
            }
            Key::Named(NamedKey::Escape) if !self.explorer.filter.is_empty() => {
                self.explorer.filter.clear();
                self.explorer_apply_filter();
                Some(true)
            }
            Key::Named(NamedKey::Escape) => {
                if self.explorer.clip.as_ref().is_some_and(|c| c.cut) {
                    self.explorer.clip = None;
                } else if self.tree.multi() {
                    self.tree.marked.clear();
                } else {
                    return None;
                }
                self.request_redraw();
                Some(true)
            }
            _ => None,
        }
    }

    /// Narrow the tree to entries whose name contains the filter text, with
    /// the folders holding them expanded; the first matching file is
    /// selected. An empty filter shows the whole tree again.
    pub(crate) fn explorer_apply_filter(&mut self) {
        let q = self.explorer.filter.to_lowercase();
        if q.is_empty() {
            self.tree.filter_keep = None;
            self.tree.filter_open.clear();
            self.tree.rebuild();
            if let Some(i) = self.tree.selected_index() {
                self.scroll_tree_to_index(i);
            }
            self.request_redraw();
            return;
        }
        let root = self.workspace_root.clone();
        let mut keep: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();
        let mut open: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();
        let matches = |p: &Path| p.file_name().is_some_and(|n| n.to_string_lossy().to_lowercase().contains(&q));
        let files = self.workspace_files.clone();
        for f in files.iter() {
            let abs = if f.is_absolute() { f.clone() } else { root.join(f) };
            // The file itself, or the innermost folder on its way that matches.
            let hit = if matches(&abs) { Some(abs.as_path()) } else { abs.ancestors().skip(1).take_while(|a| *a != root).find(|a| matches(a)) };
            let Some(hit) = hit else { continue };
            if !keep.insert(hit.to_path_buf()) {
                continue;
            }
            for a in hit.ancestors().skip(1) {
                if a == root || !a.starts_with(&root) {
                    break;
                }
                keep.insert(a.to_path_buf());
                open.insert(a.to_path_buf());
            }
        }
        self.tree.filter_keep = Some(keep);
        self.tree.filter_open = open;
        self.tree.rebuild();
        let first = self.tree.rows.iter().position(|r| !r.is_dir && r.name.to_lowercase().contains(&q)).or_else(|| self.tree.rows.iter().position(|r| r.name.to_lowercase().contains(&q)));
        if let Some(i) = first {
            let p = self.tree.rows[i].path.clone();
            self.tree.select_only(p);
            self.sidebar_scroll = 0.0;
            self.scroll_tree_to_index(i);
        }
        self.request_redraw();
    }

    // ---- Mouse ----------------------------------------------------------

    /// A press on tree row `idx`: ⌘ toggles it in the selection, ⇧ selects
    /// the range from the anchor; a plain press selects it (keeping a
    /// multi-selection it belongs to, so the whole of it can be dragged).
    /// Opening / expanding waits for the release, so a press can become a
    /// drag.
    pub(crate) fn explorer_mouse_down(&mut self, idx: usize, x: f32, y: f32) {
        let Some(row) = self.tree.rows.get(idx).filter(|r| !r.placeholder) else { return };
        let path = row.path.clone();
        // Like VS Code: the explorer keeps the keyboard after a click
        // (arrows, Enter, F2…); clicking into the editor gives it back.
        self.focus_explorer();
        let m = self.modifiers;
        let modified = m.super_key() || m.shift_key();
        let in_multi = self.tree.multi() && self.tree.is_selected(&path);
        if m.super_key() {
            self.tree.toggle_mark(path.clone());
        } else if m.shift_key() {
            self.tree.select_range(path.clone());
        } else if !in_multi {
            self.tree.select_only(path.clone());
        } else {
            self.tree.selected = Some(path.clone());
        }
        self.explorer.press = Some(Press { path, x, y, in_multi, modified });
        self.request_redraw();
    }

    /// Pointer moved: a press far enough becomes a drag; a drag tracks its
    /// drop target and opens a collapsed folder hovered for a moment.
    pub(crate) fn explorer_drag_to(&mut self, x: f32, y: f32) {
        if self.explorer.drag.is_none() {
            let Some(p) = self.explorer.press.as_ref() else { return };
            if (x - p.x).abs() < DRAG_SLOP && (y - p.y).abs() < DRAG_SLOP {
                return;
            }
            let paths = if self.tree.is_selected(&p.path) { self.tree.selection() } else { vec![p.path.clone()] };
            let paths: Vec<PathBuf> = paths.into_iter().filter(|q| *q != self.workspace_root).collect();
            if paths.is_empty() {
                return;
            }
            self.explorer.drag = Some(TreeDrag { paths, target: DropTarget::None, x, y, hover: None });
        }
        let target = self.explorer_drop_target(x, y);
        let over_row = self.explorer_row_at(x, y).and_then(|i| self.tree.rows.get(i)).filter(|r| r.is_dir && !self.tree.expanded.contains(&r.path)).map(|r| r.path.clone());
        let Some(d) = self.explorer.drag.as_mut() else { return };
        d.x = x;
        d.y = y;
        d.target = target;
        match (&d.hover, over_row) {
            (Some((h, _)), Some(r)) if *h == r => {}
            (_, Some(r)) => d.hover = Some((r, Instant::now())),
            (_, None) => d.hover = None,
        }
        self.request_redraw();
    }

    /// The tree row under (x, y), if the explorer is showing.
    fn explorer_row_at(&self, x: f32, y: f32) -> Option<usize> {
        let r = self.renderer.as_ref()?;
        let (_, h) = r.window_dims();
        let shown = self.sidebar_visible && self.sidebar_view == SidebarView::Explorer;
        if !shown || x < renderer::ACTIVITY_W || x >= r.sidebar_w || y < TREE_TOP || y >= h - renderer::STATUS_BAR_H {
            return None;
        }
        let idx = ((y - TREE_TOP + self.sidebar_scroll) / ROW_H).floor() as usize;
        (idx < self.tree.rows.len()).then_some(idx)
    }

    /// Whether (x, y) is on the explorer's tree area (rows or the space
    /// under them).
    fn explorer_in_tree(&self, x: f32, y: f32) -> bool {
        let Some(r) = self.renderer.as_ref() else { return false };
        let (_, h) = r.window_dims();
        self.sidebar_visible && self.sidebar_view == SidebarView::Explorer && x >= renderer::ACTIVITY_W && x < r.sidebar_w && y >= TREE_TOP && y < h - renderer::STATUS_BAR_H
    }

    /// The folder a drop at (x, y) goes into: the folder under the pointer,
    /// a file's folder, the root under the last row; the editor opens.
    fn explorer_drop_target(&self, x: f32, y: f32) -> DropTarget {
        let Some(r) = self.renderer.as_ref() else { return DropTarget::None };
        let Some(d) = self.explorer.drag.as_ref() else { return DropTarget::None };
        if self.explorer_in_tree(x, y) {
            let folder = match self.explorer_row_at(x, y).and_then(|i| self.tree.rows.get(i)) {
                Some(row) if row.is_dir => row.path.clone(),
                Some(row) => row.path.parent().map(Path::to_path_buf).unwrap_or_else(|| self.workspace_root.clone()),
                None => self.workspace_root.clone(),
            };
            if d.paths.iter().any(|p| folder.starts_with(p)) {
                return DropTarget::Refused(folder);
            }
            // Already there: a move would do nothing (⌥ still duplicates).
            if !self.modifiers.alt_key() && d.paths.iter().all(|p| p.parent() == Some(folder.as_path())) {
                return DropTarget::None;
            }
            return DropTarget::Folder(folder);
        }
        let (w, h) = r.window_dims();
        let left = if self.sidebar_visible { r.sidebar_w } else { renderer::ACTIVITY_W };
        let right = if self.right_panel_open() { w - r.chat_own_w() } else { w };
        if x >= left && x < right && y >= renderer::TAB_TOP_Y && y < h - renderer::STATUS_BAR_H && d.paths.iter().any(|p| p.is_file()) {
            return DropTarget::Editor;
        }
        DropTarget::None
    }

    /// Mouse released: finish a drag (drop), or a click on a row (open the
    /// file / expand the folder). Returns whether the explorer used it.
    pub(crate) fn explorer_mouse_up(&mut self) -> bool {
        let press = self.explorer.press.take();
        if self.explorer.drag.is_some() {
            let copy = self.modifiers.alt_key();
            // Where the pointer is now (⌥ may have changed since it moved).
            let target = match self.mouse_pos {
                Some((x, y)) => self.explorer_drop_target(x, y),
                None => self.explorer.drag.as_ref().map(|d| d.target.clone()).unwrap_or(DropTarget::None),
            };
            let Some(d) = self.explorer.drag.take() else { return true };
            match target {
                DropTarget::Folder(dir) => {
                    if copy {
                        let pairs = explorer_ops::plan_copies(&d.paths, &dir);
                        self.explorer_start_copy(pairs, true, false);
                    } else {
                        self.explorer_move_into(&d.paths, &dir, true);
                    }
                }
                DropTarget::Refused(_) => self.toast(ToastKind::Error, "Can't move a folder into itself"),
                DropTarget::Editor => {
                    let files: Vec<PathBuf> = d.paths.iter().filter(|p| p.is_file()).cloned().collect();
                    // Into the pane under the pointer, or a new one on the
                    // edge it is near (`panes_app.rs`).
                    let at = self.mouse_pos;
                    if !at.is_some_and(|(x, y)| self.panes_drop_files(files.clone(), x, y)) {
                        for f in files {
                            self.open_file_bg(f);
                        }
                    }
                    self.focus_editor();
                }
                DropTarget::None => {}
            }
            self.request_redraw();
            return true;
        }
        let Some(p) = press else { return false };
        if p.modified {
            return true;
        }
        if p.in_multi {
            self.tree.select_only(p.path.clone());
        }
        if p.path.is_dir() {
            self.tree.toggle(&p.path);
        } else {
            // A single click opens the preview tab; a double click keeps it (`tabs.rs`).
            self.open_preview(p.path, false);
        }
        self.request_redraw();
        true
    }

    /// A due time for `about_to_wait`: a folder hovered during a drag opens.
    /// Also follows the compact-folders setting.
    pub(crate) fn explorer_tick(&mut self, now: Instant) -> Option<Instant> {
        if self.tree.compact != self.user_settings.explorer_compact_folders {
            self.tree.compact = self.user_settings.explorer_compact_folders;
            self.tree.rebuild();
            self.request_redraw();
        }
        let d = self.explorer.drag.as_mut()?;
        let (dir, since) = d.hover.clone()?;
        let due = since + SPRING_OPEN;
        if now < due {
            return Some(due);
        }
        d.hover = None;
        if dir.is_dir() && !self.tree.expanded.contains(&dir) {
            self.tree.expanded.insert(dir);
            self.tree.rebuild();
            self.request_redraw();
        }
        None
    }

    /// Files dropped from Finder (one event per file). Over the tree they
    /// are copied into the folder under the pointer; elsewhere `false`
    /// (the caller opens them, as before).
    pub(crate) fn explorer_dropped_file(&mut self, path: &Path) -> bool {
        let Some((x, y)) = self.explorer_pointer_now() else { return false };
        if !self.explorer_in_tree(x, y) {
            return false;
        }
        let dir = match self.explorer_row_at(x, y).and_then(|i| self.tree.rows.get(i)) {
            Some(row) if row.is_dir => row.path.clone(),
            Some(row) => row.path.parent().map(Path::to_path_buf).unwrap_or_else(|| self.workspace_root.clone()),
            None => self.workspace_root.clone(),
        };
        let pairs = explorer_ops::plan_copies(&[path.to_path_buf()], &dir);
        self.explorer_start_copy(pairs, true, false);
        true
    }

    /// The pointer in window coordinates. During a drag from another app
    /// the window gets no mouse-moved events, so on macOS it is asked of
    /// the system.
    fn explorer_pointer_now(&self) -> Option<(f32, f32)> {
        if crate::background_launch() {
            return self.mouse_pos;
        }
        #[cfg(target_os = "macos")]
        if let (Some(w), Some(r)) = (self.window.as_ref(), self.renderer.as_ref()) {
            if let (Some((mx, my)), Ok(pos)) = (screen_pointer(), w.inner_position()) {
                let s = r.scale.max(1.0) as f64;
                return Some(((mx - pos.x as f64 / s) as f32, (my - pos.y as f64 / s) as f32));
            }
        }
        self.mouse_pos
    }

    // ---- Context menu ---------------------------------------------------

    /// The explorer's right-click menu for a row (`None`: the empty space
    /// under the rows, i.e. the workspace root).
    pub(crate) fn explorer_menu_items(&self, on_row: bool) -> Vec<CtxAction> {
        let mut items = vec![
            CtxAction::NewFileHere,
            CtxAction::NewFolderHere,
            // Project search scoped to this folder (a file's own folder).
            CtxAction::FindInFolder,
            CtxAction::Separator,
        ];
        if on_row {
            items.extend([CtxAction::TreeCut, CtxAction::TreeCopy]);
        }
        items.push(CtxAction::TreePaste);
        if on_row {
            items.push(CtxAction::TreeDuplicate);
            // Compare two files (`diff_tab.rs`).
            items.push(CtxAction::SelectForCompare);
            if self.diff_tabs.compare_left.is_some() {
                items.push(CtxAction::CompareWithSelected);
            }
        }
        items.extend([CtxAction::Separator, CtxAction::CopyPath, CtxAction::CopyRelativePath, CtxAction::Separator]);
        if on_row {
            items.extend([CtxAction::RenameFile, CtxAction::DeleteFile, CtxAction::Separator]);
        }
        items.extend([CtxAction::RevealInFinder, CtxAction::OpenInTerminal, CtxAction::Separator, CtxAction::CollapseAll, CtxAction::RefreshTree]);
        items
    }

    /// Right-click in the tree: the row joins the selection (a row inside
    /// a multi-selection keeps it), then the menu opens.
    pub(crate) fn explorer_context_menu(&mut self, x: f32, y: f32) {
        let row = self.explorer_row_at(x, y).and_then(|i| self.tree.rows.get(i)).filter(|r| !r.placeholder).map(|r| r.path.clone());
        let items = self.explorer_menu_items(row.is_some());
        // The tree takes the keyboard, so ⌘C / F2… after the menu act here.
        self.focus_explorer();
        if let Some(p) = row.as_ref() {
            if !self.tree.is_selected(p) || !self.tree.multi() {
                self.tree.select_only(p.clone());
            }
        }
        let path = row.unwrap_or_else(|| self.workspace_root.clone());
        self.ctx_menu = Some(crate::CtxMenu { x, y, items, path: Some(path) });
        self.request_redraw();
    }

    /// The explorer's own menu entries.
    pub(crate) fn explorer_ctx_action(&mut self, a: CtxAction, path: Option<PathBuf>) {
        match a {
            CtxAction::TreeCut | CtxAction::TreeCopy => self.explorer_copy(a == CtxAction::TreeCut),
            CtxAction::TreePaste => self.explorer_paste(path.as_deref()),
            CtxAction::TreeDuplicate => self.explorer_duplicate(),
            CtxAction::OpenInTerminal => {
                let p = path.unwrap_or_else(|| self.workspace_root.clone());
                let dir = if p.is_dir() { p } else { p.parent().map(Path::to_path_buf).unwrap_or_else(|| self.workspace_root.clone()) };
                self.explorer_open_terminal(dir);
            }
            CtxAction::CollapseAll => self.tree.collapse_all(),
            CtxAction::RefreshTree => {
                self.refresh_workspace();
                if let Some(g) = self.git.as_ref() {
                    g.refresh();
                }
            }
            _ => {}
        }
        self.request_redraw();
    }

    /// A new terminal whose shell starts in `dir`.
    fn explorer_open_terminal(&mut self, dir: PathBuf) {
        let id = self.next_term_id;
        let (rows, cols) = self.term().map(|t| t.size()).unwrap_or((crate::terminal::DEFAULT_TERM_ROWS, crate::terminal::DEFAULT_TERM_COLS));
        // Same launch as any new terminal (shell setting, Python environment).
        let launch = self.term_launch();
        match crate::TerminalSession::spawn(self.proxy.clone(), id, rows, cols, dir, launch) {
            Ok(session) => {
                self.next_term_id += 1;
                self.terminals.push(crate::TermTab { session, task: None });
                self.active_term = self.terminals.len() - 1;
                self.bottom_tab = crate::BottomTab::Terminal;
                self.terminal_visible = true;
                self.focus_editor();
                self.terminal_focused = true;
            }
            Err(e) => self.toast(ToastKind::Error, format!("Could not start a terminal: {e}")),
        }
        self.request_redraw();
    }

    // ---- Tests ------------------------------------------------------------

    /// `STATE explorer-sel` / `explorer-ops` lines for `dump`.
    pub(crate) fn explorer_state_lines(&self) -> Vec<String> {
        let rel = |p: &Path| p.strip_prefix(&self.workspace_root).unwrap_or(p).display().to_string();
        let sel: Vec<String> = self.tree.selection().iter().map(|p| rel(p)).collect();
        let mut out = vec![format!(
            "STATE explorer-sel: multi={} selection={:?} anchor={:?}",
            self.tree.multi(),
            sel,
            self.tree.anchor.as_deref().map(rel)
        )];
        let clip = self.explorer.clip.as_ref().map(|c| format!("{}{:?}", if c.cut { "cut" } else { "copy" }, c.paths.iter().map(|p| rel(p)).collect::<Vec<_>>()));
        let drag = self.explorer.drag.as_ref().map(|d| {
            let t = match &d.target {
                DropTarget::None => "none".to_string(),
                DropTarget::Folder(f) => format!("folder:{}", if *f == self.workspace_root { ".".into() } else { rel(f) }),
                DropTarget::Refused(f) => format!("refused:{}", rel(f)),
                DropTarget::Editor => "editor".to_string(),
            };
            format!("{:?}->{t}", d.paths.iter().map(|p| rel(p)).collect::<Vec<_>>())
        });
        let undo: Vec<String> = self
            .explorer
            .undo
            .iter()
            .map(|u| match &u.op {
                FileOp::Moved(p) => format!("moved{:?}", p.iter().map(|(a, b)| format!("{}>{}", rel(a), rel(b))).collect::<Vec<_>>()),
                FileOp::Created(p) => format!("created{:?}", p.iter().map(|x| rel(x)).collect::<Vec<_>>()),
            })
            .collect();
        out.push(format!("STATE explorer-ops: clip={} drag={} job={} undo={undo:?}", clip.as_deref().unwrap_or("none"), drag.as_deref().unwrap_or("none"), self.explorer.job.is_some()));
        let marks = self.explorer_marks();
        let mut files: Vec<String> = marks.files.iter().map(|(p, (e, w))| format!("{}:{e}e{w}w", rel(p))).collect();
        files.sort();
        let mut dirs: Vec<String> = marks.dirs.iter().map(|(p, s)| format!("{}:{}", rel(p), if *s == 1 { "error" } else { "warning" })).collect();
        dirs.sort();
        out.push(format!("STATE explorer-marks: files={files:?} dirs={dirs:?}"));
        if let Some(m) = self.ctx_menu.as_ref() {
            let labels: Vec<&str> = m.items.iter().map(|a| if *a == CtxAction::Separator { "-" } else { a.label() }).collect();
            out.push(format!("STATE explorer-menu: path={:?} items={labels:?}", m.path.as_deref().map(rel)));
        }
        out
    }

    /// `cmd explorer:…` script hooks:
    /// `finder-copy:/abs/a|/abs/b` (files "copied in Finder"),
    /// `drop:X,Y,/abs/path` (a file dropped from Finder at X, Y),
    /// `diag:REL:ERRORS:WARNINGS` (diagnostics for a file, as a server
    /// would publish them), `click:REL` / `dclick:REL` / `rclick:REL`.
    pub(crate) fn explorer_test_hook(&mut self, rest: &str) {
        let (verb, arg) = rest.split_once(':').unwrap_or((rest, ""));
        match verb {
            "finder-copy" => explorer_ops::fake_finder_copy(arg.split('|').filter(|s| !s.is_empty()).map(PathBuf::from).collect()),
            "drop" => {
                let mut it = arg.splitn(3, ',');
                let (Some(x), Some(y), Some(p)) = (it.next().and_then(|v| v.parse().ok()), it.next().and_then(|v| v.parse().ok()), it.next()) else {
                    eprintln!("SCRIPT ! explorer:drop:X,Y,PATH");
                    return;
                };
                self.on_cursor_moved(x, y);
                let path = PathBuf::from(p);
                if !self.explorer_dropped_file(&path) {
                    eprintln!("STATE explorer-drop: not over the tree, opened instead");
                    if path.is_file() {
                        self.open_file_bg(path);
                    }
                }
            }
            "diag" => {
                let mut it = arg.split(':');
                let (Some(rel), Some(e), Some(w)) = (it.next(), it.next().and_then(|v| v.parse::<usize>().ok()), it.next().and_then(|v| v.parse::<usize>().ok())) else {
                    eprintln!("SCRIPT ! explorer:diag:REL:ERRORS:WARNINGS");
                    return;
                };
                let path = self.workspace_root.join(rel);
                let uri = crate::lsp::path_to_file_uri(&path);
                let mut diags = Vec::new();
                for (n, sev) in std::iter::repeat_n(1u32, e).chain(std::iter::repeat_n(2u32, w)).enumerate() {
                    diags.push(crate::lsp::Diagnostic { start_line: n as u32, start_col: 0, end_line: n as u32, end_col: 1, severity: sev, message: format!("test problem {n}"), server: "qa", source: None, code: None, unnecessary: false, raw: Default::default() });
                }
                self.diag_gen += 1;
                if diags.is_empty() {
                    self.project_diags.remove(&uri);
                } else {
                    self.project_diags.insert(uri, (path, diags));
                }
            }
            // `click:REL`, `dclick:REL`, `rclick:REL`: real pointer input on
            // the row showing REL (a compact row: its deepest folder).
            "click" | "dclick" | "rclick" => {
                let path = self.workspace_root.join(arg);
                let Some(i) = self.tree.rows.iter().position(|r| r.path == path) else {
                    eprintln!("SCRIPT ! explorer:{verb}: no row for {arg:?}");
                    return;
                };
                let y = TREE_TOP + i as f32 * ROW_H - self.sidebar_scroll + ROW_H * 0.5;
                self.on_cursor_moved(renderer::ACTIVITY_W + 60.0, y);
                let button = if verb == "rclick" { winit::event::MouseButton::Right } else { winit::event::MouseButton::Left };
                for _ in 0..if verb == "dclick" { 2 } else { 1 } {
                    self.on_mouse_input(winit::event::ElementState::Pressed, button);
                    self.on_mouse_input(winit::event::ElementState::Released, button);
                }
            }
            _ => eprintln!("SCRIPT ! unknown explorer hook {rest:?}"),
        }
        self.request_redraw();
    }
}

/// The pointer in screen points, top-left origin (macOS).
#[cfg(target_os = "macos")]
fn screen_pointer() -> Option<(f64, f64)> {
    use objc2::encode::{Encode, Encoding};
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Point {
        x: f64,
        y: f64,
    }
    unsafe impl Encode for Point {
        const ENCODING: Encoding = Encoding::Struct("CGPoint", &[f64::ENCODING, f64::ENCODING]);
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Rect {
        origin: Point,
        size: Point,
    }
    unsafe impl Encode for Rect {
        const ENCODING: Encoding = Encoding::Struct("CGRect", &[Encoding::Struct("CGPoint", &[f64::ENCODING, f64::ENCODING]), Encoding::Struct("CGSize", &[f64::ENCODING, f64::ENCODING])]);
    }
    unsafe {
        let loc: Point = msg_send![class!(NSEvent), mouseLocation];
        let screens: *mut AnyObject = msg_send![class!(NSScreen), screens];
        if screens.is_null() {
            return None;
        }
        let n: usize = msg_send![screens, count];
        if n == 0 {
            return None;
        }
        let main: *mut AnyObject = msg_send![screens, objectAtIndex: 0usize];
        let frame: Rect = msg_send![main, frame];
        Some((loc.x, frame.size.y - loc.y))
    }
}

#[cfg(test)]
mod moved_path_tests {
    use super::moved_path;
    use std::path::Path;

    #[test]
    fn a_moved_file_has_no_trailing_slash() {
        let (old, new) = (Path::new("/p/src/util.ts"), Path::new("/p/src/money.ts"));
        assert_eq!(moved_path(old, old, new).to_string_lossy(), "/p/src/money.ts");
        let (old, new) = (Path::new("/p/src/lib"), Path::new("/p/src/core"));
        assert_eq!(moved_path(Path::new("/p/src/lib/a/m.ts"), old, new).to_string_lossy(), "/p/src/core/a/m.ts");
        assert_eq!(moved_path(old, old, new).to_string_lossy(), "/p/src/core");
    }
}
