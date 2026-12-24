//! Code Canvas: the whole project as a zoomable map of its real code.
//!
//! "Toggle Code Canvas" swaps the editor area for the map (sidebar, panels
//! and status bar stay). Far out, every file is a tile of syntax-coloured
//! line bars inside nested folder regions; closer, file names and their
//! top-level definitions appear; closer still the tiles hold the real,
//! highlighted text. Double-click or Enter opens a file in the editor at the
//! line under the pointer; ⌘-click on a symbol asks the language server for
//! its definition and places a card with that code beside the call, joined
//! to it by a connector.
//!
//! This file is the app side: state, the loading workers, input and the
//! language-server round trips. Geometry is in `canvas_layout.rs`, drawing
//! in `canvas_view.rs`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use winit::event::MouseScrollDelta;
use winit::keyboard::{Key, NamedKey};

use crate::canvas_layout::{self as cl, Camera, Layout, Rect};
use crate::commands::{self, KeyInput};
use crate::git::FileStatus;
use crate::syntax::{Lang, Span, SyntaxHighlighter};
use crate::{lsp, App, Handoff, ToastKind, UserEvent};

/// The map stops here (a home folder opened by mistake).
pub const MAX_FILES: usize = 6000;
/// Larger files are tiles without contents.
const MAX_FILE_BYTES: u64 = 2 << 20;
/// The same for the file of a definition card (read on its own).
const MAX_CARD_FILE_BYTES: u64 = 16 << 20;
/// Thumbnail texels across: two columns of code each.
pub const THUMB_W: u32 = 64;
pub const THUMB_COLS_PER_TEXEL: f32 = 2.0;
/// Thumbnail atlas page size and the mip levels kept below level 0.
pub const ATLAS: u32 = 2048;
/// At most this many pages (16 MB each, ~500 files): past that, far-out
/// tiles draw coarse bars instead.
const MAX_PAGES: u32 = 4;
pub const THUMB_MIPS: u32 = 4;
/// Thumbnails are allocated in rows of this many texels (keeps every mip
/// level of every cell apart).
const THUMB_ALIGN: u32 = 1 << THUMB_MIPS;
const TAB_WIDTH: usize = 4;
/// How long a hidden map keeps its contents for a quick re-open.
const FREE_AFTER: Duration = Duration::from_secs(30);
/// Longest a card shows before it scrolls.
const CARD_MAX_ROWS: u32 = 26;
const DOUBLE_CLICK: Duration = Duration::from_millis(400);
/// Room the heads-up controls take at the top and bottom of the view.
const HUD_TOP: f32 = 60.0;
const HUD_BOTTOM: f32 = 56.0;

/// Highlight spans, bars and outline of one file, made on a worker.
#[derive(Debug, Default)]
pub struct FileData {
    /// Display text: lines joined by `\n`, tabs expanded.
    pub text: String,
    /// Byte offset of each line in `text`.
    pub starts: Vec<u32>,
    /// Styled runs in display columns, flat; line `i`'s are
    /// `spans[span_starts[i]..span_starts[i + 1]]`.
    pub spans: Vec<Span>,
    pub span_starts: Vec<u32>,
    /// Ink runs of every line (non-blank stretches of one style), flat;
    /// line `i`'s are `bars[bar_starts[i]..bar_starts[i + 1]]`.
    pub bars: Vec<Bar>,
    pub bar_starts: Vec<u32>,
    /// Top-level definitions and the ones directly inside them.
    pub outline: Vec<Symbol>,
    /// The file as written, when it has tabs (display columns differ).
    pub orig: Option<String>,
    /// Too large or not text: shown without contents.
    pub skipped: bool,
}

impl FileData {
    pub fn line_count(&self) -> usize {
        self.starts.len()
    }
    pub fn line(&self, i: usize) -> &str {
        let Some(&s) = self.starts.get(i) else { return "" };
        let e = self.starts.get(i + 1).map(|&e| e as usize - 1).unwrap_or(self.text.len());
        self.text.get(s as usize..e.max(s as usize)).unwrap_or("")
    }
    pub fn bars_of(&self, i: usize) -> &[Bar] {
        let (Some(&a), Some(&b)) = (self.bar_starts.get(i), self.bar_starts.get(i + 1)) else { return &[] };
        &self.bars[a as usize..b as usize]
    }
    pub fn spans_of(&self, i: usize) -> &[Span] {
        let (Some(&a), Some(&b)) = (self.span_starts.get(i), self.span_starts.get(i + 1)) else { return &[] };
        &self.spans[a as usize..b as usize]
    }
    /// The definition starting on `line`, if the outline has one.
    pub fn symbol_at(&self, line: u32) -> Option<&Symbol> {
        self.outline.iter().find(|s| s.line == line)
    }
    /// Display column → column in the file as written (tabs).
    fn file_col(&self, line: usize, col: usize) -> usize {
        let Some(orig) = self.orig.as_ref() else { return col };
        let Some(l) = orig.split('\n').nth(line) else { return col };
        let (mut vis, mut out) = (0usize, 0usize);
        for ch in l.chars() {
            if vis >= col {
                break;
            }
            vis = if ch == '\t' { (vis / TAB_WIDTH + 1) * TAB_WIDTH } else { vis + 1 };
            out += 1;
        }
        out
    }
}

/// A non-blank run of one style on a line, in display columns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bar {
    pub c0: u16,
    pub c1: u16,
    /// `HIGHLIGHT_NAMES` index, or `PLAIN`.
    pub kind: u16,
}
pub const PLAIN: u16 = u16::MAX;

#[derive(Clone, Debug)]
pub struct Symbol {
    pub line: u32,
    pub end: u32,
    pub depth: u8,
    /// `fn render`, `class Foo`.
    pub label: String,
}

/// A thumbnail bitmap for the far view: one texel row per line, premultiplied
/// RGBA, with its mip chain.
pub struct Thumb {
    pub rows: u32,
    pub levels: Vec<Vec<u8>>,
}

/// Where a thumbnail sits in the atlas.
#[derive(Clone, Copy, Debug)]
pub struct ThumbSlot {
    pub page: u32,
    pub x: u32,
    pub y: u32,
    pub rows: u32,
}

/// Column allocator for thumbnails: `THUMB_W`-wide columns, filled top to
/// bottom, `ATLAS / THUMB_W` of them per page.
#[derive(Default)]
struct Atlas {
    cols: Vec<u32>,
}

impl Atlas {
    /// A cell for a thumbnail `rows` tall, unless the atlas is full.
    fn alloc(&mut self, rows: u32) -> Option<ThumbSlot> {
        let per_page = ATLAS / THUMB_W;
        let i = match self.cols.iter().position(|&used| used + rows <= ATLAS) {
            Some(i) => i,
            None if (self.cols.len() as u32) < per_page * MAX_PAGES => {
                self.cols.push(0);
                self.cols.len() - 1
            }
            None => return None,
        };
        let y = self.cols[i];
        self.cols[i] += rows;
        Some(ThumbSlot { page: i as u32 / per_page, x: (i as u32 % per_page) * THUMB_W, y, rows })
    }
}

/// A file on the map.
pub struct Slot {
    pub abs: PathBuf,
    pub data: Option<Arc<FileData>>,
    pub thumb: Option<ThumbSlot>,
    /// First line shown, in (fractional) lines.
    pub scroll: f32,
}

pub struct Model {
    pub root: PathBuf,
    pub layout: Layout,
    /// One per tile, in tile order.
    pub slots: Vec<Slot>,
    by_path: HashMap<PathBuf, usize>,
    pub loaded: usize,
    /// The file list the map was made from had more files than it shows.
    pub truncated: bool,
}

impl Model {
    pub fn tile_of_path(&self, p: &Path) -> Option<usize> {
        self.by_path.get(p).copied()
    }
}

/// What the IDE knows about a file, as the map shows it.
#[derive(Clone, Debug, Default)]
pub struct Deco {
    pub open: bool,
    pub active: bool,
    pub modified: bool,
    pub git: Option<FileStatus>,
    pub errors: u32,
    pub warnings: u32,
    /// Lines with project-search hits.
    pub hits: Vec<u32>,
    /// Problems: `(line, first col, end col, severity)` (1 error, 2 warning).
    pub problems: Vec<(u32, u32, u32, u8)>,
    /// The quick filter is on and this file doesn't match.
    pub dim: bool,
}

/// What a connector starts from.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Source {
    Tile(usize),
    Card(u32),
}

/// A call site: the token that was ⌘-clicked.
#[derive(Clone, Copy, Debug)]
pub struct Anchor {
    pub src: Source,
    pub line: u32,
    pub c0: u32,
    pub c1: u32,
}

/// A definition card.
pub struct Card {
    pub id: u32,
    pub from: Anchor,
    pub path: PathBuf,
    pub line: u32,
    pub col: u32,
    pub first: u32,
    pub rows: u32,
    /// World rect (moves with the map).
    pub rect: Rect,
    pub data: Option<Arc<FileData>>,
    /// The definition's own tile, when it is on the map.
    pub home: Option<usize>,
    pub title: String,
    pub scroll: f32,
    /// The symbol looked up.
    pub word: String,
}

pub const CARD_W: f32 = 760.0;
pub const CARD_HEAD: f32 = 44.0;
pub const CARD_PAD: f32 = 14.0;

impl Card {
    pub fn body(&self) -> Rect {
        Rect::new(self.rect.x + CARD_PAD, self.rect.y + CARD_HEAD, self.rect.w - CARD_PAD * 2.0, self.rows as f32 * cl::LINE_H)
    }
    /// The close button, in world units.
    pub fn close_rect(&self) -> Rect {
        Rect::new(self.rect.right() - 40.0, self.rect.y + 6.0, 32.0, 32.0)
    }
}

/// Click targets the canvas registers with the renderer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CanvasHit {
    /// The map itself (tiles, cards, empty space: resolved by position).
    Body,
    Fit,
    ZoomIn,
    ZoomOut,
    Close,
    /// The activity-bar button.
    Toggle,
    /// The overview in the corner: jump there.
    Overview,
}

#[derive(Clone, Copy, Debug)]
enum PressOn {
    Map,
    Tile(usize),
    CardHead(u32),
    CardBody(u32),
    CardClose(u32),
}

#[derive(Clone, Copy, Debug)]
struct Press {
    x: f32,
    y: f32,
    last: (f32, f32),
    on: PressOn,
    cmd: bool,
    moved: bool,
}

/// What to do when the camera animation ends.
#[derive(Clone, Debug)]
enum Then {
    Open { path: PathBuf, line: u32, col: u32 },
}

struct Anim {
    from: Camera,
    to: Camera,
    start: Instant,
    dur: Duration,
    then: Option<Then>,
}

struct DefRequest {
    id: u64,
    anchor: Anchor,
    path: PathBuf,
    uri: String,
    word: String,
    /// The server we announced the file to (it was not open in the editor).
    opened: Option<&'static str>,
}

#[derive(Clone, Debug)]
pub enum CanvasEvent {
    Layout { epoch: u64, msg: Handoff<LayoutMsg> },
    Files { epoch: u64, files: Handoff<Vec<(usize, FileData, Option<Thumb>)>> },
    Done { epoch: u64, ms: u64 },
    /// Files re-read after they changed: `(tile, lines, data, thumbnail)`,
    /// or "they changed size: map again".
    Refresh { epoch: u64, files: Handoff<Vec<(usize, u32, FileData, Option<Thumb>)>>, relayout: bool },
    Definition { req: u64, result: Option<serde_json::Value> },
    /// A definition's file that is not on the map, read and highlighted.
    External { req: u64, path: PathBuf, data: Handoff<FileData> },
}

pub struct LayoutMsg {
    layout: Layout,
    abs: Vec<PathBuf>,
    truncated: bool,
}

impl std::fmt::Debug for Thumb {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Thumb({} rows)", self.rows)
    }
}

/// Colours the workers paint thumbnails with.
#[derive(Clone, Copy)]
pub struct Palette {
    pub syntax: [[f32; 4]; 28],
    pub fg: [f32; 4],
}

impl Palette {
    fn color(&self, kind: u16) -> [f32; 4] {
        if kind == PLAIN { self.fg } else { self.syntax.get(kind as usize).copied().unwrap_or(self.fg) }
    }
    fn sig(&self) -> u64 {
        let mut h = 0xcbf2_9ce4_8422_2325u64;
        for c in self.syntax.iter().chain(std::iter::once(&self.fg)) {
            for v in c {
                h = (h ^ (v.to_bits() as u64)).wrapping_mul(0x100_0000_01b3);
            }
        }
        h
    }
}

