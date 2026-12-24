//! Project text search in the Search sidebar: its state, keys and clicks,
//! the background search (`search.rs`), results kept current while open
//! buffers are edited, replace across files with a confirmation, history,
//! "Find in Folder…", and the find bar's history / find in selection.
//! Drawing is `search_view.rs`; structural mode is `ssr_ui.rs`.

use std::cell::Cell;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use winit::event::{ElementState, MouseScrollDelta};
use winit::keyboard::{Key, NamedKey};

use crate::commands::{Command, KeyInput};
use crate::field::{FieldEvent, FieldState};
use crate::search::{self, FileMatches, HistKind, HistNav, LineMatch};
use crate::{ssr_ui, App, SearchHit, SidebarView, ToastKind, UserEvent};

/// Height of one row of the results list (file header or match).
pub const ROW: f32 = 22.0;
/// A searched open buffer was edited: look at it again after this pause.
const REFRESH_AFTER: Duration = Duration::from_millis(300);

/// Which input of the Search view has the keyboard (or the result list).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Focus {
    #[default]
    Query,
    Replace,
    Include,
    Exclude,
    /// The result list: ↑/↓ move, Enter opens, ⌫ dismisses.
    Results,
}

/// Click targets of the text Search view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchZone {
    Focus(Focus),
    ToggleCase,
    ToggleWord,
    ToggleRegex,
    /// Search files `.gitignore` leaves out.
    ToggleIgnored,
    /// Show / hide the include and exclude fields.
    ToggleFilters,
    ReplaceAll,
    ConfirmReplace,
    CancelReplace,
    /// A file header: fold or unfold its matches.
    File(u32),
    /// A match (file, match): open it.
    Open(u32, u32),
    /// Take a match / a whole file out of the list (and out of Replace All).
    Dismiss(u32, u32),
    DismissFile(u32),
    CollapseAll,
    ExpandAll,
    Clear,
}

/// Click targets of the quick text finder (`QuickTextSearch`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuickZone {
    /// Outside the picker: close it.
    Close,
    /// Inside it, not on a row.
    Body,
    /// A match (file, match): open it.
    Open(u32, u32),
    /// Show the query in the Search view.
    ToSearchView,
}

/// Rows the quick finder shows at once.
pub const QUICK_ROWS: usize = 14;
/// Generations of quick-finder searches carry this bit, so their results
/// (the same `UserEvent::Search`) go to the finder, not the Search view.
const QUICK_BIT: u64 = 1 << 62;

/// The quick text finder: a picker that searches the project as you type,
/// results grouped by file; Enter opens one.
#[derive(Debug, Clone, Default)]
pub struct QuickFinder {
    pub query: String,
    pub field: FieldState,
    pub files: Vec<FileMatches>,
    /// The selected match (file, match).
    pub selected: Option<(usize, usize)>,
    /// First row shown.
    pub scroll: usize,
    pub searching: bool,
    pub generation: u64,
    cancel: Arc<AtomicU64>,
    pub truncated: bool,
}

impl QuickFinder {
    pub fn total(&self) -> usize {
        self.files.iter().map(|f| f.matches.len()).sum()
    }

    /// Row index of match (fi, mi): each file is a header row, then its
    /// matches.
    pub fn row_of(&self, fi: usize, mi: usize) -> usize {
        self.files[..fi.min(self.files.len())].iter().map(|f| 1 + f.matches.len()).sum::<usize>() + 1 + mi
    }

    pub fn row_count(&self) -> usize {
        self.files.iter().map(|f| 1 + f.matches.len()).sum()
    }

    pub fn row_at(&self, mut row: usize) -> Option<Row> {
        for (fi, f) in self.files.iter().enumerate() {
            let n = 1 + f.matches.len();
            if row < n {
                return Some(if row == 0 { Row::File(fi) } else { Row::Match(fi, row - 1) });
            }
            row -= n;
        }
        None
    }

    fn step(&mut self, forward: bool) {
        if self.files.is_empty() {
            return;
        }
        let (fi, mi) = self.selected.unwrap_or((0, 0));
        self.selected = Some(if forward {
            if mi + 1 < self.files[fi].matches.len() {
                (fi, mi + 1)
            } else if fi + 1 < self.files.len() {
                (fi + 1, 0)
            } else {
                (fi, mi)
            }
        } else if mi > 0 {
            (fi, mi - 1)
        } else if fi > 0 {
            (fi - 1, self.files[fi - 1].matches.len().saturating_sub(1))
        } else {
            (0, 0)
        });
        // Keep the selection (and its file's header) in view.
        if let Some((fi, mi)) = self.selected {
            let row = self.row_of(fi, mi);
            if row < self.scroll + 1 {
                self.scroll = if mi == 0 { row.saturating_sub(1) } else { row };
            } else if row >= self.scroll + QUICK_ROWS {
                self.scroll = row + 1 - QUICK_ROWS;
            }
        }
    }
}

/// A row of the results list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Row {
    File(usize),
    Match(usize, usize),
}

#[derive(Debug, Clone, Default)]
pub struct SearchPanel {
    pub query: String,
    pub query_field: FieldState,
    /// Replacement text for project-wide replace.
    pub replace: String,
    pub replace_field: FieldState,
    /// Comma-separated globs (`src, *.ts`; `./dir` from the root).
    pub include: String,
    pub include_field: FieldState,
    pub exclude: String,
    pub exclude_field: FieldState,
    pub focus: Focus,
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub regex: bool,
    pub include_ignored: bool,
    /// The include / exclude fields are shown.
    pub show_filters: bool,
    /// Results in workspace order, one entry per file.
    pub files: Vec<FileMatches>,
    /// Files whose matches are folded away.
    pub collapsed: HashSet<PathBuf>,
    /// The selected match (file, match).
    pub selected: Option<(usize, usize)>,
    /// How far the list is scrolled, in pixels.
    pub scroll: f32,
    /// A search is running on worker threads; `generation` names the
    /// newest, so batches of a superseded one are dropped.
    pub searching: bool,
    pub generation: u64,
    cancel: Arc<AtomicU64>,
    /// The results on screen belong to the previous query; they stay until
    /// the new search reports (so typing does not flicker).
    pub superseded: bool,
    /// Why the query (or a glob) cannot be searched, in words.
    pub error: Option<String>,
    pub stats: Option<search::Stats>,
    /// The query and options the results on screen were found with.
    pub searched: Option<(String, search::Options)>,
    /// The Replace All confirmation is showing.
    pub confirm: bool,
    /// What the last replace did.
    pub notice: Option<String>,
    /// Matches taken out of the list (file, line, column); cleared by a new
    /// query.
    dismissed: HashSet<(PathBuf, u32, u32)>,
    /// Open buffers among the results, at the version searched.
    watched: Vec<(PathBuf, u64)>,
    pub refresh_due: Option<Instant>,
    /// The list shows references (Find All References), not a search.
    pub references: Option<usize>,
    pub history: search::History,
    /// ↑/↓ walks through history: query, replace, include, exclude.
    pub hist: [HistNav; 4],
    /// The result list's extent on screen (top, bottom), set when drawn.
    pub list_area: Cell<(f32, f32)>,
    /// Structural search (`ssr_ui.rs`): the view shows it instead of text
    /// search while `ssr.active`.
    pub ssr: ssr_ui::SsrPanel,
    /// The quick text finder, while it is open; and its last query.
    pub quick: Option<QuickFinder>,
    pub quick_last: String,
}

