//! Diff tabs, App side: side by side or unified, structural, and the
//! views of many files (Project Diff, a commit or stash, a branch).
//!
//! Every diff tab (`OpenFile.diff`) is taken over here the first frame it
//! shows (`adopt`): its `git::DiffDoc` becomes a `FileModel` (two texts,
//! aligned rows, word ranges: `diff_model.rs`), and the tab's buffer
//! becomes the *new* side's text, so the caret, selections, copy and find
//! work on it. The renderer (`diff_tab_view.rs`) draws the model from a
//! `Frame` handed over each frame and reports where it put rows (`Hits`)
//! for clicks.
//!
//! * The work-tree diff ("Open Changes") is editable: its right side is the
//!   file. Its buffer is kept equal to the file's own tab (opened in the
//!   background at the first edit when it isn't open), edits flow both ways
//!   as ranged edits (`sync_link`), ⌘S saves through that tab (formatter
//!   and all), and the diff follows every keystroke.
//! * Views of many files (`Source::Project`, `Commit`, `Branch`, `Files`)
//!   load both texts of every file on a worker (`diff_git.rs`), show only
//!   three lines of context around changes, and are read-only: Enter or a
//!   double click opens the file at that line.
//! * Per-change Stage / Unstage / Revert reuse `git_cli::stage_hunk`; per
//!   file Stage / Unstage / Revert go through the git bridge.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use winit::event::MouseScrollDelta;
use winit::keyboard::{Key, NamedKey};

use crate::commands::KeyInput;
use crate::diff_git::{self, Loaded, Section};
use crate::diff_model::{self, FileModel, Item, Kind, Options, NONE};
use crate::git_ui::GitEvent;
use crate::{App, DiffView, OpenFile, ToastKind, UserEvent};

/// Tabs made here for views of many files (`ide2-multi:project`, …).
pub const MULTI_URI: &str = "ide2-multi:";
/// Diff Clipboard with Selection.
pub const CLIP_URI: &str = "ide2-clipdiff:";
const COMMIT_URI: &str = "ide2-commit://";
const WORKTREE_URI: &str = "ide2-diff://worktree";
/// Lines of context around a change in views of many files.
const CONTEXT: u32 = 3;
/// Files with more lines get no structural diff (text diff instead).
const STRUCTURAL_MAX_BYTES: usize = 400_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Split,
    Unified,
    /// Syntax-aware diff, side by side.
    Structural,
}

impl Mode {
    pub fn from_setting(s: &str) -> Mode {
        match s {
            "unified" => Mode::Unified,
            "structural" => Mode::Structural,
            _ => Mode::Split,
        }
    }
    pub fn id(self) -> &'static str {
        match self {
            Mode::Split => "side_by_side",
            Mode::Unified => "unified",
            Mode::Structural => "structural",
        }
    }
    pub fn split(self) -> bool {
        self != Mode::Unified
    }
}

/// What a tab compares.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    /// One file from a `git::DiffDoc`: the work tree (`editable`), the
    /// index (`staged`), Claude's proposal, the Timeline.
    Single { editable: bool, staged: bool },
    /// A commit or a stash (`rev`).
    Commit { rev: String },
    /// Every uncommitted change.
    Project,
    /// The work tree against the merge base with `base`.
    Branch { base: String },
    /// Two files picked in the explorer.
    Files { a: PathBuf, b: PathBuf },
}

/// One file of a diff tab.
#[derive(Clone, Debug)]
pub struct FileEntry {
    pub path: PathBuf,
    pub rel: String,
    pub section: Section,
    pub status: char,
    pub model: FileModel,
    /// Shown instead of a diff ("Binary file").
    pub note: Option<String>,
    old_text: Arc<str>,
    new_text: Arc<str>,
    /// Syntax colours of each side, worked out on the loading thread
    /// (views of many files); `None`: the renderer works them out.
    pub spans: Option<(Spans, Spans)>,
}

/// Syntax colours of one side, per line.
pub type Spans = Arc<Vec<Vec<crate::syntax::Span>>>;

/// Both sides' colours of `l`, off the UI thread.
fn spans_of(hl: &mut crate::syntax::SyntaxHighlighter, l: &Loaded) -> Option<(Spans, Spans)> {
    let lang = crate::syntax::Lang::from_path(&l.path)?;
    if l.note.is_some() || l.old.len() + l.new.len() > 2 << 20 {
        return None;
    }
    let side = |hl: &mut crate::syntax::SyntaxHighlighter, t: &str| -> Spans {
        Arc::new(if t.is_empty() { Vec::new() } else { hl.highlight_lines(lang, t.trim_end_matches('\n')) })
    };
    Some((side(hl, &l.old), side(hl, &l.new)))
}

impl FileEntry {
    fn new(l: Loaded, mode: Mode, ignore_ws: bool) -> FileEntry {
        let model = build_model(&l.old, &l.new, &l.path, mode, ignore_ws);
        FileEntry { path: l.path, rel: l.rel, section: l.section, status: l.status, model, note: l.note, old_text: l.old.into(), new_text: l.new.into(), spans: None }
    }
}

/// The model of one file in a mode (structural falls back to text).
fn build_model(old: &str, new: &str, path: &Path, mode: Mode, ignore_ws: bool) -> FileModel {
    if mode == Mode::Structural {
        if old.len() + new.len() > STRUCTURAL_MAX_BYTES {
            let mut m = FileModel::build(old, new, Options { ignore_whitespace: ignore_ws });
            m.mode = "Text · too large for a structural diff".into();
            return m;
        }
        return crate::diff_syntax::build(old, new, path, ignore_ws);
    }
    FileModel::build(old, new, Options { ignore_whitespace: ignore_ws })
}

/// One entry of what a tab shows, top to bottom.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Line {
    /// "Staged changes" / "Changes" (Project Diff).
    Section { staged: bool, files: u32 },
    /// A file's header (sticky while its rows scroll).
    Header { file: u32 },
    Row { file: u32, row: u32 },
    /// Unchanged rows `[from, to)` folded away.
    Fold { file: u32, from: u32, to: u32 },
    /// The file's note instead of rows.
    Note { file: u32 },
    /// Nothing to show.
    Empty,
}

/// Clicks on a diff tab's buttons.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffHit {
    Mode(Mode),
    IgnoreWs,
    Prev,
    Next,
    /// Change `change` of file `file`.
    Hunk(u32, u32, HunkOp),
    File(u32, FileOp),
    /// Expand the fold starting at row `.1` of file `.0`.
    Fold(u32, u32),
    /// The scrollbar track: jump there.
    Track,
    /// Source Control's header button: Open Project Diff.
    OpenProject,
    /// The blame card's Copy SHA / Open Commit.
    BlameCopy,
    BlameOpen,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HunkOp {
    Stage,
    Unstage,
    Revert,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileOp {
    Stage,
    Unstage,
    Revert,
    Open,
    Collapse,
}

/// What hunk buttons a tab offers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Staging {
    None,
    /// Index ↔ work tree: Stage, Revert.
    WorkTree,
    /// HEAD ↔ index: Unstage.
    Index,
    /// Project Diff: by each file's section.
    Sections,
}

/// Everything the renderer needs to draw one diff tab this frame.
#[derive(Clone)]
pub struct Frame {
    /// Buffer id of the tab.
    pub tab: u64,
    pub files: Arc<Vec<FileEntry>>,
    pub lines: Arc<Vec<Line>>,
    pub mode: Mode,
    /// Laid out side by side (the mode, unless too narrow last frame).
    pub split: bool,
    pub ignore_ws: bool,
    pub top: usize,
    /// Mid-glide (smooth scrolling): the part of line `top` scrolled past,
    /// 0..1 of its height.
    pub sub: f32,
    pub scroll_x: f32,
    /// Views of many files: the line the keyboard is on.
    pub cursor: Option<usize>,
    pub multi: bool,
    pub staging: Staging,
    pub loading: Option<String>,
    /// Changes in total, and which one the caret / cursor is at (1-based, 0 = none).
    pub change_pos: (usize, usize),
    pub model_id: u64,
    pub collapsed: Arc<HashSet<(Section, String)>>,
    /// Changes along the scrollbar: `(display line, 0 added / 1 removed /
    /// 2 changed / 3 moved)`.
    pub ticks: Arc<Vec<(u32, u8)>>,
}

/// One drawn screen row of a diff tab (for clicks).
#[derive(Clone, Copy, Debug)]
pub struct HitRow {
    pub y: f32,
    pub h: f32,
    pub line: usize,
    /// Wrapped rows: first column of the new side shown on this row, and
    /// its continuation indent in cells.
    pub new_start: u32,
    pub new_indent: u32,
}

/// A text column of a drawn diff tab: `[x0, x1)` on screen, column 0 at
/// `text_x` (scrolled).
#[derive(Clone, Copy, Debug, Default)]
pub struct Pane {
    pub x0: f32,
    pub x1: f32,
    pub text_x: f32,
}

/// Where the renderer put a diff tab this frame.
#[derive(Clone, Debug, Default)]
pub struct Hits {
    pub tab: u64,
    pub area: (f32, f32, f32, f32),
    pub rows: Vec<HitRow>,
    /// Split: the old side. Unified: unused.
    pub left: Pane,
    /// Split: the new side. Unified: the one text column.
    pub right: Pane,
    pub char_w: f32,
    /// Display lines that fit on screen.
    pub page: usize,
    /// The scrollbar track `(x, y, w, h)`.
    pub track: (f32, f32, f32, f32),
    /// Too narrow for side by side: drawn unified.
    pub narrow: bool,
    /// The furthest the text may scroll sideways (the widest line shown).
    pub max_x: f32,
}

/// Renderer side: frames in, hits out, and the old sides' colours.
#[derive(Default)]
pub struct DiffUi {
    pub frames: Vec<Frame>,
    pub hits: Vec<Hits>,
    /// Toolbars to draw in the breadcrumb strip: `(file index, group)`.
    pub bars: Vec<(usize, usize)>,
    pub hl: Option<crate::syntax::SyntaxHighlighter>,
    /// Syntax spans per `(model, file, new side)`, whole texts.
    pub spans: HashMap<(u64, u32, bool), Arc<Vec<Vec<crate::syntax::Span>>>>,
    /// Drawn over the text (in the overlay layer): unified rows' change
    /// buttons and "moved" labels, which sit on a row's text.
    pub over: Vec<Over>,
    /// Blame (`blame_ui.rs`): where blame text was drawn this frame
    /// `(x, y, w, h, line)`, the column is on, the card to draw and where
    /// it went.
    pub blame_hot: Vec<(f32, f32, f32, f32, u32)>,
    pub blame_col: bool,
    pub blame_card: Option<crate::blame_ui::Card>,
    pub blame_card_rect: Option<(f32, f32, f32, f32)>,
    /// How far the focused pane's editor moved right for the blame column
    /// this frame (0 without it).
    pub blame_shift: f32,
}

/// Something a diff tab draws over its text.
#[derive(Clone, Debug)]
pub enum Over {
    /// `(right edge, row y, file, change, buttons)`.
    Buttons(f32, f32, u32, u32, Vec<HunkOp>),
    /// `(right edge, row y, text)`.
    Moved(f32, f32, String),
}

impl DiffUi {
    pub fn frame(&self, tab: u64) -> Option<&Frame> {
        self.frames.iter().find(|f| f.tab == tab)
    }
}

