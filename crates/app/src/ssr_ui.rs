//! Structural search in the Search sidebar: its state, the background
//! search over the workspace, the live rewrite preview, and applying
//! replacements. The matcher is `ssr.rs`; drawing is `ssr_view.rs`.
//!
//! A search runs on worker threads (one parser per thread, files handed out
//! one at a time) and streams results back as `UserEvent::Ssr` batches; a
//! newer search bumps `generation`, which stops the old one between files.
//! Open buffers are searched as they are in the editor (unsaved edits
//! included); every result remembers the buffer version or a fingerprint of
//! the text it was found in, and applying refuses a file that changed since.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use winit::event::{ElementState, MouseScrollDelta};
use winit::event_loop::EventLoopProxy;
use winit::keyboard::{Key, NamedKey};

use crate::commands::KeyInput;
use crate::field::{FieldEvent, FieldState};
use crate::ssr::{self, Family, Relation};
use crate::syntax::Lang;
use crate::{App, SidebarView, ToastKind, UserEvent};

/// Typing pauses this long before the workspace is searched again.
const DEBOUNCE: Duration = Duration::from_millis(180);
/// Matches collected by one search at most.
pub const MAX_MATCHES: usize = 2000;
/// Files larger than this are not searched (bundles, generated code).
const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;
/// How often a worker thread sends what it found so far.
const FLUSH_EVERY: Duration = Duration::from_millis(40);

/// Which field of the structural search has the keyboard.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum SsrFocus {
    #[default]
    Pattern,
    Constraint,
    Replace,
}

/// Click targets of the structural search view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SsrHit {
    /// The `{}` button: switch between text and structural search.
    Mode,
    Focus(SsrFocus),
    /// A relation chip (index into `Relation::ALL`).
    Relation(u8),
    /// A language chip (`None` = every language the pattern parses in).
    Lang(Option<Family>),
    /// An example in the empty state (index into `ssr::EXAMPLES`).
    Example(u8),
    /// A result (file, match): open it / apply it / skip or unskip it.
    Open(u32, u32),
    Apply(u32, u32),
    Skip(u32, u32),
    /// A file header's "replace in this file".
    ApplyFile(u32),
    /// "N files not searched": show / hide which and why.
    Unread,
    ReplaceAll,
    ConfirmReplace,
    CancelReplace,
}

/// The text a file's matches were found in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stamp {
    /// An open buffer at this version.
    Buffer(u64),
    Disk,
}

/// The matches in one file.
#[derive(Clone, Debug)]
pub struct SsrFile {
    pub path: PathBuf,
    /// Shown path, relative to the workspace.
    pub rel: String,
    /// Position in the workspace file list (results stay in that order).
    pub order: usize,
    pub lang: Lang,
    pub strip_semi: bool,
    pub stamp: Stamp,
    /// Fingerprint of the searched text.
    pub fp: u64,
    pub matches: Vec<ssr::Match>,
    pub skipped: Vec<bool>,
    /// What each match becomes with the current template.
    pub after: Vec<Option<String>>,
    /// Edited since the search: waiting for a fresh look at it.
    pub stale: bool,
}

#[derive(Clone, Debug, Default)]
pub struct SsrStats {
    pub ms: u64,
    /// Files of the searched languages, and how many were parsed (the rest
    /// lacked the pattern's words).
    pub scanned: usize,
    pub parsed: usize,
    pub truncated: bool,
    /// Files of the searched languages that could not be searched, with
    /// why (shown under the summary on request).
    pub unread: Vec<(String, &'static str)>,
}

#[derive(Clone, Debug)]
pub enum SsrEvent {
    /// The pattern was compiled: (languages searched, languages it parses
    /// in), or why it could not be.
    Compiled { generation: u64, result: Result<(Vec<Family>, Vec<Family>), String> },
    Batch { generation: u64, files: Vec<SsrFile> },
    Done { generation: u64, stats: SsrStats },
    /// One file searched again after a replacement in it.
    Rescanned { generation: u64, path: PathBuf, file: Option<SsrFile> },
}

/// A row of the results list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Item {
    File(usize),
    Match(usize, usize),
}

#[derive(Clone, Debug)]
pub struct SsrPanel {
    /// Structural mode is on (the Search view shows this instead of text
    /// search).
    pub active: bool,
    pub pattern: String,
    pub pattern_field: FieldState,
    pub relation: Relation,
    pub constraint: String,
    pub constraint_field: FieldState,
    pub template: String,
    pub template_field: FieldState,
    pub focus: SsrFocus,
    /// Picked language, `None` = all the pattern parses in.
    pub family: Option<Family>,
    pub searched: Vec<Family>,
    pub candidates: Vec<Family>,
    /// Pattern (or constraint) error, in words.
    pub error: Option<String>,
    pub template_error: Option<String>,
    pub files: Vec<SsrFile>,
    /// Selected result, as an index over all matches.
    pub selected: usize,
    /// First row of the results list shown.
    pub scroll: usize,
    pub searching: bool,
    pub generation: u64,
    cancel: Arc<AtomicU64>,
    pub due: Option<Instant>,
    /// The Replace All confirmation is showing.
    pub confirm: bool,
    pub stats: Option<SsrStats>,
    /// The list of files not searched is open.
    pub show_unread: bool,
    /// The last thing applying did, for the summary line.
    pub notice: Option<String>,
    /// Results being replaced by the next search's (kept on screen until
    /// it reports, so typing does not flicker).
    pub superseded: bool,
    /// Skipped matches as (file, matched text, occurrence of that text), so
    /// a skip survives searching the same query again; and that query.
    skip_keys: HashSet<(PathBuf, String, usize)>,
    skip_query: Option<ssr::Query>,
    /// Open buffers searched and their versions: an edit to one (typing,
    /// undo) refreshes the results while the view is up.
    watched: Vec<(PathBuf, u64)>,
}

impl Default for SsrPanel {
    fn default() -> Self {
        SsrPanel {
            active: false,
            pattern: String::new(),
            pattern_field: FieldState::default(),
            relation: Relation::NotInside,
            constraint: String::new(),
            constraint_field: FieldState::default(),
            template: String::new(),
            template_field: FieldState::default(),
            focus: SsrFocus::Pattern,
            family: None,
            searched: Vec::new(),
            candidates: Vec::new(),
            error: None,
            template_error: None,
            files: Vec::new(),
            selected: 0,
            scroll: 0,
            searching: false,
            generation: 0,
            cancel: Arc::new(AtomicU64::new(0)),
            due: None,
            confirm: false,
            stats: None,
            show_unread: false,
            notice: None,
            superseded: false,
            skip_keys: HashSet::new(),
            skip_query: None,
            watched: Vec::new(),
        }
    }
}