#[derive(Default)]
pub struct CanvasState {
    pub visible: bool,
    pub model: Option<Model>,
    pub cam: Camera,
    anim: Option<Anim>,
    pub selected: Option<usize>,
    pub hover: Option<usize>,
    pub filter: String,
    /// ⌘F: the filter field shows a caret and what to type (typing
    /// filters the map anyway; this makes it visible).
    pub filter_focus: bool,
    /// Tiles matching the filter, in reading order.
    pub matches: Vec<usize>,
    pub deco: Vec<Deco>,
    pub cards: Vec<Card>,
    next_card: u32,
    /// The card under the pointer (raised), and the one last made.
    pub hot_card: Option<u32>,
    hot_control: Option<CanvasHit>,
    press: Option<Press>,
    last_press: Option<(Instant, f32, f32)>,
    pub panning: bool,
    /// Loading: the generation in flight, and when it began.
    epoch: u64,
    cancel: Arc<AtomicU64>,
    pub loading: bool,
    load_started: Option<Instant>,
    pub load_ms: u64,
    /// Frame the whole map as soon as the layout arrives.
    fit_pending: bool,
    atlas: Atlas,
    palette_sig: u64,
    /// The workspace file list changed since the map was made.
    stale: bool,
    pending_def: Option<DefRequest>,
    next_req: u64,
    /// A definition lookup waits for its language server to start.
    def_waiting: Option<(PathBuf, Anchor, String, (u32, u32))>,
    /// Files changed on disk while the map was up.
    dirty_paths: Vec<PathBuf>,
    /// The editor's active file as the map last saw it: when it changes
    /// under the map (explorer, file finder), the map flies there.
    last_active: Option<PathBuf>,
    /// Hidden: when the tiles' contents and thumbnails are let go (kept
    /// for a quick re-open until then).
    free_at: Option<Instant>,
    /// They were let go: the next show reads them again (the layout,
    /// camera and cards stay).
    pub freed: bool,
}

/// Screen position → what is there.
enum Spot {
    Card { id: u32, head: bool, close: bool },
    Tile(usize),
    Map,
}

impl App {
    // ------------------------------------------------------------ toggling

    /// Toggle Code Canvas.
    pub(crate) fn canvas_toggle(&mut self) {
        if self.canvas.visible {
            self.canvas_hide();
        } else {
            self.canvas_show();
        }
    }

    pub(crate) fn canvas_show(&mut self) {
        let c = &mut self.canvas;
        c.visible = true;
        c.free_at = None;
        if std::mem::take(&mut c.freed) {
            c.stale = true;
        }
        c.press = None;
        c.panning = false;
        self.dismiss_overlays();
        // The map has the keyboard (typing filters it), from a clean slate.
        self.focus_editor();
        self.canvas.filter.clear();
        self.canvas.filter_focus = false;
        self.canvas.matches.clear();
        let theme_sig = self.canvas_palette().sig();
        let need_load = self.canvas.model.is_none() || self.canvas.stale || self.canvas.palette_sig != theme_sig;
        if need_load {
            if !self.canvas.loading || self.canvas.stale || self.canvas.palette_sig != theme_sig {
                self.canvas_start_load();
            }
            self.canvas.fit_pending = true;
        } else {
            self.canvas_refresh_dirty();
            self.canvas_fit_intro();
        }
        // The active file is the selection to start from.
        let active = self.active_file().path.clone();
        self.canvas.last_active = Some(active.clone());
        if let Some(m) = self.canvas.model.as_ref() {
            self.canvas.selected = m.tile_of_path(&active).or(self.canvas.selected);
        }
        self.request_redraw();
    }

    pub(crate) fn canvas_hide(&mut self) {
        self.canvas.visible = false;
        if self.canvas.model.is_some() && !self.canvas.freed {
            self.canvas.free_at = Some(Instant::now() + FREE_AFTER);
        }
        self.canvas.anim = None;
        self.canvas.press = None;
        self.canvas.panning = false;
        self.canvas.hover = None;
        self.request_redraw();
    }

    fn canvas_palette(&self) -> Palette {
        let th = self.renderer.as_ref().map(|r| r.theme).unwrap_or_else(crate::theme::Theme::midnight);
        Palette { syntax: th.syntax, fg: th.fg_text }
    }

    /// Where the map is drawn.
    pub(crate) fn canvas_view(&self) -> Rect {
        self.renderer.as_ref().map(|r| r.canvas_rect()).unwrap_or_default()
    }

    // ------------------------------------------------------------- loading

    fn canvas_start_load(&mut self) {
        self.canvas.epoch += 1;
        let epoch = self.canvas.epoch;
        self.canvas.cancel.store(epoch, Ordering::SeqCst);
        self.canvas.loading = true;
        self.canvas.stale = false;
        self.canvas.load_started = Some(Instant::now());
        self.canvas.dirty_paths.clear();
        let palette = self.canvas_palette();
        self.canvas.palette_sig = palette.sig();
        let root = self.workspace_root.clone();
        let all: Vec<PathBuf> = self.workspace_files.iter().filter(|p| !crate::imgdecode::is_image_path(p)).cloned().collect();
        let truncated = all.len() > MAX_FILES;
        let paths: Vec<PathBuf> = all.into_iter().take(MAX_FILES).collect();
        // Unsaved edits are what the map shows for those files.
        let overrides: HashMap<PathBuf, String> =
            self.files.iter().filter(|f| f.is_doc() && !f.untitled && f.editor.buffer.is_modified()).map(|f| (f.path.clone(), f.editor.buffer.text())).collect();
        let first = Some(self.active_file().path.clone());
        let cancel = self.canvas.cancel.clone();
        let proxy = self.proxy.clone();
        let spawned = std::thread::Builder::new().name("ide2-canvas".into()).spawn(move || {
            load_project(epoch, cancel, root, paths, truncated, overrides, first, palette, proxy);
        });
        if spawned.is_err() {
            self.canvas.loading = false;
        }
    }

    /// A worker sent something.
    pub(crate) fn on_canvas_event(&mut self, ev: CanvasEvent) {
        match ev {
            CanvasEvent::Layout { epoch, msg } => {
                if epoch != self.canvas.epoch {
                    return;
                }
                let Some(LayoutMsg { layout, abs, truncated }) = msg.take() else { return };
                // Keep what the old map had for files that are still there.
                let had_map = self.canvas.model.is_some();
                // Cards hang off tiles by number; carry them over by path.
                let path_of = |t: usize, m: &Option<Model>| m.as_ref().and_then(|m| m.slots.get(t)).map(|s| s.abs.clone());
                let card_srcs: Vec<Option<PathBuf>> = self.canvas.cards.iter().map(|c| match c.from.src {
                    Source::Tile(t) => path_of(t, &self.canvas.model),
                    Source::Card(_) => None,
                }).collect();
                let sel_path = self.canvas.selected.and_then(|t| path_of(t, &self.canvas.model));
                let mut old: HashMap<PathBuf, Slot> = self.canvas.model.take().map(|m| m.slots.into_iter().map(|s| (s.abs.clone(), s)).collect()).unwrap_or_default();
                let mut by_path = HashMap::new();
                let mut slots = Vec::with_capacity(abs.len());
                for (i, p) in abs.into_iter().enumerate() {
                    by_path.insert(p.clone(), i);
                    match old.remove(&p) {
                        // Its tile may have a new size: the thumbnail is
                        // redone with the new contents.
                        Some(mut s) => {
                            s.thumb = None;
                            s.scroll = 0.0;
                            slots.push(s);
                        }
                        None => slots.push(Slot { abs: p, data: None, thumb: None, scroll: 0.0 }),
                    }
                }
                self.canvas.atlas = Atlas::default();
                let loaded = slots.iter().filter(|s| s.data.is_some()).count();
                // Cards stay; their tiles may have new numbers.
                let mut lost = Vec::new();
                for (c, src) in self.canvas.cards.iter_mut().zip(card_srcs) {
                    c.home = by_path.get(&c.path).copied();
                    if let Some(p) = src {
                        match by_path.get(&p) {
                            Some(&t) => c.from.src = Source::Tile(t),
                            None => lost.push(c.id),
                        }
                    }
                }
                self.canvas.cards.retain(|c| !lost.contains(&c.id));
                self.canvas.model = Some(Model { root: self.workspace_root.clone(), layout, slots, by_path, loaded, truncated });
                self.canvas.hover = None;
                self.canvas_refilter();
                let active = self.active_file().path.clone();
                if let Some(m) = self.canvas.model.as_ref() {
                    self.canvas.selected = sel_path.and_then(|p| m.tile_of_path(&p)).or_else(|| m.tile_of_path(&active));
                }
                if std::mem::take(&mut self.canvas.fit_pending) && self.canvas.visible {
                    if had_map {
                        self.canvas_fit();
                    } else {
                        self.canvas_fit_intro();
                    }
                }
                self.request_redraw();
            }
            CanvasEvent::Files { epoch, files } => {
                if epoch != self.canvas.epoch {
                    return;
                }
                let Some(files) = files.take() else { return };
                let Some(m) = self.canvas.model.as_mut() else { return };
                for (tile, data, thumb) in files {
                    let Some(slot) = m.slots.get_mut(tile) else { continue };
                    if slot.data.is_none() {
                        m.loaded += 1;
                    }
                    slot.data = Some(Arc::new(data));
                    if let Some(s) = thumb.as_ref().and_then(|t| self.canvas.atlas.alloc(t.rows).map(|s| (s, t))) {
                        if let Some(r) = self.renderer.as_mut() {
                            r.canvas_upload_thumb(s.0, s.1);
                        }
                        slot.thumb = Some(s.0);
                    }
                }
                if self.canvas.visible {
                    self.request_redraw();
                }
            }
            CanvasEvent::Done { epoch, ms } => {
                if epoch == self.canvas.epoch {
                    self.canvas.loading = false;
                    self.canvas.load_ms = ms;
                    self.canvas.load_started = None;
                    tracing::info!("code canvas: {} files mapped in {ms} ms", self.canvas.model.as_ref().map(|m| m.slots.len()).unwrap_or(0));
                    self.request_redraw();
                }
            }
            CanvasEvent::Refresh { epoch, files, relayout } => {
                if epoch != self.canvas.epoch {
                    return;
                }
                if relayout {
                    self.canvas.stale = true;
                    if self.canvas.visible {
                        self.canvas_start_load();
                    }
                    return;
                }
                let Some(files) = files.take() else { return };
                let Some(m) = self.canvas.model.as_mut() else { return };
                for (tile, lines, data, thumb) in files {
                    let (Some(slot), Some(t)) = (m.slots.get_mut(tile), m.layout.tiles.get_mut(tile)) else { continue };
                    t.lines = lines;
                    slot.data = Some(Arc::new(data));
                    if let Some(s) = thumb.as_ref().and_then(|t| self.canvas.atlas.alloc(t.rows).map(|s| (s, t))) {
                        if let Some(r) = self.renderer.as_mut() {
                            r.canvas_upload_thumb(s.0, s.1);
                        }
                        slot.thumb = Some(s.0);
                    }
                }
                self.request_redraw();
            }
            CanvasEvent::Definition { req, result } => self.canvas_on_definition(req, result),
            CanvasEvent::External { req, path, data } => {
                if let Some(d) = data.take() {
                    let data = Arc::new(d);
                    for c in self.canvas.cards.iter_mut().filter(|c| c.path == path && c.data.is_none() && c.id as u64 == req) {
                        c.data = Some(data.clone());
                        fit_card(c);
                    }
                    self.request_redraw();
                }
            }
        }
    }

    /// The workspace's file list was rebuilt (files created or removed).
    /// Let go of what a hidden map holds that is cheap to make again: every
    /// tile's text, colours and thumbnail, and the thumbnail textures.
    /// The layout, camera and cards stay; showing the map reads the files
    /// again into the same places.
    fn canvas_free(&mut self) {
        let c = &mut self.canvas;
        c.free_at = None;
        let Some(m) = c.model.as_mut() else { return };
        // A load still going is of no use now.
        c.epoch += 1;
        c.cancel.store(c.epoch, Ordering::SeqCst);
        c.loading = false;
        c.load_started = None;
        for s in &mut m.slots {
            s.data = None;
            s.thumb = None;
        }
        m.loaded = 0;
        c.atlas = Atlas::default();
        c.deco = Vec::new();
        c.matches = Vec::new();
        c.freed = true;
        if let Some(r) = self.renderer.as_mut() {
            r.canvas_free_thumbs(MAX_PAGES);
        }
        tracing::info!("code canvas: hidden for {} s, contents freed", FREE_AFTER.as_secs());
    }

    pub(crate) fn canvas_files_changed(&mut self) {
        if self.canvas.model.is_none() {
            return;
        }
        let same = self.canvas.model.as_ref().is_some_and(|m| {
            let n = self.workspace_files.iter().filter(|p| !crate::imgdecode::is_image_path(p)).count().min(MAX_FILES);
            n == m.slots.len() && self.workspace_files.iter().filter(|p| !crate::imgdecode::is_image_path(p)).take(MAX_FILES).all(|p| m.by_path.contains_key(p))
        });
        if same {
            return;
        }
        self.canvas.stale = true;
        if self.canvas.visible {
            // Rebuild now; the camera stays where it is.
            self.canvas_start_load();
        }
    }