impl SearchPanel {
    pub fn total(&self) -> usize {
        self.files.iter().map(|f| f.matches.len()).sum()
    }

    /// The options as set in the view (smart case from the settings).
    pub fn options(&self, smart_case: bool) -> search::Options {
        search::Options {
            case_sensitive: self.case_sensitive,
            whole_word: self.whole_word,
            regex: self.regex,
            include: self.include.clone(),
            exclude: self.exclude.clone(),
            include_ignored: self.include_ignored,
            smart_case,
        }
    }

    fn rows_of(&self, fi: usize) -> usize {
        let f = &self.files[fi];
        1 + if self.collapsed.contains(&f.path) { 0 } else { f.matches.len() }
    }

    /// Rows in the list (file headers and unfolded matches).
    pub fn row_count(&self) -> usize {
        (0..self.files.len()).map(|fi| self.rows_of(fi)).sum()
    }

    /// The row at index `row`.
    pub fn row_at(&self, mut row: usize) -> Option<Row> {
        for fi in 0..self.files.len() {
            let n = self.rows_of(fi);
            if row < n {
                return Some(if row == 0 { Row::File(fi) } else { Row::Match(fi, row - 1) });
            }
            row -= n;
        }
        None
    }

    /// Index of the row showing match `mi` of file `fi` (its header when
    /// folded).
    pub fn row_of(&self, fi: usize, mi: usize) -> usize {
        let before: usize = (0..fi.min(self.files.len())).map(|i| self.rows_of(i)).sum();
        let folded = self.files.get(fi).is_none_or(|f| self.collapsed.contains(&f.path));
        before + if folded { 0 } else { 1 + mi }
    }

    /// The first row drawn and the pixel offset of the list (the scroll
    /// clamped to the list's length).
    pub fn max_scroll(&self) -> f32 {
        let (top, bottom) = self.list_area.get();
        // Whole rows are drawn: the last one must fit entirely.
        let visible = ((bottom - top) / ROW).floor().max(1.0) as usize;
        self.row_count().saturating_sub(visible) as f32 * ROW
    }

    /// Text and caret of the focused input (none for the result list).
    fn field_mut(&mut self, f: Focus) -> Option<(&mut String, &mut FieldState)> {
        match f {
            Focus::Query => Some((&mut self.query, &mut self.query_field)),
            Focus::Replace => Some((&mut self.replace, &mut self.replace_field)),
            Focus::Include => Some((&mut self.include, &mut self.include_field)),
            Focus::Exclude => Some((&mut self.exclude, &mut self.exclude_field)),
            Focus::Results => None,
        }
    }

    /// The match after (or before) the selected one, wrapping.
    fn step(&self, forward: bool) -> Option<(usize, usize)> {
        if self.files.is_empty() {
            return None;
        }
        let Some((fi, mi)) = self.selected.filter(|(fi, mi)| self.files.get(*fi).is_some_and(|f| *mi < f.matches.len())) else {
            return if forward { Some((0, 0)) } else { Some((self.files.len() - 1, self.files.last()?.matches.len().checked_sub(1)?)) };
        };
        if forward {
            if mi + 1 < self.files[fi].matches.len() {
                Some((fi, mi + 1))
            } else {
                Some(((fi + 1) % self.files.len(), 0))
            }
        } else if mi > 0 {
            Some((fi, mi - 1))
        } else {
            let pf = (fi + self.files.len() - 1) % self.files.len();
            Some((pf, self.files[pf].matches.len().saturating_sub(1)))
        }
    }
}

fn hist_slot(f: Focus) -> Option<(usize, HistKind)> {
    match f {
        Focus::Query => Some((0, HistKind::Query)),
        Focus::Replace => Some((1, HistKind::Replace)),
        Focus::Include => Some((2, HistKind::Include)),
        Focus::Exclude => Some((3, HistKind::Exclude)),
        Focus::Results => None,
    }
}

/// Group flat hits (Find All References) into files, in their order.
fn group_hits(root: &Path, hits: Vec<SearchHit>) -> Vec<FileMatches> {
    let mut files: Vec<FileMatches> = Vec::new();
    for h in hits {
        let indent = h.text.len() - h.text.trim_start().len();
        let text = h.text.trim().to_string();
        let start = (h.col as usize).saturating_sub(h.text[..indent].chars().count());
        // The identifier at the reference.
        let len = text.chars().skip(start).take_while(|c| c.is_alphanumeric() || *c == '_').count().max(1);
        let m = LineMatch { line: h.line, col: h.col, len: len as u32, text, hl: (start as u32, (start + len) as u32) };
        match files.iter_mut().find(|f| f.path == h.path) {
            Some(f) => f.matches.push(m),
            None => {
                let order = files.len();
                files.push(FileMatches { rel: search::rel_path(root, &h.path), path: h.path, order, matches: vec![m], version: None });
            }
        }
    }
    files
}

fn unescape_hook(s: &str) -> String {
    s.replace("\\n", "\n").replace("\\t", "\t")
}

impl App {
    fn search_opts(&self) -> search::Options {
        self.search.options(self.user_settings.search_smart_case)
    }

    /// Search the workspace for the query, on worker threads; results
    /// stream in as `UserEvent::Search` batches. A search still running is
    /// stopped.
    pub(crate) fn run_search(&mut self) {
        let opts = self.search_opts();
        let root = self.workspace_root.clone();
        let s = &mut self.search;
        s.notice = None;
        s.confirm = false;
        s.references = None;
        s.refresh_due = None;
        s.generation += 1;
        s.cancel.store(s.generation, Ordering::Relaxed);
        let error = if s.query.is_empty() {
            None
        } else {
            search::compile(&s.query, &opts).err().or_else(|| search::PathFilter::new(&opts.include, &opts.exclude).err())
        };
        if s.query.is_empty() || error.is_some() {
            s.error = error;
            s.files.clear();
            s.searching = false;
            s.superseded = false;
            s.stats = None;
            s.searched = None;
            s.selected = None;
            s.scroll = 0.0;
            s.watched.clear();
            self.request_redraw();
            return;
        }
        s.error = None;
        // A new query brings dismissed matches back.
        if s.searched.as_ref().is_none_or(|(q, o)| *q != s.query || *o != opts) {
            s.dismissed.clear();
        }
        s.searching = true;
        s.superseded = true;
        // Open documents are searched as they are in the editor.
        let mut open = std::collections::HashMap::new();
        for f in &self.files {
            if f.is_doc() && !f.untitled && !open.contains_key(&f.path) {
                open.insert(f.path.clone(), (f.editor.buffer.rope().clone(), f.editor.buffer.version()));
            }
        }
        let job = search::Job {
            query: s.query.clone(),
            opts,
            root,
            files: self.workspace_files.clone(),
            open,
            generation: s.generation,
            cancel: s.cancel.clone(),
            skip_name: crate::is_unopenable_name,
        };
        let proxy = self.proxy.clone();
        let _ = std::thread::Builder::new().name("ide2-search".into()).spawn(move || {
            search::run_job(job, |ev| {
                let _ = proxy.send_event(UserEvent::Search(ev));
            })
        });
        self.request_redraw();
    }