impl SsrPanel {
    pub fn query(&self) -> ssr::Query {
        ssr::Query { pattern: self.pattern.clone(), relation: self.relation, constraint: self.constraint.trim().to_string(), family: self.family }
    }

    pub fn has_template(&self) -> bool {
        !self.template.trim().is_empty()
    }

    /// Replacements can be applied: a template without errors over finished
    /// results.
    pub fn can_replace(&self) -> bool {
        self.has_template() && self.template_error.is_none() && self.error.is_none() && !self.searching && !self.superseded && self.active_count() > 0
    }

    pub fn total(&self) -> usize {
        self.files.iter().map(|f| f.matches.len()).sum()
    }

    pub fn skipped_count(&self) -> usize {
        self.files.iter().map(|f| f.skipped.iter().filter(|s| **s).count()).sum()
    }

    /// Matches Replace All would change.
    pub fn active_count(&self) -> usize {
        self.total() - self.skipped_count()
    }

    pub fn active_files(&self) -> usize {
        self.files.iter().filter(|f| f.skipped.iter().any(|s| !*s)).count()
    }

    /// (file, match) of flat match index `i`.
    pub fn flat(&self, mut i: usize) -> Option<(usize, usize)> {
        for (fi, f) in self.files.iter().enumerate() {
            if i < f.matches.len() {
                return Some((fi, i));
            }
            i -= f.matches.len();
        }
        None
    }

    pub fn flat_of(&self, fi: usize, mi: usize) -> usize {
        self.files[..fi].iter().map(|f| f.matches.len()).sum::<usize>() + mi
    }

    /// The results list, row by row.
    pub fn items(&self) -> Vec<Item> {
        let mut v = Vec::with_capacity(self.files.len() + self.total());
        for (fi, f) in self.files.iter().enumerate() {
            v.push(Item::File(fi));
            v.extend((0..f.matches.len()).map(|mi| Item::Match(fi, mi)));
        }
        v
    }

    /// Mark `f`'s skipped matches from the remembered skips.
    fn restore_skips(&self, f: &mut SsrFile) {
        let mut seen: HashMap<&str, usize> = HashMap::new();
        for (i, m) in f.matches.iter().enumerate() {
            let n = seen.entry(m.text.as_str()).or_default();
            f.skipped[i] = self.skip_keys.contains(&(f.path.clone(), m.text.clone(), *n));
            *n += 1;
        }
    }

    /// Skip (or unskip) match `mi` of file `fi`.
    pub fn toggle_skip(&mut self, fi: usize, mi: usize) {
        let Some(f) = self.files.get_mut(fi) else { return };
        let Some(m) = f.matches.get(mi) else { return };
        let nth = f.matches[..mi].iter().filter(|o| o.text == m.text).count();
        let key = (f.path.clone(), m.text.clone(), nth);
        f.skipped[mi] = !f.skipped[mi];
        if f.skipped[mi] {
            self.skip_keys.insert(key);
        } else {
            self.skip_keys.remove(&key);
        }
        self.refresh_previews();
    }

    /// Re-render every preview (the template changed, or a skip did).
    pub fn refresh_previews(&mut self) {
        let names = ssr::defined_names(&self.pattern);
        self.template_error = if self.has_template() { ssr::template_error(&self.template, &names) } else { None };
        let show = self.has_template() && self.template_error.is_none();
        let segs = ssr::parse_template(&self.template);
        for f in &mut self.files {
            preview_file(f, &segs, show);
        }
    }

    /// The match's lines as shown, before and (with a template) after.
    pub fn shown(&self, fi: usize, mi: usize) -> (Vec<Shown>, usize, Option<(Vec<Shown>, usize)>) {
        let f = &self.files[fi];
        let m = &f.matches[mi];
        let (before, more) = shown_lines(&m.prefix, &m.text, &m.suffix, &m.indent, MAX_SHOWN);
        let after = f.after.get(mi).cloned().flatten().filter(|_| !f.skipped[mi]).map(|a| shown_lines(&m.prefix, &a, &m.suffix, &m.indent, MAX_SHOWN));
        (before, more, after)
    }
}

fn preview_file(f: &mut SsrFile, segs: &[ssr::Seg], show: bool) {
    f.after = vec![None; f.matches.len()];
    if !show {
        return;
    }
    let skipped = f.skipped.clone();
    let active = |j: usize| !skipped.get(j).copied().unwrap_or(false);
    let rw = ssr::Rewrite { matches: &f.matches, segs, strip_semi: f.strip_semi, active: &active };
    f.after = (0..f.matches.len()).map(|i| Some(rw.render(i))).collect();
}

/// Lines of code shown per side of a result.
pub const MAX_SHOWN: usize = 4;

/// One line of a result as drawn: its text (tabs expanded) and the part
/// that is the match / the replacement, in characters.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shown {
    pub text: String,
    pub hl: Option<(usize, usize)>,
}

/// `prefix + body + suffix` split into lines, the shared `indent` taken off,
/// at most `max` lines; also how many more there were.
pub fn shown_lines(prefix: &str, body: &str, suffix: &str, indent: &str, max: usize) -> (Vec<Shown>, usize) {
    let mut lines: Vec<Vec<(char, bool)>> = vec![Vec::new()];
    for (part, hl) in [(prefix, false), (body, true), (suffix, false)] {
        for ch in part.chars() {
            if ch == '\n' {
                lines.push(Vec::new());
            } else if ch != '\r' {
                lines.last_mut().unwrap().push((ch, hl));
            }
        }
    }
    // A continuation line's indentation is layout, not the match.
    for l in lines.iter_mut().skip(1) {
        for (c, hl) in l.iter_mut() {
            if *c != ' ' && *c != '\t' {
                break;
            }
            *hl = false;
        }
    }
    let total = lines.len();
    let ind: Vec<char> = indent.chars().collect();
    let out: Vec<Shown> = lines
        .into_iter()
        .take(max)
        .map(|l| {
            let cut = l.iter().zip(ind.iter()).take_while(|((c, _), i)| c == *i).count();
            let mut text = String::new();
            let (mut a, mut b) = (None, None);
            let mut col = 0usize;
            for &(c, hl) in &l[cut..] {
                let w = if c == '\t' { 2 } else { 1 };
                if hl {
                    a.get_or_insert(col);
                    b = Some(col + w);
                }
                if c == '\t' {
                    text.push_str("  ");
                } else {
                    text.push(c);
                }
                col += w;
            }
            Shown { text, hl: a.zip(b) }
        })
        .collect();
    (out, total.saturating_sub(max))
}