/// A worker's result.
#[derive(Debug, Clone)]
pub enum DiffEvent {
    Loaded { tab: u64, generation: u64, result: Result<(Option<String>, Vec<(Loaded, Option<(Spans, Spans)>)>), String> },
}

/// Per tab state.
#[derive(Clone)]
pub struct TabState {
    pub source: Source,
    files: Arc<Vec<FileEntry>>,
    lines: Arc<Vec<Line>>,
    pub mode: Mode,
    pub ignore_ws: bool,
    pub top: usize,
    pub scroll_x: f32,
    wheel: f32,
    cursor: usize,
    collapsed: Arc<HashSet<(Section, String)>>,
    open_folds: HashSet<(String, u32)>,
    /// Buffer version the model was built from (single file).
    built: u64,
    /// Caret offset last seen (the view follows it).
    head: usize,
    /// The file's own tab: `(buffer id, our version, its version)` when
    /// they were last made equal.
    link: Option<(u64, u64, u64)>,
    loading: Option<String>,
    generation: u64,
    model_id: u64,
    title: String,
    /// Commit tab from File History: this file goes first.
    focus: Option<PathBuf>,
    /// Drawn unified because the tab is too narrow for side by side.
    narrow: bool,
    ticks: Arc<Vec<(u32, u8)>>,
    /// Smooth scrolling (`diff_glide`): the glide `(from, to, start)` in
    /// display lines, where it was drawn last `(position, lines, frame)`,
    /// and "the next move is the user's own direct scrolling" (trackpad,
    /// scrollbar, drag): no glide.
    glide: Option<(f64, f64, Instant)>,
    shown: Option<(f64, usize, u64)>,
    direct: bool,
}

impl TabState {
    fn new(source: Source, mode: Mode, ignore_ws: bool, model_id: u64) -> TabState {
        TabState {
            source,
            files: Arc::new(Vec::new()),
            lines: Arc::new(vec![Line::Empty]),
            mode,
            ignore_ws,
            top: 0,
            scroll_x: 0.0,
            wheel: 0.0,
            cursor: 0,
            collapsed: Arc::new(HashSet::new()),
            open_folds: HashSet::new(),
            built: u64::MAX,
            head: usize::MAX,
            link: None,
            loading: None,
            generation: 0,
            model_id,
            title: String::new(),
            focus: None,
            narrow: false,
            ticks: Arc::new(Vec::new()),
            glide: None,
            shown: None,
            direct: false,
        }
    }

    /// Side by side as drawn (not when too narrow).
    pub fn split(&self) -> bool {
        self.mode.split() && !self.narrow
    }

    pub fn multi(&self) -> bool {
        !matches!(self.source, Source::Single { .. })
    }

    fn editable(&self) -> bool {
        matches!(self.source, Source::Single { editable: true, .. })
    }

    fn staging(&self) -> Staging {
        match self.source {
            Source::Single { editable: true, .. } => Staging::WorkTree,
            Source::Single { staged: true, .. } => Staging::Index,
            Source::Project => Staging::Sections,
            _ => Staging::None,
        }
    }

    /// Rebuild what is shown from the files, the mode and what is
    /// collapsed / unfolded.
    fn relayout(&mut self) {
        let split = self.split();
        let mut lines = Vec::new();
        if !self.multi() {
            if let Some(f) = self.files.first() {
                lines.extend((0..f.model.rows(split).len() as u32).map(|row| Line::Row { file: 0, row }));
            }
        } else {
            let mut section: Option<Section> = None;
            for (fi, f) in self.files.iter().enumerate() {
                let fi = fi as u32;
                if f.section != Section::Plain && section != Some(f.section) {
                    section = Some(f.section);
                    let n = self.files.iter().filter(|g| g.section == f.section).count() as u32;
                    lines.push(Line::Section { staged: f.section == Section::Staged, files: n });
                }
                lines.push(Line::Header { file: fi });
                if self.collapsed.contains(&(f.section, f.rel.clone())) {
                    continue;
                }
                let rows = f.model.rows(split);
                if f.note.is_some() || rows.is_empty() || (f.model.changes.is_empty() && f.model.old == f.model.new) {
                    lines.push(Line::Note { file: fi });
                    continue;
                }
                for it in diff_model::fold_context(rows, CONTEXT) {
                    match it {
                        Item::Row(r) => lines.push(Line::Row { file: fi, row: r }),
                        Item::Fold { from, to } => {
                            if self.open_folds.contains(&(f.rel.clone(), from)) {
                                lines.extend((from..to).map(|row| Line::Row { file: fi, row }));
                            } else {
                                lines.push(Line::Fold { file: fi, from, to });
                            }
                        }
                    }
                }
            }
        }
        if lines.is_empty() {
            lines.push(Line::Empty);
        }
        let mut ticks = Vec::new();
        for (i, l) in lines.iter().enumerate() {
            if let Line::Row { file, row } = *l {
                let r = self.files[file as usize].model.rows(split)[row as usize];
                let k = match r.kind {
                    Kind::Same => continue,
                    Kind::Added => 0,
                    Kind::Removed => 1,
                    Kind::Changed => 2,
                    Kind::Moved => 3,
                };
                // One tick per run of changed rows.
                if ticks.last().is_some_and(|&(p, pk): &(u32, u8)| p + 1 == i as u32 && pk == k) {
                    ticks.last_mut().expect("tick").0 = i as u32;
                    continue;
                }
                ticks.push((i as u32, k));
            }
        }
        self.ticks = Arc::new(ticks);
        self.top = self.top.min(lines.len().saturating_sub(1));
        self.cursor = self.cursor.min(lines.len().saturating_sub(1));
        self.lines = Arc::new(lines);
    }

    /// Rebuild every file's model (mode or whitespace changed).
    fn remodel(&mut self) {
        let (mode, ws) = (self.mode, self.ignore_ws);
        let files: Vec<FileEntry> = self
            .files
            .iter()
            .map(|f| {
                let mut g = f.clone();
                g.model = build_model(&f.old_text, &f.new_text, &f.path, mode, ws);
                g
            })
            .collect();
        self.files = Arc::new(files);
        self.relayout();
    }

    /// Display line of the first row of each change, in order.
    fn change_lines(&self) -> Vec<usize> {
        let split = self.split();
        let mut out = Vec::new();
        for (i, l) in self.lines.iter().enumerate() {
            if let Line::Row { file, row } = *l {
                let Some(f) = self.files.get(file as usize) else { continue };
                let r = f.model.rows(split)[row as usize];
                if r.change == NONE {
                    continue;
                }
                let c = &f.model.changes[r.change as usize];
                let first = if split { c.split_row } else { c.unified_row };
                if first == row {
                    out.push(i);
                }
            }
        }
        out
    }

    /// The file a display line belongs to.
    fn file_at(&self, line: usize) -> Option<u32> {
        self.lines[..=line.min(self.lines.len().saturating_sub(1))].iter().rev().find_map(|l| match *l {
            Line::Header { file } | Line::Row { file, .. } | Line::Fold { file, .. } | Line::Note { file } => Some(file),
            _ => None,
        })
    }
}

/// All diff tabs, by buffer id.
#[derive(Default)]
pub struct DiffTabs {
    tabs: HashMap<u64, TabState>,
    /// Diff tabs that are not diffs (the Timeline's preview).
    skip: HashSet<u64>,
    next_model: u64,
    /// File History picked a commit for this file: its tab shows it first.
    pub history_file: Option<PathBuf>,
    /// Explorer: "Select for Compare".
    pub compare_left: Option<PathBuf>,
    /// Last click: `(when, tab, display line)` (double click).
    last_click: Option<(Instant, u64, usize)>,
    /// Drag-selecting in this tab.
    drag: Option<u64>,
    /// Blame (`blame_ui.rs`): the column is on, the card shown, commits
    /// looked up (by short id).
    pub blame_col: bool,
    pub blame_card: Option<crate::blame_ui::Card>,
    pub blame_cache: HashMap<String, crate::blame_ui::Card>,
    /// Frames drawn (a glide only goes on in consecutive frames).
    frame: u64,
}

impl DiffTabs {
    /// Tab `id` is the Project Diff (several files): the keymap's
    /// `projectDiffFocus` (`keymap.rs`).
    pub(crate) fn is_project_diff(&self, id: u64) -> bool {
        self.tabs.get(&id).is_some_and(|t| t.multi())
    }

    fn model_id(&mut self) -> u64 {
        self.next_model += 1;
        self.next_model
    }
}

/// Lines of the text `a` ⟶ the buffer's offset of `(line, col)`.
fn caret_cols(text: &str, cells: f32, tab: u32) -> usize {
    ide_editor::cells::col_at_cells(text, cells, tab)
}

impl App {
    fn diff_id(&self, i: usize) -> u64 {
        self.files[i].editor.buffer.id.0
    }

    /// The active tab's diff state, when it is a diff tab shown here.
    fn diff_state(&self) -> Option<&TabState> {
        let f = self.files.get(self.active_idx)?;
        f.diff.as_ref()?;
        self.diff_tabs.tabs.get(&f.editor.buffer.id.0)
    }

    /// `files[i]` is a diff tab drawn here (its rows and scroll are its
    /// own; the editor viewport only follows them for syntax colours).
    pub(crate) fn diff_tab_drawn(&self, i: usize) -> bool {
        self.files.get(i).is_some_and(|f| f.diff.is_some() && self.diff_tabs.tabs.contains_key(&f.editor.buffer.id.0))
    }

    /// The new side's text on screen in the diff tab `files[i]`, as drawn
    /// last frame, top to bottom: `(line, first column, end column)` per
    /// screen row (`u32::MAX`: to the line's end). For jump labels, which
    /// can only land in the tab's buffer (the new side). `None`: not a
    /// diff tab drawn here.
    pub(crate) fn diff_tab_new_rows(&self, i: usize) -> Option<Vec<(u32, u32, u32)>> {
        let id = self.diff_id(i);
        let st = self.diff_tabs.tabs.get(&id)?;
        let h = self.renderer.as_ref().and_then(|r| r.diff_ui.hits.iter().find(|h| h.tab == id))?;
        let mut out: Vec<(u32, u32, u32)> = Vec::new();
        if st.multi() {
            return Some(out);
        }
        let split = st.split();
        let Some(f) = st.files.first() else { return Some(out) };
        let rows = f.model.rows(split);
        for hr in &h.rows {
            let Some(Line::Row { row, .. }) = st.lines.get(hr.line).copied() else { continue };
            let Some(r) = rows.get(row as usize) else { continue };
            if r.new == NONE {
                continue;
            }
            match out.last_mut() {
                // A wrapped line's next row (the old side may wrap further:
                // rows with nothing new on them repeat the start).
                Some(last) if last.0 == r.new => {
                    if hr.new_start > last.1 {
                        last.2 = hr.new_start;
                        out.push((r.new, hr.new_start, u32::MAX));
                    }
                }
                _ => out.push((r.new, hr.new_start, u32::MAX)),
            }
        }
        Some(out)
    }

    /// Whether `files[i]` is an editable diff tab (edits are not undone).
    pub(crate) fn diff_tab_editable(&self, i: usize) -> bool {
        self.files.get(i).and_then(|f| self.diff_tabs.tabs.get(&f.editor.buffer.id.0)).is_some_and(|s| s.editable())
    }

    /// The text a read-only diff tab's buffer must hold (its new side).
    pub(crate) fn diff_tab_readonly_text(&self, i: usize) -> Option<String> {
        let st = self.diff_tabs.tabs.get(&self.files.get(i)?.editor.buffer.id.0)?;
        if st.multi() {
            return Some(String::new());
        }
        st.files.first().map(|f| f.new_text.to_string())
    }