    /// Results from the worker threads.
    pub(crate) fn search_event(&mut self, ev: search::SearchEvent) {
        let generation = match &ev {
            search::SearchEvent::Batch { generation, .. } | search::SearchEvent::Done { generation, .. } => *generation,
        };
        if generation & QUICK_BIT != 0 {
            self.quick_event(ev);
            return;
        }
        let s = &mut self.search;
        let take_over = |s: &mut SearchPanel| {
            if s.superseded {
                s.superseded = false;
                s.files.clear();
                s.selected = None;
                s.scroll = 0.0;
                s.watched.clear();
            }
        };
        match ev {
            search::SearchEvent::Batch { generation, files } => {
                if generation != s.generation {
                    return;
                }
                take_over(s);
                for f in files {
                    if let Some(v) = f.version {
                        s.watched.push((f.path.clone(), v));
                    }
                    let at = s.files.partition_point(|x| x.order < f.order);
                    if let Some((sf, _)) = s.selected.as_mut() {
                        if at <= *sf {
                            *sf += 1;
                        }
                    }
                    s.files.insert(at, f);
                }
            }
            search::SearchEvent::Done { generation, stats } => {
                if generation != s.generation {
                    return;
                }
                take_over(s);
                s.searching = false;
                s.stats = Some(stats);
                let opts = self.search.options(self.user_settings.search_smart_case);
                let s = &mut self.search;
                s.searched = Some((s.query.clone(), opts));
            }
        }
        self.request_redraw();
    }

    /// Show Find All References in the Search view.
    pub(crate) fn search_show_hits(&mut self, hits: Vec<SearchHit>) {
        let root = self.workspace_root.clone();
        let s = &mut self.search;
        s.generation += 1;
        s.cancel.store(s.generation, Ordering::Relaxed);
        let n = hits.len();
        s.query = String::new();
        s.query_field = FieldState::default();
        s.files = group_hits(&root, hits);
        s.searching = false;
        s.superseded = false;
        s.error = None;
        s.stats = None;
        s.searched = None;
        s.confirm = false;
        s.notice = None;
        s.selected = None;
        s.scroll = 0.0;
        s.watched.clear();
        s.references = Some(n);
        s.ssr.active = false;
    }

    /// Show the Search view with the include field set to `dir` (the
    /// explorer's "Find in Folder…").
    pub(crate) fn search_in_folder(&mut self, dir: &Path) {
        let rel = search::rel_path(&self.workspace_root, dir);
        let s = &mut self.search;
        s.ssr.active = false;
        s.include = if rel.is_empty() { String::new() } else { format!("./{}", search::escape_glob(&rel)) };
        s.include_field = FieldState::at_end(&s.include);
        s.show_filters = true;
        s.focus = Focus::Query;
        s.query_field.select_all(&s.query);
        self.show_sidebar_view(SidebarView::Search);
        self.search_focused = true;
        self.git_panel.focused = false;
        self.run_search();
    }

    /// Remember what is in the fields (a search was used: Enter, a result
    /// opened, a replace, the view left).
    pub(crate) fn search_commit_history(&mut self, with_replace: bool) {
        let root = self.workspace_root.clone();
        let s = &mut self.search;
        if s.query.is_empty() || s.error.is_some() {
            return;
        }
        s.history.push(&root, HistKind::Query, &s.query.clone());
        if with_replace {
            s.history.push(&root, HistKind::Replace, &s.replace.clone());
        }
        if !s.include.trim().is_empty() {
            s.history.push(&root, HistKind::Include, &s.include.clone());
        }
        if !s.exclude.trim().is_empty() {
            s.history.push(&root, HistKind::Exclude, &s.exclude.clone());
        }
    }

    /// ↑ / ↓ in a field: an earlier (or later) entry of its history.
    fn search_history_step(&mut self, older: bool) {
        let root = self.workspace_root.clone();
        let focus = self.search.focus;
        let Some((slot, kind)) = hist_slot(focus) else { return };
        let s = &mut self.search;
        s.history.ensure(&root);
        let list = s.history.list(kind).to_vec();
        let current = s.field_mut(focus).map(|(t, _)| t.clone()).unwrap_or_default();
        if let Some(text) = s.hist[slot].step(&list, &current, older) {
            if let Some((t, f)) = s.field_mut(focus) {
                *t = text;
                *f = FieldState::at_end(t);
            }
            if focus != Focus::Replace {
                self.run_search();
            }
        }
    }

    pub(crate) fn search_toggle(&mut self, zone: SearchZone) {
        let s = &mut self.search;
        match zone {
            SearchZone::ToggleCase => s.case_sensitive = !s.case_sensitive,
            SearchZone::ToggleWord => s.whole_word = !s.whole_word,
            SearchZone::ToggleRegex => s.regex = !s.regex,
            SearchZone::ToggleIgnored => s.include_ignored = !s.include_ignored,
            _ => return,
        }
        self.run_search();
    }

    /// The project search view has the keyboard (its option shortcuts
    /// apply to it instead of the find bar).
    pub(crate) fn search_has_keyboard(&self) -> bool {
        self.sidebar_visible && self.sidebar_view == SidebarView::Search && self.search_focused && !self.search.ssr.active
    }

    pub(crate) fn handle_search_key(&mut self, ev: &KeyInput) -> bool {
        if ev.state != ElementState::Pressed {
            return false;
        }
        if self.search.ssr.active {
            return self.ssr_key(ev);
        }
        let mods = self.modifiers;
        // (⌥⌘C, Copy Path elsewhere, toggles case here: a context binding,
        // `searchViewletFocus`, `keymap.rs`.)
        let toggle = match crate::commands::lookup(ev, mods) {
            Some(Command::ToggleFindCase) => Some(SearchZone::ToggleCase),
            Some(Command::ToggleFindWholeWord) => Some(SearchZone::ToggleWord),
            Some(Command::ToggleFindRegex) => Some(SearchZone::ToggleRegex),
            _ => None,
        };
        if let Some(zone) = toggle {
            self.search_toggle(zone);
            return true;
        }
        if self.search.focus == Focus::Results {
            return self.search_results_key(ev);
        }
        if let Key::Named(named) = &ev.logical_key {
            match named {
                NamedKey::Tab => {
                    let s = &mut self.search;
                    let mut order = vec![Focus::Query, Focus::Replace];
                    if s.show_filters {
                        order.extend([Focus::Include, Focus::Exclude]);
                    }
                    let i = order.iter().position(|f| *f == s.focus).unwrap_or(0);
                    let n = order.len();
                    s.focus = if mods.shift_key() { order[(i + n - 1) % n] } else { order[(i + 1) % n] };
                    self.request_redraw();
                    return true;
                }
                // ⌘↓: into the result list (VS Code's Focus Search List).
                NamedKey::ArrowDown if mods.super_key() || mods.control_key() => {
                    if self.search.total() > 0 {
                        self.search.focus = Focus::Results;
                        if self.search.selected.is_none() {
                            self.search.selected = self.search.step(true);
                        }
                        self.search_reveal_selected();
                    }
                    self.request_redraw();
                    return true;
                }
                NamedKey::ArrowUp | NamedKey::ArrowDown if !mods.super_key() && !mods.control_key() && !mods.alt_key() => {
                    self.search_history_step(*named == NamedKey::ArrowUp);
                    self.request_redraw();
                    return true;
                }
                _ => {}
            }
        }
        let focus = self.search.focus;
        let Some((text, field)) = self.search.field_mut(focus) else { return false };
        match field.key(text, ev, mods, false) {
            FieldEvent::Cancel => {
                if self.search.confirm {
                    self.search.confirm = false;
                } else {
                    self.search_commit_history(false);
                    self.close_search();
                }
            }
            FieldEvent::Submit => {
                let primary = mods.super_key() || mods.control_key();
                if self.search.confirm {
                    self.search_apply_replace();
                } else if primary || focus == Focus::Replace {
                    self.replace_all_in_files();
                } else {
                    // Enter walks the results (⇧Enter backwards), the
                    // keyboard staying here.
                    self.search_commit_history(false);
                    self.search_next(!mods.shift_key(), false);
                }
            }
            FieldEvent::Edited => {
                if let Some((slot, _)) = hist_slot(focus) {
                    self.search.hist[slot].reset();
                }
                self.search.confirm = false;
                if focus != Focus::Replace {
                    self.run_search();
                }
            }
            FieldEvent::Moved => {}
            FieldEvent::Ignored => self.field_fallthrough(ev),
        }
        self.request_redraw();
        true
    }