/// What one search needs, moved to its worker thread.
struct Job {
    query: ssr::Query,
    files: Arc<Vec<PathBuf>>,
    /// Open buffers: their text and version.
    open: HashMap<PathBuf, (String, u64)>,
    root: PathBuf,
    generation: u64,
    cancel: Arc<AtomicU64>,
    /// Search just this file (after a replacement in it).
    only: Option<PathBuf>,
}

fn rel_path(root: &Path, p: &Path) -> String {
    p.strip_prefix(root).unwrap_or(p).to_string_lossy().to_string()
}

fn run_job(job: Job, proxy: EventLoopProxy<UserEvent>) {
    let t0 = Instant::now();
    let generation = job.generation;
    let live = || job.cancel.load(Ordering::Relaxed) == generation;
    let send = |ev: SsrEvent| {
        let _ = proxy.send_event(UserEvent::Ssr(ev));
    };
    // Which languages the workspace has, most files first.
    let mut counts: HashMap<Family, usize> = HashMap::new();
    let mut todo: Vec<(usize, Lang)> = Vec::new();
    for (i, p) in job.files.iter().enumerate() {
        if let Some(lang) = Lang::from_path(p) {
            if let Some(f) = Family::of(lang) {
                *counts.entry(f).or_default() += 1;
                todo.push((i, lang));
            }
        }
    }
    let mut present: Vec<Family> = counts.keys().copied().collect();
    present.sort_by_key(|f| (std::cmp::Reverse(counts[f]), *f));
    let compiled = match ssr::compile(&job.query, &present) {
        Ok(c) => c,
        Err(e) => {
            if job.only.is_none() {
                send(SsrEvent::Compiled { generation, result: Err(e) });
            }
            return;
        }
    };
    if job.only.is_none() {
        // With a language picked, still say which others it would parse in.
        let mut candidates = compiled.candidates.clone();
        if job.query.family.is_some() {
            let auto = ssr::Query { family: None, ..job.query.clone() };
            if let Ok(c) = ssr::compile(&auto, &present) {
                for f in c.candidates {
                    if !candidates.contains(&f) {
                        candidates.push(f);
                    }
                }
            }
        }
        candidates.sort();
        send(SsrEvent::Compiled { generation, result: Ok((compiled.families.clone(), candidates)) });
    }
    todo.retain(|(_, l)| compiled.langs.iter().any(|lp| lp.lang == *l));
    let next = AtomicUsize::new(0);
    let found = AtomicUsize::new(0);
    let parsed = AtomicUsize::new(0);
    // Some matches were left out: files not searched, or a file's matches
    // cut at the cap (finding 2,000 is not by itself a cut).
    let cut = std::sync::atomic::AtomicBool::new(false);
    let unread: parking_lot::Mutex<Vec<(String, &'static str)>> = parking_lot::Mutex::new(Vec::new());
    let skip = |p: &Path, why: &'static str| unread.lock().push((rel_path(&job.root, p), why));
    let threads = if job.only.is_some() { 1 } else { std::thread::available_parallelism().map(|n| n.get().min(8)).unwrap_or(4) };
    let rescanned: parking_lot::Mutex<Option<SsrFile>> = parking_lot::Mutex::new(None);
    std::thread::scope(|sc| {
        for _ in 0..threads {
            sc.spawn(|| {
                let mut parser = tree_sitter::Parser::new();
                let mut batch: Vec<SsrFile> = Vec::new();
                let mut flushed = Instant::now();
                loop {
                    if !live() || found.load(Ordering::Relaxed) >= MAX_MATCHES {
                        if next.load(Ordering::Relaxed) < todo.len() {
                            cut.store(true, Ordering::Relaxed);
                        }
                        break;
                    }
                    let k = next.fetch_add(1, Ordering::Relaxed);
                    let Some(&(idx, lang)) = todo.get(k) else { break };
                    let path = &job.files[idx];
                    let Some(lp) = compiled.langs.iter().find(|l| l.lang == lang) else { continue };
                    let (text, stamp): (Cow<str>, Stamp) = match job.open.get(path) {
                        Some((t, v)) => (Cow::Borrowed(t.as_str()), Stamp::Buffer(*v)),
                        None => {
                            match std::fs::metadata(path) {
                                Ok(m) if m.len() > MAX_FILE_BYTES => {
                                    skip(path, "too large (over 2 MB)");
                                    continue;
                                }
                                Ok(_) => {}
                                Err(_) => {
                                    skip(path, "could not be read");
                                    continue;
                                }
                            }
                            match std::fs::read_to_string(path) {
                                Ok(t) => (Cow::Owned(t), Stamp::Disk),
                                Err(e) => {
                                    skip(path, if e.kind() == std::io::ErrorKind::InvalidData { "not UTF-8 text" } else { "could not be read" });
                                    continue;
                                }
                            }
                        }
                    };
                    // A NUL byte: a binary file with a source extension.
                    if text.contains('\0') {
                        skip(path, "contains NUL bytes (binary)");
                        continue;
                    }
                    if !ssr::may_match(lp, &text) {
                        continue;
                    }
                    parsed.fetch_add(1, Ordering::Relaxed);
                    let Some(tree) = ssr::parse(&mut parser, lang, &text) else {
                        skip(path, "could not be parsed");
                        continue;
                    };
                    let room = MAX_MATCHES.saturating_sub(found.load(Ordering::Relaxed)).max(1);
                    let matches = ssr::find_matches(&compiled, lp, &text, &tree, room);
                    if matches.len() >= room {
                        cut.store(true, Ordering::Relaxed);
                    }
                    if matches.is_empty() {
                        continue;
                    }
                    found.fetch_add(matches.len(), Ordering::Relaxed);
                    let n = matches.len();
                    batch.push(SsrFile {
                        path: path.clone(),
                        rel: rel_path(&job.root, path),
                        order: idx,
                        lang,
                        strip_semi: lp.strip_semi,
                        stamp,
                        fp: ssr::fingerprint(&text),
                        matches,
                        skipped: vec![false; n],
                        after: vec![None; n],
                        stale: false,
                    });
                    if job.only.is_none() && flushed.elapsed() >= FLUSH_EVERY && live() {
                        send(SsrEvent::Batch { generation, files: std::mem::take(&mut batch) });
                        flushed = Instant::now();
                    }
                }
                if job.only.is_some() {
                    *rescanned.lock() = batch.pop();
                } else if !batch.is_empty() && live() {
                    send(SsrEvent::Batch { generation, files: batch });
                }
            });
        }
    });
    if !live() {
        return;
    }
    if let Some(path) = job.only {
        send(SsrEvent::Rescanned { generation, path, file: rescanned.into_inner() });
        return;
    }
    let stats = SsrStats {
        ms: t0.elapsed().as_millis() as u64,
        scanned: todo.len(),
        parsed: parsed.load(Ordering::Relaxed),
        truncated: cut.load(Ordering::Relaxed),
        unread: {
            let mut v = unread.into_inner();
            v.sort();
            v
        },
    };
    send(SsrEvent::Done { generation, stats });
}

/// Byte offsets (sorted ascending) → char offsets, in one pass over `text`.
fn chars_at(text: &str, bytes: &[usize]) -> Vec<usize> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut it = bytes.iter().peekable();
    let mut chars = 0usize;
    for (b, _) in text.char_indices() {
        while let Some(&&want) = it.peek() {
            if want <= b {
                out.push(chars);
                it.next();
            } else {
                break;
            }
        }
        chars += 1;
    }
    for _ in it {
        out.push(chars);
    }
    out
}