    /// Before drawing: take over new diff tabs, follow edits and the caret,
    /// and hand the renderer what to draw.
    pub(crate) fn diff_tab_before_render(&mut self) {
        let alive: HashSet<u64> = self.files.iter().filter(|f| f.diff.is_some()).map(|f| f.editor.buffer.id.0).collect();
        self.diff_tabs.tabs.retain(|id, _| alive.contains(id));
        self.diff_tabs.skip.retain(|id| alive.contains(id));
        let mut shown: Vec<usize> = Vec::new();
        for g in 0..self.group_count {
            let idx = if g == self.focused_group() { Some(self.active_idx) } else { self.group_active_idx(g) };
            if let Some(i) = idx.filter(|&i| i < self.files.len() && self.files[i].diff.is_some()) {
                shown.push(i);
            }
        }
        let mut frames = Vec::new();
        self.diff_tabs.frame += 1;
        let smooth = !shown.is_empty() && self.smooth_scroll_enabled();
        for i in shown {
            self.diff_prepare(i);
            let id = self.diff_id(i);
            let glide = self.diff_glide(id, smooth);
            if let Some(mut f) = self.diff_frame(i) {
                if let Some((top, sub)) = glide {
                    f.top = top.min(f.lines.len().saturating_sub(1));
                    f.sub = sub;
                }
                frames.push(f);
            }
        }
        let blame_col = self.diff_tabs.blame_col && self.files.get(self.active_idx).is_some_and(|f| f.is_doc() && f.blame.is_some());
        let card = self.diff_tabs.blame_card.clone().filter(|c| self.files.get(self.active_idx).is_some_and(|f| f.path == c.path));
        if let Some(r) = self.renderer.as_mut() {
            r.diff_ui.frames = frames;
            r.diff_ui.blame_col = blame_col;
            r.diff_ui.blame_card = card;
        }
    }

    fn diff_prepare(&mut self, i: usize) {
        let id = self.diff_id(i);
        if self.diff_tabs.skip.contains(&id) {
            return;
        }
        if !self.diff_tabs.tabs.contains_key(&id) && !self.diff_adopt(i) {
            self.diff_tabs.skip.insert(id);
            return;
        }
        // Too narrow for side by side last frame: lay out unified.
        let narrow = self.renderer.as_ref().and_then(|r| r.diff_ui.hits.iter().find(|h| h.tab == id)).map(|h| h.narrow);
        if let (Some(n), Some(st)) = (narrow, self.diff_tabs.tabs.get_mut(&id)) {
            if st.narrow != n {
                let line = st.lines.get(st.top).copied();
                st.narrow = n;
                st.relayout();
                // Keep the top row's line in view.
                if let Some(Line::Row { file, row }) = line {
                    let split = st.split();
                    if let Some(f) = st.files.get(file as usize) {
                        if let Some(&r) = f.model.rows(!split).get(row as usize) {
                            // The same line of either side, whichever comes first.
                            let by_new = (r.new != NONE).then(|| f.model.row_of_new(split, r.new));
                            let by_old = (r.old != NONE).then(|| f.model.row_of_old(split, r.old));
                            if let Some(k) = by_new.into_iter().chain(by_old).min() {
                                st.top = st.lines.iter().position(|l| matches!(*l, Line::Row { file: f2, row: r2 } if f2 == file && r2 as usize >= k)).unwrap_or(st.top);
                            }
                        }
                    }
                }
                st.head = usize::MAX - 1;
            }
        }
        let editable = self.diff_tabs.tabs.get(&id).is_some_and(|s| s.editable());
        if editable {
            self.diff_sync_link(i);
        }
        let Some(st) = self.diff_tabs.tabs.get(&id) else { return };
        if st.multi() {
            return;
        }
        // Single file: the diff follows the buffer.
        let v = self.files[i].editor.buffer.version();
        if st.built != v {
            let text = self.files[i].editor.buffer.text();
            let path = self.files[i].path.clone();
            let st = self.diff_tabs.tabs.get_mut(&id).expect("state");
            if let Some(f) = st.files.first() {
                let mut g = f.clone();
                g.new_text = text.into();
                g.model = build_model(&g.old_text, &g.new_text, &path, st.mode, st.ignore_ws);
                st.files = Arc::new(vec![g]);
            }
            st.built = v;
            st.relayout();
        }
        // The view follows the caret (keys, find, go to line).
        let head = self.files[i].editor.buffer.selections.primary().head;
        let line = self.files[i].editor.buffer.offset_to_line_col(head).0 as u32;
        let page = self.diff_page(id);
        let st = self.diff_tabs.tabs.get_mut(&id).expect("state");
        if head != st.head {
            let first_time = st.head == usize::MAX;
            st.head = head;
            if let Some(f) = st.files.first() {
                let row = f.model.row_of_new(st.split(), line);
                if first_time {
                    // The first change's first row (its removed lines in
                    // unified come before the caret's line).
                    let first = f.model.changes.first().map(|c| if st.split() { c.split_row } else { c.unified_row } as usize).unwrap_or(row);
                    st.top = first.min(row).saturating_sub(page / 3);
                } else if row < st.top {
                    st.top = row;
                } else if row + 2 > st.top + page {
                    st.top = (row + 2).saturating_sub(page);
                }
            }
        }
        // Keep the editor's own viewport on what is shown, so the syntax
        // colours are worked out for those lines.
        let new_top = st.files.first().and_then(|f| {
            let rows = f.model.rows(st.split());
            rows[st.top.min(rows.len().saturating_sub(1))..].iter().find(|r| r.new != NONE).map(|r| r.new)
        });
        if let Some(t) = new_top {
            self.files[i].editor.viewport.top_line = t;
        }
    }

    /// Smooth scrolling for a diff tab (it scrolls its own rows, not an
    /// editor viewport, so `smooth_scroll.rs` leaves it alone): when its top
    /// line moved by itself since the last frame, glide there. Returns where
    /// to draw it this frame: the top line and the part of it scrolled past.
    fn diff_glide(&mut self, id: u64, enabled: bool) -> Option<(usize, f32)> {
        use crate::smooth_scroll::{duration, glide_at, glide_start};
        let page = self.diff_page(id) as f64;
        let frame = self.diff_tabs.frame;
        let st = self.diff_tabs.tabs.get_mut(&id)?;
        let target = st.top as f64;
        let key = Arc::as_ptr(&st.lines) as usize;
        let continuing = st.shown.is_some_and(|(_, k, f)| k == key && f + 1 == frame);
        if !enabled || !continuing || std::mem::take(&mut st.direct) {
            st.glide = None;
        } else if let Some((pos, _, _)) = st.shown {
            let moved = match st.glide {
                Some((_, to, _)) => (to - target).abs() > 1e-6,
                None => (pos - target).abs() > 1e-6,
            };
            if moved {
                st.glide = Some((glide_start(pos, target, page), target, Instant::now()));
            }
        }
        let mut pos = target;
        let was = st.glide.is_some();
        if let Some((from, to, start)) = st.glide {
            let t = start.elapsed().as_secs_f64() / duration().as_secs_f64();
            if t >= 1.0 {
                st.glide = None;
            } else {
                pos = glide_at(from, to, t).max(0.0);
            }
        }
        st.shown = Some((pos, key, frame));
        let animating = st.glide.is_some();
        if std::env::var_os("IDE2_SCROLL_TRACE").is_some() {
            if animating {
                eprintln!("SCROLLANIM frame={frame} diff={id} pos={pos:.3} target={target:.3}");
            } else if was {
                eprintln!("SCROLLANIM end diff={id} frame={frame} top={target:.0}");
            }
        }
        if animating {
            self.request_redraw();
        }
        Some((pos.floor() as usize, (pos - pos.floor()) as f32))
    }

    fn diff_page(&self, id: u64) -> usize {
        self.renderer.as_ref().and_then(|r| r.diff_ui.hits.iter().find(|h| h.tab == id)).map(|h| h.page.max(4)).unwrap_or(30)
    }

    fn diff_frame(&self, i: usize) -> Option<Frame> {
        let id = self.diff_id(i);
        let st = self.diff_tabs.tabs.get(&id)?;
        let changes = st.change_lines();
        let at = if st.multi() {
            changes.iter().rposition(|&l| l <= st.cursor).map(|k| k + 1).unwrap_or(0)
        } else {
            let f = &self.files[i];
            let line = f.editor.buffer.offset_to_line_col(f.editor.buffer.selections.primary().head).0 as u32;
            st.files.first().and_then(|e| e.model.change_at_new(line)).map(|k| k + 1).unwrap_or(0)
        };
        Some(Frame {
            tab: id,
            files: st.files.clone(),
            lines: st.lines.clone(),
            mode: st.mode,
            split: st.split(),
            ignore_ws: st.ignore_ws,
            top: st.top,
            sub: 0.0,
            scroll_x: st.scroll_x,
            cursor: st.multi().then_some(st.cursor),
            multi: st.multi(),
            staging: st.staging(),
            loading: st.loading.clone(),
            change_pos: (changes.len(), at),
            model_id: st.model_id,
            collapsed: st.collapsed.clone(),
            ticks: st.ticks.clone(),
        })
    }

    /// Take over the diff tab `files[i]`. False when it isn't a diff this
    /// view shows (the Timeline's preview of the past).
    fn diff_adopt(&mut self, i: usize) -> bool {
        let mode = Mode::from_setting(&self.user_settings.diff_view);
        let ws = self.user_settings.diff_ignore_whitespace;
        let model_id = self.diff_tabs.model_id();
        let f = &self.files[i];
        let id = f.editor.buffer.id.0;
        let Some(d) = f.diff.as_ref() else { return false };
        if f.uri.starts_with(crate::timeline::PREVIEW_URI) || f.uri.starts_with(MULTI_URI) {
            return false;
        }
        if let Some(rev) = f.uri.strip_prefix(COMMIT_URI) {
            let mut st = TabState::new(Source::Commit { rev: rev.to_string() }, mode, ws, model_id);
            st.title = d.commit.clone().unwrap_or_default();
            st.focus = self.diff_tabs.history_file.take();
            self.diff_tabs.tabs.insert(id, st);
            self.diff_load(id);
            return true;
        }
        let editable = f.uri.starts_with(WORKTREE_URI) && !d.staged && d.review.is_none() && d.commit.is_none();
        let staged = d.staged && d.review.is_none() && d.commit.is_none();
        let (old, mut new) = diff_model::texts_of_doc(&d.doc);
        let path = f.path.clone();
        let title = if let Some(c) = d.commit.as_deref() {
            c.to_string()
        } else if d.review.is_some() {
            "Current ↔ Proposed by Claude".into()
        } else if d.staged {
            "HEAD ↔ Index (staged)".into()
        } else {
            "Index ↔ Working Tree".into()
        };
        let mut link = None;
        let mut buffer = None;
        if editable {
            // The right side is the file: its tab's text (unsaved edits
            // too), else the file on disk.
            if let Some(t) = self.files.iter().position(|o| o.path == path && o.is_doc() && !o.untitled) {
                let tb = &self.files[t].editor.buffer;
                new = tb.text();
                let mut b = ide_buffer::Buffer::from_text(ide_buffer::BufferId(id), &new);
                b.set_line_ending(tb.line_ending());
                b.mark_saved();
                if tb.is_modified() {
                    b.set_saved_state(tb.saved_state());
                }
                link = Some((tb.id.0, 0, tb.version()));
                buffer = Some((b, self.files[t].encoding));
            } else if let Ok((disk, enc)) = crate::encoding::read_text_file(&path, Some(self.files[i].encoding)) {
                let mut b = ide_buffer::Buffer::from_text(ide_buffer::BufferId(id), &disk);
                b.mark_saved();
                new = b.text();
                buffer = Some((b, enc));
            }
        }
        let (buffer, enc) = buffer.unwrap_or_else(|| {
            let mut b = ide_buffer::Buffer::from_text(ide_buffer::BufferId(id), &new);
            b.mark_saved();
            (b, self.files[i].encoding)
        });
        let rel = path.strip_prefix(&self.workspace_root).unwrap_or(&path).to_string_lossy().to_string();
        let entry = FileEntry::new(Loaded { path: path.clone(), rel, section: Section::Plain, status: 'M', old, new, note: None }, mode, ws);
        let first_change = entry.model.changes.first().map(|c| c.hunk.new_start).unwrap_or(0);
        let mut st = TabState::new(Source::Single { editable, staged }, mode, ws, model_id);
        st.title = title;
        st.files = Arc::new(vec![entry]);
        st.link = link;
        st.relayout();
        let f = &mut self.files[i];
        let mut ed = ide_editor::Editor::new(buffer);
        ed.viewport = f.editor.viewport;
        ed.indent = f.editor.indent;
        f.editor = ed;
        f.encoding = enc;
        let off = f.editor.buffer.line_col_to_offset(first_change.min(f.editor.buffer.line_count().saturating_sub(1) as u32) as usize, 0).unwrap_or(0);
        f.editor.move_cursor_to(off);
        st.built = f.editor.buffer.version();
        if let Some(l) = st.link.as_mut() {
            l.1 = st.built;
        }
        self.diff_tabs.tabs.insert(id, st);
        true
    }