    /// Keys while the result list has the keyboard.
    fn search_results_key(&mut self, ev: &KeyInput) -> bool {
        let mods = self.modifiers;
        match &ev.logical_key {
            Key::Named(NamedKey::ArrowDown) | Key::Named(NamedKey::ArrowUp) if !mods.super_key() => {
                let down = matches!(&ev.logical_key, Key::Named(NamedKey::ArrowDown));
                self.search.selected = self.search.step(down);
                if let Some((fi, _)) = self.search.selected {
                    let p = self.search.files[fi].path.clone();
                    self.search.collapsed.remove(&p);
                }
                self.search_reveal_selected();
            }
            Key::Named(NamedKey::ArrowUp) | Key::Named(NamedKey::Escape) => self.search.focus = Focus::Query,
            Key::Named(NamedKey::Enter) => {
                if let Some((fi, mi)) = self.search.selected {
                    self.search_open_match(fi, mi, false);
                }
            }
            Key::Named(NamedKey::ArrowLeft) | Key::Named(NamedKey::ArrowRight) => {
                if let Some((fi, _)) = self.search.selected {
                    let p = self.search.files[fi].path.clone();
                    if matches!(&ev.logical_key, Key::Named(NamedKey::ArrowLeft)) {
                        self.search.collapsed.insert(p);
                    } else {
                        self.search.collapsed.remove(&p);
                    }
                    self.search_reveal_selected();
                }
            }
            Key::Named(NamedKey::Backspace) | Key::Named(NamedKey::Delete) => {
                if let Some((fi, mi)) = self.search.selected {
                    self.search_dismiss(fi, Some(mi));
                }
            }
            _ => {
                if let Some(cmd) = crate::commands::lookup(ev, mods) {
                    if cmd.allowed_while_typing() {
                        self.run_command(cmd);
                    }
                }
            }
        }
        self.request_redraw();
        true
    }

    /// Go to the next (previous) result and open it. `focus_editor` hands
    /// the keyboard to the editor (F4 from the editor keeps it there).
    pub(crate) fn search_next(&mut self, forward: bool, focus_editor: bool) {
        if self.search.ssr.active || self.search.files.is_empty() {
            return;
        }
        let Some((fi, mi)) = self.search.step(forward) else { return };
        self.search.selected = Some((fi, mi));
        let p = self.search.files[fi].path.clone();
        self.search.collapsed.remove(&p);
        self.search_reveal_selected();
        self.search_open_match(fi, mi, focus_editor);
    }

    /// Scroll the list so the selected row is in view.
    fn search_reveal_selected(&mut self) {
        let s = &mut self.search;
        let Some((fi, mi)) = s.selected else { return };
        let row = s.row_of(fi, mi) as f32;
        let (top, bottom) = s.list_area.get();
        let h = (bottom - top).max(ROW * 3.0);
        let y = row * ROW;
        if y < s.scroll + ROW {
            // Keep the file header above the first match in view.
            s.scroll = (y - ROW * 2.0).max(0.0);
        } else if y + ROW > s.scroll + h {
            s.scroll = y + ROW * 2.0 - h;
        }
        s.scroll = s.scroll.clamp(0.0, s.max_scroll().max(0.0));
    }

    /// Open match `mi` of file `fi` with it selected.
    fn search_open_match(&mut self, fi: usize, mi: usize, focus_editor: bool) {
        let Some(f) = self.search.files.get(fi) else { return };
        let Some(m) = f.matches.get(mi) else { return };
        let (path, line, col, len) = (f.path.clone(), m.line, m.col, m.len);
        self.search.selected = Some((fi, mi));
        if self.search.references.is_none() {
            self.search_commit_history(false);
        }
        self.record_nav();
        // A result opens in the preview tab (`tabs.rs`).
        self.open_preview(path.clone(), true);
        if self.active_file().path != path {
            return;
        }
        let ed = &mut self.active_file_mut().editor;
        if let Some(start) = ed.buffer.line_col_to_offset(line as usize, col as usize) {
            let end = (start + len as usize).min(ed.buffer.len_chars());
            ed.set_selection(ide_buffer::selection::Selection::new(start, end));
            ed.reveal_cursor();
        } else {
            self.goto_line_col(line, col);
        }
        if focus_editor {
            self.search_focused = false;
        }
        self.request_redraw();
    }

    /// Take a match (or with `None`, a whole file) out of the list; Replace
    /// All leaves it alone.
    fn search_dismiss(&mut self, fi: usize, mi: Option<usize>) {
        let s = &mut self.search;
        let Some(f) = s.files.get_mut(fi) else { return };
        let gone: Vec<LineMatch> = match mi {
            Some(mi) if mi < f.matches.len() => vec![f.matches.remove(mi)],
            Some(_) => return,
            None => std::mem::take(&mut f.matches),
        };
        let path = f.path.clone();
        for m in gone {
            s.dismissed.insert((path.clone(), m.line, m.col));
        }
        if s.files[fi].matches.is_empty() {
            s.files.remove(fi);
        }
        s.confirm = false;
        // Keep the selection on the row that took the dismissed one's place.
        s.selected = match s.selected {
            _ if s.files.is_empty() => None,
            Some((sf, sm)) => {
                let sf = sf.min(s.files.len() - 1);
                Some((sf, sm.min(s.files[sf].matches.len().saturating_sub(1))))
            }
            None => None,
        };
        s.scroll = s.scroll.min(s.max_scroll());
        self.request_redraw();
    }

    pub(crate) fn search_click(&mut self, zone: SearchZone) {
        match zone {
            SearchZone::Focus(f) => {
                self.search_focused = true;
                self.git_panel.focused = false;
                self.search.focus = f;
            }
            SearchZone::ToggleCase | SearchZone::ToggleWord | SearchZone::ToggleRegex | SearchZone::ToggleIgnored => {
                self.search_focused = true;
                self.search_toggle(zone);
            }
            SearchZone::ToggleFilters => {
                let s = &mut self.search;
                s.show_filters = !s.show_filters;
                if s.show_filters {
                    s.focus = Focus::Include;
                    self.search_focused = true;
                } else if matches!(s.focus, Focus::Include | Focus::Exclude) {
                    s.focus = Focus::Query;
                }
            }
            SearchZone::ReplaceAll => self.replace_all_in_files(),
            SearchZone::ConfirmReplace => self.search_apply_replace(),
            SearchZone::CancelReplace => self.search.confirm = false,
            SearchZone::File(fi) => {
                let s = &mut self.search;
                if let Some(f) = s.files.get(fi as usize) {
                    let p = f.path.clone();
                    if !s.collapsed.remove(&p) {
                        s.collapsed.insert(p);
                    }
                    s.scroll = s.scroll.min(s.max_scroll());
                }
            }
            SearchZone::Open(fi, mi) => self.search_open_match(fi as usize, mi as usize, true),
            SearchZone::Dismiss(fi, mi) => self.search_dismiss(fi as usize, Some(mi as usize)),
            SearchZone::DismissFile(fi) => self.search_dismiss(fi as usize, None),
            SearchZone::CollapseAll => {
                let s = &mut self.search;
                s.collapsed = s.files.iter().map(|f| f.path.clone()).collect();
                s.scroll = 0.0;
            }
            SearchZone::ExpandAll => {
                self.search.collapsed.clear();
                self.search_reveal_selected();
            }
            SearchZone::Clear => {
                let s = &mut self.search;
                s.query.clear();
                s.query_field = FieldState::default();
                s.focus = Focus::Query;
                self.search_focused = true;
                self.run_search();
            }
        }
        self.request_redraw();
    }