    /// Files changed on disk: their tiles are read again.
    pub(crate) fn canvas_paths_changed(&mut self, paths: &[PathBuf]) {
        let Some(m) = self.canvas.model.as_ref() else { return };
        for p in paths {
            if m.by_path.contains_key(p) && !self.canvas.dirty_paths.contains(p) {
                self.canvas.dirty_paths.push(p.clone());
            }
        }
        if self.canvas.visible {
            self.canvas_refresh_dirty();
        }
    }

    /// Re-read the files that changed: a fresh map when any changed length
    /// (tiles would change size), else just their contents.
    fn canvas_refresh_dirty(&mut self) {
        // Unsaved edits in open files are changes too.
        if let Some(m) = self.canvas.model.as_ref() {
            for f in self.files.iter().filter(|f| f.is_doc() && !f.untitled && f.editor.buffer.is_modified()) {
                if m.by_path.contains_key(&f.path) && !self.canvas.dirty_paths.contains(&f.path) {
                    self.canvas.dirty_paths.push(f.path.clone());
                }
            }
        }
        if self.canvas.dirty_paths.is_empty() || self.canvas.loading {
            return;
        }
        let Some(m) = self.canvas.model.as_ref() else { return };
        // Just those files, on a worker; a tile that would change size
        // means a fresh map instead.
        let jobs: Vec<(usize, PathBuf, u32)> = std::mem::take(&mut self.canvas.dirty_paths)
            .into_iter()
            .filter_map(|p| m.tile_of_path(&p).map(|t| (t, p, m.layout.tiles[t].body_lines)))
            .collect();
        let overrides: HashMap<PathBuf, String> = self
            .files
            .iter()
            .filter(|f| f.is_doc() && !f.untitled && f.editor.buffer.is_modified() && jobs.iter().any(|j| j.1 == f.path))
            .map(|f| (f.path.clone(), f.editor.buffer.text()))
            .collect();
        let (epoch, proxy, palette) = (self.canvas.epoch, self.proxy.clone(), self.canvas_palette());
        let _ = std::thread::Builder::new().name("ide2-canvas-refresh".into()).spawn(move || {
            let mut hl = SyntaxHighlighter::new();
            let mut out = Vec::new();
            for (t, p, body) in jobs {
                let text = read_text(&p, &overrides);
                let lines = text.as_deref().map(count_lines).unwrap_or(1);
                if text.is_some() && cl::body_lines(lines) != body {
                    let _ = proxy.send_event(UserEvent::Canvas(CanvasEvent::Refresh { epoch, files: Handoff::new(Vec::new()), relayout: true }));
                    return;
                }
                let (data, thumb) = match text.as_deref() {
                    Some(text) => analyze(&mut hl, &p, text, &palette, body),
                    None => (FileData { skipped: true, ..Default::default() }, None),
                };
                out.push((t, lines, data, thumb));
            }
            let _ = proxy.send_event(UserEvent::Canvas(CanvasEvent::Refresh { epoch, files: Handoff::new(out), relayout: false }));
        });
    }

    // ------------------------------------------------------------ camera

    /// The camera showing all of `r` clear of the heads-up controls.
    fn canvas_frame(&self, r: Rect) -> Camera {
        let view = self.canvas_view();
        let inner = Rect::new(view.x + 28.0, view.y + HUD_TOP, view.w - 56.0, view.h - HUD_TOP - HUD_BOTTOM);
        let mut cam = Camera::framing(r, inner, 0.0);
        let (ic, vc) = (inner.center(), view.center());
        cam.cx -= (ic.0 - vc.0) / cam.z;
        cam.cy -= (ic.1 - vc.1) / cam.z;
        cam
    }

    /// Frame the whole project, with a short settle-in zoom.
    fn canvas_fit_intro(&mut self) {
        let Some(b) = self.canvas.model.as_ref().map(|m| m.layout.bounds) else { return };
        let to = self.canvas_frame(b);
        let from = Camera { z: to.z * 1.22, ..to };
        self.canvas.cam = from;
        self.canvas_animate(to, 420, None);
    }

    fn canvas_fit(&mut self) {
        let Some(b) = self.canvas.model.as_ref().map(|m| m.layout.bounds) else { return };
        let to = self.canvas_frame(b);
        self.canvas_animate(to, 380, None);
    }

    fn canvas_animate(&mut self, to: Camera, ms: u64, then: Option<Then>) {
        let from = self.canvas.cam;
        self.canvas.anim = Some(Anim { from, to, start: Instant::now(), dur: Duration::from_millis(ms), then });
        self.request_redraw();
    }

    /// The camera the animation is heading to (or the current one).
    fn canvas_target(&self) -> Camera {
        self.canvas.anim.as_ref().map(|a| a.to).unwrap_or(self.canvas.cam)
    }

    /// The readable zoom: code at about the editor's size.
    fn canvas_read_zoom(&self) -> f32 {
        let px = self.user_settings.font_size.clamp(11.0, 16.0) - 1.0;
        (px / cl::CODE_PX).clamp(0.8, cl::ZOOM_MAX)
    }

    /// Show tile `t` at reading zoom, its line `line` a third of the way
    /// down (or its top).
    fn canvas_camera_for_line(&self, t: usize, line: Option<u32>) -> Option<Camera> {
        let m = self.canvas.model.as_ref()?;
        let tile = m.layout.tiles.get(t)?;
        let view = self.canvas_view();
        // Already reading: keep that zoom.
        let z = self.canvas_read_zoom().max(self.canvas_target().z).min(cl::ZOOM_MAX);
        let body = tile.body();
        let scroll = m.slots.get(t).map(|s| s.scroll).unwrap_or(0.0);
        let cy = match line {
            Some(l) => {
                let y = body.y + (l as f32 - scroll).clamp(0.0, tile.body_lines as f32) * cl::LINE_H;
                y + view.h * 0.5 / z - view.h * 0.3 / z
            }
            None => tile.rect.y + view.h * 0.5 / z - HUD_TOP / z,
        };
        // The whole width of the tile when it fits, else its left side.
        let cx = if tile.rect.w * z <= view.w - 48.0 { tile.rect.center().0 } else { tile.rect.x - 24.0 / z + view.w * 0.5 / z };
        Some(Camera { cx, cy, z })
    }

    /// Zoom to tile `t` (Space, a search hit…).
    fn canvas_focus_tile(&mut self, t: usize, line: Option<u32>) {
        if let Some(c) = self.canvas_camera_for_line(t, line) {
            self.canvas.selected = Some(t);
            self.canvas_animate(c, 460, None);
        }
    }

    /// Bring tile `t` on screen if it is not, at the current zoom.
    fn canvas_reveal(&mut self, t: usize) {
        let Some(r) = self.canvas.model.as_ref().and_then(|m| m.layout.tiles.get(t)).map(|t| t.rect) else { return };
        let view = self.canvas_view();
        let cam = self.canvas_target();
        let s = cam.rect_to_screen(view, r);
        let inner = Rect::new(view.x + 24.0, view.y + HUD_TOP, view.w - 48.0, view.h - HUD_TOP - HUD_BOTTOM);
        if s.x >= inner.x && s.right() <= inner.right() && s.y >= inner.y && s.bottom() <= inner.bottom() {
            return;
        }
        let mut to = cam;
        if s.w > inner.w || s.h > inner.h {
            // Bigger than the view: show its top-left part.
            to.cx = r.x - 24.0 / cam.z + view.w * 0.5 / cam.z;
            to.cy = r.y - HUD_TOP / cam.z + view.h * 0.5 / cam.z;
            if s.w <= inner.w {
                to.cx = r.center().0;
            }
        } else {
            let (cx, cy) = r.center();
            to.cx = cx;
            to.cy = cy;
        }
        self.canvas_animate(to, 300, None);
    }

    fn canvas_zoom_step(&mut self, dir: f32) {
        let view = self.canvas_view();
        let mut to = self.canvas_target();
        // Around the selection when it is on screen, else the centre.
        let (sx, sy) = self
            .canvas
            .selected
            .and_then(|t| self.canvas.model.as_ref()?.layout.tiles.get(t).map(|t| t.rect))
            .map(|r| to.to_screen(view, r.center().0, r.center().1))
            .filter(|&(x, y)| view.contains(x, y))
            .unwrap_or(view.center());
        to.zoom_at(view, sx, sy, if dir > 0.0 { 1.6 } else { 1.0 / 1.6 });
        self.canvas_animate(to, 220, None);
    }

    /// Per-wake-up upkeep: advance the camera animation. Returns when to
    /// wake next (only while something moves).
    pub(crate) fn tick_canvas(&mut self, now: Instant) -> Option<Instant> {
        if !self.canvas.visible {
            // One wake-up, when the hidden map's contents are let go.
            return match self.canvas.free_at {
                Some(at) if now >= at => {
                    self.canvas_free();
                    None
                }
                other => other,
            };
        }
        let view = self.canvas_view();
        let mut then = None;
        if let Some(a) = self.canvas.anim.as_ref() {
            let t = now.duration_since(a.start).as_secs_f32() / a.dur.as_secs_f32().max(0.001);
            if t >= 1.0 {
                self.canvas.cam = a.to;
                then = self.canvas.anim.take().and_then(|a| a.then);
            } else {
                self.canvas.cam = cl::lerp_camera(a.from, a.to, cl::ease(t), view);
            }
            self.request_redraw();
        }
        if let Some(Then::Open { path, line, col }) = then {
            self.canvas_hide();
            self.open_file(path);
            self.goto_line_col(line, col);
            self.focus_editor();
        }
        if self.canvas.anim.is_some() {
            return Some(now + Duration::from_millis(8));
        }
        if self.canvas.loading {
            // The progress line moves.
            return Some(now + Duration::from_millis(250));
        }
        None
    }

    // -------------------------------------------------------- per frame

    /// Before each frame: what the tiles show of the IDE's state.
    pub(crate) fn canvas_before_render(&mut self) {
        if !self.canvas.visible {
            return;
        }
        if !self.canvas.loading && self.canvas.model.is_some() && self.canvas_palette().sig() != self.canvas.palette_sig {
            self.canvas_start_load();
        }
        // A file opened some other way while the map is up: show it here.
        let active = self.active_file().path.clone();
        if self.canvas.last_active.as_ref() != Some(&active) && self.canvas.anim.as_ref().is_none_or(|a| a.then.is_none()) {
            self.canvas.last_active = Some(active.clone());
            if let Some(t) = self.canvas.model.as_ref().and_then(|m| m.tile_of_path(&active)) {
                self.canvas_focus_tile(t, None);
            }
        }
        let Some(m) = self.canvas.model.as_ref() else { return };
        let n = m.slots.len();
        let mut deco = std::mem::take(&mut self.canvas.deco);
        deco.resize_with(n, Deco::default);
        for d in deco.iter_mut() {
            d.open = false;
            d.active = false;
            d.modified = false;
            d.git = None;
            d.errors = 0;
            d.warnings = 0;
            d.hits.clear();
            d.problems.clear();
            d.dim = false;
        }
        let active = self.active_file().path.clone();
        for f in self.files.iter().filter(|f| f.is_doc() && !f.untitled) {
            if let Some(t) = m.tile_of_path(&f.path) {
                deco[t].open = true;
                deco[t].active |= f.path == active;
                deco[t].modified |= f.editor.buffer.is_modified();
                for d in &f.diagnostics {
                    match d.severity {
                        1 => deco[t].errors += 1,
                        2 => deco[t].warnings += 1,
                        _ => continue,
                    }
                    let end = if d.end_line == d.start_line { d.end_col.max(d.start_col + 1) } else { u32::MAX };
                    deco[t].problems.push((d.start_line, d.start_col, end, d.severity as u8));
                }
            }
        }
        for (p, s) in &self.git_status.files {
            if let Some(t) = m.tile_of_path(p) {
                deco[t].git = Some(*s);
            }
        }
        for (path, diags) in self.project_diags.values() {
            if let Some(t) = m.tile_of_path(path) {
                if deco[t].open {
                    continue;
                }
                for d in diags {
                    match d.severity {
                        1 => deco[t].errors += 1,
                        2 => deco[t].warnings += 1,
                        _ => continue,
                    }
                    let end = if d.end_line == d.start_line { d.end_col.max(d.start_col + 1) } else { u32::MAX };
                    deco[t].problems.push((d.start_line, d.start_col, end, d.severity as u8));
                }
            }
        }
        for f in &self.search.files {
            if let Some(t) = m.tile_of_path(&f.path) {
                for h in &f.matches {
                    if deco[t].hits.last() != Some(&h.line) {
                        deco[t].hits.push(h.line);
                    }
                }
            }
        }
        if !self.canvas.filter.is_empty() {
            for d in deco.iter_mut() {
                d.dim = true;
            }
            for &t in &self.canvas.matches {
                deco[t].dim = false;
            }
        }
        self.canvas.deco = deco;
    }

