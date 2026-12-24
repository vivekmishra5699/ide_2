//! Tabs and the workspace around them:
//!
//! - the tab right-click menu (Close, Close Others / Left / Right / Saved /
//!   All, Pin, Copy Path, Reveal, Split Right) and its palette commands;
//!   closing several tabs asks once about all their unsaved changes;
//! - pinned tabs (left of their group, skipped by the bulk closes);
//! - preview tabs: a file opened from the explorer, a search result or a
//!   definition shows in one reused tab (italic title) until it is edited,
//!   saved, double-clicked, dragged or pinned (setting `preview_tabs`);
//! - the recently-used tab switcher (⌃Tab held, released to switch);
//! - Open Recent (⌥⌘O, File menu): recently opened folders;
//! - what survives a restart besides `session.rs`: the split layout with
//!   pins and previews, the window frame, each file's cursor / scroll /
//!   folds (`workspace_store.rs`) and unsaved buffers (`hot_exit.rs`).

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use winit::event::{ElementState, MouseButton};
use winit::keyboard::{Key, NamedKey};

use crate::commands::KeyInput;
use crate::workspace_store::{self, FileState, Layout, LayoutTab, WindowFrame};
use crate::{App, CtxAction, CtxMenu, OpenFile, ToastKind};

/// Two clicks closer than this are a double-click.
const DOUBLE_CLICK: Duration = Duration::from_millis(450);

/// What the tab menu (and its palette commands) can do to a tab.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TabAct {
    Close,
    CloseOthers,
    CloseLeft,
    CloseRight,
    CloseSaved,
    CloseAll,
    Pin,
    Unpin,
    KeepOpen,
    CopyPath,
    CopyRelativePath,
    RevealInExplorer,
    RevealInFinder,
    SplitRight,
    SplitDown,
    SplitLeft,
    SplitUp,
}

impl TabAct {
    pub fn label(self) -> &'static str {
        match self {
            TabAct::Close => "Close",
            TabAct::CloseOthers => "Close Others",
            TabAct::CloseLeft => "Close to the Left",
            TabAct::CloseRight => "Close to the Right",
            TabAct::CloseSaved => "Close Saved",
            TabAct::CloseAll => "Close All",
            TabAct::Pin => "Pin Tab",
            TabAct::Unpin => "Unpin Tab",
            TabAct::KeepOpen => "Keep Open",
            TabAct::CopyPath => "Copy Path",
            TabAct::CopyRelativePath => "Copy Relative Path",
            TabAct::RevealInExplorer => "Reveal in Explorer",
            TabAct::RevealInFinder => "Reveal in Finder",
            TabAct::SplitRight => "Split Right",
            TabAct::SplitDown => "Split Down",
            TabAct::SplitLeft => "Split Left",
            TabAct::SplitUp => "Split Up",
        }
    }

    /// The command with the same effect on the active tab (for its key).
    fn command(self) -> Option<crate::commands::Command> {
        use crate::commands::Command as C;
        Some(match self {
            TabAct::Close => C::CloseTab,
            TabAct::CloseOthers => C::CloseOtherTabs,
            TabAct::CloseLeft => C::CloseTabsToLeft,
            TabAct::CloseRight => C::CloseTabsToRight,
            TabAct::CloseSaved => C::CloseSavedTabs,
            TabAct::CloseAll => C::CloseAllTabs,
            TabAct::Pin | TabAct::Unpin => C::TogglePinTab,
            TabAct::KeepOpen => C::KeepEditorOpen,
            TabAct::CopyPath => C::CopyPath,
            TabAct::CopyRelativePath => C::CopyRelativePath,
            TabAct::RevealInExplorer => C::RevealActiveFile,
            TabAct::RevealInFinder => C::RevealInFinder,
            TabAct::SplitRight => C::SplitEditor,
            TabAct::SplitDown => C::SplitEditorDown,
            TabAct::SplitLeft => C::SplitEditorLeft,
            TabAct::SplitUp => C::SplitEditorUp,
        })
    }

    /// Its shortcut, from the keymap as it is now (static: menus draw
    /// `&'static str`; `keymap::intern`).
    pub fn shortcut(self) -> Option<&'static str> {
        ALL_ACTS.iter().find(|a| **a == self).and_then(|a| a.command()).and_then(crate::keymap::shortcut_static)
    }
}

const ALL_ACTS: &[TabAct] = &[
    TabAct::Close,
    TabAct::CloseOthers,
    TabAct::CloseLeft,
    TabAct::CloseRight,
    TabAct::CloseSaved,
    TabAct::CloseAll,
    TabAct::Pin,
    TabAct::Unpin,
    TabAct::KeepOpen,
    TabAct::CopyPath,
    TabAct::CopyRelativePath,
    TabAct::RevealInExplorer,
    TabAct::RevealInFinder,
    TabAct::SplitRight,
    TabAct::SplitDown,
    TabAct::SplitLeft,
    TabAct::SplitUp,
];

/// A preview tab: opened by a single click and not touched since (its
/// text is still the version it was opened at).
pub fn is_preview(f: &OpenFile) -> bool {
    f.preview.is_some_and(|v| v == f.editor.buffer.version()) && !f.editor.buffer.is_modified() && !f.pinned
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PopupKind {
    /// ⌃Tab: the group's tabs, most recently used first.
    Switcher,
    /// ⌥⌘O: recently opened folders.
    Recent,
}

/// One row of the switcher or of Open Recent.
#[derive(Clone, Debug)]
pub struct PopupRow {
    pub name: String,
    /// Dimmed after the name: the folder it is in.
    pub detail: String,
    pub dirty: bool,
    pub pinned: bool,
    pub preview: bool,
    /// Drawn receded (a folder that no longer exists).
    pub dim: bool,
    /// A folder (Open Recent) rather than a file.
    pub folder: bool,
    /// The tab's buffer id (switcher).
    pub id: u64,
    pub path: PathBuf,
}

/// The ⌃Tab list or the Open Recent list.
#[derive(Clone, Debug)]
pub struct Popup {
    pub kind: PopupKind,
    pub rows: Vec<PopupRow>,
    /// Rows shown (indices into `rows`), after filtering by `query`.
    pub matches: Vec<usize>,
    /// Index into `matches`.
    pub selected: usize,
    pub query: String,
}

impl Popup {
    fn refilter(&mut self) {
        let q: Vec<char> = self.query.to_lowercase().chars().filter(|c| !c.is_whitespace()).collect();
        self.matches = (0..self.rows.len())
            .filter(|&i| {
                let hay = format!("{} {}", self.rows[i].name, self.rows[i].path.display()).to_lowercase();
                let mut it = hay.chars();
                q.iter().all(|c| it.any(|h| h == *c))
            })
            .collect();
        self.selected = self.selected.min(self.matches.len().saturating_sub(1));
    }

    pub fn selected_row(&self) -> Option<&PopupRow> {
        self.matches.get(self.selected).and_then(|&i| self.rows.get(i))
    }

    fn step(&mut self, delta: isize) {
        let n = self.matches.len() as isize;
        if n > 0 {
            self.selected = (self.selected as isize + delta).rem_euclid(n) as usize;
        }
    }
}

/// A click on the popup.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PopupHit {
    Row(usize),
    /// Open Recent: forget this row's folder.
    Remove(usize),
    /// Outside the popup.
    Backdrop,
    /// On the popup's own background.
    Body,
}