fn unescape(s: &str) -> String {
    s.replace("\\n", "\n").replace("\\t", "\t")
}

impl App {
    /// The "Structural Search" command: the Search view in structural mode,
    /// the pattern field focused.
    pub(crate) fn ssr_open(&mut self) {
        self.show_sidebar_view(SidebarView::Search);
        let s = &mut self.search.ssr;
        let was = s.active;
        s.active = true;
        s.focus = SsrFocus::Pattern;
        s.pattern_field.select_all(&s.pattern);
        self.search_focused = true;
        self.git_panel.focused = false;
        if !was {
            self.ssr_mode_entered();
        }
        self.request_redraw();
    }

    fn ssr_mode_entered(&mut self) {
        // (The text query is not carried over: text is rarely a valid
        // pattern, and an error would greet the switch.)
        if !self.search.ssr.pattern.trim().is_empty() {
            self.ssr_search_now();
        }
    }

    /// The `{}` button: switch between text and structural search.
    pub(crate) fn ssr_toggle_mode(&mut self) {
        let on = !self.search.ssr.active;
        self.search.ssr.active = on;
        self.search.ssr.confirm = false;
        self.search_focused = true;
        if on {
            self.search.ssr.focus = SsrFocus::Pattern;
            self.ssr_mode_entered();
        } else {
            // Stop a running structural search.
            self.search.ssr.generation += 1;
            self.search.ssr.cancel.store(self.search.ssr.generation, Ordering::Relaxed);
            self.search.ssr.searching = false;
            self.search.focus = crate::search_ui::Focus::Query;
            self.run_search();
        }
        self.request_redraw();
    }

    /// Search again right away.
    pub(crate) fn ssr_search_now(&mut self) {
        let s = &mut self.search.ssr;
        s.due = None;
        s.confirm = false;
        s.generation += 1;
        s.cancel.store(s.generation, Ordering::Relaxed);
        if s.pattern.trim().is_empty() {
            s.files.clear();
            s.error = None;
            s.searching = false;
            s.superseded = false;
            s.stats = None;
            s.candidates.clear();
            s.searched.clear();
            s.selected = 0;
            s.scroll = 0;
            s.refresh_previews();
            self.request_redraw();
            return;
        }
        s.searching = true;
        s.superseded = true;
        s.notice = None;
        let q = s.query();
        if s.skip_query.as_ref() != Some(&q) {
            s.skip_keys.clear();
            s.skip_query = Some(q);
        }
        let open = self.ssr_open_buffers();
        self.search.ssr.watched = open.iter().map(|(p, (_, v))| (p.clone(), *v)).collect();
        let s = &self.search.ssr;
        let job = Job {
            query: s.query(),
            files: self.workspace_files.clone(),
            open,
            root: self.workspace_root.clone(),
            generation: s.generation,
            cancel: s.cancel.clone(),
            only: None,
        };
        let proxy = self.proxy.clone();
        let _ = std::thread::Builder::new().name("ide2-ssr".into()).spawn(move || run_job(job, proxy));
        self.request_redraw();
    }

    /// Text and version of every open document structural search covers.
    fn ssr_open_buffers(&self) -> HashMap<PathBuf, (String, u64)> {
        let mut m = HashMap::new();
        for f in &self.files {
            if f.is_doc() && !f.untitled && Lang::from_path(&f.path).and_then(Family::of).is_some() && !m.contains_key(&f.path) {
                m.insert(f.path.clone(), (f.editor.buffer.text(), f.editor.buffer.version()));
            }
        }
        m
    }

    /// Search one file again (its matches moved after a replacement).
    fn ssr_rescan(&mut self, path: PathBuf) {
        let s = &self.search.ssr;
        let open: HashMap<PathBuf, (String, u64)> = self
            .files
            .iter()
            .find(|f| f.path == path && f.is_doc())
            .map(|f| (path.clone(), (f.editor.buffer.text(), f.editor.buffer.version())))
            .into_iter()
            .collect();
        let job = Job {
            query: s.query(),
            files: Arc::new(vec![path.clone()]),
            open,
            root: self.workspace_root.clone(),
            generation: s.generation,
            cancel: s.cancel.clone(),
            only: Some(path),
        };
        let proxy = self.proxy.clone();
        let _ = std::thread::Builder::new().name("ide2-ssr".into()).spawn(move || run_job(job, proxy));
    }