    // -------------------------------------------------------------- input

    /// What is at screen (`x`, `y`): cards first (they float above).
    fn canvas_spot(&self, x: f32, y: f32) -> Spot {
        let view = self.canvas_view();
        let cam = self.canvas.cam;
        let (wx, wy) = cam.to_world(view, x, y);
        for c in self.canvas.cards.iter().rev() {
            if c.rect.contains(wx, wy) {
                let close = c.close_rect().contains(wx, wy) && c.close_rect().w * cam.z >= 10.0;
                return Spot::Card { id: c.id, head: wy < c.rect.y + CARD_HEAD, close };
            }
        }
        match self.canvas.model.as_ref().and_then(|m| m.layout.tile_at(wx, wy)) {
            Some(t) => Spot::Tile(t),
            None => Spot::Map,
        }
    }

    /// Code position under the pointer in tile `t` or card `card`:
    /// `(line, display column)`, when text is legible there.
    fn canvas_text_pos(&mut self, x: f32, y: f32, on: Source) -> Option<(u32, u32)> {
        let view = self.canvas_view();
        let cam = self.canvas.cam;
        let (font_px, cw) = self.renderer.as_mut()?.canvas_metrics(cam.z);
        let _ = font_px;
        let (body, first, scroll, rows) = match on {
            Source::Tile(t) => {
                let m = self.canvas.model.as_ref()?;
                let tile = m.layout.tiles.get(t)?;
                (tile.body(), 0u32, m.slots.get(t)?.scroll, tile.body_lines)
            }
            Source::Card(id) => {
                let c = self.canvas.cards.iter().find(|c| c.id == id)?;
                (c.body(), c.first, c.scroll, c.rows)
            }
        };
        let _ = rows;
        let sb = cam.rect_to_screen(view, body);
        if !sb.contains(x, y) {
            return None;
        }
        let line_px = cl::LINE_H * cam.z;
        let line = (first as f32 + scroll + (y - sb.y) / line_px).floor().max(0.0) as u32;
        let col = ((x - sb.x) / cw.max(0.5)).floor().max(0.0) as u32;
        Some((line, col))
    }

    fn canvas_data_of(&self, on: Source) -> Option<Arc<FileData>> {
        match on {
            Source::Tile(t) => self.canvas.model.as_ref()?.slots.get(t)?.data.clone(),
            Source::Card(id) => self.canvas.cards.iter().find(|c| c.id == id)?.data.clone(),
        }
    }

    fn canvas_path_of(&self, on: Source) -> Option<PathBuf> {
        match on {
            Source::Tile(t) => Some(self.canvas.model.as_ref()?.slots.get(t)?.abs.clone()),
            Source::Card(id) => Some(self.canvas.cards.iter().find(|c| c.id == id)?.path.clone()),
        }
    }

    /// A click on the map (from the renderer's zones).
    pub(crate) fn canvas_click(&mut self, hit: CanvasHit, x: f32, y: f32) {
        let cmd = self.modifiers.super_key() || self.modifiers.control_key();
        match hit {
            CanvasHit::Fit => return self.canvas_fit(),
            CanvasHit::ZoomIn => return self.canvas_zoom_step(1.0),
            CanvasHit::ZoomOut => return self.canvas_zoom_step(-1.0),
            // ⌘-click is a lookup: on code that has slid under the close
            // button it must not close the map.
            CanvasHit::Close if cmd => {}
            CanvasHit::Close => return self.canvas_hide(),
            CanvasHit::Toggle => return self.canvas_toggle(),
            CanvasHit::Overview => {
                if let Some(to) = self.renderer.as_ref().and_then(|r| r.canvas_overview_target(x, y, self.canvas.model.as_ref()?, self.canvas.cam)) {
                    self.canvas_animate(to, 300, None);
                }
                return;
            }
            CanvasHit::Body => {}
        }
        self.focus_editor();
        self.explorer_focused = false;
        let now = Instant::now();
        let double = self.canvas.last_press.is_some_and(|(t, lx, ly)| now.duration_since(t) <= DOUBLE_CLICK && (lx - x).abs() <= 5.0 && (ly - y).abs() <= 5.0);
        self.canvas.last_press = Some((now, x, y));
        let on = match self.canvas_spot(x, y) {
            Spot::Card { id, close: true, .. } => PressOn::CardClose(id),
            Spot::Card { id, head: true, .. } => PressOn::CardHead(id),
            Spot::Card { id, .. } => PressOn::CardBody(id),
            Spot::Tile(t) => PressOn::Tile(t),
            Spot::Map => PressOn::Map,
        };
        if let PressOn::CardHead(id) | PressOn::CardBody(id) | PressOn::CardClose(id) = on {
            // Bring it to the front.
            if let Some(i) = self.canvas.cards.iter().position(|c| c.id == id) {
                let c = self.canvas.cards.remove(i);
                self.canvas.cards.push(c);
            }
        }
        if double && !cmd {
            self.canvas.last_press = None;
            match on {
                PressOn::Tile(t) => {
                    let line = self.canvas_text_pos(x, y, Source::Tile(t)).map(|(l, _)| l).or_else(|| self.canvas_line_at(x, y, t));
                    self.canvas_open_tile(t, line);
                }
                PressOn::CardBody(id) | PressOn::CardHead(id) => self.canvas_open_card(id, x, y),
                _ => self.canvas_fit(),
            }
            return;
        }
        self.canvas.press = Some(Press { x, y, last: (x, y), on, cmd, moved: false });
        self.request_redraw();
    }

    /// The line at screen `y` in tile `t` whatever the zoom (bars).
    fn canvas_line_at(&self, _x: f32, y: f32, t: usize) -> Option<u32> {
        let m = self.canvas.model.as_ref()?;
        let tile = m.layout.tiles.get(t)?;
        let view = self.canvas_view();
        let sb = self.canvas.cam.rect_to_screen(view, tile.body());
        let rel = (y - sb.y) / (cl::LINE_H * self.canvas.cam.z);
        if rel < 0.0 {
            return Some(0);
        }
        Some((m.slots[t].scroll + rel).floor().min(tile.lines.saturating_sub(1) as f32) as u32)
    }

    /// The pointer moved with the button down. Returns whether the canvas
    /// took it.
    pub(crate) fn canvas_drag_to(&mut self, x: f32, y: f32) -> bool {
        let Some(mut p) = self.canvas.press else { return false };
        if !self.canvas.visible {
            self.canvas.press = None;
            return false;
        }
        if !p.moved && ((x - p.x).abs() > 4.0 || (y - p.y).abs() > 4.0) {
            p.moved = true;
            self.canvas.last_press = None;
        }
        if p.moved {
            let (dx, dy) = (x - p.last.0, y - p.last.1);
            match p.on {
                PressOn::CardHead(id) | PressOn::CardBody(id) => {
                    let z = self.canvas.cam.z;
                    if let Some(c) = self.canvas.cards.iter_mut().find(|c| c.id == id) {
                        c.rect.x += dx / z;
                        c.rect.y += dy / z;
                    }
                }
                _ => {
                    self.canvas.anim = None;
                    self.canvas.panning = true;
                    self.canvas.cam.pan_px(dx, dy);
                    self.canvas_clamp();
                }
            }
            p.last = (x, y);
            self.request_redraw();
        }
        self.canvas.press = Some(p);
        true
    }

    /// The button came up: a click that did not move selects, or (⌘) looks
    /// up a definition.
    pub(crate) fn canvas_mouse_up(&mut self) {
        let Some(p) = self.canvas.press.take() else { return };
        self.canvas.panning = false;
        if p.moved {
            self.request_redraw();
            return;
        }
        match p.on {
            PressOn::CardClose(id) => self.canvas_close_card(id),
            PressOn::Tile(t) => {
                if p.cmd {
                    self.canvas_lookup_at(p.x, p.y, Source::Tile(t));
                }
                self.canvas.selected = Some(t);
            }
            PressOn::CardBody(id) if p.cmd => self.canvas_lookup_at(p.x, p.y, Source::Card(id)),
            PressOn::Map if !p.cmd => self.canvas.selected = None,
            _ => {}
        }
        self.request_redraw();
    }

    /// Hover feedback: redraw only when what is under the pointer changes.
    pub(crate) fn canvas_hover(&mut self, x: f32, y: f32) {
        if !self.canvas.visible || self.canvas.press.is_some() {
            return;
        }
        let in_view = self.canvas_view().contains(x, y);
        let (tile, card) = if in_view {
            match self.canvas_spot(x, y) {
                Spot::Tile(t) => (Some(t), None),
                Spot::Card { id, .. } => (None, Some(id)),
                Spot::Map => (None, None),
            }
        } else {
            (None, None)
        };
        // The heads-up buttons light up under the pointer too.
        let control = match self.renderer.as_ref().and_then(|r| r.hit_test_overlay(x, y)) {
            Some(crate::renderer::OverlayHit::Canvas(h)) if h != CanvasHit::Body => Some(h),
            _ => None,
        };
        if tile != self.canvas.hover || card != self.canvas.hot_card || control != self.canvas.hot_control {
            self.canvas.hover = tile;
            self.canvas.hot_card = card;
            self.canvas.hot_control = control;
            self.request_redraw();
        }
    }

    fn canvas_clamp(&mut self) {
        if let Some(b) = self.canvas.model.as_ref().map(|m| m.layout.bounds) {
            let view = self.canvas_view();
            self.canvas.cam.clamp_to(b, view);
        }
    }

    fn pointer_in_canvas(&self) -> Option<(f32, f32)> {
        let view = self.canvas_view();
        self.mouse_pos.filter(|&(x, y)| self.canvas.visible && view.contains(x, y))
    }

    /// Zoom by `factor` about the pointer (pinch, ⌘-scroll, the wheel).
    fn canvas_zoom_about(&mut self, x: f32, y: f32, factor: f32) {
        self.canvas.anim = None;
        let view = self.canvas_view();
        self.canvas.cam.zoom_at(view, x, y, factor);
        self.canvas_clamp();
        self.request_redraw();
    }

    /// Trackpad pinch. Returns whether the canvas took it.
    pub(crate) fn canvas_pinch(&mut self, delta: f64) -> bool {
        let Some((x, y)) = self.pointer_in_canvas() else { return false };
        self.canvas_zoom_about(x, y, (1.0 + delta as f32).clamp(0.5, 2.0));
        true
    }

    /// Two-finger double tap: the tile under the pointer ⇄ the whole map.
    pub(crate) fn canvas_smart_zoom(&mut self) -> bool {
        let Some((x, y)) = self.pointer_in_canvas() else { return false };
        match self.canvas_spot(x, y) {
            Spot::Tile(t) if cl::Level::of(self.canvas.cam.z) != cl::Level::Near => {
                let line = self.canvas_line_at(x, y, t);
                self.canvas_focus_tile(t, line);
            }
            _ => self.canvas_fit(),
        }
        true
    }

    /// Wheel / trackpad scroll over the map. A trackpad pans (and scrolls
    /// a tile's code at reading zoom); ⌘ or Ctrl zooms; a mouse wheel zooms.
    pub(crate) fn canvas_wheel(&mut self, delta: MouseScrollDelta) -> bool {
        let Some((x, y)) = self.pointer_in_canvas() else { return false };
        let zoom_mod = self.modifiers.super_key() || self.modifiers.control_key();
        match delta {
            MouseScrollDelta::PixelDelta(p) => {
                let (dx, dy) = (p.x as f32, p.y as f32);
                if zoom_mod {
                    self.canvas_zoom_about(x, y, (dy * 0.01).exp());
                    return true;
                }
                // Reading zoom: a vertical scroll over a long file (or a
                // card) scrolls its code until it reaches an end.
                if dy.abs() > dx.abs() && cl::text_alpha(self.canvas.cam.z) > 0.5 && self.canvas_scroll_content(x, y, -dy) {
                    self.request_redraw();
                    return true;
                }
                self.canvas.anim = None;
                self.canvas.cam.pan_px(dx, dy);
                self.canvas_clamp();
            }
            MouseScrollDelta::LineDelta(dx, dy) => {
                if self.modifiers.shift_key() && !zoom_mod {
                    self.canvas.cam.pan_px((dy + dx) * 60.0, 0.0);
                    self.canvas_clamp();
                } else if !zoom_mod && cl::text_alpha(self.canvas.cam.z) > 0.5 && self.canvas_scroll_content(x, y, -dy * 3.0 * cl::LINE_H * self.canvas.cam.z) {
                } else {
                    self.canvas_zoom_about(x, y, 1.25f32.powf(dy.clamp(-4.0, 4.0)));
                }
            }
        }
        self.request_redraw();
        true
    }