    /// A refreshed `DiffDoc` for the single-file tab `files[i]` (after a
    /// save, a stage, a commit). Returns false when the tab isn't one of
    /// ours (the caller refreshes it the old way).
    pub(crate) fn diff_tab_refresh(&mut self, i: usize, doc: &crate::git::DiffDoc) -> bool {
        let id = self.diff_id(i);
        let Some(st) = self.diff_tabs.tabs.get(&id) else { return false };
        if st.multi() {
            return false;
        }
        let (old, new) = diff_model::texts_of_doc(doc);
        let editable = st.editable();
        let path = self.files[i].path.clone();
        let f = &mut self.files[i];
        if let Some(d) = f.diff.as_mut() {
            d.doc = doc.clone();
        }
        // A read-only side, or a file changed on disk while nobody edits
        // it here: the buffer takes the new text (cursor kept).
        let replace = !editable || (!f.editor.buffer.is_modified() && st.link.is_none());
        if replace && f.editor.buffer.text() != new {
            let rope = ide_buffer::ropey::Rope::from_str(&new);
            if let Some((pre, old_end, new_end)) = ide_buffer::rope::diff_chars(f.editor.buffer.rope(), &rope) {
                let ins: String = rope.slice(pre..new_end).into();
                let head = f.editor.buffer.selections.primary().head;
                f.editor.buffer.replace(pre, old_end, &ins);
                f.editor.move_cursor_to(head.min(f.editor.buffer.len_chars()));
                // What the side now holds is what is saved (a read-only side,
                // or the file as it is on disk).
                f.editor.buffer.mark_saved();
            }
        }
        let text = f.editor.buffer.text();
        let v = f.editor.buffer.version();
        let st = self.diff_tabs.tabs.get_mut(&id).expect("state");
        if let Some(e) = st.files.first() {
            let mut g = e.clone();
            g.old_text = old.into();
            g.new_text = text.into();
            g.model = build_model(&g.old_text, &g.new_text, &path, st.mode, st.ignore_ws);
            st.files = Arc::new(vec![g]);
        }
        st.built = v;
        if let Some(l) = st.link.as_mut() {
            l.1 = v;
        }
        st.relayout();
        self.request_redraw();
        true
    }

    /// A second view (Split, ⌥-drag to another pane) of the diff tab
    /// `files[src]`: `view`, made by `make_view_of` as a plain view of the
    /// same buffer text, shows the same diff instead, with its own scroll.
    /// (As a plain view at the file's path, a proposed edit's or an old
    /// commit's text could be saved over the file.) A work-tree diff's
    /// second view is editable too, linked to the file's own tab like the
    /// first.
    pub(crate) fn diff_tab_view_of(&mut self, src: usize, view: &mut OpenFile) {
        let Some(s) = self.files.get(src) else { return };
        let Some(d) = s.diff.as_ref() else { return };
        view.uri = s.uri.clone();
        view.diff = Some(DiffView { doc: d.doc.clone(), staged: d.staged, review: d.review.clone(), commit: d.commit.clone() });
        view.editor.viewport = s.editor.viewport;
        let (sid, id) = (s.editor.buffer.id.0, view.editor.buffer.id.0);
        if self.diff_tabs.skip.contains(&sid) {
            self.diff_tabs.skip.insert(id);
        }
        let Some(st) = self.diff_tabs.tabs.get(&sid) else { return };
        let mut c = st.clone();
        let v = view.editor.buffer.version();
        c.built = v;
        c.head = view.editor.buffer.selections.primary().head;
        if let Some(l) = c.link.as_mut() {
            l.1 = v;
        }
        // Its own colour cache entry (the renderer keys by model), its own glide.
        c.model_id = self.diff_tabs.model_id();
        c.glide = None;
        c.shown = None;
        self.diff_tabs.tabs.insert(id, c);
    }

    /// Forget the state of `files[i]` (its contents were replaced): it is
    /// taken over again on the next frame.
    pub(crate) fn diff_tab_forget(&mut self, i: usize) {
        if let Some(f) = self.files.get(i) {
            let id = f.editor.buffer.id.0;
            self.diff_tabs.tabs.remove(&id);
            self.diff_tabs.skip.remove(&id);
        }
    }

    // ------------------------------------------------ the editable side

    /// Keep the work-tree diff tab `files[d]` and the file's own tab equal.
    fn diff_sync_link(&mut self, d: usize) {
        let id = self.diff_id(d);
        let Some(st) = self.diff_tabs.tabs.get(&id) else { return };
        let path = self.files[d].path.clone();
        // The file's tab may have been opened since.
        let link = match st.link {
            Some(l) if self.files.iter().any(|f| f.editor.buffer.id.0 == l.0) => l,
            _ => match self.files.iter().find(|f| f.path == path && f.is_doc() && !f.untitled) {
                Some(t) => (t.editor.buffer.id.0, u64::MAX, u64::MAX),
                None => {
                    if let Some(s) = self.diff_tabs.tabs.get_mut(&id) {
                        s.link = None;
                    }
                    // Edited with no tab of the file: open one (in the
                    // background), which holds the edits from now on.
                    if self.files[d].editor.buffer.is_modified() {
                        self.diff_open_backing(d);
                    }
                    return;
                }
            },
        };
        let Some(t) = self.files.iter().position(|f| f.editor.buffer.id.0 == link.0) else { return };
        let (dv, tv) = (self.files[d].editor.buffer.version(), self.files[t].editor.buffer.version());
        let (from, to) = if link.1 == u64::MAX {
            // Just linked: the side with unsaved edits wins.
            if self.files[d].editor.buffer.is_modified() && !self.files[t].editor.buffer.is_modified() {
                (d, t)
            } else {
                (t, d)
            }
        } else if dv != link.1 {
            (d, t)
        } else if tv != link.2 {
            (t, d)
        } else {
            (d, d)
        };
        if from != to {
            let text = self.files[from].editor.buffer.rope().clone();
            let other = self.files[to].editor.buffer.rope().clone();
            if let Some((pre, old_end, new_end)) = ide_buffer::rope::diff_chars(&other, &text) {
                let ins: String = text.slice(pre..new_end).into();
                let buf = &mut self.files[to].editor.buffer;
                let sels: Vec<ide_buffer::selection::Selection> = buf.selections.all().to_vec();
                buf.replace(pre, old_end, &ins);
                let shift = |o: usize| -> usize {
                    if o >= old_end {
                        o + new_end - old_end
                    } else if o > pre {
                        pre + (o - pre).min(new_end - pre)
                    } else {
                        o
                    }
                };
                buf.selections.set_all(sels.into_iter().map(|s| ide_buffer::selection::Selection::new(shift(s.anchor), shift(s.head))).collect());
            }
            if to == t {
                self.push_lsp_change(t);
            }
        }
        // The file's saved state is the tab's.
        let st_saved = self.files[t].editor.buffer.saved_state();
        if !self.files[t].editor.buffer.is_modified() && self.files[d].editor.buffer.is_modified() {
            self.files[d].editor.buffer.set_saved_state(st_saved);
        }
        let (dv, tv) = (self.files[d].editor.buffer.version(), self.files[t].editor.buffer.version());
        if let Some(s) = self.diff_tabs.tabs.get_mut(&id) {
            s.link = Some((link.0, dv, tv));
        }
    }

    /// Open the file of the work-tree diff tab `files[d]` in a tab of its
    /// own without leaving the diff, and link the two.
    fn diff_open_backing(&mut self, d: usize) {
        let id = self.diff_id(d);
        let path = self.files[d].path.clone();
        self.open_file(path.clone());
        let Some(t) = self.files.iter().position(|f| f.path == path && f.is_doc() && !f.untitled) else { return };
        let tid = self.diff_id(t);
        if let Some(back) = self.files.iter().position(|f| f.editor.buffer.id.0 == id) {
            self.switch_tab(back);
        }
        if let Some(s) = self.diff_tabs.tabs.get_mut(&id) {
            s.link = Some((tid, u64::MAX, u64::MAX));
        }
        if let Some(back) = self.files.iter().position(|f| f.editor.buffer.id.0 == id) {
            self.diff_sync_link(back);
        }
    }

    /// ⌘S in a diff tab. `None`: not an editable diff tab (the caller
    /// carries on); otherwise whether it saved.
    pub(crate) fn diff_tab_save(&mut self) -> Option<bool> {
        let d = self.active_idx;
        if !self.diff_tab_editable(d) {
            return None;
        }
        let id = self.diff_id(d);
        if !self.files[d].editor.buffer.is_modified() && self.diff_tabs.tabs.get(&id).is_some_and(|s| s.link.is_none()) {
            return Some(true);
        }
        self.diff_sync_link(d);
        let d = self.files.iter().position(|f| f.editor.buffer.id.0 == id)?;
        if self.diff_tabs.tabs.get(&id).is_some_and(|s| s.link.is_none()) {
            self.diff_open_backing(d);
        }
        let link = self.diff_tabs.tabs.get(&id).and_then(|s| s.link)?;
        let t = self.files.iter().position(|f| f.editor.buffer.id.0 == link.0)?;
        let d = self.files.iter().position(|f| f.editor.buffer.id.0 == id)?;
        let prev = d;
        self.active_idx = t;
        let ok = self.save_active_file();
        self.active_idx = self.files.iter().position(|f| f.editor.buffer.id.0 == id).unwrap_or(prev);
        self.diff_sync_link(self.active_idx);
        self.request_redraw();
        Some(ok)
    }