    /// Debounced search; returns when to wake up for it.
    pub(crate) fn ssr_tick(&mut self, now: Instant) -> Option<Instant> {
        // A searched buffer was edited (typing, undo): search again shortly,
        // while the results are on screen.
        let s = &self.search.ssr;
        if s.active && s.due.is_none() && !s.searching && !s.watched.is_empty() && self.sidebar_visible && self.sidebar_view == SidebarView::Search {
            let changed = s.watched.iter().any(|(p, v)| self.files.iter().find(|f| f.path == *p && f.is_doc()).is_some_and(|f| f.editor.buffer.version() != *v));
            if changed {
                self.search.ssr.due = Some(now + DEBOUNCE * 2);
            }
        }
        match self.search.ssr.due {
            Some(due) if now >= due => {
                self.ssr_search_now();
                None
            }
            other => other,
        }
    }

    pub(crate) fn ssr_event(&mut self, ev: SsrEvent) {
        let s = &mut self.search.ssr;
        match ev {
            SsrEvent::Compiled { generation, result } => {
                if generation != s.generation {
                    return;
                }
                s.files.clear();
                s.superseded = false;
                s.selected = 0;
                s.scroll = 0;
                s.stats = None;
                match result {
                    Ok((searched, candidates)) => {
                        s.error = None;
                        s.searched = searched;
                        s.candidates = candidates;
                    }
                    Err(e) => {
                        s.error = Some(e);
                        s.searching = false;
                        s.searched.clear();
                        s.candidates.clear();
                    }
                }
                s.refresh_previews();
            }
            SsrEvent::Batch { generation, mut files } => {
                if generation != s.generation {
                    return;
                }
                let segs = ssr::parse_template(&s.template);
                let show = s.has_template() && s.template_error.is_none();
                for mut f in files.drain(..) {
                    s.restore_skips(&mut f);
                    preview_file(&mut f, &segs, show);
                    let at = s.files.partition_point(|x| x.order < f.order);
                    s.files.insert(at, f);
                }
            }
            SsrEvent::Done { generation, stats } => {
                if generation != s.generation {
                    return;
                }
                s.searching = false;
                s.superseded = false;
                tracing::info!("structural search: {} matches in {} files, {} of {} files parsed, {} ms", s.total(), s.files.len(), stats.parsed, stats.scanned, stats.ms);
                s.stats = Some(stats);
            }
            SsrEvent::Rescanned { generation, path, file } => {
                if generation != s.generation {
                    return;
                }
                let Some(fi) = s.files.iter().position(|f| f.path == path) else { return };
                match file {
                    Some(mut f) => {
                        s.restore_skips(&mut f);
                        if let Stamp::Buffer(v) = f.stamp {
                            if let Some(w) = s.watched.iter_mut().find(|(p, _)| *p == f.path) {
                                w.1 = v;
                            }
                        }
                        let segs = ssr::parse_template(&s.template);
                        let show = s.has_template() && s.template_error.is_none();
                        preview_file(&mut f, &segs, show);
                        s.files[fi] = f;
                    }
                    None => {
                        s.files.remove(fi);
                    }
                }
                let n = s.total();
                s.selected = s.selected.min(n.saturating_sub(1));
            }
        }
        self.request_redraw();
    }

    /// Keys while a structural search field has the keyboard.
    pub(crate) fn ssr_key(&mut self, ev: &KeyInput) -> bool {
        if ev.state != ElementState::Pressed {
            return false;
        }
        if let Key::Named(NamedKey::Tab) = &ev.logical_key {
            let s = &mut self.search.ssr;
            let order = [SsrFocus::Pattern, SsrFocus::Constraint, SsrFocus::Replace];
            let i = order.iter().position(|f| *f == s.focus).unwrap_or(0);
            s.focus = if self.modifiers.shift_key() { order[(i + 2) % 3] } else { order[(i + 1) % 3] };
            self.request_redraw();
            return true;
        }
        let mods = self.modifiers;
        let s = &mut self.search.ssr;
        let focus = s.focus;
        let (text, field) = match focus {
            SsrFocus::Pattern => (&mut s.pattern, &mut s.pattern_field),
            SsrFocus::Constraint => (&mut s.constraint, &mut s.constraint_field),
            SsrFocus::Replace => (&mut s.template, &mut s.template_field),
        };
        match field.key(text, ev, mods, true) {
            FieldEvent::Cancel => {
                if self.search.ssr.confirm {
                    self.search.ssr.confirm = false;
                } else {
                    self.close_search();
                }
            }
            FieldEvent::Submit => {
                let primary = mods.super_key() || mods.control_key();
                if self.search.ssr.confirm {
                    self.ssr_replace_all();
                } else if primary {
                    self.ssr_click(SsrHit::ReplaceAll);
                } else if self.search.ssr.due.is_some() || self.search.ssr.files.is_empty() {
                    self.ssr_search_now();
                } else if let Some((fi, mi)) = self.search.ssr.flat(self.search.ssr.selected) {
                    self.ssr_open_match(fi, mi, false);
                }
            }
            FieldEvent::Edited => {
                let s = &mut self.search.ssr;
                s.confirm = false;
                match focus {
                    SsrFocus::Pattern | SsrFocus::Constraint => {
                        // An empty constraint changes nothing worth a search
                        // unless one was in use.
                        s.due = Some(Instant::now() + DEBOUNCE);
                        // The template's names come from the pattern.
                        if focus == SsrFocus::Pattern {
                            s.refresh_previews();
                        }
                    }
                    SsrFocus::Replace => s.refresh_previews(),
                }
            }
            FieldEvent::Moved => {}
            FieldEvent::Ignored => {
                let down = matches!(&ev.logical_key, Key::Named(NamedKey::ArrowDown));
                let up = matches!(&ev.logical_key, Key::Named(NamedKey::ArrowUp));
                if (down || up) && !mods.super_key() {
                    let s = &mut self.search.ssr;
                    let n = s.total();
                    if n > 0 {
                        s.selected = if down { (s.selected + 1) % n } else { (s.selected + n - 1) % n };
                        self.ssr_reveal_selected();
                    }
                } else {
                    self.field_fallthrough(ev);
                }
            }
        }
        self.request_redraw();
        true
    }