    /// Replace All: ask first (the confirmation states the counts).
    pub(crate) fn replace_all_in_files(&mut self) {
        let s = &self.search;
        if s.references.is_some() || s.query.is_empty() {
            return;
        }
        if s.searching || s.superseded {
            self.toast(ToastKind::Info, "Wait for the search to finish");
            return;
        }
        if s.files.is_empty() {
            return;
        }
        self.search.confirm = true;
        self.search.notice = None;
        self.request_redraw();
    }

    /// What Replace All would do: (matches, files, files not open).
    pub(crate) fn search_replace_plan(&self) -> (usize, usize, usize) {
        let s = &self.search;
        let closed = s.files.iter().filter(|f| !self.files.iter().any(|o| o.path == f.path && o.is_doc())).count();
        (s.total(), s.files.len(), closed)
    }

    /// Replace every listed match (after the confirmation): open documents
    /// are edited through the editor (one undo step each), other files are
    /// rewritten on disk and recorded in the Timeline as one event.
    pub(crate) fn search_apply_replace(&mut self) {
        self.search.confirm = false;
        let Some((query, opts)) = self.search.searched.clone() else { return };
        if self.search.searching || self.search.superseded || self.search.references.is_some() {
            return;
        }
        let template = self.search.replace.clone();
        let targets: Vec<PathBuf> = self.search.files.iter().map(|f| f.path.clone()).collect();
        let (mut total, mut changed, mut failed) = (0usize, 0usize, Vec::<String>::new());
        let mut written: Vec<PathBuf> = Vec::new();
        for path in targets {
            let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            let open_idx = self.files.iter().position(|o| o.path == path && o.is_doc());
            let text = match open_idx {
                Some(i) => self.files[i].editor.buffer.text(),
                None => match std::fs::read_to_string(&path) {
                    Ok(t) => t,
                    Err(e) => {
                        failed.push(format!("could not read {name}: {e}"));
                        continue;
                    }
                },
            };
            let mut edits = match search::replacements(&text, &query, &opts, &template) {
                Ok(e) => e,
                Err(e) => {
                    failed.push(e);
                    break;
                }
            };
            // Dismissed matches stay as they are.
            if !self.search.dismissed.is_empty() {
                let starts: Vec<usize> = edits.iter().map(|e| e.0).collect();
                let pos = search::line_cols(&text, &starts);
                let mut k = 0;
                edits.retain(|_| {
                    let (l, c) = pos[k];
                    k += 1;
                    !self.search.dismissed.contains(&(path.clone(), l, c))
                });
            }
            if edits.is_empty() {
                continue;
            }
            match open_idx {
                Some(idx) => {
                    let mut offs: Vec<usize> = edits.iter().flat_map(|(a, b, _)| [*a, *b]).collect();
                    offs.sort_unstable();
                    offs.dedup();
                    let chars = search::chars_at(&text, &offs);
                    let to_char = |b: usize| chars[offs.binary_search(&b).unwrap_or(0)];
                    let buf = &mut self.files[idx].editor.buffer;
                    buf.begin_transaction();
                    for (a, b, r) in edits.iter().rev() {
                        buf.replace(to_char(*a), to_char(*b), r);
                    }
                    buf.end_transaction();
                    let len = self.files[idx].editor.buffer.len_chars();
                    let head = self.files[idx].editor.buffer.selections.primary().head.min(len);
                    self.files[idx].editor.move_cursor_to(head);
                    if idx == self.active_idx {
                        self.sync_lsp_after_edit();
                    }
                }
                None => {
                    // Line breaks a replacement adds take the file's own
                    // line ending (the rest of the file is kept as it is).
                    if ide_buffer::LineEnding::detect(&text) == Some(ide_buffer::LineEnding::CrLf) {
                        for e in &mut edits {
                            e.2 = ide_buffer::with_line_ending(&ide_buffer::normalize_line_endings(&e.2), ide_buffer::LineEnding::CrLf).into_owned();
                        }
                    }
                    let out = search::apply(&text, &edits);
                    if let Err(e) = std::fs::write(&path, &out) {
                        failed.push(format!("could not write {name}: {e}"));
                        continue;
                    }
                    written.push(path.clone());
                }
            }
            total += edits.len();
            changed += 1;
        }
        // Files rewritten on disk can't be undone with ⌘Z: the Timeline
        // has them, as one change made by the editor.
        let one = |t: &str| t.split_whitespace().collect::<Vec<_>>().join(" ");
        let what = format!("Replace: {} → {}", one(&query), one(&template));
        self.timeline_ide_wrote(&what, &written);
        let msg = format!("Replaced {total} match{} in {changed} file{}", if total == 1 { "" } else { "es" }, if changed == 1 { "" } else { "s" });
        if failed.is_empty() {
            self.toast(ToastKind::Success, msg.clone());
        } else {
            self.toast(ToastKind::Error, format!("{msg}; {} left alone: {}", failed.len(), failed[0]));
        }
        self.search_commit_history(true);
        self.run_search();
        self.search.notice = Some(msg);
        if let Some(g) = self.git.as_ref() {
            g.refresh();
        }
        self.request_redraw();
    }

    /// Open buffers among the results were edited: search them again after
    /// a pause. Returns when to wake for it.
    pub(crate) fn search_tick(&mut self, now: Instant) -> Option<Instant> {
        let s = &self.search;
        if s.watched.is_empty() || s.searching || s.references.is_some() || s.ssr.active {
            self.search.refresh_due = None;
            return None;
        }
        if s.refresh_due.is_none() {
            let changed = s.watched.iter().any(|(p, v)| self.files.iter().find(|f| f.path == *p && f.is_doc()).is_some_and(|f| f.editor.buffer.version() != *v));
            if changed {
                self.search.refresh_due = Some(now + REFRESH_AFTER);
            }
        }
        match self.search.refresh_due {
            Some(due) if now >= due => {
                self.search.refresh_due = None;
                self.search_refresh_edited();
                None
            }
            other => other,
        }
    }