    /// From the work-tree diff: the file's own tab (opened if need be),
    /// with the diff's selection, in front.
    pub(crate) fn diff_tab_reveal_file(&mut self) {
        let d = self.active_idx;
        let id = self.diff_id(d);
        self.diff_sync_link(d);
        if self.diff_tabs.tabs.get(&id).is_some_and(|s| s.link.is_none()) {
            if let Some(d) = self.files.iter().position(|f| f.editor.buffer.id.0 == id) {
                self.diff_open_backing(d);
            }
        }
        let Some(link) = self.diff_tabs.tabs.get(&id).and_then(|s| s.link) else { return };
        let (Some(d), Some(t)) = (self.files.iter().position(|f| f.editor.buffer.id.0 == id), self.files.iter().position(|f| f.editor.buffer.id.0 == link.0)) else { return };
        let sels = self.files[d].editor.buffer.selections.all().to_vec();
        self.switch_tab(t);
        let ed = &mut self.files[t].editor;
        ed.set_selections(sels);
        ed.reveal_cursor();
        self.request_redraw();
    }

    // ------------------------------------------------ views of many files

    fn diff_load(&mut self, id: u64) {
        let Some(st) = self.diff_tabs.tabs.get_mut(&id) else { return };
        st.generation += 1;
        let generation = st.generation;
        if st.files.is_empty() {
            st.loading = Some("Loading…".into());
        }
        let source = st.source.clone();
        let root = self.workspace_root.clone();
        let proxy = self.proxy.clone();
        let _ = std::thread::Builder::new().name("ide2-diff".into()).spawn(move || {
            let result = match source {
                Source::Project => diff_git::project(&root).map(|f| (None, f)),
                Source::Commit { rev } => diff_git::commit(&root, &rev).map(|(t, f)| (Some(t), f)),
                Source::Branch { base } => diff_git::branch(&root, &base).map(|(t, f)| (Some(t), f)),
                Source::Files { a, b } => Ok((None, diff_git::files(&a, &b, &root))),
                Source::Single { .. } => Err("not a view of many files".into()),
            };
            // Colours too, here rather than while drawing.
            let result = result.map(|(t, files)| {
                let mut hl = crate::syntax::SyntaxHighlighter::new();
                (t, files.into_iter().map(|l| {
                    let s = spans_of(&mut hl, &l);
                    (l, s)
                }).collect())
            });
            let _ = proxy.send_event(UserEvent::DiffTab(DiffEvent::Loaded { tab: id, generation, result }));
        });
    }

    pub(crate) fn diff_tab_event(&mut self, e: DiffEvent) {
        match e {
            DiffEvent::Loaded { tab, generation, result } => {
                let Some(st) = self.diff_tabs.tabs.get_mut(&tab) else { return };
                if st.generation != generation {
                    return;
                }
                st.loading = None;
                match result {
                    Ok((title, files)) => {
                        let (mode, ws) = (st.mode, st.ignore_ws);
                        let mut files = files;
                        if let Some(p) = st.focus.as_ref() {
                            if let Some(k) = files.iter().position(|f| &f.0.path == p) {
                                let f = files.remove(k);
                                files.insert(0, f);
                            }
                        }
                        // Unchanged since the last load: keep everything.
                        let same = st.files.len() == files.len() && st.files.iter().zip(&files).all(|(a, (b, _))| a.rel == b.rel && a.section == b.section && *a.old_text == *b.old && *a.new_text == *b.new);
                        if let Some(t) = title {
                            st.title = t;
                        }
                        if !same {
                            st.files = Arc::new(
                                files
                                    .into_iter()
                                    .map(|(l, spans)| {
                                        let mut e = FileEntry::new(l, mode, ws);
                                        e.spans = spans;
                                        e
                                    })
                                    .collect(),
                            );
                            st.relayout();
                        }
                    }
                    Err(e) => {
                        st.loading = Some(format!("Can't show these changes: {e}"));
                    }
                }
                self.request_redraw();
            }
        }
    }

    /// The repository changed (status refreshed): views of the work tree
    /// load again.
    pub(crate) fn diff_tab_repo_changed(&mut self) {
        let ids: Vec<u64> = self.diff_tabs.tabs.iter().filter(|(_, s)| matches!(s.source, Source::Project | Source::Branch { .. })).map(|(id, _)| *id).collect();
        for id in ids {
            self.diff_load(id);
        }
    }

    /// Open (or show) a tab of many files.
    fn diff_open_multi(&mut self, key: &str, name: &str, title: &str, source: Source) {
        let uri = format!("{MULTI_URI}{key}");
        if let Some(i) = self.files.iter().position(|f| f.uri == uri) {
            self.switch_tab(i);
            self.focus_editor();
            let id = self.diff_id(i);
            self.diff_load(id);
            self.request_redraw();
            return;
        }
        let id = self.next_buffer_id;
        self.next_buffer_id += 1;
        let mut f = OpenFile::new(self.workspace_root.join(name), String::new(), id);
        f.uri = uri;
        f.diff = Some(DiffView { doc: Default::default(), staged: false, review: None, commit: Some(title.to_string()) });
        f.group = self.focused_group();
        self.files.push(f);
        self.active_idx = self.files.len() - 1;
        let mode = Mode::from_setting(&self.user_settings.diff_view);
        let model_id = self.diff_tabs.model_id();
        let mut st = TabState::new(source, mode, self.user_settings.diff_ignore_whitespace, model_id);
        st.title = title.to_string();
        self.diff_tabs.tabs.insert(id, st);
        self.diff_load(id);
        self.dismiss_overlays();
        self.on_active_file_changed();
        // The keyboard goes to the new tab (not the Source Control box).
        self.focus_editor();
        self.request_redraw();
    }

    /// Git: Open Project Diff.
    pub(crate) fn diff_open_project(&mut self) {
        if self.git.is_none() {
            self.toast(ToastKind::Info, "Not a git repository");
            return;
        }
        self.diff_open_multi("project", "Uncommitted Changes", "Uncommitted changes", Source::Project);
    }

    /// Git: Compare with Branch… (the branch picker).
    pub(crate) fn diff_compare_branch_prompt(&mut self) {
        if self.git.is_none() {
            self.toast(ToastKind::Info, "Not a git repository");
            return;
        }
        let (branches, current) = match crate::git::list_branches(&self.workspace_root) {
            Ok(b) => b,
            Err(e) => return self.toast(ToastKind::Error, format!("Could not list branches: {}", e.message())),
        };
        let others: Vec<String> = branches.into_iter().filter(|b| Some(b) != current.as_ref()).collect();
        if others.is_empty() {
            return self.toast(ToastKind::Info, "There is no other branch to compare with");
        }
        self.open_pick(crate::PickKind::GitBranch(2), "Compare the work tree with a branch (from where they split)", others, Vec::new(), None);
    }

    pub(crate) fn diff_compare_branch(&mut self, base: &str) {
        self.palette = None;
        let base = base.trim();
        if base.is_empty() {
            return;
        }
        self.diff_open_multi(&format!("branch:{base}"), &format!("Changes since {base}"), &format!("Changes since {base}"), Source::Branch { base: base.to_string() });
    }

    /// A stash's changes (`stash@{n}`), as a commit tab.
    pub(crate) fn diff_open_stash(&mut self, name: &str) {
        let name = name.trim_end_matches(':');
        self.diff_open_multi(&format!("stash:{name}"), &format!("{name}.diff"), name, Source::Commit { rev: name.to_string() });
    }

    /// Compare two files (explorer).
    pub(crate) fn diff_compare_files(&mut self, a: PathBuf, b: PathBuf) {
        let rel = |p: &Path| p.strip_prefix(&self.workspace_root).unwrap_or(p).to_string_lossy().to_string();
        let title = format!("{} ↔ {}", rel(&a), rel(&b));
        let name = format!("{} ↔ {}", a.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(), b.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default());
        self.diff_open_multi(&format!("files:{}:{}", a.display(), b.display()), &name, &title, Source::Files { a, b });
    }

    /// Explorer: Select for Compare / Compare with Selected.
    pub(crate) fn diff_ctx_compare(&mut self, compare: bool, path: Option<PathBuf>) {
        let Some(p) = path.filter(|p| p.is_file()) else {
            self.toast(ToastKind::Info, "Pick a file to compare");
            return;
        };
        if !compare {
            let name = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            self.diff_tabs.compare_left = Some(p);
            self.toast(ToastKind::Info, format!("Selected {name} for compare: right-click another file → Compare with Selected"));
            return;
        }
        let Some(a) = self.diff_tabs.compare_left.clone() else { return };
        if a == p {
            self.toast(ToastKind::Info, "That is the file selected for compare");
            return;
        }
        self.diff_compare_files(a, p);
    }

    /// Diff Clipboard with Selection: the clipboard (left) against the
    /// selection, or the whole file without one (right), in a read-only
    /// diff tab.
    pub(crate) fn diff_clipboard_with_selection(&mut self) {
        let clip = match crate::clip::Clipboard::new().and_then(|mut c| c.get_text()) {
            Ok(t) if !t.is_empty() => t,
            _ => {
                self.toast(ToastKind::Info, "The clipboard holds no text");
                return;
            }
        };
        let f = self.active_file();
        let sel = *f.editor.buffer.selections.primary();
        let text = if sel.is_empty() { f.editor.buffer.text() } else { f.editor.buffer.rope().slice(sel.start()..sel.end()).to_string() };
        let path = f.path.clone();
        let norm = |t: &str| -> String {
            let mut t = ide_buffer::normalize_line_endings(t).into_owned();
            if !t.ends_with('\n') {
                t.push('\n');
            }
            t
        };
        let (old, new) = (norm(&clip), norm(&text));
        let doc = crate::git::diff_doc_for_texts(&old, &new);
        let id = self.next_buffer_id;
        self.next_buffer_id += 1;
        let mut tab = OpenFile::new(path.clone(), doc.text.clone(), id);
        tab.uri = format!("{CLIP_URI}{id}");
        let what = if sel.is_empty() { "File" } else { "Selection" };
        tab.diff = Some(DiffView { doc, staged: false, review: None, commit: Some(format!("Clipboard ↔ {what}")) });
        tab.group = self.focused_group();
        self.files.push(tab);
        self.active_idx = self.files.len() - 1;
        self.dismiss_overlays();
        self.on_active_file_changed();
        self.focus_editor();
        self.request_redraw();
    }

    // ------------------------------------------------ input

    /// Which diff tab (and its hits) is under `(x, y)`.
    fn diff_hits_at(&self, x: f32, y: f32) -> Option<Hits> {
        let r = self.renderer.as_ref()?;
        r.diff_ui.hits.iter().find(|h| x >= h.area.0 && x < h.area.2 && y >= h.area.1 && y < h.area.3).cloned()
    }

    pub(crate) fn diff_tab_wheel(&mut self, delta: MouseScrollDelta) -> bool {
        let Some((mx, my)) = self.mouse_pos else { return false };
        let Some(h) = self.diff_hits_at(mx, my) else { return false };
        let lh = crate::renderer::line_height().max(1.0);
        let shift = self.modifiers.shift_key();
        let Some(st) = self.diff_tabs.tabs.get_mut(&h.tab) else { return false };
        let (dx, dy) = match delta {
            MouseScrollDelta::LineDelta(dx, dy) => (-dx * 3.0 * h.char_w, -dy * 3.0 * lh),
            MouseScrollDelta::PixelDelta(p) => {
                // The trackpad moves by itself: no glide.
                st.direct = true;
                (-(p.x as f32), -(p.y as f32))
            }
        };
        let (dx, dy) = if shift && dx == 0.0 { (dy, 0.0) } else { (dx, dy) };
        st.wheel += dy;
        let rows = (st.wheel / lh).trunc();
        st.wheel -= rows * lh;
        let max_top = st.lines.len().saturating_sub(1) as i64;
        st.top = (st.top as i64 + rows as i64).clamp(0, max_top) as usize;
        // Not past the widest line on screen (nor back past the start).
        st.scroll_x = if dx > 0.0 { (st.scroll_x + dx).min(h.max_x.max(st.scroll_x)) } else { (st.scroll_x + dx).max(0.0) };
        self.request_redraw();
        true
    }