    /// Scroll the code of the tile or card under (`x`, `y`) by `dy_px`
    /// screen pixels. False when there is nothing to scroll that way.
    fn canvas_scroll_content(&mut self, x: f32, y: f32, dy_px: f32) -> bool {
        let lines = dy_px / (cl::LINE_H * self.canvas.cam.z);
        match self.canvas_spot(x, y) {
            Spot::Card { id, .. } => {
                let Some(c) = self.canvas.cards.iter_mut().find(|c| c.id == id) else { return false };
                let total = c.data.as_ref().map(|d| d.line_count() as f32).unwrap_or(0.0);
                let max = (total - c.first as f32 - c.rows as f32).max(0.0);
                let next = (c.scroll + lines).clamp(-(c.first as f32), max);
                let moved = (next - c.scroll).abs() > 1e-3;
                c.scroll = next;
                moved
            }
            Spot::Tile(t) => {
                let Some(m) = self.canvas.model.as_mut() else { return false };
                let tile = &m.layout.tiles[t];
                let max = (tile.lines as f32 - tile.body_lines as f32 + 1.0).max(0.0);
                let s = &mut m.slots[t];
                let next = (s.scroll + lines).clamp(0.0, max);
                let moved = (next - s.scroll).abs() > 1e-3;
                s.scroll = next;
                moved
            }
            Spot::Map => false,
        }
    }

    /// Zoom In / Zoom Out / Reset Zoom while the canvas is up.
    pub(crate) fn canvas_zoom_command(&mut self, dir: i32) -> bool {
        if !self.canvas.visible {
            return false;
        }
        match dir {
            0 => self.canvas_fit(),
            d => self.canvas_zoom_step(d as f32),
        }
        true
    }

    /// A key while the canvas is up. `None` lets the caller carry on.
    pub(crate) fn canvas_key(&mut self, ev: &KeyInput) -> Option<bool> {
        if !self.canvas.visible {
            return None;
        }
        let mods = self.modifiers;
        let primary = mods.super_key() || mods.control_key();
        if let Some(cmd) = commands::lookup(ev, mods) {
            use commands::Command as C;
            match cmd {
                C::ZoomIn | C::ZoomOut | C::ZoomReset | C::ToggleCodeCanvas => {
                    self.run_command(cmd);
                    return Some(true);
                }
                // Find: the map's filter (typing filters it).
                C::Find => {
                    self.canvas.filter_focus = true;
                    self.request_redraw();
                    return Some(true);
                }
                // Text editing has nothing to act on here.
                C::Replace | C::FindNext | C::FindPrev | C::GoToLine | C::Undo | C::Redo | C::Cut | C::Paste | C::SelectAll => return Some(true),
                // Everything else works as usual (a file opened through the
                // finder is then shown on the map).
                _ if primary || matches!(ev.logical_key, Key::Named(NamedKey::F1 | NamedKey::F5)) => {
                    self.run_command(cmd);
                    return Some(true);
                }
                _ => {}
            }
        }
        if primary {
            return Some(false);
        }
        let filtering = !self.canvas.filter.is_empty();
        match &ev.logical_key {
            Key::Named(NamedKey::Escape) => {
                if filtering || self.canvas.filter_focus {
                    self.canvas.filter.clear();
                    self.canvas.filter_focus = false;
                    self.canvas_refilter();
                } else {
                    self.canvas_hide();
                }
            }
            Key::Named(NamedKey::Enter) => {
                let t = self.canvas.selected.or_else(|| self.canvas.matches.first().copied());
                if let Some(t) = t {
                    self.canvas_open_tile(t, None);
                }
            }
            Key::Named(NamedKey::Backspace | NamedKey::Delete) => {
                if self.canvas.filter.pop().is_some() {
                    self.canvas_refilter();
                } else if let Some(id) = self.canvas.hot_card {
                    // No filter to edit: the card under the pointer goes.
                    self.canvas_close_card(id);
                }
            }
            Key::Named(NamedKey::Tab) => self.canvas_cycle(if mods.shift_key() { -1 } else { 1 }),
            Key::Named(NamedKey::ArrowLeft) => self.canvas_move_sel(-1, 0),
            Key::Named(NamedKey::ArrowRight) => self.canvas_move_sel(1, 0),
            Key::Named(NamedKey::ArrowUp) => self.canvas_move_sel(0, -1),
            Key::Named(NamedKey::ArrowDown) => self.canvas_move_sel(0, 1),
            Key::Named(NamedKey::Home) => self.canvas_fit(),
            // One key to the active file.
            Key::Named(NamedKey::Space) if !filtering => self.canvas_zoom_to_active(),
            Key::Named(NamedKey::PageUp) => self.canvas_zoom_step(1.0),
            Key::Named(NamedKey::PageDown) => self.canvas_zoom_step(-1.0),
            Key::Character(s) => {
                let s = s.as_str();
                match s {
                    "+" | "=" if !filtering => self.canvas_zoom_step(1.0),
                    "-" | "_" if !filtering => self.canvas_zoom_step(-1.0),
                    "0" if !filtering => self.canvas_fit(),
                    _ => {
                        let typed: String = s.chars().filter(|c| !c.is_control()).collect();
                        if typed.is_empty() {
                            return Some(false);
                        }
                        self.canvas.filter.push_str(&typed);
                        self.canvas_refilter();
                    }
                }
            }
            _ => return Some(false),
        }
        self.request_redraw();
        Some(true)
    }

    fn canvas_zoom_to_active(&mut self) {
        let active = self.active_file().path.clone();
        let line = self.active_file().editor.viewport.top_line;
        let t = self.canvas.model.as_ref().and_then(|m| m.tile_of_path(&active));
        match t {
            Some(t) => {
                if let Some(m) = self.canvas.model.as_mut() {
                    let tile = &m.layout.tiles[t];
                    let max = (tile.lines as f32 - tile.body_lines as f32 + 1.0).max(0.0);
                    m.slots[t].scroll = (line as f32).min(max);
                }
                self.canvas_focus_tile(t, None);
            }
            None => self.toast(ToastKind::Info, "The active file is not on the map"),
        }
    }

    fn canvas_move_sel(&mut self, dx: i32, dy: i32) {
        let Some(m) = self.canvas.model.as_ref() else { return };
        let from = match self.canvas.selected {
            Some(t) => t,
            None => {
                // Start from the tile nearest the centre of the view.
                let view = self.canvas_view();
                let (cx, cy) = (self.canvas.cam.cx, self.canvas.cam.cy);
                let _ = view;
                let best = m.layout.tiles.iter().enumerate().min_by(|a, b| {
                    let d = |t: &cl::Tile| {
                        let (x, y) = t.rect.center();
                        (x - cx).powi(2) + (y - cy).powi(2)
                    };
                    d(a.1).total_cmp(&d(b.1))
                });
                if let Some((i, _)) = best {
                    self.canvas.selected = Some(i);
                    self.canvas_reveal(i);
                }
                return;
            }
        };
        if let Some(n) = m.layout.neighbor(from, dx, dy) {
            self.canvas.selected = Some(n);
            self.canvas_reveal(n);
        }
    }

    /// Tab: the next filter match (or the next tile in reading order).
    fn canvas_cycle(&mut self, dir: i32) {
        let Some(m) = self.canvas.model.as_ref() else { return };
        let list = if self.canvas.filter.is_empty() { m.layout.reading_order() } else { self.canvas.matches.clone() };
        if list.is_empty() {
            return;
        }
        let at = self.canvas.selected.and_then(|s| list.iter().position(|&t| t == s));
        let next = match at {
            Some(i) => list[(i as i32 + dir).rem_euclid(list.len() as i32) as usize],
            None => list[0],
        };
        self.canvas.selected = Some(next);
        self.canvas_reveal(next);
    }

    fn canvas_refilter(&mut self) {
        let q = self.canvas.filter.to_lowercase();
        let Some(m) = self.canvas.model.as_ref() else {
            self.canvas.matches.clear();
            return;
        };
        if q.is_empty() {
            self.canvas.matches.clear();
            return;
        }
        let order = m.layout.reading_order();
        self.canvas.matches = order
            .into_iter()
            .filter(|&t| {
                let tile = &m.layout.tiles[t];
                tile.name.to_lowercase().contains(&q) || (q.contains('/') && tile.rel.to_string_lossy().to_lowercase().contains(&q))
            })
            .collect();
        let keep = self.canvas.selected.is_some_and(|s| self.canvas.matches.contains(&s));
        if !keep {
            self.canvas.selected = self.canvas.matches.first().copied();
        }
        if let Some(t) = self.canvas.selected.filter(|_| !keep) {
            self.canvas_reveal(t);
        }
    }

    // -------------------------------------------------------- opening

    /// Open tile `t`'s file in the editor at `line`, after a short zoom in.
    fn canvas_open_tile(&mut self, t: usize, line: Option<u32>) {
        let Some(m) = self.canvas.model.as_ref() else { return };
        let Some(slot) = m.slots.get(t) else { return };
        let path = slot.abs.clone();
        let line = line.unwrap_or(slot.scroll.floor() as u32);
        let col = slot.data.as_ref().map(|d| d.line(line as usize).chars().take_while(|c| c.is_whitespace()).count() as u32).unwrap_or(0);
        let col = slot.data.as_ref().map(|d| d.file_col(line as usize, col as usize) as u32).unwrap_or(col);
        self.canvas.selected = Some(t);
        let then = Some(Then::Open { path, line, col });
        match self.canvas_camera_for_line(t, Some(line)) {
            Some(mut to) => {
                // Push in a little past reading size: the editor takes over.
                let view = self.canvas_view();
                let (sx, sy) = to.to_screen(view, to.cx, to.cy);
                to.zoom_at(view, sx, sy, 1.15);
                self.canvas_animate(to, 300, then);
            }
            None => {
                self.canvas.anim = Some(Anim { from: self.canvas.cam, to: self.canvas.cam, start: Instant::now(), dur: Duration::from_millis(1), then });
            }
        }
    }

    fn canvas_open_card(&mut self, id: u32, x: f32, y: f32) {
        let pos = self.canvas_text_pos(x, y, Source::Card(id));
        let Some(c) = self.canvas.cards.iter().find(|c| c.id == id) else { return };
        let (line, col) = match pos {
            Some((l, _)) => (l, 0),
            None => (c.line, c.col),
        };
        let path = c.path.clone();
        self.canvas.anim = Some(Anim { from: self.canvas.cam, to: self.canvas.cam, start: Instant::now(), dur: Duration::from_millis(1), then: Some(Then::Open { path, line, col }) });
        self.request_redraw();
    }

    // ---------------------------------------------- definition cards

    /// ⌘-click at (`x`, `y`) in a tile or card: look up the symbol there.
    fn canvas_lookup_at(&mut self, x: f32, y: f32, on: Source) {
        if cl::text_alpha(self.canvas.cam.z) < 0.5 {
            // Not legible yet: get closer first.
            match on {
                Source::Tile(t) => {
                    let line = self.canvas_line_at(x, y, t);
                    self.canvas_focus_tile(t, line);
                }
                Source::Card(_) => {
                    let view = self.canvas_view();
                    let z = self.canvas_read_zoom();
                    let mut to = self.canvas.cam;
                    to.zoom_at(view, x, y, z / to.z);
                    self.canvas_animate(to, 360, None);
                }
            }
            return;
        }
        let Some((line, col)) = self.canvas_text_pos(x, y, on) else { return };
        let Some(data) = self.canvas_data_of(on) else { return };
        let text = data.line(line as usize).to_string();
        let Some((c0, c1, word)) = word_at(&text, col as usize) else {
            self.toast(ToastKind::Info, "⌘-click a name to see its definition");
            return;
        };
        let Some(path) = self.canvas_path_of(on) else { return };
        let fcol = data.file_col(line as usize, c0);
        let orig_line = data.orig.as_ref().and_then(|o| o.split('\n').nth(line as usize).map(str::to_string)).unwrap_or(text.clone());
        let u16col = lsp::char_to_utf16_col(&orig_line, fcol);
        let anchor = Anchor { src: on, line, c0: c0 as u32, c1: c1 as u32 };
        self.canvas_request_definition(path, anchor, word, (line, u16col));
    }