    /// Scroll the list so the selected result is in view.
    fn ssr_reveal_selected(&mut self) {
        let s = &self.search.ssr;
        let Some((fi, mi)) = s.flat(s.selected) else { return };
        let items = s.items();
        let Some(row) = items.iter().position(|it| *it == Item::Match(fi, mi)) else { return };
        // The list starts about a third of the way down the sidebar; rows
        // are about 40 px (header + a line or two, or before/after lines).
        let h = self.renderer.as_ref().map(|r| r.window_dims().1).unwrap_or(900.0);
        let per = if s.has_template() { 56.0 } else { 28.0 };
        let visible = (((h - 330.0) / per).floor() as usize).max(2);
        let s = &mut self.search.ssr;
        if row < s.scroll + 1 {
            s.scroll = row.saturating_sub(1);
        } else if row >= s.scroll + visible {
            s.scroll = row + 1 - visible;
        }
    }

    pub(crate) fn ssr_click(&mut self, hit: SsrHit) {
        match hit {
            SsrHit::Mode => self.ssr_toggle_mode(),
            SsrHit::Unread => self.search.ssr.show_unread = !self.search.ssr.show_unread,
            SsrHit::Focus(f) => {
                self.search_focused = true;
                self.git_panel.focused = false;
                self.search.ssr.focus = f;
            }
            SsrHit::Relation(i) => {
                let s = &mut self.search.ssr;
                s.relation = Relation::ALL[(i as usize).min(3)];
                s.focus = SsrFocus::Constraint;
                self.search_focused = true;
                if !s.constraint.trim().is_empty() {
                    self.ssr_search_now();
                }
            }
            SsrHit::Lang(f) => {
                self.search.ssr.family = f;
                self.ssr_search_now();
            }
            SsrHit::Example(i) => self.ssr_example(i as usize),
            SsrHit::Open(fi, mi) => {
                self.search.ssr.selected = self.search.ssr.flat_of(fi as usize, mi as usize);
                self.ssr_open_match(fi as usize, mi as usize, true);
            }
            SsrHit::Apply(fi, mi) => {
                if self.search.ssr.can_replace() {
                    self.ssr_apply_file(fi as usize, Some(mi as usize));
                }
            }
            SsrHit::Skip(fi, mi) => {
                let s = &mut self.search.ssr;
                s.toggle_skip(fi as usize, mi as usize);
                s.confirm = false;
            }
            SsrHit::ApplyFile(fi) => {
                if self.search.ssr.can_replace() {
                    self.ssr_apply_file(fi as usize, None);
                }
            }
            SsrHit::ReplaceAll => {
                let s = &mut self.search.ssr;
                if s.can_replace() {
                    s.confirm = true;
                } else if !s.has_template() {
                    self.toast(ToastKind::Info, "Type a replacement first (the field below the pattern)");
                }
            }
            SsrHit::ConfirmReplace => self.ssr_replace_all(),
            SsrHit::CancelReplace => self.search.ssr.confirm = false,
        }
        self.request_redraw();
    }

    fn ssr_example(&mut self, i: usize) {
        let Some(&(_, pat, rel, cons, tpl, fam)) = ssr::EXAMPLES.get(i) else { return };
        let s = &mut self.search.ssr;
        s.pattern = pat.to_string();
        s.pattern_field = FieldState::at_end(&s.pattern);
        s.relation = rel;
        s.constraint = cons.to_string();
        s.constraint_field = FieldState::at_end(&s.constraint);
        s.template = tpl.to_string();
        s.template_field = FieldState::at_end(&s.template);
        s.family = fam;
        s.focus = SsrFocus::Pattern;
        self.search_focused = true;
        self.ssr_search_now();
    }

    /// Open a result with the match selected. `focus_editor` hands the
    /// keyboard to the editor (a click); Enter keeps it in the field.
    fn ssr_open_match(&mut self, fi: usize, mi: usize, focus_editor: bool) {
        let Some(f) = self.search.ssr.files.get(fi) else { return };
        let Some(m) = f.matches.get(mi) else { return };
        let (path, stamp, fp, start, end, line, col) = (f.path.clone(), f.stamp, f.fp, m.start, m.end, m.line, m.col);
        self.record_nav();
        self.open_file(path.clone());
        if self.active_file().path != path {
            return;
        }
        let text = self.active_file().editor.buffer.text();
        let same = match stamp {
            Stamp::Buffer(v) => self.active_file().editor.buffer.version() == v || ssr::fingerprint(&text) == fp,
            Stamp::Disk => ssr::fingerprint(&text) == fp,
        };
        if same {
            let at = chars_at(&text, &[start, end]);
            let ed = &mut self.active_file_mut().editor;
            ed.set_selection(ide_buffer::selection::Selection::new(at[0], at[1]));
            ed.reveal_cursor();
        } else {
            self.goto_line_col(line, col);
        }
        if focus_editor {
            self.search_focused = false;
        }
        self.request_redraw();
    }

    /// Apply the matches of file `fi` (just `only`, or all not skipped).
    /// Open buffers are edited through the editor (one undo step); other
    /// files are rewritten on disk. Returns how many matches changed.
    fn ssr_apply_file(&mut self, fi: usize, only: Option<usize>) -> Option<usize> {
        let on_disk = self.search.ssr.files.get(fi).is_some_and(|f| !self.files.iter().any(|o| o.path == f.path && o.is_doc()));
        match self.ssr_apply_inner(fi, only) {
            Ok(n) => {
                let path = self.search.ssr.files[fi].path.clone();
                if on_disk && n > 0 {
                    let what = self.ssr_timeline_label();
                    self.timeline_ide_wrote(&what, std::slice::from_ref(&path));
                }
                self.search.ssr.files[fi].stale = true;
                let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                self.search.ssr.notice = Some(format!("Replaced {n} match{} in {name}", if n == 1 { "" } else { "es" }));
                self.ssr_rescan(path);
                if let Some(g) = self.git.as_ref() {
                    g.refresh();
                }
                Some(n)
            }
            Err(e) => {
                self.toast(ToastKind::Error, e);
                self.ssr_search_now();
                None
            }
        }
    }