/// How a "save before closing?" question was answered.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Answer {
    Save,
    Discard,
    Cancel,
}

#[derive(Default)]
pub struct Tabs {
    /// Buffer ids, most recently active first.
    pub mru: Vec<u64>,
    pub popup: Option<Popup>,
    /// The tab the right-click menu is about (buffer id).
    menu_tab: Option<u64>,
    /// A file opened as a preview whose tab is still loading.
    pending_preview: Option<PathBuf>,
    /// The last preview open (a second one of the same file soon after,
    /// a double-click in the explorer, keeps the tab).
    last_preview_open: Option<(PathBuf, Instant)>,
    /// The last left click on a tab (buffer id), for double-click.
    last_tab_click: Option<(u64, Instant)>,
    /// Test runs: how the next "save before closing?" is answered.
    script_answer: Option<Answer>,
    /// Hot exit (`hot_exit.rs`).
    pub hot: crate::hot_exit::HotExitState,
    /// The stored state as last read or written (file states are looked
    /// up on every open).
    cache: RefCell<Option<workspace_store::Store>>,
    /// The frame the window was given at start (from the store, clamped
    /// to the screens) — in a background test run only recorded.
    restored_frame: Option<WindowFrame>,
    /// Background test runs: the frame the window "has" (the real one is
    /// parked off screen and must stay there).
    virtual_frame: Option<WindowFrame>,
    /// Folders listed in the native Open Recent menu, in its order.
    native_recent: Vec<PathBuf>,
    native_recent_synced: bool,
}

impl App {
    // ------------------------------------------------------------ queries

    fn tab_by_id(&self, id: u64) -> Option<usize> {
        self.files.iter().position(|f| f.editor.buffer.id.0 == id)
    }