    fn canvas_request_definition(&mut self, path: PathBuf, anchor: Anchor, word: String, pos: (u32, u32)) {
        const METHOD: &str = "textDocument/definition";
        let server = self.servers_for(&path).into_iter().find(|b| b.supports(METHOD)).map(|b| b.key());
        let Some(key) = server else {
            // Not running (yet): start it, and ask once it is up.
            if !self.lsp_keys_for(&path).is_empty() && self.lsp_keys_for(&path).iter().any(|k| !self.lsp_unavailable.contains(k)) {
                // Asleep (Resource Meter): this ⌘-click wakes it.
                if !self.res_wake_for_use(&path) {
                    self.ensure_lsp_for(&path);
                }
                if self.lsp_keys_for(&path).iter().any(|k| self.lsp_starting.contains(k)) {
                    self.canvas.def_waiting = Some((path, anchor, word, pos));
                    self.toast(ToastKind::Info, "Starting the language server…");
                    return;
                }
            }
            self.toast(ToastKind::Info, format!("No language server can look up `{word}` in this file"));
            return;
        };
        let uri = lsp::path_to_file_uri(&path);
        // A file the editor has not opened is announced for the lookup and
        // closed again after it.
        let in_editor = self.files.iter().any(|f| f.is_doc() && f.path == path && f.last_lsp_version != u64::MAX);
        let mut opened = None;
        if !in_editor {
            let text = std::fs::read_to_string(&path).unwrap_or_default();
            if let Some(b) = self.lsps.get(key) {
                b.notify_did_open(uri.clone(), text);
                opened = Some(key);
            }
        }
        self.canvas.next_req += 1;
        let id = self.canvas.next_req;
        let params = serde_json::json!({ "textDocument": { "uri": uri }, "position": { "line": pos.0, "character": pos.1 } });
        let proxy = self.proxy.clone();
        if let Some(b) = self.lsps.get(key) {
            b.request_raw(METHOD, params, move |v| {
                let _ = proxy.send_event(UserEvent::Canvas(CanvasEvent::Definition { req: id, result: v }));
            });
        }
        tracing::info!("canvas: definition of {word:?} at {}:{}:{} via {key}", path.display(), pos.0 + 1, pos.1);
        let (again_path, again_word) = (path.clone(), word.clone());
        self.canvas.pending_def = Some(DefRequest { id, anchor, path, uri, word, opened });
        // A server that has only just come up (woken from sleep) may answer
        // from the file alone: asked again while the canvas is up.
        self.res_lookup_sent(key, |app| app.canvas.visible, move |app| app.canvas_request_definition(again_path.clone(), anchor, again_word.clone(), pos));
    }

    /// A language server finished starting: a lookup waiting for it goes.
    pub(crate) fn canvas_lsp_ready(&mut self) {
        if let Some((path, anchor, word, pos)) = self.canvas.def_waiting.take() {
            if self.servers_for(&path).iter().any(|b| b.supports("textDocument/definition")) {
                self.canvas_request_definition(path, anchor, word, pos);
            } else if self.lsp_keys_for(&path).iter().any(|k| self.lsp_starting.contains(k)) {
                self.canvas.def_waiting = Some((path, anchor, word, pos));
            }
        }
    }

    fn canvas_on_definition(&mut self, req: u64, result: Option<serde_json::Value>) {
        let Some(pending) = self.canvas.pending_def.take_if(|p| p.id == req) else { return };
        if let Some(key) = pending.opened {
            // Unless the editor opened it meanwhile.
            let now_open = self.files.iter().any(|f| f.is_doc() && f.path == pending.path && f.last_lsp_version != u64::MAX);
            if let (false, Some(b)) = (now_open, self.lsps.get(key)) {
                b.notify_did_close(pending.uri.clone());
            }
        }
        let loc = result.as_ref().and_then(first_location);
        // Nothing, or the tile's own import line, from a server still
        // loading its project: asked again shortly (Resource Meter).
        let weak = match &loc {
            None => true,
            Some((u, l, _)) => lsp::file_uri_to_path(u).is_some_and(|p| p == pending.path) && crate::resources::inside_import(&|n| self.res_line_of(&pending.path, n), *l as usize),
        };
        if self.res_lookup_answer(weak) {
            return;
        }
        let Some((target_uri, line, col)) = loc else {
            self.toast(ToastKind::Info, format!("No definition found for `{}`", pending.word));
            return;
        };
        let Some(path) = lsp::file_uri_to_path(&target_uri) else {
            self.toast(ToastKind::Info, format!("`{}` is defined outside the file system ({target_uri})", pending.word));
            return;
        };
        if path == pending.path && line == pending.anchor.line && matches!(pending.anchor.src, Source::Tile(_)) {
            // Already at the definition.
            self.toast(ToastKind::Info, format!("`{}` is defined right here", pending.word));
            return;
        }
        self.canvas_add_card(pending.anchor, path, line, col, pending.word);
    }

    fn canvas_add_card(&mut self, from: Anchor, path: PathBuf, line: u32, col: u32, word: String) {
        let home = self.canvas.model.as_ref().and_then(|m| m.tile_of_path(&path));
        let data = home.and_then(|t| self.canvas.model.as_ref()?.slots[t].data.clone());
        self.canvas.next_card += 1;
        let id = self.canvas.next_card;
        let title = format!("{}:{}", short_path(&path, &self.workspace_root), line + 1);
        // Beside what was clicked, its first line level with the call.
        let (src_rect, call_y) = match from.src {
            Source::Tile(t) => {
                let Some(m) = self.canvas.model.as_ref() else { return };
                let tile = &m.layout.tiles[t];
                let s = m.slots[t].scroll;
                (tile.rect, tile.body().y + (from.line as f32 - s).clamp(0.0, tile.body_lines as f32) * cl::LINE_H)
            }
            Source::Card(cid) => {
                let Some(c) = self.canvas.cards.iter().find(|c| c.id == cid) else { return };
                (c.rect, c.body().y + (from.line as f32 - c.first as f32 - c.scroll).clamp(0.0, c.rows as f32) * cl::LINE_H)
            }
        };
        let mut card = Card {
            id,
            from,
            path: path.clone(),
            line,
            col,
            first: line.saturating_sub(1),
            rows: 12,
            rect: Rect::new(src_rect.right() + cl::GAP * 2.0, call_y - CARD_HEAD - cl::LINE_H, CARD_W, 0.0),
            data,
            home,
            title,
            scroll: 0.0,
            word,
        };
        fit_card(&mut card);
        // Clear of the other cards.
        for _ in 0..32 {
            let Some(o) = self.canvas.cards.iter().find(|o| o.rect.inflate(cl::GAP * 0.5).intersects(&card.rect)) else { break };
            card.rect.y = o.rect.bottom() + cl::GAP;
        }
        if card.data.is_none() {
            // Not on the map (a library): read it on a worker.
            let proxy = self.proxy.clone();
            let p = path.clone();
            let palette = self.canvas_palette();
            let _ = std::thread::Builder::new().name("ide2-canvas-ext".into()).spawn(move || {
                let mut hl = SyntaxHighlighter::new();
                // A library's definitions can be in a big file
                // (`lib.dom.d.ts`, where `console` is, is 2.3 MB).
                let text = read_text_upto(&p, &HashMap::new(), MAX_CARD_FILE_BYTES).unwrap_or_default();
                let (data, _) = analyze(&mut hl, &p, &text, &palette, 0);
                let _ = proxy.send_event(UserEvent::Canvas(CanvasEvent::External { req: id as u64, path: p, data: Handoff::new(data) }));
            });
        }
        let r = card.rect;
        self.canvas.cards.push(card);
        // Keep the call and the card in view.
        let view = self.canvas_view();
        let cam = self.canvas_target();
        let cw = self.renderer.as_mut().map(|r| r.canvas_metrics(1.0).1).unwrap_or(7.2);
        let call_x = src_rect.x + cl::TILE_PAD + from.c0 as f32 * cw;
        // Keep the zoom (the card is for reading); move so the card shows,
        // and the call too when both fit.
        let inner = Rect::new(view.x + 24.0, view.y + HUD_TOP, view.w - 48.0, view.h - HUD_TOP - HUD_BOTTOM);
        let s = cam.rect_to_screen(view, r);
        if !(inner.contains(s.x, s.y) && inner.contains(s.right() - 1.0, s.bottom() - 1.0)) {
            // Out a little if that shows the call and the card together and
            // the code stays legible (9 px).
            let world_span = r.right() - (call_x - 60.0);
            let legible = 9.0 / cl::CODE_PX;
            let z = cam.z.min((inner.w / world_span).max(legible)).min(cam.z);
            let mut to = Camera { z, ..cam };
            let span = world_span * z;
            let want_left = if span <= inner.w { inner.x + (inner.w - span) * 0.5 + 60.0 * z + (r.x - call_x) * z } else { inner.right() - r.w * z - 16.0 };
            let want_left = want_left.max(inner.x + 16.0);
            to.cx = r.x - (want_left - view.center().0) / z;
            let want_top = if r.h * z <= inner.h { inner.y + (inner.h - r.h * z) * 0.5 } else { inner.y + 8.0 };
            to.cy = r.y - (want_top - view.center().1) / z;
            self.canvas_animate(to, 360, None);
        }
        self.request_redraw();
    }

    fn canvas_close_card(&mut self, id: u32) {
        // Cards chained from it go too.
        let mut gone = vec![id];
        loop {
            let more: Vec<u32> = self.canvas.cards.iter().filter(|c| matches!(c.from.src, Source::Card(p) if gone.contains(&p)) && !gone.contains(&c.id)).map(|c| c.id).collect();
            if more.is_empty() {
                break;
            }
            gone.extend(more);
        }
        self.canvas.cards.retain(|c| !gone.contains(&c.id));
        if self.canvas.hot_card.is_some_and(|h| gone.contains(&h)) {
            self.canvas.hot_card = None;
        }
        self.request_redraw();
    }

    // ------------------------------------------------------- test hooks

    /// `cmd canvas:…` in a script.
    pub(crate) fn canvas_test_hook(&mut self, rest: &str) {
        let (verb, arg) = rest.split_once(':').unwrap_or((rest, ""));
        let view = self.canvas_view();
        match verb {
            "show" => {
                if !self.canvas.visible {
                    self.canvas_show();
                }
            }
            "hide" => self.canvas_hide(),
            // Let go of the hidden map's contents now (as 30 s after hiding).
            "free" => {
                if !self.canvas.visible {
                    self.canvas_free();
                }
            }
            "fit" => self.canvas_fit(),
            // Exact zoom about the view's centre, no animation.
            "zoom" => {
                if let Ok(z) = arg.parse::<f32>() {
                    self.canvas.anim = None;
                    let (cx, cy) = view.center();
                    let f = z / self.canvas.cam.z;
                    self.canvas.cam.zoom_at(view, cx, cy, f);
                }
            }
            // Zoom about a screen point: `zoomat:X:Y:FACTOR`.
            "zoomat" => {
                let v: Vec<f32> = arg.split(':').filter_map(|s| s.parse().ok()).collect();
                if v.len() == 3 {
                    self.canvas_zoom_about(v[0], v[1], v[2]);
                }
            }
            "pan" => {
                let v: Vec<f32> = arg.split(':').filter_map(|s| s.parse().ok()).collect();
                if v.len() == 2 {
                    self.canvas.anim = None;
                    self.canvas.cam.pan_px(v[0], v[1]);
                    self.canvas_clamp();
                }
            }
            // `focus:REL[:LINE]` — zoom to a file (at a line).
            "focus" => {
                let (rel, line) = match arg.rsplit_once(':') {
                    Some((r, l)) if l.parse::<u32>().is_ok() => (r, l.parse::<u32>().ok().map(|l| l.saturating_sub(1))),
                    _ => (arg, None),
                };
                let t = self.canvas.model.as_ref().and_then(|m| m.layout.tile_of(Path::new(rel)));
                match t {
                    Some(t) => {
                        if let (Some(l), Some(m)) = (line, self.canvas.model.as_mut()) {
                            let tile = &m.layout.tiles[t];
                            let max = (tile.lines as f32 - tile.body_lines as f32 + 1.0).max(0.0);
                            m.slots[t].scroll = (l as f32 - 4.0).clamp(0.0, max);
                        }
                        self.canvas_focus_tile(t, line);
                    }
                    None => eprintln!("SCRIPT ! canvas: no tile {rel:?}"),
                }
            }
            "select" => {
                let t = self.canvas.model.as_ref().and_then(|m| m.layout.tile_of(Path::new(arg)));
                self.canvas.selected = t;
            }
            "filter" => {
                self.canvas.filter = arg.to_string();
                self.canvas_refilter();
            }
            // `where:REL:LINE:COL` — print the screen point of a code position.
            // `cmdclick:REL:LINE:COL` — ⌘-click there (1-based line, 0-based col).
            "where" | "cmdclick" | "dclick" => {
                let mut it = arg.rsplitn(3, ':');
                let col = it.next().and_then(|c| c.parse::<f32>().ok()).unwrap_or(0.0);
                let line = it.next().and_then(|c| c.parse::<f32>().ok()).unwrap_or(1.0);
                let rel = it.next().unwrap_or("");
                let Some(pt) = self.canvas_point_of(rel, line - 1.0, col) else {
                    eprintln!("SCRIPT ! canvas: {rel}:{line}:{col} is not on screen");
                    return;
                };
                eprintln!("STATE canvas-point: {rel}:{line}:{col} at {:.0},{:.0}", pt.0, pt.1);
                if verb == "where" {
                    return;
                }
                let saved = self.modifiers;
                if verb == "cmdclick" {
                    self.modifiers = winit::keyboard::ModifiersState::SUPER;
                }
                let n = if verb == "dclick" { 2 } else { 1 };
                for _ in 0..n {
                    self.on_cursor_moved(pt.0, pt.1);
                    self.on_mouse_input(winit::event::ElementState::Pressed, winit::event::MouseButton::Left);
                    self.on_mouse_input(winit::event::ElementState::Released, winit::event::MouseButton::Left);
                }
                self.modifiers = saved;
            }
            // Real pointer input on card `ID`: `dragcard:ID:DX:DY` (by its
            // header), `closecard:ID` (its × button).
            "dragcard" | "closecard" => {
                let v: Vec<f32> = arg.split(':').filter_map(|s| s.parse().ok()).collect();
                let Some(c) = v.first().and_then(|&id| self.canvas.cards.iter().find(|c| c.id == id as u32)) else {
                    eprintln!("SCRIPT ! canvas: no card {arg:?}");
                    return;
                };
                let cam = self.canvas.cam;
                let (x, y) = if verb == "closecard" {
                    let r = c.close_rect();
                    cam.to_screen(view, r.center().0, r.center().1)
                } else {
                    cam.to_screen(view, c.rect.x + 120.0, c.rect.y + CARD_HEAD * 0.5)
                };
                let (dx, dy) = (v.get(1).copied().unwrap_or(0.0), v.get(2).copied().unwrap_or(0.0));
                eprintln!("STATE canvas-point: card {} {verb} at {x:.0},{y:.0}", c.id);
                use winit::event::{ElementState, MouseButton};
                self.on_cursor_moved(x, y);
                self.on_mouse_input(ElementState::Pressed, MouseButton::Left);
                if verb == "dragcard" {
                    for i in 1..=8 {
                        let t = i as f32 / 8.0;
                        self.on_cursor_moved(x + dx * t, y + dy * t);
                    }
                }
                self.on_mouse_input(ElementState::Released, MouseButton::Left);
            }
            "cards" => {
                for c in &self.canvas.cards {
                    eprintln!("STATE canvas-card: #{} {} line={} rows={} home={:?} from={:?} rect=({:.0},{:.0},{:.0},{:.0})", c.id, c.title, c.line + 1, c.rows, c.home, c.from.src, c.rect.x, c.rect.y, c.rect.w, c.rect.h);
                }
            }
            _ => eprintln!("SCRIPT ! unknown canvas hook {rest:?}"),
        }
        self.request_redraw();
    }