    fn ssr_apply_inner(&mut self, fi: usize, only: Option<usize>) -> Result<usize, String> {
        let s = &self.search.ssr;
        let Some(f) = s.files.get(fi) else { return Err("That result is gone".into()) };
        let name = f.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        if f.stale {
            return Err(format!("{name} changed; searching again"));
        }
        let segs = ssr::parse_template(&s.template);
        let skipped = f.skipped.clone();
        let active = |j: usize| match only {
            Some(o) => j == o,
            None => !skipped.get(j).copied().unwrap_or(false),
        };
        let rw = ssr::Rewrite { matches: &f.matches, segs: &segs, strip_semi: f.strip_semi, active: &active };
        let edits = rw.edits();
        if edits.is_empty() {
            return Ok(0);
        }
        let count = (0..f.matches.len()).filter(|&j| active(j)).count();
        let (path, stamp, fp) = (f.path.clone(), f.stamp, f.fp);
        if let Some(idx) = self.files.iter().position(|o| o.path == path && o.is_doc()) {
            let text = self.files[idx].editor.buffer.text();
            let same = match stamp {
                Stamp::Buffer(v) => self.files[idx].editor.buffer.version() == v,
                Stamp::Disk => ssr::fingerprint(&text) == fp,
            };
            if !same {
                return Err(format!("{name} changed since the search; searching again"));
            }
            let mut offs: Vec<usize> = edits.iter().flat_map(|(a, b, _)| [*a, *b]).collect();
            offs.sort_unstable();
            let chars = chars_at(&text, &offs);
            let to_char = |b: usize| chars[offs.binary_search(&b).unwrap_or(0)];
            let buf = &mut self.files[idx].editor.buffer;
            buf.begin_transaction();
            for (a, b, r) in edits.iter().rev() {
                buf.replace(to_char(*a), to_char(*b), r);
            }
            buf.end_transaction();
            let first = to_char(edits[0].0);
            if only.is_some() {
                self.files[idx].editor.move_cursor_to(first);
            } else {
                let len = self.files[idx].editor.buffer.len_chars();
                let head = self.files[idx].editor.buffer.selections.primary().head.min(len);
                self.files[idx].editor.move_cursor_to(head);
            }
            if idx == self.active_idx {
                self.sync_lsp_after_edit();
            }
            // The rescan that follows covers this edit.
            let v = self.files[idx].editor.buffer.version();
            if let Some(w) = self.search.ssr.watched.iter_mut().find(|(p, _)| *p == path) {
                w.1 = v;
            }
        } else {
            let content = std::fs::read_to_string(&path).map_err(|e| format!("Could not read {name}: {e}"))?;
            if ssr::fingerprint(&content) != fp {
                return Err(format!("{name} changed on disk since the search; searching again"));
            }
            let out = ssr::apply_edits(&content, &edits);
            std::fs::write(&path, &out).map_err(|e| format!("Could not write {name}: {e}"))?;
        }
        Ok(count)
    }

    /// Replace every match not skipped (after the confirmation).
    fn ssr_replace_all(&mut self) {
        self.search.ssr.confirm = false;
        if !self.search.ssr.can_replace() {
            return;
        }
        let (mut total, mut files, mut failed) = (0usize, 0usize, Vec::new());
        let mut written = Vec::new();
        for fi in 0..self.search.ssr.files.len() {
            if self.search.ssr.files[fi].skipped.iter().all(|k| *k) {
                continue;
            }
            let path = self.search.ssr.files[fi].path.clone();
            let on_disk = !self.files.iter().any(|o| o.path == path && o.is_doc());
            match self.ssr_apply_inner(fi, None) {
                Ok(0) => {}
                Ok(n) => {
                    total += n;
                    files += 1;
                    if on_disk {
                        written.push(path);
                    }
                }
                Err(e) => failed.push(e),
            }
        }
        // Files rewritten on disk can't be undone with ⌘Z: the Timeline
        // has them, as the editor's change (not an outside one).
        let what = self.ssr_timeline_label();
        self.timeline_ide_wrote(&what, &written);
        let msg = format!("Replaced {total} match{} in {files} file{}", if total == 1 { "" } else { "es" }, if files == 1 { "" } else { "s" });
        if failed.is_empty() {
            self.toast(ToastKind::Success, msg.clone());
        } else {
            self.toast(ToastKind::Error, format!("{msg}; {} left alone: {}", failed.len(), failed[0]));
        }
        self.ssr_search_now();
        self.search.ssr.notice = Some(msg);
        if let Some(g) = self.git.as_ref() {
            g.refresh();
        }
        self.request_redraw();
    }

    /// What a structural replacement did, for the Timeline.
    fn ssr_timeline_label(&self) -> String {
        let s = &self.search.ssr;
        let one = |t: &str| t.split_whitespace().collect::<Vec<_>>().join(" ");
        format!("Structural replace: {} → {}", one(&s.pattern), one(&s.template))
    }

    /// Wheel over the structural results: scroll them by rows.
    pub(crate) fn ssr_wheel(&mut self, delta: MouseScrollDelta) -> bool {
        if !(self.sidebar_visible && self.sidebar_view == SidebarView::Search && self.search.ssr.active) {
            return false;
        }
        let over = match (self.mouse_pos, self.renderer.as_ref()) {
            (Some((mx, _)), Some(r)) => mx >= renderer_activity_w() && mx < r.sidebar_w,
            _ => false,
        };
        if !over {
            return false;
        }
        let rows = match delta {
            MouseScrollDelta::LineDelta(_, dy) => -(dy.round() as i32) * 2,
            MouseScrollDelta::PixelDelta(p) => -self.scroll.add_pixels(p.y as f32),
        };
        let s = &mut self.search.ssr;
        let n = s.items().len();
        s.scroll = (s.scroll as i64 + rows as i64).clamp(0, n.saturating_sub(1) as i64) as usize;
        self.request_redraw();
        true
    }