    /// Left button pressed over a diff tab. True when it was ours.
    pub(crate) fn diff_tab_mouse_down(&mut self, x: f32, y: f32) -> bool {
        let Some(h) = self.diff_hits_at(x, y) else { return false };
        let Some(i) = self.files.iter().position(|f| f.editor.buffer.id.0 == h.tab) else { return false };
        if i != self.active_idx {
            self.switch_tab(i);
        }
        self.focus_editor();
        let Some(hr) = h.rows.iter().find(|r| y >= r.y && y < r.y + r.h).copied() else { return true };
        let now = Instant::now();
        let double = matches!(self.diff_tabs.last_click, Some((t, tab, l)) if tab == h.tab && l == hr.line && now.duration_since(t) < Duration::from_millis(450));
        self.diff_tabs.last_click = Some((now, h.tab, hr.line));
        let Some(st) = self.diff_tabs.tabs.get_mut(&h.tab) else { return true };
        let line = st.lines.get(hr.line).copied();
        if st.multi() {
            st.cursor = hr.line;
            match line {
                Some(Line::Header { file }) => {
                    self.diff_file_op(h.tab, file, FileOp::Collapse);
                }
                Some(Line::Fold { file, from, .. }) => self.diff_tab_hit(DiffHit::Fold(file, from)),
                Some(Line::Row { .. }) if double => self.diff_open_at(h.tab, hr.line),
                _ => {}
            }
            self.request_redraw();
            return true;
        }
        // One file: a click on the new side puts the caret there.
        let Some(Line::Row { row, .. }) = line else { return true };
        let split = st.split();
        let Some(f) = st.files.first() else { return true };
        let Some(&r) = f.model.rows(split).get(row as usize) else { return true };
        let on_new = !split || x >= h.right.x0;
        if double && !st.editable() {
            self.diff_open_at(h.tab, hr.line);
            return true;
        }
        let (target_line, col) = if on_new && r.new != NONE {
            let text = f.model.new.get(r.new as usize).map(String::as_str).unwrap_or("");
            let base = ide_editor::cells::cell_of_col(text, hr.new_start as usize, self.files[i].editor.tab_size());
            let cells = ((x - h.right.text_x) / h.char_w.max(1.0) - hr.new_indent as f32).max(0.0) + base as f32;
            (r.new, caret_cols(text, cells, self.files[i].editor.tab_size()))
        } else {
            // The old side or a filler: the nearest line of the new side.
            let rows = f.model.rows(split);
            let n = rows[row as usize..].iter().find(|r| r.new != NONE).or_else(|| rows[..row as usize].iter().rev().find(|r| r.new != NONE)).map(|r| r.new).unwrap_or(0);
            (n, 0)
        };
        let shift = self.modifiers.shift_key();
        let fe = &mut self.files[i].editor;
        if let Some(off) = fe.buffer.line_col_to_offset(target_line as usize, col) {
            if shift {
                let anchor = fe.buffer.selections.primary().anchor;
                fe.set_selection(ide_buffer::selection::Selection::new(anchor, off));
            } else if double {
                fe.move_cursor_to(off);
                fe.select_word();
            } else {
                fe.move_cursor_to(off);
            }
            st.head = fe.buffer.selections.primary().head;
        }
        self.diff_tabs.drag = Some(h.tab);
        self.request_redraw();
        true
    }

    /// Pointer moved while the button is down after `diff_tab_mouse_down`.
    pub(crate) fn diff_tab_drag_to(&mut self, x: f32, y: f32) -> bool {
        let Some(tab) = self.diff_tabs.drag else { return false };
        let Some(h) = self.renderer.as_ref().and_then(|r| r.diff_ui.hits.iter().find(|h| h.tab == tab).cloned()) else { return false };
        let Some(i) = self.files.iter().position(|f| f.editor.buffer.id.0 == tab) else { return false };
        let Some(st) = self.diff_tabs.tabs.get_mut(&tab) else { return false };
        // Past the top or bottom edge: scroll (no glide).
        if y < h.area.1 && st.top > 0 {
            st.top -= 1;
            st.direct = true;
        } else if y >= h.area.3 && st.top + 1 < st.lines.len() {
            st.top += 1;
            st.direct = true;
        }
        let y = y.clamp(h.area.1, h.area.3 - 1.0);
        let Some(hr) = h.rows.iter().find(|r| y >= r.y && y < r.y + r.h).copied().or_else(|| h.rows.last().copied()) else { return true };
        let Some(Line::Row { row, .. }) = st.lines.get(hr.line).copied() else { return true };
        let split = st.split();
        let Some(f) = st.files.first() else { return true };
        let Some(&r) = f.model.rows(split).get(row as usize) else { return true };
        if r.new == NONE {
            return true;
        }
        let text = f.model.new.get(r.new as usize).map(String::as_str).unwrap_or("");
        let tab_size = self.files[i].editor.tab_size();
        let base = ide_editor::cells::cell_of_col(text, hr.new_start as usize, tab_size);
        let cells = ((x - h.right.text_x) / h.char_w.max(1.0) - hr.new_indent as f32).max(0.0) + base as f32;
        let col = caret_cols(text, cells, tab_size);
        let fe = &mut self.files[i].editor;
        if let Some(off) = fe.buffer.line_col_to_offset(r.new as usize, col) {
            let anchor = fe.buffer.selections.primary().anchor;
            fe.set_selection(ide_buffer::selection::Selection::new(anchor, off));
            st.head = off;
        }
        self.request_redraw();
        true
    }

    pub(crate) fn diff_tab_mouse_up(&mut self) {
        self.diff_tabs.drag = None;
    }

    /// Keys for a diff tab. `None`: carry on as usual (the one-file tabs'
    /// text keys).
    pub(crate) fn diff_tab_key(&mut self, ev: &KeyInput) -> Option<bool> {
        let id = self.files.get(self.active_idx).filter(|f| f.diff.is_some())?.editor.buffer.id.0;
        let st = self.diff_tabs.tabs.get(&id)?;
        let mods = self.modifiers;
        let plain = !(mods.super_key() || mods.control_key() || mods.alt_key());
        if !st.multi() {
            // A read-only file: Enter opens the file at the caret.
            if !st.editable() && plain && matches!(ev.logical_key, Key::Named(NamedKey::Enter)) {
                self.open_diff_source();
                return Some(true);
            }
            return None;
        }
        if let Some(cmd) = crate::commands::lookup(ev, mods) {
            use crate::commands::Command as C;
            if matches!(cmd, C::Find | C::Replace | C::FindNext | C::FindPrev | C::GoToLine | C::GoToSymbol) {
                return Some(false);
            }
            self.run_command(cmd);
            return Some(true);
        }
        if !plain {
            return Some(false);
        }
        let page = self.diff_page(id);
        let st = self.diff_tabs.tabs.get_mut(&id)?;
        let n = st.lines.len();
        let cur = st.cursor;
        let file = st.file_at(cur);
        let header = matches!(st.lines.get(cur), Some(Line::Header { .. }));
        match &ev.logical_key {
            Key::Named(NamedKey::ArrowDown) => st.cursor = (cur + 1).min(n.saturating_sub(1)),
            Key::Named(NamedKey::ArrowUp) => st.cursor = cur.saturating_sub(1),
            Key::Named(NamedKey::PageDown) => st.cursor = (cur + page).min(n.saturating_sub(1)),
            Key::Named(NamedKey::PageUp) => st.cursor = cur.saturating_sub(page),
            Key::Named(NamedKey::Home) => st.cursor = 0,
            Key::Named(NamedKey::End) => st.cursor = n.saturating_sub(1),
            Key::Named(NamedKey::Enter) => {
                match st.lines.get(cur).copied() {
                    Some(Line::Fold { file, from, .. }) => self.diff_tab_hit(DiffHit::Fold(file, from)),
                    Some(Line::Header { file }) => self.diff_file_op(id, file, FileOp::Collapse),
                    _ => self.diff_open_at(id, cur),
                }
                self.request_redraw();
                return Some(true);
            }
            Key::Named(NamedKey::Space) | Key::Named(NamedKey::ArrowLeft) | Key::Named(NamedKey::ArrowRight) if header => {
                if let Some(f) = file {
                    self.diff_file_op(id, f, FileOp::Collapse);
                }
                self.request_redraw();
                return Some(true);
            }
            _ => return Some(false),
        }
        let c = st.cursor;
        if c < st.top {
            st.top = c;
        } else if c + 2 > st.top + page {
            st.top = (c + 2).saturating_sub(page);
        }
        self.request_redraw();
        Some(true)
    }

    /// Next / previous change in the active diff tab. False when it isn't
    /// one (the editor's own change navigation runs).
    pub(crate) fn diff_tab_goto_change(&mut self, dir: i32) -> bool {
        let Some(st) = self.diff_state() else { return false };
        let id = self.diff_id(self.active_idx);
        let page = self.diff_page(id);
        if st.multi() {
            let lines = st.change_lines();
            if lines.is_empty() {
                self.toast(ToastKind::Info, "No changes");
                return true;
            }
            let cur = st.cursor;
            let next = if dir > 0 { lines.iter().copied().find(|&l| l > cur).unwrap_or(lines[0]) } else { lines.iter().rev().copied().find(|&l| l < cur).unwrap_or(*lines.last().unwrap()) };
            let st = self.diff_tabs.tabs.get_mut(&id).expect("state");
            st.cursor = next;
            st.top = next.saturating_sub(page / 3);
            self.request_redraw();
            return true;
        }
        let Some(f) = st.files.first() else { return true };
        let starts: Vec<u32> = f.model.changes.iter().map(|c| c.hunk.new_start).collect();
        if starts.is_empty() {
            self.toast(ToastKind::Info, "No changes in this file");
            return true;
        }
        let buf = &self.files[self.active_idx].editor.buffer;
        let line = buf.offset_to_line_col(buf.selections.primary().head).0 as u32;
        let cur = f.model.change_at_new(line);
        let n = starts.len();
        let k = match (cur, dir > 0) {
            (Some(c), true) => (c + 1) % n,
            (Some(c), false) => (c + n - 1) % n,
            (None, true) => starts.iter().position(|&s| s > line).unwrap_or(0),
            (None, false) => starts.iter().rposition(|&s| s < line).unwrap_or(n - 1),
        };
        let split = st.split();
        let row = f.model.changes[k].split_row.min(f.model.changes[k].unified_row.max(f.model.changes[k].split_row));
        let row = if split { f.model.changes[k].split_row } else { row.max(f.model.changes[k].unified_row) } as usize;
        let last = buf.line_count().saturating_sub(1) as u32;
        let target = starts[k].min(last);
        self.goto_line_col(target, 0);
        let head = self.files[self.active_idx].editor.buffer.selections.primary().head;
        let st = self.diff_tabs.tabs.get_mut(&id).expect("state");
        st.head = head;
        st.top = row.saturating_sub(page / 3);
        self.request_redraw();
        true
    }