    /// Screen point of display column `col` on 0-based `line` of file `rel`
    /// (or of card `#ID`).
    fn canvas_point_of(&mut self, rel: &str, line: f32, col: f32) -> Option<(f32, f32)> {
        let view = self.canvas_view();
        let cam = self.canvas.cam;
        let (_, cw) = self.renderer.as_mut()?.canvas_metrics(cam.z);
        let (body, top) = match rel.strip_prefix('#').and_then(|id| id.parse::<u32>().ok()) {
            Some(id) => {
                let c = self.canvas.cards.iter().find(|c| c.id == id)?;
                (c.body(), c.first as f32 + c.scroll)
            }
            None => {
                let m = self.canvas.model.as_ref()?;
                let t = m.layout.tile_of(Path::new(rel))?;
                (m.layout.tiles[t].body(), m.slots[t].scroll)
            }
        };
        let body = cam.rect_to_screen(view, body);
        let y = body.y + (line - top + 0.5) * cl::LINE_H * cam.z;
        let x = body.x + (col + 0.5) * cw;
        (view.contains(x, y) && body.contains(x, y)).then_some((x, y))
    }

    /// `STATE canvas: …` for `dump`.
    pub(crate) fn canvas_state_line(&self) -> String {
        let c = &self.canvas;
        let rel = |t: usize| c.model.as_ref().map(|m| m.layout.tiles[t].rel.display().to_string()).unwrap_or_default();
        let (tiles, regions, loaded) = c.model.as_ref().map(|m| (m.slots.len(), m.layout.regions.len(), m.loaded)).unwrap_or((0, 0, 0));
        let view = self.canvas_view();
        let shown = c.model.as_ref().map(|m| {
            let vis = c.cam.visible(view);
            m.layout.tiles.iter().filter(|t| t.rect.intersects(&vis)).count()
        });
        let deco = |f: fn(&Deco) -> bool| c.deco.iter().filter(|d| f(d)).count();
        format!(
            "visible={} loading={} tiles={tiles} loaded={loaded} regions={regions} zoom={:.4} level={} code_px={:.1} cam=({:.0},{:.0}) on_screen={} selected={:?} hover={:?} filter={:?} matches={} cards={} open={} modified={} git={} diag={} hits={} load_ms={} freed={} free_in={:?}",
            c.visible,
            c.loading,
            c.cam.z,
            cl::Level::of(c.cam.z).name(),
            cl::CODE_PX * c.cam.z,
            c.cam.cx,
            c.cam.cy,
            shown.unwrap_or(0),
            c.selected.map(rel),
            c.hover.map(rel),
            c.filter,
            c.matches.len(),
            c.cards.len(),
            deco(|d| d.open),
            deco(|d| d.modified),
            deco(|d| d.git.is_some()),
            deco(|d| d.errors + d.warnings > 0),
            deco(|d| !d.hits.is_empty()),
            c.load_ms,
            c.freed,
            c.free_at.map(|t| t.saturating_duration_since(Instant::now()).as_secs()),
        )
    }
}

/// Make the card as tall as its definition (up to a limit).
fn fit_card(c: &mut Card) {
    let (total, end) = match c.data.as_ref() {
        Some(d) => (d.line_count() as u32, d.outline.iter().filter(|s| s.line == c.line).map(|s| s.end).max()),
        None => (c.line + 12, None),
    };
    let end = end.unwrap_or(c.line + 14).max(c.line + 2);
    c.first = c.line.saturating_sub(1).min(total.saturating_sub(1));
    let last = end.min(total.saturating_sub(1)).max(c.first);
    c.rows = (last - c.first + 1).clamp(4, CARD_MAX_ROWS);
    c.rect.h = CARD_HEAD + c.rows as f32 * cl::LINE_H + CARD_PAD;
}

/// A path as a card names it: relative to the project, or from the package
/// it lives in (`typescript/lib/lib.es5.d.ts`), or its last three parts.
pub fn short_path(p: &Path, root: &Path) -> String {
    if let Ok(r) = p.strip_prefix(root) {
        return r.to_string_lossy().into_owned();
    }
    let s = p.to_string_lossy();
    for marker in ["node_modules/", "site-packages/", ".cargo/registry/src/", "lib/python"] {
        if let Some(i) = s.rfind(marker) {
            return s[i + marker.len()..].to_string();
        }
    }
    let parts: Vec<&str> = s.split('/').filter(|x| !x.is_empty()).collect();
    format!("…/{}", parts[parts.len().saturating_sub(3)..].join("/"))
}

/// The identifier around display column `col`: `(start, end, text)`.
pub fn word_at(line: &str, col: usize) -> Option<(usize, usize, String)> {
    let chars: Vec<char> = line.chars().collect();
    let is_word = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
    let mut at = col.min(chars.len());
    if at == chars.len() || !is_word(chars[at]) {
        // Just past a word counts too.
        if at > 0 && is_word(chars[at - 1]) {
            at -= 1;
        } else {
            return None;
        }
    }
    let mut a = at;
    while a > 0 && is_word(chars[a - 1]) {
        a -= 1;
    }
    let mut b = at;
    while b < chars.len() && is_word(chars[b]) {
        b += 1;
    }
    let w: String = chars[a..b].iter().collect();
    (!w.chars().all(|c| c.is_ascii_digit())).then_some((a, b, w))
}

/// The first location in a `textDocument/definition` answer:
/// `Location | Location[] | LocationLink[]`.
pub fn first_location(v: &serde_json::Value) -> Option<(String, u32, u32)> {
    let item = match v {
        serde_json::Value::Array(a) => a.first()?,
        serde_json::Value::Null => return None,
        o => o,
    };
    let uri = item.get("uri").or_else(|| item.get("targetUri"))?.as_str()?;
    let range = item.get("targetSelectionRange").or_else(|| item.get("range")).or_else(|| item.get("targetRange"))?;
    let start = range.get("start")?;
    Some((lsp::normalize_uri(uri), start.get("line")?.as_u64()? as u32, start.get("character")?.as_u64()? as u32))
}

// ------------------------------------------------------------- workers

fn read_text(p: &Path, overrides: &HashMap<PathBuf, String>) -> Option<String> {
    read_text_upto(p, overrides, MAX_FILE_BYTES)
}

fn read_text_upto(p: &Path, overrides: &HashMap<PathBuf, String>, max: u64) -> Option<String> {
    if let Some(t) = overrides.get(p) {
        return Some(t.clone());
    }
    let meta = std::fs::metadata(p).ok()?;
    if !meta.is_file() || meta.len() > max {
        return None;
    }
    let bytes = std::fs::read(p).ok()?;
    if bytes[..bytes.len().min(8192)].contains(&0) {
        return None;
    }
    Some(match String::from_utf8(bytes) {
        Ok(s) => s,
        Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
    })
}

fn count_lines(t: &str) -> u32 {
    let n = t.bytes().filter(|&b| b == b'\n').count() as u32;
    if t.ends_with('\n') || t.is_empty() { n.max(1) } else { n + 1 }
}

#[allow(clippy::too_many_arguments)]
fn load_project(
    epoch: u64,
    cancel: Arc<AtomicU64>,
    root: PathBuf,
    paths: Vec<PathBuf>,
    truncated: bool,
    overrides: HashMap<PathBuf, String>,
    first: Option<PathBuf>,
    palette: Palette,
    proxy: winit::event_loop::EventLoopProxy<UserEvent>,
) {
    let t0 = Instant::now();
    let workers = std::thread::available_parallelism().map(|n| n.get().saturating_sub(2)).unwrap_or(2).clamp(1, 6);
    // 1. Read every file (lengths decide the layout).
    let mut texts: Vec<Option<String>> = vec![None; paths.len()];
    {
        let chunk = paths.len().div_ceil(workers).max(1);
        std::thread::scope(|s| {
            for (ps, out) in paths.chunks(chunk).zip(texts.chunks_mut(chunk)) {
                let overrides = &overrides;
                s.spawn(move || {
                    for (p, o) in ps.iter().zip(out.iter_mut()) {
                        *o = read_text(p, overrides);
                    }
                });
            }
        });
    }
    if cancel.load(Ordering::SeqCst) != epoch {
        return;
    }
    let infiles: Vec<cl::InFile> = paths
        .iter()
        .zip(&texts)
        .map(|(p, t)| {
            let lines = match t {
                Some(t) => count_lines(t),
                None => std::fs::metadata(p).map(|m| (m.len() / 40) as u32).unwrap_or(1).max(1),
            };
            cl::InFile { rel: p.strip_prefix(&root).unwrap_or(p).to_path_buf(), lines }
        })
        .collect();
    let root_name = root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "project".into());
    let layout = cl::build(&root_name, &infiles);
    let abs: Vec<PathBuf> = layout.tiles.iter().map(|t| paths[t.src].clone()).collect();
    let srcs: Vec<usize> = layout.tiles.iter().map(|t| t.src).collect();
    let body: Vec<u32> = layout.tiles.iter().map(|t| t.body_lines).collect();
    let mut order = layout.reading_order();
    if let Some(i) = first.as_ref().and_then(|f| abs.iter().position(|a| a == f)) {
        order.retain(|&t| t != i);
        order.insert(0, i);
    }
    tracing::debug!("code canvas: read {} files in {} ms", paths.len(), t0.elapsed().as_millis());
    let _ = proxy.send_event(UserEvent::Canvas(CanvasEvent::Layout { epoch, msg: Handoff::new(LayoutMsg { layout, abs: abs.clone(), truncated }) }));

    // 2. Highlight, outline and thumbnail, in parallel, nearest first.
    let next = AtomicUsize::new(0);
    std::thread::scope(|s| {
        for _ in 0..workers {
            let (next, order, texts, abs, srcs, body, cancel, proxy) = (&next, &order, &texts, &abs, &srcs, &body, &cancel, &proxy);
            s.spawn(move || {
                let mut hl = SyntaxHighlighter::new();
                let mut batch: Vec<(usize, FileData, Option<Thumb>)> = Vec::new();
                let mut sent = Instant::now();
                loop {
                    if cancel.load(Ordering::SeqCst) != epoch {
                        return;
                    }
                    let k = next.fetch_add(1, Ordering::SeqCst);
                    let Some(&t) = order.get(k) else { break };
                    let (data, thumb) = match texts[srcs[t]].as_deref() {
                        Some(text) => analyze(&mut hl, &abs[t], text, &palette, body[t]),
                        None => (FileData { skipped: true, ..Default::default() }, None),
                    };
                    batch.push((t, data, thumb));
                    if batch.len() >= 32 || sent.elapsed() > Duration::from_millis(60) {
                        let _ = proxy.send_event(UserEvent::Canvas(CanvasEvent::Files { epoch, files: Handoff::new(std::mem::take(&mut batch)) }));
                        sent = Instant::now();
                    }
                }
                if !batch.is_empty() {
                    let _ = proxy.send_event(UserEvent::Canvas(CanvasEvent::Files { epoch, files: Handoff::new(batch) }));
                }
            });
        }
    });
    if cancel.load(Ordering::SeqCst) == epoch {
        let _ = proxy.send_event(UserEvent::Canvas(CanvasEvent::Done { epoch, ms: t0.elapsed().as_millis() as u64 }));
    }
}