    /// `STATE ssr…` lines for the test harness.
    pub(crate) fn ssr_dump(&self) {
        let s = &self.search.ssr;
        let fams = |v: &[Family]| v.iter().map(|f| f.short()).collect::<Vec<_>>().join(",");
        eprintln!(
            "STATE ssr: active={} focus={:?} pattern={:?} rel={:?} constraint={:?} template={:?} family={} searched=[{}] candidates=[{}] error={:?} template_error={:?} searching={} files={} matches={} skipped={} selected={} confirm={} stats={} notice={:?}",
            s.active,
            s.focus,
            s.pattern,
            s.relation.label(),
            s.constraint,
            s.template,
            s.family.map(|f| f.short()).unwrap_or("all"),
            fams(&s.searched),
            fams(&s.candidates),
            s.error,
            s.template_error,
            s.searching,
            s.files.len(),
            s.total(),
            s.skipped_count(),
            s.selected,
            s.confirm,
            s.stats.as_ref().map(|t| format!("{}ms/{}scanned/{}parsed{}", t.ms, t.scanned, t.parsed, if t.truncated { "/truncated" } else { "" })).unwrap_or_else(|| "-".into()),
            s.notice,
        );
        for (rel, why) in s.stats.iter().flat_map(|t| t.unread.iter()) {
            eprintln!("STATE ssr unread: {rel} ({why}) shown={}", s.show_unread);
        }
        let mut shown = 0;
        for (fi, f) in s.files.iter().enumerate() {
            for (mi, m) in f.matches.iter().enumerate() {
                if shown >= 16 {
                    break;
                }
                shown += 1;
                eprintln!(
                    "STATE ssr match {fi}:{mi}: {}:{}:{} {:?}{}{}",
                    f.rel,
                    m.line + 1,
                    m.col + 1,
                    m.text,
                    f.after.get(mi).cloned().flatten().filter(|_| !f.skipped[mi]).map(|a| format!(" => {a:?}")).unwrap_or_default(),
                    if f.skipped[mi] { " (skipped)" } else { "" },
                );
            }
        }
    }

    /// Harness hooks: `cmd ssr:VERB:ARG` (`\n` in ARG is a newline).
    pub(crate) fn ssr_hook(&mut self, rest: &str) {
        let (verb, arg) = rest.split_once(':').unwrap_or((rest, ""));
        let pair = |a: &str| -> Option<(u32, u32)> {
            let (x, y) = a.split_once(':')?;
            Some((x.trim().parse().ok()?, y.trim().parse().ok()?))
        };
        match verb {
            "open" => self.ssr_open(),
            "mode" => {
                if (arg == "on") != self.search.ssr.active {
                    self.ssr_toggle_mode();
                }
            }
            "pattern" | "constraint" | "replace" => {
                let text = unescape(arg);
                let s = &mut self.search.ssr;
                match verb {
                    "pattern" => {
                        s.pattern = text;
                        s.pattern_field = FieldState::at_end(&s.pattern);
                    }
                    "constraint" => {
                        s.constraint = text;
                        s.constraint_field = FieldState::at_end(&s.constraint);
                    }
                    _ => {
                        s.template = text;
                        s.template_field = FieldState::at_end(&s.template);
                    }
                }
                if verb == "replace" {
                    s.refresh_previews();
                } else {
                    self.ssr_search_now();
                }
            }
            "rel" => match Relation::from_name(arg) {
                Some(r) => {
                    let i = Relation::ALL.iter().position(|x| *x == r).unwrap_or(0) as u8;
                    self.ssr_click(SsrHit::Relation(i));
                }
                None => eprintln!("SCRIPT ! unknown relation {arg:?}"),
            },
            "lang" => {
                let f = if arg == "all" { None } else { Family::from_name(arg) };
                self.ssr_click(SsrHit::Lang(f));
            }
            "example" => self.ssr_click(SsrHit::Example(arg.parse().unwrap_or(0))),
            "search" => self.ssr_search_now(),
            "apply" | "skip" | "openmatch" => match pair(arg) {
                Some((f, m)) => self.ssr_click(match verb {
                    "apply" => SsrHit::Apply(f, m),
                    "skip" => SsrHit::Skip(f, m),
                    _ => SsrHit::Open(f, m),
                }),
                None => eprintln!("SCRIPT ! ssr:{verb} wants FILE:MATCH"),
            },
            "applyfile" => self.ssr_click(SsrHit::ApplyFile(arg.parse().unwrap_or(0))),
            "replaceall" => self.ssr_click(SsrHit::ReplaceAll),
            "confirm" => self.ssr_click(SsrHit::ConfirmReplace),
            _ => eprintln!("SCRIPT ! unknown ssr hook {rest:?}"),
        }
        self.request_redraw();
    }
}

fn renderer_activity_w() -> f32 {
    crate::renderer::ACTIVITY_W
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shown_lines_mark_the_match_and_drop_the_indent() {
        let (v, more) = shown_lines("    let x = ", "foo(1)", ";", "    ", 4);
        assert_eq!(more, 0);
        assert_eq!(v, vec![Shown { text: "let x = foo(1);".into(), hl: Some((8, 14)) }]);
        let (v, more) = shown_lines("  ", "a(\n    b,\n  )", "", "  ", 2);
        assert_eq!(more, 1);
        assert_eq!(v[0], Shown { text: "a(".into(), hl: Some((0, 2)) });
        assert_eq!(v[1], Shown { text: "  b,".into(), hl: Some((2, 4)) });
        // Tabs show as two spaces.
        let (v, _) = shown_lines("\t", "x\ty", "", "\t", 4);
        assert_eq!(v[0], Shown { text: "x  y".into(), hl: Some((0, 4)) });
    }

    #[test]
    fn byte_to_char_offsets() {
        let t = "aé😀b";
        assert_eq!(chars_at(t, &[0, 1, 3, 7, 8, 99]), vec![0, 1, 2, 3, 4, 4]);
    }

    #[test]
    fn panel_counts_and_flat_indexes() {
        let mut p = SsrPanel::default();
        let m = ssr::Match { start: 0, end: 1, line: 0, col: 0, end_line: 0, text: "x".into(), indent: String::new(), prefix: String::new(), suffix: String::new(), captures: Vec::new(), stmt: false };
        for (i, n) in [2usize, 3].iter().enumerate() {
            p.files.push(SsrFile {
                path: PathBuf::from(format!("/f{i}")),
                rel: format!("f{i}"),
                order: i,
                lang: Lang::Js,
                strip_semi: false,
                stamp: Stamp::Disk,
                fp: 0,
                matches: vec![m.clone(); *n],
                skipped: vec![false; *n],
                after: vec![None; *n],
                stale: false,
            });
        }
        p.files[1].skipped[0] = true;
        assert_eq!((p.total(), p.skipped_count(), p.active_count(), p.active_files()), (5, 1, 4, 2));
        assert_eq!(p.flat(3), Some((1, 1)));
        assert_eq!(p.flat_of(1, 1), 3);
        assert_eq!(p.items().len(), 7);
        assert_eq!(p.items()[2], Item::Match(0, 1));
    }
}