    /// Search the edited open buffers again and update their results.
    fn search_refresh_edited(&mut self) {
        let Some((query, opts)) = self.search.searched.clone() else { return };
        let watched = std::mem::take(&mut self.search.watched);
        let mut keep = Vec::with_capacity(watched.len());
        for (path, v) in watched {
            let Some(f) = self.files.iter().find(|f| f.path == path && f.is_doc()) else { continue };
            let now_v = f.editor.buffer.version();
            if now_v == v {
                keep.push((path, v));
                continue;
            }
            let text = f.editor.buffer.text();
            let mut matches = search::search_one(&text, &query, &opts);
            let s = &mut self.search;
            matches.retain(|m| !s.dismissed.contains(&(path.clone(), m.line, m.col)));
            keep.push((path.clone(), now_v));
            match s.files.iter().position(|x| x.path == path) {
                Some(fi) if matches.is_empty() => {
                    s.files.remove(fi);
                }
                Some(fi) => {
                    s.files[fi].matches = matches;
                    s.files[fi].version = Some(now_v);
                }
                None if matches.is_empty() => {}
                None => {
                    // Matches again (an undo): back in its place, by path.
                    let order = self.workspace_files.binary_search(&path).unwrap_or_else(|i| i);
                    let rel = search::rel_path(&self.workspace_root, &path);
                    let at = s.files.partition_point(|x| x.path < path);
                    if let Some((sf, _)) = s.selected.as_mut() {
                        if at <= *sf {
                            *sf += 1;
                        }
                    }
                    s.files.insert(at, FileMatches { path: path.clone(), rel, order, matches, version: Some(now_v) });
                }
            }
        }
        let s = &mut self.search;
        s.watched = keep;
        s.selected = s.selected.filter(|(fi, mi)| s.files.get(*fi).is_some_and(|f| *mi < f.matches.len()));
        s.scroll = s.scroll.min(s.max_scroll());
        self.request_redraw();
    }

    /// Wheel over the text search results.
    pub(crate) fn search_wheel(&mut self, delta: MouseScrollDelta) -> bool {
        if !(self.sidebar_visible && self.sidebar_view == SidebarView::Search && !self.search.ssr.active) {
            return false;
        }
        let (top, bottom) = self.search.list_area.get();
        let over = match (self.mouse_pos, self.renderer.as_ref()) {
            (Some((mx, my)), Some(r)) => mx >= crate::renderer::ACTIVITY_W && mx < r.sidebar_w && my >= top && my < bottom,
            _ => false,
        };
        if !over {
            return false;
        }
        let dy = match delta {
            MouseScrollDelta::LineDelta(_, y) => -y * ROW * 3.0,
            MouseScrollDelta::PixelDelta(p) => -p.y as f32,
        };
        let s = &mut self.search;
        let max = s.max_scroll();
        s.scroll = (s.scroll + dy).clamp(0.0, max);
        self.request_redraw();
        true
    }