    /// Open the file a display line of a diff tab shows, at that line.
    fn diff_open_at(&mut self, tab: u64, line: usize) {
        let Some(st) = self.diff_tabs.tabs.get(&tab) else { return };
        let split = st.split();
        let Some(fi) = st.file_at(line) else { return };
        let Some(f) = st.files.get(fi as usize) else { return };
        let target = match st.lines.get(line).copied() {
            Some(Line::Row { row, .. }) => {
                let rows = f.model.rows(split);
                let r = rows[row as usize];
                if r.new != NONE {
                    r.new
                } else {
                    rows[..row as usize].iter().rev().find(|r| r.new != NONE).map(|r| r.new + 1).unwrap_or(0)
                }
            }
            Some(Line::Fold { to, .. }) => f.model.rows(split).get(to as usize).map(|r| r.new).filter(|&n| n != NONE).unwrap_or(0),
            _ => f.model.changes.first().map(|c| c.hunk.new_start).unwrap_or(0),
        };
        let path = f.path.clone();
        if !path.exists() {
            self.toast(ToastKind::Info, "The file no longer exists");
            return;
        }
        self.record_nav();
        self.open_file(path);
        let last = self.active_file().editor.buffer.line_count().saturating_sub(1) as u32;
        self.goto_line_col(target.min(last), 0);
        self.active_file_mut().editor.scroll_cursor(ide_editor::editor::ScrollTo::Center);
        self.request_redraw();
    }

    /// Git: Open File from a one-file diff tab: the caret's line.
    pub(crate) fn diff_tab_source_line(&self) -> Option<u32> {
        let st = self.diff_state()?;
        if st.multi() {
            return None;
        }
        let buf = &self.active_file().editor.buffer;
        Some(buf.offset_to_line_col(buf.selections.primary().head).0 as u32)
    }

    /// A click on a diff tab's buttons.
    pub(crate) fn diff_tab_hit(&mut self, h: DiffHit) {
        match h {
            DiffHit::OpenProject => return self.diff_open_project(),
            DiffHit::BlameCopy => return self.blame_card_act(false),
            DiffHit::BlameOpen => return self.blame_card_act(true),
            _ => {}
        }
        let Some(id) = self.files.get(self.active_idx).filter(|f| f.diff.is_some()).map(|f| f.editor.buffer.id.0) else { return };
        match h {
            DiffHit::Mode(m) => self.diff_set_mode(id, m),
            DiffHit::IgnoreWs => {
                let on = !self.diff_tabs.tabs.get(&id).is_some_and(|s| s.ignore_ws);
                self.user_settings.diff_ignore_whitespace = on;
                self.persist_settings();
                if let Some(st) = self.diff_tabs.tabs.get_mut(&id) {
                    st.ignore_ws = on;
                    st.remodel();
                }
            }
            DiffHit::Prev => {
                self.diff_tab_goto_change(-1);
            }
            DiffHit::Next => {
                self.diff_tab_goto_change(1);
            }
            DiffHit::Hunk(file, change, op) => self.diff_hunk_op(id, file, change, op),
            DiffHit::File(file, op) => self.diff_file_op(id, file, op),
            DiffHit::Fold(file, from) => {
                if let Some(st) = self.diff_tabs.tabs.get_mut(&id) {
                    if let Some(f) = st.files.get(file as usize) {
                        let key = (f.rel.clone(), from);
                        st.open_folds.insert(key);
                        st.relayout();
                    }
                }
            }
            DiffHit::OpenProject | DiffHit::BlameCopy | DiffHit::BlameOpen => {}
            DiffHit::Track => {
                let (Some((_, my)), Some(h)) = (self.mouse_pos, self.renderer.as_ref().and_then(|r| r.diff_ui.hits.iter().find(|h| h.tab == id).cloned())) else { return };
                if let Some(st) = self.diff_tabs.tabs.get_mut(&id) {
                    let frac = ((my - h.track.1) / h.track.3.max(1.0)).clamp(0.0, 1.0);
                    st.top = ((st.lines.len() as f32 * frac) as usize).saturating_sub(h.page / 2).min(st.lines.len().saturating_sub(1));
                }
            }
        }
        self.request_redraw();
    }

    fn diff_set_mode(&mut self, id: u64, m: Mode) {
        self.user_settings.diff_view = m.id().to_string();
        self.persist_settings();
        let Some(i) = self.files.iter().position(|f| f.editor.buffer.id.0 == id) else { return };
        let head = self.files[i].editor.buffer.selections.primary().head;
        let line = self.files[i].editor.buffer.offset_to_line_col(head).0 as u32;
        let page = self.diff_page(id);
        let Some(st) = self.diff_tabs.tabs.get_mut(&id) else { return };
        if st.mode == m {
            return;
        }
        // Keep the same place in view: the file / row at the top.
        let top_new = st.lines.get(st.top).and_then(|l| match *l {
            Line::Row { file, row } => st.files.get(file as usize).map(|f| (file, f.model.rows(st.split())[row as usize])),
            _ => None,
        });
        let remodel = (st.mode == Mode::Structural) != (m == Mode::Structural);
        st.mode = m;
        if remodel {
            st.remodel();
        } else {
            st.relayout();
        }
        if !st.multi() {
            if let Some(f) = st.files.first() {
                st.top = f.model.row_of_new(st.split(), line).saturating_sub(page / 3);
            }
        } else if let Some((file, r)) = top_new {
            let target = st.lines.iter().position(|l| matches!(*l, Line::Row { file: f2, row } if f2 == file && st.files[file as usize].model.rows(st.split())[row as usize].new == r.new && r.new != NONE));
            if let Some(t) = target {
                st.top = t;
            }
        }
    }

    fn diff_hunk_op(&mut self, id: u64, file: u32, change: u32, op: HunkOp) {
        let Some(st) = self.diff_tabs.tabs.get(&id) else { return };
        let Some(f) = st.files.get(file as usize) else { return };
        let Some(c) = f.model.changes.get(change as usize).cloned() else { return };
        let path = f.path.clone();
        let section = f.section;
        let new_text = f.new_text.to_string();
        let old_lines: Vec<String> = f.model.old[(c.hunk.old_start as usize).min(f.model.old.len())..(c.hunk.old_end() as usize).min(f.model.old.len())].to_vec();
        let single = !st.multi();
        let staging = st.staging();
        let (s, e) = (c.hunk.new_start, c.hunk.new_end());
        if self.git.is_none() {
            return;
        }
        match op {
            HunkOp::Revert if single && staging == Staging::WorkTree => {
                // An edit of the file (one undo step), as in the editor.
                let Some(i) = self.files.iter().position(|f| f.editor.buffer.id.0 == id) else { return };
                let buf = &mut self.files[i].editor.buffer;
                let total = buf.line_count();
                let a = buf.line_col_to_offset(s as usize, 0).unwrap_or(buf.len_chars());
                let b = if (e as usize) < total { buf.line_col_to_offset(e as usize, 0).unwrap_or(buf.len_chars()) } else { buf.len_chars() };
                let mut ins: String = old_lines.iter().map(|l| format!("{l}\n")).collect();
                // At the very end without a final newline.
                if (e as usize) >= total && b == buf.len_chars() && !buf.text().ends_with('\n') && ins.ends_with('\n') && a < b {
                    ins.pop();
                }
                buf.replace(a, b, &ins);
                self.files[i].editor.move_cursor_to(a);
                self.request_redraw();
            }
            HunkOp::Revert => {
                // Project Diff (read-only): the change goes from the file
                // on disk; an unsaved tab of it must be saved first.
                if self.files.iter().any(|f| f.path == path && f.is_doc() && f.editor.buffer.is_modified()) {
                    self.toast(ToastKind::Info, "Save the file first: it has unsaved changes");
                    return;
                }
                let proxy = self.proxy.clone();
                let lines: Vec<String> = old_lines.iter().map(|l| format!("{l}\n")).collect();
                std::thread::spawn(move || {
                    let root = path.parent().map(Path::to_path_buf).unwrap_or_default();
                    let result = revert_on_disk(&root, &path, &new_text, s, e, &lines);
                    let _ = proxy.send_event(UserEvent::GitMore(GitEvent::HunkDone { path, result }));
                });
            }
            HunkOp::Stage | HunkOp::Unstage => {
                let stage = op == HunkOp::Stage;
                // Stage from the work-tree text; unstage against the index
                // (the index's text is the new side of a staged view).
                let text = if single {
                    match self.files.iter().find(|f| f.editor.buffer.id.0 == id) {
                        Some(f) if staging == Staging::WorkTree => f.editor.buffer.text_for_save(),
                        Some(f) => f.editor.buffer.text(),
                        None => return,
                    }
                } else {
                    new_text
                };
                let _ = section;
                let what = if stage { "stage change" } else { "unstage change" };
                self.timeline_git(format!("Git: {what} in {}", path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()), false);
                let (root, proxy) = (self.workspace_root.clone(), self.proxy.clone());
                std::thread::spawn(move || {
                    let result = match crate::git_cli::repo_rel(&root, &path) {
                        Some(rel) => crate::git_cli::stage_hunk(&root, &rel, &text, s, e, stage),
                        None => Err("The file is outside the repository".into()),
                    };
                    let _ = proxy.send_event(UserEvent::GitMore(GitEvent::HunkDone { path, result }));
                });
            }
        }
    }

    fn diff_file_op(&mut self, id: u64, file: u32, op: FileOp) {
        let Some(st) = self.diff_tabs.tabs.get_mut(&id) else { return };
        let Some(f) = st.files.get(file as usize) else { return };
        let path = f.path.clone();
        let key = (f.section, f.rel.clone());
        match op {
            FileOp::Collapse => {
                let mut set = (*st.collapsed).clone();
                if !set.remove(&key) {
                    set.insert(key);
                }
                st.collapsed = Arc::new(set);
                let at = st.lines.iter().position(|l| *l == Line::Header { file });
                st.relayout();
                if let Some(a) = at {
                    st.cursor = a.min(st.lines.len().saturating_sub(1));
                    if st.top > a {
                        st.top = a;
                    }
                }
            }
            FileOp::Open => {
                let line = st.lines.iter().position(|l| *l == Line::Header { file }).unwrap_or(0);
                self.diff_open_at(id, line);
            }
            FileOp::Stage => {
                if let Some(g) = self.git.as_ref() {
                    g.stage(vec![path]);
                }
            }
            FileOp::Unstage => {
                if let Some(g) = self.git.as_ref() {
                    g.unstage(vec![path]);
                }
            }
            FileOp::Revert => self.git_discard(vec![path]),
        }
        self.request_redraw();
    }

    // ------------------------------------------------ tests