/// Highlight, outline and (when `rows` > 0) the thumbnail of one file.
fn analyze(hl: &mut SyntaxHighlighter, path: &Path, text: &str, palette: &Palette, rows: u32) -> (FileData, Option<Thumb>) {
    let lang = Lang::from_path(path);
    let (spans, outline) = match lang {
        Some(l) => hl.analyze(l, text),
        None => (Vec::new(), Vec::new()),
    };
    let mut d = FileData::default();
    let has_tabs = text.contains('\t');
    for (i, raw) in text.split('\n').enumerate() {
        let raw = raw.strip_suffix('\r').unwrap_or(raw);
        let line_spans = spans.get(i).map(|v| v.as_slice()).unwrap_or(&[]);
        let (line, sp): (std::borrow::Cow<str>, Vec<Span>) = if raw.contains('\t') { expand_tabs(raw, line_spans) } else { (raw.into(), line_spans.to_vec()) };
        d.starts.push(d.text.len() as u32);
        d.text.push_str(&line);
        d.text.push('\n');
        d.bar_starts.push(d.bars.len() as u32);
        push_bars(&line, &sp, &mut d.bars);
        d.span_starts.push(d.spans.len() as u32);
        d.spans.extend_from_slice(&sp);
    }
    d.text.pop();
    d.bar_starts.push(d.bars.len() as u32);
    d.span_starts.push(d.spans.len() as u32);
    d.text.shrink_to_fit();
    d.spans.shrink_to_fit();
    d.bars.shrink_to_fit();
    if has_tabs {
        d.orig = Some(text.to_string());
    }
    d.outline = outline
        .into_iter()
        .map(|(depth, s)| Symbol { line: s.start_line as u32, end: s.end_line as u32, depth, label: s.label })
        .collect();
    let thumb = (rows > 0).then(|| make_thumb(&d, rows, palette));
    (d, thumb)
}

/// Tabs → spaces, with the spans moved to match.
fn expand_tabs<'a>(raw: &'a str, spans: &[Span]) -> (std::borrow::Cow<'a, str>, Vec<Span>) {
    let mut out = String::with_capacity(raw.len() + 16);
    let mut col_of: Vec<u32> = Vec::with_capacity(raw.len() + 1);
    let mut vis = 0usize;
    for ch in raw.chars() {
        col_of.push(vis as u32);
        if ch == '\t' {
            let next = (vis / TAB_WIDTH + 1) * TAB_WIDTH;
            for _ in vis..next {
                out.push(' ');
            }
            vis = next;
        } else {
            out.push(ch);
            vis += 1;
        }
    }
    col_of.push(vis as u32);
    let map = |c: u32| col_of.get(c as usize).copied().unwrap_or(vis as u32);
    let sp = spans.iter().map(|s| Span { start: map(s.start), end: map(s.end), kind: s.kind }).collect();
    (out.into(), sp)
}

/// Non-blank runs of one style.
fn push_bars(line: &str, spans: &[Span], out: &mut Vec<Bar>) {
    // Spans come sorted and apart: walk them alongside the characters.
    let mut si = 0;
    let mut cur: Option<Bar> = None;
    for (col, ch) in line.chars().enumerate().take(u16::MAX as usize - 1) {
        let col = col as u32;
        if ch.is_whitespace() {
            if let Some(b) = cur.take() {
                out.push(b);
            }
            continue;
        }
        while si < spans.len() && spans[si].end <= col {
            si += 1;
        }
        let k = match spans.get(si) {
            Some(s) if s.start <= col && col < s.end => s.kind,
            _ => PLAIN,
        };
        match cur.as_mut() {
            Some(b) if b.kind == k => b.c1 = col as u16 + 1,
            _ => {
                if let Some(b) = cur.take() {
                    out.push(b);
                }
                cur = Some(Bar { c0: col as u16, c1: col as u16 + 1, kind: k });
            }
        }
    }
    if let Some(b) = cur {
        out.push(b);
    }
}

/// The far view's picture of a tile: its first `rows` lines, one texel row
/// each, two columns per texel.
fn make_thumb(d: &FileData, rows: u32, palette: &Palette) -> Thumb {
    let alloc = rows.div_ceil(THUMB_ALIGN) * THUMB_ALIGN;
    let w = THUMB_W as usize;
    let mut px = vec![0u8; w * alloc as usize * 4];
    // Coverage per texel, accumulated per colour channel (premultiplied).
    for line in 0..(rows as usize).min(d.line_count()) {
        let row = &mut px[line * w * 4..(line + 1) * w * 4];
        for b in d.bars_of(line) {
            let c = palette.color(b.kind);
            // Comments recede.
            let a = if b.kind == 1 { 0.45 } else if b.kind == PLAIN { 0.62 } else { 0.85 };
            let (x0, x1) = (b.c0 as f32 / THUMB_COLS_PER_TEXEL, b.c1 as f32 / THUMB_COLS_PER_TEXEL);
            let (i0, i1) = (x0.floor() as usize, (x1.ceil() as usize).min(w));
            for i in i0..i1 {
                let cover = (x1.min(i as f32 + 1.0) - x0.max(i as f32)).clamp(0.0, 1.0) * a;
                let p = &mut row[i * 4..i * 4 + 4];
                let keep = 1.0 - cover;
                for ch in 0..3 {
                    p[ch] = (p[ch] as f32 * keep + c[ch] * cover * 255.0).round().min(255.0) as u8;
                }
                p[3] = (p[3] as f32 * keep + cover * 255.0).round().min(255.0) as u8;
            }
        }
    }
    let mut levels = vec![px];
    let (mut lw, mut lh) = (w, alloc as usize);
    for _ in 0..THUMB_MIPS {
        let prev = levels.last().expect("level 0");
        let (nw, nh) = ((lw / 2).max(1), (lh / 2).max(1));
        let mut next = vec![0u8; nw * nh * 4];
        for y in 0..nh {
            for x in 0..nw {
                for ch in 0..4 {
                    let at = |xx: usize, yy: usize| prev[((yy.min(lh - 1)) * lw + xx.min(lw - 1)) * 4 + ch] as u32;
                    let s = at(x * 2, y * 2) + at(x * 2 + 1, y * 2) + at(x * 2, y * 2 + 1) + at(x * 2 + 1, y * 2 + 1);
                    next[(y * nw + x) * 4 + ch] = ((s + 2) / 4) as u8;
                }
            }
        }
        levels.push(next);
        (lw, lh) = (nw, nh);
    }
    Thumb { rows: alloc, levels }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_under_the_pointer() {
        assert_eq!(word_at("let total = add(a, b);", 13).map(|w| w.2), Some("add".into()));
        assert_eq!(word_at("let total = add(a, b);", 15).map(|w| w.2), Some("add".into()));
        assert_eq!(word_at("let total = add(a, b);", 4), Some((4, 9, "total".into())));
        assert_eq!(word_at("x = 42", 5), None);
        assert_eq!(word_at("   ", 1), None);
        assert_eq!(word_at("$el.foo", 1).map(|w| w.2), Some("$el".into()));
    }

    #[test]
    fn card_titles_stay_short() {
        let root = Path::new("/p/proj");
        assert_eq!(short_path(Path::new("/p/proj/src/a.ts"), root), "src/a.ts");
        assert_eq!(short_path(Path::new("/x/lsp/node_modules/typescript/lib/lib.es5.d.ts"), root), "typescript/lib/lib.es5.d.ts");
        assert_eq!(short_path(Path::new("/usr/lib/a/b/c/d.h"), root), "…/b/c/d.h");
    }

    #[test]
    fn definition_answers_in_every_shape() {
        let loc = serde_json::json!({"uri": "file:///a/b.ts", "range": {"start": {"line": 4, "character": 2}, "end": {"line": 4, "character": 5}}});
        assert_eq!(first_location(&loc), Some(("file:///a/b.ts".into(), 4, 2)));
        assert_eq!(first_location(&serde_json::json!([loc])), Some(("file:///a/b.ts".into(), 4, 2)));
        let link = serde_json::json!([{"targetUri": "file:///c.py", "targetRange": {"start": {"line": 9, "character": 0}}, "targetSelectionRange": {"start": {"line": 10, "character": 4}}}]);
        assert_eq!(first_location(&link), Some(("file:///c.py".into(), 10, 4)));
        assert_eq!(first_location(&serde_json::json!([])), None);
        assert_eq!(first_location(&serde_json::Value::Null), None);
    }

    #[test]
    fn bars_and_tabs_follow_the_text() {
        let spans = [Span { start: 0, end: 3, kind: 10 }, Span { start: 4, end: 5, kind: 25 }];
        let mut bars = Vec::new();
        push_bars("let x = 1;", &spans, &mut bars);
        assert_eq!(bars[0], Bar { c0: 0, c1: 3, kind: 10 });
        assert_eq!(bars[1], Bar { c0: 4, c1: 5, kind: 25 });
        assert_eq!(bars.len(), 4, "{bars:?}");
        let (line, sp) = expand_tabs("\tfoo\tx", &[Span { start: 1, end: 4, kind: 6 }]);
        assert_eq!(line, "    foo x");
        assert_eq!(sp, vec![Span { start: 4, end: 7, kind: 6 }]);
        let d = FileData { orig: Some("\tfoo".into()), text: "    foo".into(), starts: vec![0], ..Default::default() };
        assert_eq!(d.file_col(0, 4), 1);
        assert_eq!(d.line(0), "    foo");
    }

    #[test]
    fn thumbnails_have_every_mip_and_ink_where_code_is() {
        let palette = Palette { syntax: [[1.0, 0.0, 0.0, 1.0]; 28], fg: [1.0; 4] };
        let mut hl = SyntaxHighlighter::new();
        let (d, t) = analyze(&mut hl, Path::new("x.rs"), "fn main() {\n    let x = 1;\n}\n", &palette, 6);
        let t = t.expect("thumb");
        assert_eq!(d.line_count(), 4);
        assert_eq!(t.rows, 16);
        assert_eq!(t.levels.len(), THUMB_MIPS as usize + 1);
        assert_eq!(t.levels[0].len(), (THUMB_W * 16 * 4) as usize);
        assert_eq!(t.levels[4].len(), (4 * 1 * 4) as usize);
        // Row 0 has ink at its left, row 3 (empty) none.
        assert!(t.levels[0][3] > 0);
        assert!(t.levels[0][(3 * THUMB_W as usize) * 4..(4 * THUMB_W as usize) * 4].iter().all(|&b| b == 0));
        assert!(d.outline.iter().any(|s| s.label == "fn main" && s.line == 0));
    }

    #[test]
    fn atlas_cells_never_overlap() {
        let mut a = Atlas::default();
        let cells: Vec<ThumbSlot> = (0..300).filter_map(|i| a.alloc(16 * (1 + i % 12))).collect();
        assert_eq!(cells.len(), 300);
        // A full atlas says so instead of growing without bound.
        let mut b = Atlas::default();
        assert!((0..100_000).map(|_| b.alloc(192)).any(|s| s.is_none()));
        for (i, p) in cells.iter().enumerate() {
            assert!(p.y + p.rows <= ATLAS && p.x + THUMB_W <= ATLAS);
            for q in &cells[i + 1..] {
                let same = p.page == q.page && p.x == q.x;
                assert!(!same || p.y + p.rows <= q.y || q.y + q.rows <= p.y);
            }
        }
    }
}