    /// `STATE search…` lines for the test harness.
    pub(crate) fn search_dump(&self) {
        let s = &self.search;
        let hist = |k: HistKind| s.history.list(k).to_vec();
        eprintln!(
            "STATE search: query={:?} focus={:?} case={} word={} regex={} ignored={} filters={} include={:?} exclude={:?} replace={:?} error={:?} searching={} files={} matches={} rows={} truncated={} too_large={} searched_files={} selected={:?} collapsed={} confirm={} plan={:?} notice={:?} scroll={:.0} max_scroll={:.0} references={:?} history={:?} find_history={:?}",
            s.query,
            s.focus,
            s.case_sensitive,
            s.whole_word,
            s.regex,
            s.include_ignored,
            s.show_filters,
            s.include,
            s.exclude,
            s.replace,
            s.error,
            s.searching,
            s.files.len(),
            s.total(),
            s.row_count(),
            s.stats.as_ref().is_some_and(|t| t.truncated),
            s.stats.as_ref().map(|t| t.too_large).unwrap_or(0),
            s.stats.as_ref().map(|t| t.files_searched).unwrap_or(0),
            s.selected,
            s.collapsed.len(),
            s.confirm,
            self.search_replace_plan(),
            s.notice,
            s.scroll,
            s.max_scroll(),
            s.references,
            hist(HistKind::Query),
            hist(HistKind::Find),
        );
        if let Some(t) = &s.stats {
            eprintln!("STATE search stats: {} ms", t.ms);
        }
        if let Some(q) = &s.quick {
            eprintln!("STATE quick: query={:?} searching={} files={} matches={} selected={:?} scroll={} truncated={}", q.query, q.searching, q.files.len(), q.total(), q.selected, q.scroll, q.truncated);
            for (fi, f) in q.files.iter().enumerate().take(6) {
                eprintln!("STATE quick file {fi}: {} count={}", f.rel, f.matches.len());
            }
        }
        let fb = &self.find;
        eprintln!(
            "STATE findbar: visible={} query={:?} replace={:?} regex={} case={} word={} in_selection={} scope={:?} matches={} current={} first={:?}",
            fb.visible,
            fb.query,
            fb.replace,
            fb.regex,
            fb.case_sensitive,
            fb.whole_word,
            fb.in_selection,
            fb.scope,
            fb.matches.len(),
            fb.current,
            fb.matches.first(),
        );
        for (fi, f) in s.files.iter().enumerate().take(24) {
            eprintln!("STATE search file {fi}: {} count={}{}", f.rel, f.matches.len(), if s.collapsed.contains(&f.path) { " (collapsed)" } else { "" });
        }
        let mut shown = 0;
        'out: for (fi, f) in s.files.iter().enumerate() {
            for (mi, m) in f.matches.iter().enumerate() {
                if shown >= 24 {
                    break 'out;
                }
                shown += 1;
                let hl: String = m.text.chars().skip(m.hl.0 as usize).take((m.hl.1 - m.hl.0) as usize).collect();
                eprintln!("STATE search match {fi}:{mi}: {}:{}:{} {:?} hl={hl:?}", f.rel, m.line + 1, m.col + 1, m.text);
            }
        }
    }

    /// Harness hooks: `cmd search:VERB:ARG` (`\n` in ARG is a newline).
    pub(crate) fn search_hook(&mut self, rest: &str) {
        let (verb, arg) = rest.split_once(':').unwrap_or((rest, ""));
        let pair = |a: &str| -> Option<(u32, u32)> {
            let (x, y) = a.split_once(':')?;
            Some((x.trim().parse().ok()?, y.trim().parse().ok()?))
        };
        match verb {
            "query" | "replace" | "include" | "exclude" => {
                let text = unescape_hook(arg);
                let s = &mut self.search;
                s.ssr.active = false;
                let f = match verb {
                    "query" => Focus::Query,
                    "replace" => Focus::Replace,
                    "include" => Focus::Include,
                    _ => Focus::Exclude,
                };
                if matches!(f, Focus::Include | Focus::Exclude) {
                    s.show_filters = true;
                }
                if let Some((t, fs)) = s.field_mut(f) {
                    *t = text;
                    *fs = FieldState::at_end(t);
                }
                if f != Focus::Replace {
                    self.run_search();
                }
            }
            "case" => self.search_click(SearchZone::ToggleCase),
            "word" => self.search_click(SearchZone::ToggleWord),
            "regex" => self.search_click(SearchZone::ToggleRegex),
            "ignored" => self.search_click(SearchZone::ToggleIgnored),
            "filters" => self.search_click(SearchZone::ToggleFilters),
            "focus" => {
                self.search_focused = true;
                self.search.focus = match arg {
                    "replace" => Focus::Replace,
                    "include" => Focus::Include,
                    "exclude" => Focus::Exclude,
                    "results" => Focus::Results,
                    _ => Focus::Query,
                };
            }
            "open" | "dismiss" => match pair(arg) {
                Some((f, m)) => self.search_click(if verb == "open" { SearchZone::Open(f, m) } else { SearchZone::Dismiss(f, m) }),
                None => eprintln!("SCRIPT ! search:{verb} wants FILE:MATCH"),
            },
            "fold" => self.search_click(SearchZone::File(arg.parse().unwrap_or(0))),
            "dismissfile" => self.search_click(SearchZone::DismissFile(arg.parse().unwrap_or(0))),
            "collapseall" => self.search_click(SearchZone::CollapseAll),
            "expandall" => self.search_click(SearchZone::ExpandAll),
            "replaceall" => self.search_click(SearchZone::ReplaceAll),
            "confirm" => self.search_click(SearchZone::ConfirmReplace),
            "folder" => {
                let dir = self.workspace_root.join(arg);
                self.search_in_folder(&dir);
            }
            // Set the smart-case setting as its settings-page toggle does.
            // `search:smartcase:on|off`.
            "smartcase" => {
                let want = arg != "off";
                if self.user_settings.search_smart_case != want {
                    if let Some(i) = crate::settings::SCHEMA.iter().position(|d| d.id == "search_smart_case") {
                        self.apply_setting_action(i, 0);
                    }
                }
                self.run_search();
            }
            "quick" => self.quick_open(),
            "scroll" => {
                let s = &mut self.search;
                s.scroll = arg.parse::<f32>().unwrap_or(0.0).clamp(0.0, s.max_scroll());
            }
            _ => eprintln!("SCRIPT ! unknown search hook {rest:?}"),
        }
        self.request_redraw();
    }

    // -----------------------------------------------------------------
    // The quick text finder.
    // -----------------------------------------------------------------

    /// Open the quick text finder, seeded with the selection (or the
    /// last query).
    pub(crate) fn quick_open(&mut self) {
        let seed = self.active_file().editor.selected_text().filter(|t| !t.contains('\n') && !t.is_empty());
        let mut q = self.search.quick.take().unwrap_or_default();
        q.query = seed.unwrap_or_else(|| self.search.quick_last.clone());
        q.field = FieldState::default();
        q.field.select_all(&q.query);
        q.files.clear();
        q.selected = None;
        q.scroll = 0;
        self.search.quick = Some(q);
        self.quick_search();
    }

    fn quick_search(&mut self) {
        let opts = search::Options { smart_case: self.user_settings.search_smart_case, ..Default::default() };
        let root = self.workspace_root.clone();
        let mut open = std::collections::HashMap::new();
        for f in &self.files {
            if f.is_doc() && !f.untitled && !open.contains_key(&f.path) {
                open.insert(f.path.clone(), (f.editor.buffer.rope().clone(), f.editor.buffer.version()));
            }
        }
        let files = self.workspace_files.clone();
        let Some(q) = self.search.quick.as_mut() else { return };
        q.generation = (q.generation + 1) | QUICK_BIT;
        q.cancel.store(q.generation, Ordering::Relaxed);
        q.files.clear();
        q.selected = None;
        q.scroll = 0;
        q.truncated = false;
        if q.query.is_empty() {
            q.searching = false;
            self.request_redraw();
            return;
        }
        q.searching = true;
        let job = search::Job { query: q.query.clone(), opts, root, files, open, generation: q.generation, cancel: q.cancel.clone(), skip_name: crate::is_unopenable_name };
        let proxy = self.proxy.clone();
        let _ = std::thread::Builder::new().name("ide2-quick-search".into()).spawn(move || {
            search::run_job(job, |ev| {
                let _ = proxy.send_event(UserEvent::Search(ev));
            })
        });
        self.request_redraw();
    }

    fn quick_event(&mut self, ev: search::SearchEvent) {
        let Some(q) = self.search.quick.as_mut() else { return };
        match ev {
            search::SearchEvent::Batch { generation, files } => {
                if generation != q.generation {
                    return;
                }
                for f in files {
                    let at = q.files.partition_point(|x| x.order < f.order);
                    if let Some((sf, _)) = q.selected.as_mut() {
                        if at <= *sf {
                            *sf += 1;
                        }
                    }
                    q.files.insert(at, f);
                }
            }
            search::SearchEvent::Done { generation, stats } => {
                if generation != q.generation {
                    return;
                }
                q.searching = false;
                q.truncated = stats.truncated;
                // Results arrive out of order: start at the top.
                if !q.files.is_empty() {
                    q.selected = Some((0, 0));
                    q.scroll = 0;
                }
            }
        }
        if q.selected.is_none() && !q.files.is_empty() {
            q.selected = Some((0, 0));
            q.scroll = 0;
        }
        self.request_redraw();
    }

    pub(crate) fn quick_key(&mut self, ev: &KeyInput) -> bool {
        if ev.state != ElementState::Pressed {
            return false;
        }
        let mods = self.modifiers;
        if let Key::Named(named) = &ev.logical_key {
            match named {
                NamedKey::ArrowDown | NamedKey::ArrowUp if !mods.super_key() => {
                    if let Some(q) = self.search.quick.as_mut() {
                        q.step(*named == NamedKey::ArrowDown);
                    }
                    self.request_redraw();
                    return true;
                }
                NamedKey::PageDown | NamedKey::PageUp => {
                    if let Some(q) = self.search.quick.as_mut() {
                        for _ in 0..QUICK_ROWS - 2 {
                            q.step(*named == NamedKey::PageDown);
                        }
                    }
                    self.request_redraw();
                    return true;
                }
                _ => {}
            }
        }
        let Some(q) = self.search.quick.as_mut() else { return false };
        match q.field.key(&mut q.query, ev, mods, false) {
            FieldEvent::Cancel => self.search.quick = None,
            FieldEvent::Submit => {
                if mods.super_key() || mods.control_key() {
                    self.quick_click(QuickZone::ToSearchView);
                } else if let Some((fi, mi)) = q.selected {
                    self.quick_click(QuickZone::Open(fi as u32, mi as u32));
                }
            }
            FieldEvent::Edited => self.quick_search(),
            FieldEvent::Moved | FieldEvent::Ignored => {}
        }
        self.request_redraw();
        true
    }

    pub(crate) fn quick_click(&mut self, zone: QuickZone) {
        match zone {
            QuickZone::Close => self.search.quick = None,
            QuickZone::Body => {}
            QuickZone::Open(fi, mi) => {
                let Some(q) = self.search.quick.take() else { return };
                let Some(f) = q.files.get(fi as usize) else { return };
                let Some(m) = f.matches.get(mi as usize) else { return };
                let (path, line, col, len) = (f.path.clone(), m.line, m.col, m.len);
                let root = self.workspace_root.clone();
                self.search.history.push(&root, HistKind::Query, &q.query);
                // Offered again the next time the finder opens.
                self.search.quick_last = q.query.clone();
                self.record_nav();
                self.open_file(path.clone());
                if self.active_file().path == path {
                    let ed = &mut self.active_file_mut().editor;
                    if let Some(start) = ed.buffer.line_col_to_offset(line as usize, col as usize) {
                        let end = (start + len as usize).min(ed.buffer.len_chars());
                        ed.set_selection(ide_buffer::selection::Selection::new(start, end));
                        ed.reveal_cursor();
                    }
                }
                self.search_focused = false;
            }
            QuickZone::ToSearchView => {
                let Some(q) = self.search.quick.take() else { return };
                let s = &mut self.search;
                s.ssr.active = false;
                s.query = q.query;
                s.query_field = FieldState::at_end(&s.query);
                s.focus = Focus::Query;
                self.show_sidebar_view(SidebarView::Search);
                self.search_focused = true;
                self.run_search();
            }
        }
        self.request_redraw();
    }

    // -----------------------------------------------------------------
    // The find bar (⌘F): history, find in selection, ⌘E.
    // -----------------------------------------------------------------

    /// Remember the find bar's query.
    pub(crate) fn find_commit_history(&mut self) {
        let root = self.workspace_root.clone();
        let q = self.find.query.clone();
        if !q.is_empty() && !self.find.regex_error {
            self.search.history.push(&root, HistKind::Find, &q);
        }
    }

    /// ↑ / ↓ in the find bar's query: earlier queries. Returns whether the
    /// query changed.
    pub(crate) fn find_history_step(&mut self, older: bool) -> bool {
        let root = self.workspace_root.clone();
        self.search.history.ensure(&root);
        let list = self.search.history.list(HistKind::Find).to_vec();
        match self.find.hist.step(&list, &self.find.query.clone(), older) {
            Some(q) => {
                self.find.query_field = FieldState::at_end(&q);
                self.find.query = q;
                true
            }
            None => false,
        }
    }

    /// Limit the find bar to the selection (its range is kept as anchors,
    /// so edits inside it move its ends).
    pub(crate) fn find_scope_from_selection(&mut self) -> bool {
        let sel = *self.active_file().editor.buffer.selections.primary();
        if sel.is_empty() {
            return false;
        }
        let buf = &self.active_file().editor.buffer;
        let a = buf.anchor_at(sel.start(), ide_buffer::Bias::Right);
        let b = buf.anchor_at(sel.end(), ide_buffer::Bias::Left);
        self.find.scope_anchors = Some((a, b));
        self.find.scope = Some((sel.start(), sel.end()));
        self.find.in_selection = true;
        true
    }

    /// The find-in-selection toggle (⌥⌘L, or the button).
    pub(crate) fn toggle_find_in_selection(&mut self) {
        if self.find.in_selection {
            self.find.in_selection = false;
            self.find.scope = None;
            self.find.scope_anchors = None;
        } else if !self.find_scope_from_selection() {
            self.toast(ToastKind::Info, "Select the text to search in first");
            return;
        }
        self.find.current = 0;
        self.refresh_find_matches();
        self.find_jump_to_current();
        self.request_redraw();
    }

    /// Matches outside the find scope dropped (when finding in selection);
    /// the scope's offsets brought up to date.
    pub(crate) fn find_apply_scope(&mut self) {
        if !self.find.in_selection {
            return;
        }
        let Some((a, b)) = self.find.scope_anchors else { return };
        let buf = &self.active_file().editor.buffer;
        let (lo, hi) = (buf.resolve(a), buf.resolve(b));
        self.find.scope = Some((lo, hi.max(lo)));
        self.find.matches.retain(|&(s, e)| s >= lo && e <= hi);
    }

    /// The replacement for each current find-bar match, `$1` / `\n`
    /// expanded in regex mode. `None` when there is nothing to expand (a
    /// literal search: the text goes in as typed).
    pub(crate) fn find_replacements(&self) -> Option<Vec<(usize, usize, String)>> {
        if !self.find.regex {
            return None;
        }
        let text = self.active_file().editor.buffer.text();
        let opts = search::Options { case_sensitive: self.find.case_sensitive, whole_word: self.find.whole_word, regex: true, ..Default::default() };
        let edits = search::replacements(&text, &self.find.query, &opts, &self.find.replace).ok()?;
        let mut offs: Vec<usize> = edits.iter().flat_map(|(a, b, _)| [*a, *b]).collect();
        offs.sort_unstable();
        offs.dedup();
        let chars = search::chars_at(&text, &offs);
        let to_char = |b: usize| chars[offs.binary_search(&b).unwrap_or(0)];
        let wanted: HashSet<(usize, usize)> = self.find.matches.iter().copied().collect();
        Some(edits.into_iter().map(|(a, b, r)| (to_char(a), to_char(b), r)).filter(|(a, b, _)| wanted.contains(&(*a, *b))).collect())
    }

    /// ⌘E: the selection (or the word at the caret) becomes the find query;
    /// ⌘G / ⇧⌘G then go through it.
    pub(crate) fn use_selection_for_find(&mut self) {
        let ed = &self.active_file().editor;
        let sel = *ed.buffer.selections.primary();
        let (a, b) = if sel.is_empty() { ed.word_bounds(sel.head) } else { (sel.start(), sel.end()) };
        if a >= b {
            return;
        }
        let text: String = ed.buffer.rope().slice(a..b).to_string();
        if text.contains('\n') {
            return;
        }
        self.find.query = text;
        self.find.query_field = FieldState::at_end(&self.find.query);
        self.find.in_selection = false;
        self.find.scope = None;
        self.find.scope_anchors = None;
        // Whatever is typed is found as typed.
        self.find.regex = false;
        self.find_commit_history();
        self.refresh_find_matches();
        // Start from the occurrence at the caret.
        self.find.current = self.find.matches.iter().position(|&(s, _)| s >= a).unwrap_or(0);
        self.toast(ToastKind::Info, format!("Find: “{}”", self.find.query));
        self.request_redraw();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fm(path: &str, n: usize) -> FileMatches {
        FileMatches {
            path: PathBuf::from(path),
            rel: path.to_string(),
            order: 0,
            matches: (0..n).map(|i| LineMatch { line: i as u32, col: 0, len: 1, text: "x".into(), hl: (0, 1) }).collect(),
            version: None,
        }
    }

    #[test]
    fn rows_fold_and_step() {
        let mut s = SearchPanel { files: vec![fm("/a", 2), fm("/b", 3)], ..Default::default() };
        assert_eq!(s.row_count(), 7);
        assert_eq!(s.row_at(0), Some(Row::File(0)));
        assert_eq!(s.row_at(2), Some(Row::Match(0, 1)));
        assert_eq!(s.row_at(3), Some(Row::File(1)));
        assert_eq!(s.row_at(6), Some(Row::Match(1, 2)));
        assert_eq!(s.row_at(7), None);
        assert_eq!(s.row_of(1, 1), 5);
        s.collapsed.insert(PathBuf::from("/a"));
        assert_eq!(s.row_count(), 5);
        assert_eq!(s.row_at(1), Some(Row::File(1)));
        assert_eq!(s.row_of(0, 1), 0);
        // Stepping goes through every match, folded or not, and wraps.
        assert_eq!(s.step(true), Some((0, 0)));
        s.selected = Some((0, 1));
        assert_eq!(s.step(true), Some((1, 0)));
        s.selected = Some((1, 2));
        assert_eq!(s.step(true), Some((0, 0)));
        s.selected = Some((0, 0));
        assert_eq!(s.step(false), Some((1, 2)));
    }

    #[test]
    fn references_group_by_file_with_the_identifier_marked() {
        let hits = vec![
            SearchHit { path: PathBuf::from("/w/a.rs"), line: 3, col: 8, text: "    let foo_bar = 1;".into() },
            SearchHit { path: PathBuf::from("/w/b.rs"), line: 0, col: 0, text: "foo_bar()".into() },
            SearchHit { path: PathBuf::from("/w/a.rs"), line: 9, col: 4, text: "x = foo_bar".into() },
        ];
        let g = group_hits(Path::new("/w"), hits);
        assert_eq!(g.len(), 2);
        assert_eq!(g[0].rel, "a.rs");
        assert_eq!(g[0].matches.len(), 2);
        let m = &g[0].matches[0];
        assert_eq!(m.text, "let foo_bar = 1;");
        assert_eq!(m.hl, (4, 11));
        assert_eq!(g[1].matches[0].hl, (0, 7));
    }
}