    fn store(&self) -> std::cell::Ref<'_, Option<workspace_store::Store>> {
        if self.tabs.cache.borrow().is_none() {
            *self.tabs.cache.borrow_mut() = Some(workspace_store::load());
        }
        self.tabs.cache.borrow()
    }

    fn store_update(&self, f: impl FnOnce(&mut workspace_store::Store)) {
        let s = workspace_store::update(f);
        *self.tabs.cache.borrow_mut() = Some(s);
    }

    // ------------------------------------------------------------ menu

    /// Right-click on a tab: its menu. Returns false when (x, y) is not on
    /// a tab.
    pub(crate) fn tabs_context_menu(&mut self, x: f32, y: f32) -> bool {
        let Some(r) = self.renderer.as_ref() else { return false };
        let hit = r.hit_test(x, y, self.files.len(), 0, 0.0, 0, 0, 0, 0, false, false);
        let i = match hit {
            crate::renderer::HitTarget::Tab(i) | crate::renderer::HitTarget::TabClose(i) if i < self.files.len() => i,
            _ => return false,
        };
        let f = &self.files[i];
        let id = f.editor.buffer.id.0;
        let on_disk = (f.is_doc() || f.image.is_some()) && !f.untitled && f.path.exists();
        let mut items: Vec<CtxAction> = [TabAct::Close, TabAct::CloseOthers, TabAct::CloseLeft, TabAct::CloseRight, TabAct::CloseSaved, TabAct::CloseAll].into_iter().map(CtxAction::Tab).collect();
        items.push(CtxAction::Separator);
        items.push(CtxAction::Tab(if f.pinned { TabAct::Unpin } else { TabAct::Pin }));
        if is_preview(f) {
            items.push(CtxAction::Tab(TabAct::KeepOpen));
        }
        if on_disk {
            items.extend([CtxAction::Separator, CtxAction::Tab(TabAct::CopyPath), CtxAction::Tab(TabAct::CopyRelativePath), CtxAction::Separator, CtxAction::Tab(TabAct::RevealInExplorer), CtxAction::Tab(TabAct::RevealInFinder)]);
        }
        if f.is_doc() || f.image.is_some() {
            items.extend([CtxAction::Separator, CtxAction::Tab(TabAct::SplitRight), CtxAction::Tab(TabAct::SplitDown), CtxAction::Tab(TabAct::SplitLeft), CtxAction::Tab(TabAct::SplitUp)]);
        }
        self.tabs.menu_tab = Some(id);
        self.ctx_menu = Some(CtxMenu { x, y, items, path: None });
        self.request_redraw();
        true
    }

    /// A tab-menu entry was chosen (the tab it was opened on).
    pub(crate) fn run_tab_act(&mut self, act: TabAct) {
        let id = self.tabs.menu_tab.take().unwrap_or_else(|| self.active_file().editor.buffer.id.0);
        self.tab_act(act, id);
    }

    /// `act` on the tab whose buffer is `id`.
    pub(crate) fn tab_act(&mut self, act: TabAct, id: u64) {
        let Some(i) = self.tab_by_id(id) else { return };
        match act {
            TabAct::Close => {
                self.close_tab(i);
            }
            TabAct::CloseOthers | TabAct::CloseLeft | TabAct::CloseRight | TabAct::CloseSaved | TabAct::CloseAll => {
                let g = self.files[i].group;
                let group: Vec<usize> = (0..self.files.len()).filter(|&k| self.files[k].group == g).collect();
                let pos = group.iter().position(|&k| k == i).unwrap_or(0);
                let pick: Vec<usize> = match act {
                    TabAct::CloseOthers => group.iter().copied().filter(|&k| k != i).collect(),
                    TabAct::CloseLeft => group[..pos].to_vec(),
                    TabAct::CloseRight => group[pos + 1..].to_vec(),
                    TabAct::CloseSaved => group.iter().copied().filter(|&k| !self.files[k].editor.buffer.is_modified()).collect(),
                    _ => group.clone(),
                };
                // Pinned tabs stay.
                let ids: Vec<u64> = pick.into_iter().filter(|&k| !self.files[k].pinned).map(|k| self.files[k].editor.buffer.id.0).collect();
                let keep_front = matches!(act, TabAct::CloseOthers | TabAct::CloseLeft | TabAct::CloseRight);
                if keep_front {
                    self.switch_tab(i);
                }
                self.close_tabs(ids);
                if keep_front {
                    if let Some(k) = self.tab_by_id(id) {
                        self.switch_tab(k);
                    }
                }
            }
            TabAct::Pin | TabAct::Unpin => self.set_pinned(id, act == TabAct::Pin),
            TabAct::KeepOpen => {
                self.files[i].preview = None;
                self.save_session();
            }
            TabAct::CopyPath | TabAct::CopyRelativePath => {
                let p = self.files[i].path.clone();
                let a = if act == TabAct::CopyPath { CtxAction::CopyPath } else { CtxAction::CopyRelativePath };
                self.run_ctx_action(a, Some(p));
            }
            TabAct::RevealInFinder => {
                let p = self.files[i].path.clone();
                self.run_ctx_action(CtxAction::RevealInFinder, Some(p));
            }
            TabAct::RevealInExplorer => {
                self.switch_tab(i);
                self.run_command(crate::commands::Command::RevealActiveFile);
            }
            TabAct::SplitRight | TabAct::SplitDown | TabAct::SplitLeft | TabAct::SplitUp => {
                self.switch_tab(i);
                self.split_dir(match act {
                    TabAct::SplitDown => crate::panes::Dir::Down,
                    TabAct::SplitLeft => crate::panes::Dir::Left,
                    TabAct::SplitUp => crate::panes::Dir::Up,
                    _ => crate::panes::Dir::Right,
                });
            }
        }
        self.request_redraw();
    }

    /// Close the tabs holding these buffers, asking once about the unsaved
    /// work among them (listing it). Returns false if the user cancelled.
    pub(crate) fn close_tabs(&mut self, ids: Vec<u64>) -> bool {
        let closing: HashSet<u64> = ids.iter().copied().collect();
        // An inline answer never accepted goes before anything is asked.
        for &id in &ids {
            if let Some(i) = self.tab_by_id(id) {
                self.assist_closing(Some(i));
            }
        }
        // A tab whose file stays open in another view loses nothing.
        let loses = |me: &Self, i: usize| {
            let f = &me.files[i];
            f.editor.buffer.is_modified() && !(f.is_doc() && !f.untitled && me.files.iter().any(|o| !closing.contains(&o.editor.buffer.id.0) && o.is_doc() && o.path == f.path))
        };
        let mut dirty: Vec<u64> = Vec::new();
        let mut names: Vec<String> = Vec::new();
        for &id in &ids {
            if let Some(i) = self.tab_by_id(id).filter(|&i| loses(self, i)) {
                let name = self.files[i].display_name();
                // Two views of one file: asked about once.
                if !self.files[i].untitled && dirty.iter().any(|&d| self.tab_by_id(d).is_some_and(|j| self.files[j].path == self.files[i].path)) {
                    continue;
                }
                dirty.push(id);
                names.push(name);
            }
        }
        if !dirty.is_empty() {
            match self.ask_save_before_closing(&names) {
                Answer::Cancel => return false,
                Answer::Discard => {}
                Answer::Save => {
                    let active = self.active_file().editor.buffer.id.0;
                    for &id in &dirty {
                        let Some(i) = self.tab_by_id(id) else { continue };
                        self.active_idx = i;
                        let ok = self.save_active_file();
                        // A formatter answers later; write now (the tab is
                        // about to go).
                        self.flush_pending_save();
                        if !ok || self.tab_by_id(id).is_some_and(|i| self.files[i].untitled) {
                            self.active_idx = self.tab_by_id(active).unwrap_or(0);
                            return false;
                        }
                    }
                    self.active_idx = self.tab_by_id(active).unwrap_or(0);
                }
            }
        }
        for id in ids {
            if let Some(i) = self.tab_by_id(id) {
                // Decided above: no second question per tab.
                if self.files[i].editor.buffer.is_modified() {
                    self.files[i].editor.buffer.mark_saved();
                }
                self.close_tab(i);
            }
        }
        true
    }

    fn ask_save_before_closing(&mut self, names: &[String]) -> Answer {
        let msg = if names.len() == 1 {
            format!("Save changes to {} before closing?", names[0])
        } else {
            let mut list: Vec<String> = names.iter().take(12).map(|n| format!("  • {n}")).collect();
            if names.len() > 12 {
                list.push(format!("  … and {} more", names.len() - 12));
            }
            format!("Save changes to these {} files before closing?\n\n{}", names.len(), list.join("\n"))
        };
        if !crate::dialogs_enabled() || crate::background_launch() {
            let a = self.tabs.script_answer.take().unwrap_or(Answer::Discard);
            eprintln!("STATE tabs: asked once {:?} -> {a:?}", msg.replace('\n', " ⏎ "));
            return a;
        }
        let res = rfd::MessageDialog::new()
            .set_title("Unsaved changes")
            .set_description(&msg)
            .set_level(rfd::MessageLevel::Warning)
            .set_buttons(rfd::MessageButtons::YesNoCancelCustom(if names.len() == 1 { "Save".into() } else { "Save All".into() }, "Don't Save".into(), "Cancel".into()))
            .show();
        match res {
            rfd::MessageDialogResult::Yes => Answer::Save,
            rfd::MessageDialogResult::No => Answer::Discard,
            rfd::MessageDialogResult::Custom(l) if l.starts_with("Save") => Answer::Save,
            rfd::MessageDialogResult::Custom(l) if l == "Don't Save" => Answer::Discard,
            _ => Answer::Cancel,
        }
    }

    /// The bulk close commands, on the active tab.
    pub(crate) fn tabs_command(&mut self, act: TabAct) {
        let id = self.active_file().editor.buffer.id.0;
        match act {
            TabAct::Pin | TabAct::Unpin => {
                let pinned = self.active_file().pinned;
                self.set_pinned(id, !pinned);
            }
            _ => self.tab_act(act, id),
        }
    }

    /// ⌘K W style "Close All Editors" from the palette: every group, pinned
    /// tabs stay.
    pub(crate) fn close_all_unpinned(&mut self) {
        let ids: Vec<u64> = self.files.iter().filter(|f| !f.pinned).map(|f| f.editor.buffer.id.0).collect();
        self.close_tabs(ids);
    }

    // ------------------------------------------------------------ pins

    pub(crate) fn set_pinned(&mut self, id: u64, on: bool) {
        let Some(i) = self.tab_by_id(id) else { return };
        self.files[i].pinned = on;
        if on {
            self.files[i].preview = None;
        }
        self.order_pins();
        self.save_session();
        self.request_redraw();
    }

    /// Pinned tabs first in every group (a stable move: each group's tabs
    /// keep their order otherwise).
    pub(crate) fn order_pins(&mut self) {
        if !self.files.iter().any(|f| f.pinned) {
            return;
        }
        let active = self.active_file().editor.buffer.id.0;
        let (mut pinned, rest): (Vec<OpenFile>, Vec<OpenFile>) = std::mem::take(&mut self.files).into_iter().partition(|f| f.pinned);
        pinned.extend(rest);
        self.files = pinned;
        self.active_idx = self.tab_by_id(active).unwrap_or(0);
    }

    /// The close button of a pinned tab unpins it (as in VS Code). Returns
    /// whether it did.
    pub(crate) fn tabs_close_button(&mut self, idx: usize) -> bool {
        match self.files.get(idx) {
            Some(f) if f.pinned => {
                let id = f.editor.buffer.id.0;
                self.set_pinned(id, false);
                true
            }
            _ => false,
        }
    }

    // ------------------------------------------------------------ preview

    /// Open `path` in the group's preview tab (explorer click, search
    /// result, go to definition); `now`: synchronously, for callers that
    /// move the caret right after.
    pub(crate) fn open_preview(&mut self, path: PathBuf, now: bool) {
        let t = Instant::now();
        if !self.user_settings.preview_tabs || crate::imgdecode::is_image_path(&path) || crate::pdf::is_pdf_path(&path) {
            self.tabs.pending_preview = None;
            if now {
                self.open_file(path);
            } else {
                self.open_file_bg(path);
            }
            return;
        }
        let again = self.tabs.last_preview_open.as_ref().is_some_and(|(p, at)| *p == path && t.duration_since(*at) < DOUBLE_CLICK);
        self.tabs.last_preview_open = Some((path.clone(), t));
        if self.files.iter().any(|f| f.path == path && f.is_doc()) {
            self.tabs.pending_preview = None;
            self.open_file(path);
            if again {
                // Double-click in the explorer: keep it.
                self.files[self.active_idx].preview = None;
            }
            return;
        }
        if again && self.opening.contains_key(&path) {
            // Double-click on a file still loading in the background: it
            // arrives kept.
            self.tabs.pending_preview = None;
            return;
        }
        self.tabs.pending_preview = Some(path.clone());
        if now {
            self.open_file(path);
        } else {
            self.open_file_bg(path);
        }
    }

    /// `install_file` put a new tab at `active_idx`: its remembered view
    /// state, and — opened as a preview — it takes the place of the
    /// group's current preview tab.
    pub(crate) fn tabs_after_install(&mut self) {
        let i = self.active_idx;
        self.apply_file_state(i);
        let path = self.files[i].path.clone();
        if self.tabs.pending_preview.as_ref() != Some(&path) {
            return;
        }
        self.tabs.pending_preview = None;
        let id = self.files[i].editor.buffer.id.0;
        let g = self.files[i].group;
        let old = self.files.iter().position(|f| f.group == g && f.editor.buffer.id.0 != id && is_preview(f));
        let v = self.files[i].editor.buffer.version();
        self.files[i].preview = Some(v);
        if let Some(j) = old {
            let f = self.files.remove(i);
            self.files.insert(j, f);
            self.active_idx = j;
            self.close_tab(j + 1);
            self.active_idx = self.tab_by_id(id).unwrap_or(self.active_idx);
        }
    }

    /// A left click on tab `idx`: a second one soon after keeps a preview
    /// tab.
    pub(crate) fn tabs_tab_clicked(&mut self, idx: usize) {
        let Some(f) = self.files.get(idx) else { return };
        let id = f.editor.buffer.id.0;
        let t = Instant::now();
        if self.tabs.last_tab_click.is_some_and(|(i, at)| i == id && t.duration_since(at) < DOUBLE_CLICK) {
            if self.files[idx].preview.take().is_some() {
                self.save_session();
            }
            self.tabs.last_tab_click = None;
        } else {
            self.tabs.last_tab_click = Some((id, t));
        }
    }

    /// A tab was dragged to a new place: it is kept (no longer a preview),
    /// and pinned tabs stay in front.
    pub(crate) fn tabs_drag_finished(&mut self) {
        let i = self.active_idx;
        if let Some(f) = self.files.get_mut(i) {
            f.preview = None;
        }
        self.order_pins();
    }

    // ------------------------------------------------------------ MRU

    /// The active tab moved to the front of the recently-used list.
    pub(crate) fn tabs_note_active(&mut self) {
        let Some(f) = self.files.get(self.active_idx) else { return };
        let id = f.editor.buffer.id.0;
        if self.tabs.mru.first() != Some(&id) {
            self.tabs.mru.retain(|&x| x != id);
            self.tabs.mru.insert(0, id);
            self.tabs.mru.truncate(256);
        }
    }

    fn tab_row(&self, i: usize) -> PopupRow {
        let f = &self.files[i];
        let name = if f.is_doc() || f.image.is_some() { f.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "untitled".into()) } else { f.display_name() };
        let detail = if f.untitled {
            "unsaved".to_string()
        } else {
            let parent = f.path.parent().unwrap_or(Path::new(""));
            let rel = parent.strip_prefix(&self.workspace_root).unwrap_or(parent);
            rel.display().to_string()
        };
        PopupRow { name, detail, dirty: f.editor.buffer.is_modified(), pinned: f.pinned, preview: is_preview(f), dim: false, folder: false, id: f.editor.buffer.id.0, path: f.path.clone() }
    }

    /// ⌃Tab (`back`: ⌃⇧Tab): the switcher, on the tab used before this
    /// one. Returns false when the group has a single tab.
    pub(crate) fn open_switcher(&mut self, back: bool) -> bool {
        self.tabs_note_active();
        let g = self.focused_group();
        let in_group: Vec<usize> = (0..self.files.len()).filter(|&i| self.files[i].group == g).collect();
        let mut order: Vec<usize> = self.tabs.mru.iter().filter_map(|&id| in_group.iter().copied().find(|&i| self.files[i].editor.buffer.id.0 == id)).collect();
        for i in in_group {
            if !order.contains(&i) {
                order.push(i);
            }
        }
        if order.len() < 2 {
            return false;
        }
        let rows: Vec<PopupRow> = order.iter().map(|&i| self.tab_row(i)).collect();
        let n = rows.len();
        self.dismiss_overlays();
        self.tabs.popup = Some(Popup { kind: PopupKind::Switcher, matches: (0..n).collect(), selected: if back { n - 1 } else { 1 }, rows, query: String::new() });
        self.request_redraw();
        true
    }

    fn commit_popup(&mut self) {
        let Some(p) = self.tabs.popup.take() else { return };
        let Some(row) = p.selected_row().cloned() else {
            self.request_redraw();
            return;
        };
        match p.kind {
            PopupKind::Switcher => {
                if let Some(i) = self.tab_by_id(row.id) {
                    self.switch_tab(i);
                    self.focus_editor();
                }
            }
            PopupKind::Recent => self.open_recent_folder(row.path, false),
        }
        self.request_redraw();
    }

    /// Keys while the switcher or Open Recent is up. Returns whether the
    /// key was taken.
    pub(crate) fn tabs_key(&mut self, ev: &KeyInput) -> bool {
        if ev.state != ElementState::Pressed {
            return false;
        }
        let m = self.modifiers;
        // (⌃Tab / ⌃⇧Tab open the switcher: context bindings, `!terminalFocus
        // && !chatFocus`, `keymap.rs`.)
        let Some(kind) = self.tabs.popup.as_ref().map(|p| p.kind) else {
            return false;
        };
        let p = self.tabs.popup.as_mut().expect("popup");
        match &ev.logical_key {
            Key::Named(NamedKey::Tab) => p.step(if m.shift_key() { -1 } else { 1 }),
            Key::Named(NamedKey::ArrowDown) => p.step(1),
            Key::Named(NamedKey::ArrowUp) => p.step(-1),
            Key::Named(NamedKey::Escape) => self.tabs.popup = None,
            Key::Named(NamedKey::Enter) if kind == PopupKind::Recent && (m.super_key() || m.alt_key()) => {
                if let Some(row) = p.selected_row().cloned() {
                    self.tabs.popup = None;
                    self.open_recent_folder(row.path, true);
                }
            }
            Key::Named(NamedKey::Enter) => self.commit_popup(),
            Key::Named(NamedKey::Backspace) if kind == PopupKind::Recent && m.super_key() => {
                if let Some(i) = p.matches.get(p.selected).copied() {
                    self.remove_recent_row(i);
                }
            }
            Key::Named(NamedKey::Backspace) if kind == PopupKind::Recent => {
                p.query.pop();
                p.refilter();
            }
            _ if kind == PopupKind::Recent && !m.super_key() && !m.control_key() => {
                if let Some(t) = ev.text.as_ref().filter(|t| t.chars().all(|c| !c.is_control())) {
                    p.query.push_str(t);
                    p.selected = 0;
                    p.refilter();
                }
            }
            _ => {}
        }
        self.request_redraw();
        true
    }

    /// The modifier keys changed: letting go of ⌃ picks the switcher's row.
    pub(crate) fn tabs_modifiers_changed(&mut self) {
        if self.tabs.popup.as_ref().is_some_and(|p| p.kind == PopupKind::Switcher) && !self.modifiers.control_key() {
            self.commit_popup();
        }
    }

    pub(crate) fn tabs_popup_click(&mut self, hit: PopupHit) {
        match hit {
            PopupHit::Row(m) => {
                if let Some(p) = self.tabs.popup.as_mut() {
                    p.selected = m;
                }
                self.commit_popup();
            }
            PopupHit::Remove(m) => {
                if let Some(i) = self.tabs.popup.as_ref().and_then(|p| p.matches.get(m).copied()) {
                    self.remove_recent_row(i);
                }
            }
            PopupHit::Backdrop => self.tabs.popup = None,
            PopupHit::Body => {}
        }
        self.request_redraw();
    }

    // ------------------------------------------------------------ recent folders

    /// ⌥⌘O: the recently opened folders (this one excepted).
    pub(crate) fn open_recent_popup(&mut self) {
        let root = self.workspace_root.clone();
        let rows: Vec<PopupRow> = self
            .store()
            .as_ref()
            .map(|s| s.recent.iter().filter(|r| r.path != root).cloned().collect::<Vec<_>>())
            .unwrap_or_default()
            .into_iter()
            .map(|r| {
                let name = r.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| r.path.display().to_string());
                let missing = !r.path.is_dir();
                let parent = tilde(r.path.parent().unwrap_or(Path::new("/")));
                let detail = if missing { format!("not found · {parent}") } else { parent };
                PopupRow { name, detail, dirty: false, pinned: false, preview: false, dim: missing, folder: true, id: 0, path: r.path }
            })
            .collect();
        if rows.is_empty() {
            self.toast(ToastKind::Info, "No recently opened folders yet");
            return;
        }
        self.dismiss_overlays();
        self.palette = None;
        let n = rows.len();
        self.tabs.popup = Some(Popup { kind: PopupKind::Recent, rows, matches: (0..n).collect(), selected: 0, query: String::new() });
        self.request_redraw();
    }

    fn remove_recent_row(&mut self, row: usize) {
        let Some(p) = self.tabs.popup.as_mut() else { return };
        if row >= p.rows.len() {
            return;
        }
        let path = p.rows.remove(row).path;
        p.refilter();
        if p.rows.is_empty() {
            self.tabs.popup = None;
        }
        self.store_update(|s| s.remove_recent(&path));
        self.tabs.native_recent_synced = false;
        self.request_redraw();
    }

    /// Open a recent folder here (`new_window`: in another window).
    pub(crate) fn open_recent_folder(&mut self, path: PathBuf, new_window: bool) {
        if !path.is_dir() {
            self.toast(ToastKind::Error, format!("{} no longer exists (⌘⌫ in Open Recent removes it)", tilde(&path)));
            return;
        }
        if path == self.workspace_root {
            return;
        }
        if new_window {
            if crate::external_suppressed(format!("open in a new window: {}", path.display())) {
                return;
            }
            if let Ok(exe) = std::env::current_exe() {
                let _ = std::process::Command::new(exe).arg(&path).spawn();
            }
            return;
        }
        self.switch_workspace(path);
        self.tabs.native_recent_synced = false;
    }

    /// From the native File › Open Recent submenu: its `n`-th folder.
    pub(crate) fn open_recent_index(&mut self, n: usize) {
        if let Some(p) = self.tabs.native_recent.get(n).cloned() {
            self.open_recent_folder(p, false);
        }
    }

    pub(crate) fn clear_recent(&mut self) {
        let root = self.workspace_root.clone();
        self.store_update(|s| s.recent.retain(|r| r.path == root));
        self.tabs.native_recent_synced = false;
        self.toast(ToastKind::Info, "Cleared the list of recently opened folders");
    }

    /// Keep the native Open Recent submenu in step with the list.
    fn sync_native_recent(&mut self) {
        if self.tabs.native_recent_synced || self.native_menu_due || self.window.is_none() {
            return;
        }
        self.tabs.native_recent_synced = true;
        let root = self.workspace_root.clone();
        let list: Vec<PathBuf> = self.store().as_ref().map(|s| s.recent.iter().filter(|r| r.path != root).take(12).map(|r| r.path.clone()).collect()).unwrap_or_default();
        self.tabs.native_recent = list.clone();
        #[cfg(target_os = "macos")]
        crate::native_menu::set_recent(&list.iter().map(|p| (tilde(p), p.is_dir())).collect::<Vec<_>>());
    }

    // ------------------------------------------------------------ per-file state

    fn file_state_of(&self, i: usize) -> Option<FileState> {
        let f = self.files.get(i)?;
        if !f.is_doc() || f.untitled {
            return None;
        }
        let head = f.editor.buffer.selections.primary().head;
        let (line, col) = f.editor.buffer.offset_to_line_col(head);
        Some(FileState { path: f.path.clone(), line, col, top: f.editor.viewport.top_line, folds: f.editor.folds.ranges().iter().map(|r| r.0).collect(), lines: f.editor.buffer.line_count() })
    }

    /// Put back where `files[i]` was left last time it was open.
    fn apply_file_state(&mut self, i: usize) {
        let Some(f) = self.files.get(i).filter(|f| f.is_doc() && !f.untitled) else { return };
        let Some(st) = self.store().as_ref().and_then(|s| s.file_state(&f.path).cloned()) else { return };
        let ed = &mut self.files[i].editor;
        let lines = ed.buffer.line_count();
        ed.goto_line_col(st.line, st.col);
        ed.viewport.top_line = st.top.min(lines.saturating_sub(1) as u32);
        if st.lines == lines {
            for h in st.folds {
                // The grammar's region when known (else by indentation, or
                // once the outline worker has the grammar's regions).
                ed.restore_fold(h);
            }
        }
    }

    /// The file opened at startup is not installed through `install_file`:
    /// its caret, scroll and folds of last time (the session and the
    /// command line's `:line` still move the caret after).
    pub(crate) fn tabs_startup_file_state(&mut self) {
        self.apply_file_state(self.active_idx);
    }

    /// The folds remembered for `files[i]` again, after hot exit put its
    /// unsaved text back (replacing the whole text drops every fold).
    pub(crate) fn tabs_restore_folds(&mut self, i: usize) {
        let Some(f) = self.files.get(i).filter(|f| f.is_doc() && !f.untitled) else { return };
        let Some(st) = self.store().as_ref().and_then(|s| s.file_state(&f.path).cloned()) else { return };
        let ed = &mut self.files[i].editor;
        if st.lines == ed.buffer.line_count() {
            for h in st.folds {
                ed.restore_fold(h);
            }
        }
    }

    /// `close_tab` is about to drop `files[idx]`: remember where it was
    /// left (when it was the file's last view).
    pub(crate) fn tabs_before_close(&mut self, idx: usize) {
        let Some(f) = self.files.get(idx) else { return };
        let id = f.editor.buffer.id.0;
        self.tabs.mru.retain(|&x| x != id);
        let others = self.files.iter().filter(|o| o.is_doc() && o.path == f.path).count();
        if others > 1 {
            return;
        }
        if let Some(st) = self.file_state_of(idx) {
            self.store_update(|s| s.put_file_state(st));
        }
    }

    // ------------------------------------------------------------ session

    /// The editor layout for the store: tabs in strip order with group,
    /// pin and preview, the active ones, the divider.
    fn layout_snapshot(&self) -> Layout {
        let keep = |f: &OpenFile| !f.untitled && (f.is_doc() || f.image.as_ref().is_some_and(|v| !v.preview) || f.pdf.is_some());
        let mut tabs = Vec::new();
        let mut at: HashMap<usize, usize> = HashMap::new();
        for (i, f) in self.files.iter().enumerate().filter(|(_, f)| keep(f)) {
            at.insert(i, tabs.len());
            tabs.push(LayoutTab { path: f.path.clone(), group: f.group, pinned: f.pinned, preview: is_preview(f) });
        }
        Layout {
            groups: self.group_count,
            ratio: self.pane_tree.root_ratio(),
            active: at.get(&self.active_idx).copied(),
            group_active: (0..self.group_count).map(|g| self.group_active_idx(g).and_then(|i| at.get(&i).copied())).collect(),
            tabs,
            tree: (self.group_count > 1).then(|| self.pane_tree.clone()),
            zoom: self.pane_zoom,
        }
    }

    /// The window's frame now (`None` before there is a window).
    fn window_frame(&self) -> Option<WindowFrame> {
        if crate::background_launch() {
            return self.tabs.virtual_frame;
        }
        let w = self.window.as_ref()?;
        let scale = w.scale_factor();
        let pos = w.outer_position().ok()?.to_logical::<f64>(scale);
        let size = w.inner_size().to_logical::<f64>(scale);
        Some(WindowFrame { x: pos.x, y: pos.y, w: size.width, h: size.height, fullscreen: w.fullscreen().is_some(), maximized: w.is_maximized() })
    }

    /// Called by `save_session`: the layout, the window frame, where each
    /// open file is, and this folder at the top of Open Recent.
    pub(crate) fn tabs_save_state(&self) {
        // The session's tabs are still being opened: what is open now is
        // not the layout to keep (it is about to be put back).
        if self.res.restoring {
            return;
        }
        let root = self.workspace_root.clone();
        let layout = self.layout_snapshot();
        let zen = self.zen_on();
        let frame = self.window_frame();
        let states: Vec<FileState> = (0..self.files.len()).filter(|&i| !self.is_twin(i)).filter_map(|i| self.file_state_of(i)).collect();
        self.store_update(|s| {
            if s.recent.first().map(|r| &r.path) != Some(&root) && root != crate::onboarding::no_folder_dir() {
                s.note_recent(&root);
            }
            let w = s.workspace_mut(&root);
            w.layout = Some(layout);
            w.zen = zen;
            if let Some(f) = frame {
                // Full screen keeps the frame it had before.
                w.window = Some(match (f.fullscreen, w.window) {
                    (true, Some(old)) => WindowFrame { fullscreen: true, ..old },
                    _ => f,
                });
            }
            for st in states {
                s.put_file_state(st);
            }
        });
    }

    /// End of `restore_session`: the split layout, pins and previews, the
    /// unsaved buffers of last time, and this folder in Open Recent.
    pub(crate) fn tabs_after_restore(&mut self) {
        // Read afresh: another window may have written since.
        *self.tabs.cache.borrow_mut() = Some(workspace_store::load());
        let root = self.workspace_root.clone();
        if !self.no_folder() && self.store().as_ref().is_some_and(|s| s.recent.first().map(|r| &r.path) != Some(&root)) {
            self.store_update(|s| s.note_recent(&root));
        }
        self.restore_layout();
        // Zen mode as it was left (entered once the window exists).
        if self.store().as_ref().and_then(|s| s.workspace(&root)).is_some_and(|w| w.zen) {
            self.zen_restore_later();
        }
        self.hot_exit_restore();
        self.tabs.native_recent_synced = false;
        self.tabs.mru.clear();
        self.tabs_note_active();
    }

    fn restore_layout(&mut self) {
        let root = self.workspace_root.clone();
        let Some(layout) = self.store().as_ref().and_then(|s| s.workspace(&root)).and_then(|w| w.layout.clone()) else { return };
        if layout.tabs.is_empty() {
            return;
        }
        // The pane tree (a session before it had one: two groups side by
        // side, or one). Groups without a tab left close on normalizing.
        let n = layout.groups.max(1);
        let tree = match layout.tree.clone() {
            Some(t) if t.is_valid(n) => t,
            _ if n >= 2 => {
                let mut t = crate::panes::Node::two(layout.ratio);
                for g in 2..n {
                    t.split(g - 1, g, crate::panes::Dir::Right);
                }
                t
            }
            _ => crate::panes::Node::Leaf(0),
        };
        self.group_count = n;
        self.pane_tree = tree;
        self.pane_zoom = None;
        self.group_active = vec![0; n];
        let shows = |f: &OpenFile| f.is_doc() || f.image.is_some() || f.pdf.is_some();
        let mut placed: Vec<Option<u64>> = vec![None; layout.tabs.len()];
        let mut used: HashSet<u64> = HashSet::new();
        for (k, t) in layout.tabs.iter().enumerate() {
            let group = t.group.min(self.group_count - 1);
            let idx = match self.files.iter().position(|f| f.path == t.path && shows(f) && !used.contains(&f.editor.buffer.id.0)) {
                Some(i) => i,
                None => {
                    // The same file in the other group: a second view.
                    let Some(src) = self.files.iter().position(|f| f.path == t.path && shows(f)) else { continue };
                    let twin = self.make_view_of(src, group);
                    self.files.push(twin);
                    self.files.len() - 1
                }
            };
            let f = &mut self.files[idx];
            f.group = group;
            f.pinned = t.pinned;
            f.preview = (t.preview && !t.pinned).then(|| f.editor.buffer.version());
            used.insert(f.editor.buffer.id.0);
            placed[k] = Some(f.editor.buffer.id.0);
        }
        // Strip order as saved; anything else (the startup file) after.
        let rank: HashMap<u64, usize> = placed.iter().enumerate().filter_map(|(k, id)| id.map(|id| (id, k))).collect();
        let active = self.active_file().editor.buffer.id.0;
        let mut files: Vec<(usize, OpenFile)> = std::mem::take(&mut self.files).into_iter().enumerate().collect();
        files.sort_by_key(|(i, f)| rank.get(&f.editor.buffer.id.0).copied().unwrap_or(placed.len() + i));
        self.files = files.into_iter().map(|(_, mut f)| {
            if !rank.contains_key(&f.editor.buffer.id.0) {
                f.group = 0;
            }
            f
        }).collect();
        let id_at = |k: Option<usize>| k.and_then(|k| placed.get(k).copied().flatten());
        for g in 0..self.group_count {
            if let Some(id) = id_at(layout.group_active.get(g).copied().flatten()) {
                self.group_active[g] = id;
            }
        }
        let want = id_at(layout.active).unwrap_or(active);
        self.active_idx = self.tab_by_id(want).or_else(|| self.tab_by_id(active)).unwrap_or(0);
        self.order_pins();
        // Every group shows what it showed (normalizing may renumber
        // groups that lost all their tabs, so by buffer id).
        let shown: Vec<(usize, u64)> = (0..self.group_count).filter_map(|g| id_at(layout.group_active.get(g).copied().flatten()).map(|id| (g, id))).collect();
        self.normalize_groups();
        for (_, id) in shown {
            if let Some(i) = self.tab_by_id(id) {
                let g = self.files[i].group;
                if g != self.focused_group() && g < self.group_active.len() {
                    self.group_active[g] = id;
                }
            }
        }
        if let Some(z) = layout.zoom.filter(|&z| z < self.group_count && z == self.focused_group()) {
            self.pane_zoom = Some(z);
        }
        self.sync_pane_renderer();
    }

    /// Before the window exists: where it goes (the frame saved for this
    /// folder, moved onto today's screens). A background test run only
    /// records it — its window is parked off screen and must stay there.
    pub(crate) fn tabs_window_attrs(&mut self, attrs: winit::window::WindowAttributes, el: &winit::event_loop::ActiveEventLoop) -> winit::window::WindowAttributes {
        let root = self.workspace_root.clone();
        let saved = self.store().as_ref().and_then(|s| s.workspace(&root)).and_then(|w| w.window);
        let Some(saved) = saved else { return attrs };
        let screens: Vec<(f64, f64, f64, f64)> = el
            .available_monitors()
            .map(|m| {
                let s = m.scale_factor();
                let p = m.position().to_logical::<f64>(s);
                let z = m.size().to_logical::<f64>(s);
                (p.x, p.y, z.width, z.height)
            })
            .collect();
        let f = workspace_store::clamp_frame(saved, &screens, (880.0, 520.0));
        self.tabs.restored_frame = Some(f);
        if crate::background_launch() {
            self.tabs.virtual_frame = Some(f);
            return attrs;
        }
        if std::env::var_os("IDE2_WINDOW_SIZE").is_some() {
            return attrs;
        }
        let mut attrs = attrs.with_position(winit::dpi::LogicalPosition::new(f.x, f.y)).with_inner_size(winit::dpi::LogicalSize::new(f.w, f.h));
        if f.fullscreen {
            attrs = attrs.with_fullscreen(Some(winit::window::Fullscreen::Borderless(None)));
        } else if f.maximized {
            attrs = attrs.with_maximized(true);
        }
        attrs
    }

    // ------------------------------------------------------------ tick, tests

    /// From `about_to_wait`: hot exit's copies, the native Open Recent
    /// menu. Returns when it wants to run again.
    pub(crate) fn tabs_tick(&mut self, now: Instant) -> Option<Instant> {
        self.sync_native_recent();
        self.hot_exit_tick(now)
    }

    /// `STATE …` lines for `dump`.
    pub(crate) fn tabs_state_lines(&self) -> Vec<String> {
        let mut out = Vec::new();
        let groups: Vec<String> = (0..self.group_count)
            .map(|g| {
                let tabs: Vec<String> = (0..self.files.len())
                    .filter(|&i| self.files[i].group == g)
                    .map(|i| {
                        let f = &self.files[i];
                        let name = f.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                        let mut flags = String::new();
                        if i == self.active_idx {
                            flags.push('>');
                        }
                        if f.pinned {
                            flags.push_str("pin:");
                        }
                        if is_preview(f) {
                            flags.push_str("preview:");
                        }
                        let dirty = if f.editor.buffer.is_modified() { "*" } else { "" };
                        format!("{flags}{name}{dirty}")
                    })
                    .collect();
                format!("g{g}[{}]", tabs.join(" "))
            })
            .collect();
        out.push(format!("STATE tabstrip: {} ratio={:.2}", groups.join(" "), self.pane_tree.root_ratio()));
        if let Some(r) = self.renderer.as_ref() {
            let ranges: Vec<String> = r.tab_ranges().iter().filter_map(|&(i, a, b)| self.files.get(i).map(|f| format!("{}@{a:.0}-{b:.0}", f.path.file_name().unwrap_or_default().to_string_lossy()))).collect();
            out.push(format!("STATE tabranges: {}", ranges.join(" ")));
            let tints: Vec<String> = r.tab_tint_names().into_iter().filter_map(|(i, t)| self.files.get(i).map(|f| format!("{}={t}", f.path.file_name().unwrap_or_default().to_string_lossy()))).collect();
            out.push(format!("STATE tabtints: {}", tints.join(" ")));
        }
        let mru: Vec<String> = self.tabs.mru.iter().filter_map(|&id| self.tab_by_id(id)).map(|i| self.files[i].path.file_name().unwrap_or_default().to_string_lossy().to_string()).collect();
        out.push(format!("STATE mru: {}", mru.join(" ")));
        match &self.tabs.popup {
            Some(p) => {
                let rows: Vec<String> = p.matches.iter().map(|&i| {
                    let r = &p.rows[i];
                    format!("{}{}{}{}", r.name, if r.dirty { "*" } else { "" }, if r.dim { "(missing)" } else { "" }, if r.detail.is_empty() { String::new() } else { format!(" [{}]", r.detail) })
                }).collect();
                out.push(format!("STATE tabpopup: kind={:?} selected={} query={:?} rows={rows:?}", p.kind, p.selected, p.query));
            }
            None => out.push("STATE tabpopup: closed".into()),
        }
        let f = self.active_file();
        out.push(format!("STATE folds: {} {:?}", f.path.file_name().unwrap_or_default().to_string_lossy(), f.editor.folds.ranges()));
        out.push(format!("STATE window: frame={:?} restored={:?} background={}", self.window_frame(), self.tabs.restored_frame, crate::background_launch()));
        if let Some(s) = self.store().as_ref() {
            let recent: Vec<String> = s.recent.iter().map(|r| r.path.file_name().unwrap_or_default().to_string_lossy().to_string()).collect();
            out.push(format!("STATE recent: {recent:?} native={:?}", self.tabs.native_recent.iter().map(|p| p.file_name().unwrap_or_default().to_string_lossy().to_string()).collect::<Vec<_>>()));
        }
        out.push(self.hot_exit_state_line());
        out
    }

    /// Script hooks `cmd tabs:…`:
    /// `release` (let go of ⌃), `rclick:NAME` (right-click that tab),
    /// `menu:LABEL` (choose in the open right-click menu), `click:NAME`,
    /// `dclick:NAME`, `drag:NAME`, `answer:save|discard|cancel` (the next "save before
    /// closing?"), `frame:X,Y,W,H` (the window frame), `preview:PATH`.
    pub(crate) fn tabs_test_hook(&mut self, rest: &str) {
        let (verb, arg) = rest.split_once(':').unwrap_or((rest, ""));
        let tab_x = |me: &Self, name: &str| -> Option<(f32, f32)> {
            let r = me.renderer.as_ref()?;
            r.tab_ranges().iter().find(|&&(i, _, _)| me.files.get(i).is_some_and(|f| f.path.file_name().is_some_and(|n| n.to_string_lossy() == name))).map(|&(i, a, b)| (a + (b - a) * 0.35, r.tab_strip_y(i) + crate::renderer::TAB_H * 0.5))
        };
        match verb {
            "release" => {
                self.modifiers = winit::keyboard::ModifiersState::empty();
                self.tabs_modifiers_changed();
            }
            "rclick" | "click" | "dclick" => match tab_x(self, arg) {
                Some((x, y)) => {
                    let button = if verb == "rclick" { MouseButton::Right } else { MouseButton::Left };
                    self.on_cursor_moved(x, y);
                    for _ in 0..if verb == "dclick" { 2 } else { 1 } {
                        self.on_mouse_input(ElementState::Pressed, button);
                        self.on_mouse_input(ElementState::Released, button);
                    }
                }
                None => eprintln!("SCRIPT ! no tab named {arg:?}"),
            },
            "drag" => match tab_x(self, arg) {
                // Press on the tab, slide it one tab-width left, let go.
                Some((x, y)) => {
                    self.on_cursor_moved(x, y);
                    self.on_mouse_input(ElementState::Pressed, MouseButton::Left);
                    for k in 1..=8 {
                        self.on_cursor_moved(x - 16.0 * k as f32, y);
                    }
                    self.on_mouse_input(ElementState::Released, MouseButton::Left);
                }
                None => eprintln!("SCRIPT ! no tab named {arg:?}"),
            },
            "menu" => {
                let pick = self.ctx_menu.as_ref().and_then(|m| m.items.iter().position(|a| a.label() == arg));
                match pick {
                    Some(i) => {
                        let m = self.ctx_menu.take().expect("menu");
                        self.run_ctx_action(m.items[i], m.path);
                    }
                    None => eprintln!("SCRIPT ! no menu item {arg:?} in {:?}", self.ctx_menu.as_ref().map(|m| m.items.iter().map(|a| a.label()).collect::<Vec<_>>())),
                }
            }
            "answer" => {
                self.tabs.script_answer = Some(match arg {
                    "save" => Answer::Save,
                    "cancel" => Answer::Cancel,
                    _ => Answer::Discard,
                })
            }
            "frame" => {
                let n: Vec<f64> = arg.split(',').filter_map(|v| v.trim().parse().ok()).collect();
                if n.len() == 4 {
                    let f = WindowFrame { x: n[0], y: n[1], w: n[2], h: n[3], ..Default::default() };
                    if crate::background_launch() {
                        self.tabs.virtual_frame = Some(f);
                    } else if let Some(w) = self.window.as_ref() {
                        w.set_outer_position(winit::dpi::LogicalPosition::new(f.x, f.y));
                        let _ = w.request_inner_size(winit::dpi::LogicalSize::new(f.w, f.h));
                    }
                }
            }
            "preview" => {
                let p = self.workspace_root.join(arg);
                self.open_preview(p, true);
            }
            // The process dies without quitting (a crash, minus the crash
            // reporter): what hot exit copied a second after typing stays.
            "crash" => std::process::exit(3),
            _ => eprintln!("SCRIPT ! unknown tabs hook {rest:?}"),
        }
        self.request_redraw();
    }
}