    /// `STATE diff …` lines: the active diff tab's mode, rows on screen
    /// (`L12|R13~` = old line 12 beside new line 13, changed; `-` filler),
    /// changes and files.
    pub(crate) fn diff_tab_state_lines(&self) -> Vec<String> {
        let Some(st) = self.diff_state() else { return Vec::new() };
        let f = self.active_file();
        let page = self.diff_page(f.editor.buffer.id.0);
        let split = st.split();
        let mut rows: Vec<String> = Vec::new();
        for l in st.lines.iter().skip(st.top).take(page.min(40)) {
            rows.push(match *l {
                Line::Section { staged, files } => format!("[{}:{files}]", if staged { "staged" } else { "changes" }),
                Line::Header { file } => format!("#{}", st.files.get(file as usize).map(|f| f.rel.as_str()).unwrap_or("?")),
                Line::Fold { from, to, .. } => format!("…{}", to - from),
                Line::Note { file } => format!("({})", st.files.get(file as usize).and_then(|f| f.note.clone()).unwrap_or_else(|| "no changes".into())),
                Line::Empty => "(empty)".into(),
                Line::Row { file, row } => {
                    let Some(fe) = st.files.get(file as usize) else { continue };
                    let Some(&r) = fe.model.rows(split).get(row as usize) else { continue };
                    let side = |n: u32| if n == NONE { "-".to_string() } else { (n + 1).to_string() };
                    let k = match r.kind {
                        Kind::Same => "",
                        Kind::Changed => "~",
                        Kind::Removed => "-",
                        Kind::Added => "+",
                        Kind::Moved => "m",
                    };
                    format!("L{}|R{}{k}", side(r.old), side(r.new))
                }
            });
        }
        let files: Vec<String> = st.files.iter().map(|f| format!("{}{}:{}+{}-{}c{}", match f.section { Section::Staged => "S:", Section::Unstaged => "U:", Section::Plain => "" }, f.rel, f.status, f.model.added, f.model.removed, f.model.changes.len())).collect();
        let marks: usize = st.files.iter().map(|f| f.model.marks_old.len() + f.model.marks_new.len()).sum();
        let moved = st.files.iter().map(|f| f.model.changes.iter().filter(|c| c.moved.is_some()).count()).sum::<usize>();
        vec![
            format!(
                "STATE diff: mode={} algo={:?} ws={} source={:?} editable={} top={} cursor={} lines={} files={} marks={} moved={} loading={:?} link={} modified={}",
                st.mode.id(),
                st.files.first().map(|f| f.model.mode.clone()).unwrap_or_default(),
                st.ignore_ws,
                st.source,
                st.editable(),
                st.top,
                st.cursor,
                st.lines.len(),
                st.files.len(),
                marks,
                moved,
                st.loading,
                st.link.is_some(),
                f.editor.buffer.is_modified(),
            ),
            format!("STATE diff files: {}", files.join(" ")),
            format!("STATE diff rows: {}", rows.join(" ")),
        ]
    }

    /// Test hooks: `diff:mode:unified|side_by_side|structural`, `diff:ws`,
    /// `diff:next`, `diff:prev`, `diff:hunk:F:C:stage|unstage|revert`,
    /// `diff:file:F:stage|unstage|revert|open|collapse`, `diff:fold:F:ROW`,
    /// `diff:top:N`, `diff:cursor:N`, `diff:reveal:S|U|-:REL`, `diff:open` (the cursor's line),
    /// `diff:project`, `diff:branch:NAME`, `diff:stash:NAME`,
    /// `diff:files:A:B`.
    pub(crate) fn diff_test_hook(&mut self, rest: &str) {
        let (verb, arg) = rest.split_once(':').unwrap_or((rest, ""));
        let id = self.files.get(self.active_idx).map(|f| f.editor.buffer.id.0).unwrap_or(0);
        let num = |s: &str| s.parse::<u32>().unwrap_or(0);
        match verb {
            "mode" => self.diff_tab_hit(DiffHit::Mode(Mode::from_setting(arg))),
            "ws" => self.diff_tab_hit(DiffHit::IgnoreWs),
            "next" => self.diff_tab_hit(DiffHit::Next),
            "prev" => self.diff_tab_hit(DiffHit::Prev),
            "hunk" => {
                let p: Vec<&str> = arg.split(':').collect();
                let op = match p.get(2).copied() {
                    Some("unstage") => HunkOp::Unstage,
                    Some("revert") => HunkOp::Revert,
                    _ => HunkOp::Stage,
                };
                self.diff_tab_hit(DiffHit::Hunk(num(p.first().unwrap_or(&"0")), num(p.get(1).unwrap_or(&"0")), op));
            }
            "file" => {
                let (f, op) = arg.split_once(':').unwrap_or((arg, "open"));
                let op = match op {
                    "stage" => FileOp::Stage,
                    "unstage" => FileOp::Unstage,
                    "revert" => FileOp::Revert,
                    "collapse" => FileOp::Collapse,
                    _ => FileOp::Open,
                };
                self.diff_tab_hit(DiffHit::File(num(f), op));
            }
            "fold" => {
                let (f, r) = arg.split_once(':').unwrap_or((arg, "0"));
                self.diff_tab_hit(DiffHit::Fold(num(f), num(r)));
            }
            "top" => {
                if let Some(st) = self.diff_tabs.tabs.get_mut(&id) {
                    st.top = (num(arg) as usize).min(st.lines.len().saturating_sub(1));
                }
            }
            "reveal" => {
                // `diff:reveal:SECTION:REL` (S, U or -): that file's header at the top.
                if let Some(st) = self.diff_tabs.tabs.get_mut(&id) {
                    let (sec, rel) = arg.split_once(':').unwrap_or(("-", arg));
                    let want = match sec {
                        "S" => Section::Staged,
                        "U" => Section::Unstaged,
                        _ => Section::Plain,
                    };
                    if let Some(fi) = st.files.iter().position(|f| f.rel == rel && f.section == want) {
                        if let Some(l) = st.lines.iter().position(|l| *l == Line::Header { file: fi as u32 }) {
                            st.top = l;
                            st.cursor = l;
                        }
                    }
                }
            }
            "cursor" => {
                if let Some(st) = self.diff_tabs.tabs.get_mut(&id) {
                    st.cursor = (num(arg) as usize).min(st.lines.len().saturating_sub(1));
                }
            }
            "open" => {
                let cur = self.diff_tabs.tabs.get(&id).map(|s| s.cursor).unwrap_or(0);
                self.diff_open_at(id, cur);
            }
            "blamehover" => {
                // Pointer onto the N-th piece of blame text drawn.
                let n: usize = arg.parse().unwrap_or(0);
                let at = self.renderer.as_ref().and_then(|r| r.diff_ui.blame_hot.get(n).copied());
                match at {
                    Some((x, y, w, h, _)) => {
                        let (px, py) = (x + w.min(60.0) * 0.5, y + h * 0.5);
                        self.mouse_pos = Some((px, py));
                        self.blame_pointer(px, py);
                    }
                    None => eprintln!("SCRIPT ! no blame text #{n} on screen"),
                }
            }
            "ctx" => {
                // Click the open right-click menu's entry labelled ARG (its
                // real zone, like `clickzone`).
                let i = self.ctx_menu.as_ref().and_then(|m| m.items.iter().position(|a| a.label() == arg));
                let zone = i.and_then(|i| self.renderer.as_ref().and_then(|r| r.debug_zones().into_iter().find(|z| z.4 == format!("CtxItem({i})"))));
                match zone {
                    Some((x, y, w, h, name)) => {
                        eprintln!("SCRIPT   -> {name} ({arg}) at {:.0},{:.0}", x + w * 0.5, y + h * 0.5);
                        self.mouse_pos = Some((x + w * 0.5, y + h * 0.5));
                        self.handle_left_click(x + w * 0.5, y + h * 0.5);
                    }
                    None => eprintln!("SCRIPT ! no menu entry {arg:?}"),
                }
            }
            "project" => self.diff_open_project(),
            "branch" => self.diff_compare_branch(arg),
            "stash" => self.diff_open_stash(arg),
            "files" => {
                let (a, b) = arg.split_once(':').unwrap_or((arg, ""));
                let (a, b) = (self.workspace_root.join(a), self.workspace_root.join(b));
                self.diff_compare_files(a, b);
            }
            _ => eprintln!("SCRIPT ! unknown diff hook {rest:?}"),
        }
        self.request_redraw();
    }
}

/// Put the old lines of one change back into the file on disk (Project
/// Diff's Revert): `new_text` must still be what the file holds.
fn revert_on_disk(_root: &Path, path: &Path, new_text: &str, s: u32, e: u32, old_lines: &[String]) -> Result<String, String> {
    let disk = std::fs::read(path).map_err(|e| e.to_string())?;
    let disk_s = String::from_utf8_lossy(&disk);
    let crlf = disk_s.contains("\r\n");
    let norm = disk_s.replace("\r\n", "\n");
    if norm != new_text {
        return Err("The file changed since; refresh and try again".into());
    }
    let lines = crate::hunks::split_lines_keep(&norm);
    let (a, b) = ((s as usize).min(lines.len()), (e as usize).min(lines.len()));
    let mut out = String::with_capacity(norm.len());
    for l in &lines[..a] {
        out.push_str(l);
    }
    for l in old_lines {
        out.push_str(l);
    }
    for l in &lines[b..] {
        out.push_str(l);
    }
    let out = if crlf { out.replace('\n', "\r\n") } else { out };
    std::fs::write(path, out).map_err(|e| e.to_string())?;
    Ok("Reverted the change".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn loaded(rel: &str, section: Section, old: &str, new: &str) -> Loaded {
        Loaded { path: PathBuf::from(rel), rel: rel.into(), section, status: 'M', old: old.into(), new: new.into(), note: None }
    }

    #[test]
    fn project_layout_sections_headers_folds() {
        let long: String = (0..40).map(|i| format!("line {i}\n")).collect();
        let changed = long.replace("line 20\n", "LINE 20\n");
        let mut st = TabState::new(Source::Project, Mode::Split, false, 1);
        st.files = Arc::new(vec![
            FileEntry::new(loaded("a.txt", Section::Staged, "x\n", "y\n"), Mode::Split, false),
            FileEntry::new(loaded("b.txt", Section::Unstaged, &long, &changed), Mode::Split, false),
            FileEntry::new(Loaded { note: Some("Binary file".into()), ..loaded("c.bin", Section::Unstaged, "", "") }, Mode::Split, false),
        ]);
        st.relayout();
        let l = &st.lines;
        assert_eq!(l[0], Line::Section { staged: true, files: 1 });
        assert_eq!(l[1], Line::Header { file: 0 });
        assert_eq!(l[2], Line::Row { file: 0, row: 0 });
        assert_eq!(l[3], Line::Section { staged: false, files: 2 });
        assert_eq!(l[4], Line::Header { file: 1 });
        assert_eq!(l[5], Line::Fold { file: 1, from: 0, to: 17 });
        assert_eq!(l[6], Line::Row { file: 1, row: 17 });
        assert!(matches!(l[13], Line::Fold { file: 1, from: 24, to: 40 }), "{:?}", l[13]);
        assert_eq!(l[14], Line::Header { file: 2 });
        assert_eq!(l[15], Line::Note { file: 2 });
        assert_eq!(st.change_lines(), vec![2, 9]);
        // Collapsing a file hides its rows; opening a fold shows them.
        st.collapsed = Arc::new([(Section::Unstaged, "b.txt".to_string())].into_iter().collect());
        st.relayout();
        assert_eq!(st.lines[5], Line::Header { file: 2 });
        st.collapsed = Arc::new(HashSet::new());
        st.open_folds.insert(("b.txt".into(), 0));
        st.relayout();
        assert_eq!(st.lines[5], Line::Row { file: 1, row: 0 });
        assert_eq!(st.file_at(5), Some(1));
    }

    #[test]
    fn revert_on_disk_restores_one_change() {
        let dir = std::env::temp_dir().join(format!("ide2-difftab-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("f.txt");
        std::fs::write(&p, "a\r\nB\r\nc\r\n").unwrap();
        revert_on_disk(&dir, &p, "a\nB\nc\n", 1, 2, &["b\n".to_string()]).unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "a\r\nb\r\nc\r\n");
        assert!(revert_on_disk(&dir, &p, "stale\n", 0, 1, &[]).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