/// `~/projects/x` for a path in the home folder.
pub fn tilde(p: &Path) -> String {
    match dirs::home_dir().and_then(|h| p.strip_prefix(&h).ok().map(Path::to_path_buf)) {
        Some(rel) if rel.as_os_str().is_empty() => "~".into(),
        Some(rel) => format!("~/{}", rel.display()),
        None => p.display().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(name: &str, path: &str) -> PopupRow {
        PopupRow { name: name.into(), detail: String::new(), dirty: false, pinned: false, preview: false, dim: false, folder: true, id: 0, path: PathBuf::from(path) }
    }

    #[test]
    fn popup_filters_by_subsequence_and_wraps() {
        let mut p = Popup { kind: PopupKind::Recent, rows: vec![row("ide_2", "/u/projects/ide_2"), row("web", "/u/work/web"), row("notes", "/u/notes")], matches: vec![0, 1, 2], selected: 0, query: String::new() };
        p.step(-1);
        assert_eq!(p.selected, 2);
        p.step(1);
        assert_eq!(p.selected, 0);
        p.query = "wk".into();
        p.refilter();
        assert_eq!(p.matches, vec![1], "w…k in /u/work/web");
        p.query = "zz".into();
        p.refilter();
        assert!(p.matches.is_empty());
        assert!(p.selected_row().is_none());
    }

    #[test]
    fn preview_ends_with_an_edit_or_a_pin() {
        let mut f = OpenFile::new(PathBuf::from("/x/a.rs"), "fn a() {}\n".into(), 1);
        assert!(!is_preview(&f));
        f.preview = Some(f.editor.buffer.version());
        assert!(is_preview(&f));
        f.pinned = true;
        assert!(!is_preview(&f));
        f.pinned = false;
        f.editor.buffer.insert(0, "x");
        assert!(!is_preview(&f), "edited");
    }

    #[test]
    fn tab_acts_have_labels_and_shortcuts_from_the_keymap() {
        assert_eq!(TabAct::CloseRight.label(), "Close to the Right");
        assert_eq!(TabAct::Close.shortcut(), Some("⌘W"));
        assert_eq!(TabAct::SplitRight.shortcut(), Some("⌘\\"));
        // A chord (VS Code's ⌘K U, `keymap.rs`).
        assert_eq!(TabAct::CloseSaved.shortcut(), Some("⌘K U"));
        assert_eq!(TabAct::CloseRight.shortcut(), None);
    }
}
