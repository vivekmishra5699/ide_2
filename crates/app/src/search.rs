//! Project text search: the engine behind the Search view (no UI here).
//!
//! A query plus its options (case, whole word, regex, include / exclude
//! globs, ignored files) compiles to one byte regex and a path filter. A
//! search runs on worker threads that take files one at a time in workspace
//! order and stream what they find back in batches; a newer search bumps the
//! shared generation, which stops the old one between files. Open buffers
//! are searched as they are in the editor (unsaved edits included), never
//! their file on disk.
//!
//! Also here: replacement templates (`$1`, `${name}`, `\n`), the per-file
//! replacement list used by project replace and the find bar, and the
//! per-workspace search history kept across restarts.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ide_buffer::ropey::Rope;
use serde::{Deserialize, Serialize};

/// A search stops once matches were found in this many files…
pub const MAX_FILES: usize = 5_000;
/// …or this many matches in all.
pub const MAX_MATCHES: usize = 10_000;
/// Files larger than this are not searched (bundles, data dumps).
pub const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;
/// How often a worker sends what it found so far.
const FLUSH_EVERY: Duration = Duration::from_millis(40);
/// A shown line is cut to about this many bytes around its match.
const SNIPPET_BYTES: usize = 240;

/// What a query means beyond its text.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Options {
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub regex: bool,
    /// Comma-separated globs; empty = every file.
    pub include: String,
    pub exclude: String,
    /// Search files `.gitignore` leaves out too.
    pub include_ignored: bool,
    /// Without the case toggle, a query with a capital letter matches case.
    pub smart_case: bool,
}

impl Options {
    /// Whether the query is matched with case, after smart case.
    pub fn effective_case(&self, query: &str) -> bool {
        self.case_sensitive || (self.smart_case && query.chars().any(|c| c.is_uppercase()))
    }
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// The regex source for `query` under `opts` (without flags).
fn pattern(query: &str, opts: &Options) -> String {
    let mut pat = if opts.regex { query.to_string() } else { regex::escape(query) };
    if opts.whole_word {
        if opts.regex {
            pat = format!(r"\b(?:{pat})\b");
        } else {
            // A boundary only where the query has a word character: `.foo`
            // still finds `x.foo`, `foo(` finds `foo(`.
            let first = query.chars().next().is_some_and(is_word_char);
            let last = query.chars().last().is_some_and(is_word_char);
            pat = format!("{}{pat}{}", if first { r"\b" } else { "" }, if last { r"\b" } else { "" });
        }
    }
    pat
}

/// The regex crate's error in words, without its multi-line layout.
pub fn regex_error_message(e: &regex::Error) -> String {
    match e {
        regex::Error::Syntax(s) => {
            let why = s.lines().rev().find_map(|l| l.trim().strip_prefix("error:")).map(str::trim).unwrap_or("syntax error");
            format!("Invalid regular expression: {why}")
        }
        regex::Error::CompiledTooBig(_) => "The regular expression is too large".to_string(),
        _ => "Invalid regular expression".to_string(),
    }
}

/// Compile `query` for searching bytes (files on disk, buffers).
pub fn compile(query: &str, opts: &Options) -> Result<regex::bytes::Regex, String> {
    regex::bytes::RegexBuilder::new(&pattern(query, opts))
        .case_insensitive(!opts.effective_case(query))
        .multi_line(true)
        .crlf(true)
        .build()
        .map_err(|e| regex_error_message(&e))
}

/// Compile `query` for text (replacement with capture groups).
pub fn compile_str(query: &str, opts: &Options) -> Result<regex::Regex, String> {
    regex::RegexBuilder::new(&pattern(query, opts))
        .case_insensitive(!opts.effective_case(query))
        .multi_line(true)
        .crlf(true)
        .build()
        .map_err(|e| regex_error_message(&e))
}

// ---------------------------------------------------------------------------
// Paths
// ---------------------------------------------------------------------------

/// Include / exclude globs, matched against workspace-relative paths with
/// `/` separators.
///
/// Each comma-separated entry matches anywhere in the tree (`*.rs`,
/// `tests`, `src/ui`) unless it starts with `./` or `/`, which anchors it at
/// the workspace root (`./crates/app`). A folder entry covers everything in
/// it.
#[derive(Clone, Debug, Default)]
pub struct PathFilter {
    include: Option<globset::GlobSet>,
    exclude: Option<globset::GlobSet>,
}

fn glob_set(list: &str, what: &str) -> Result<Option<globset::GlobSet>, String> {
    let mut b = globset::GlobSetBuilder::new();
    let mut any = false;
    for raw in list.split(',') {
        let p = raw.trim();
        if p.is_empty() {
            continue;
        }
        let p = p.replace('\\', "/");
        let p = p.trim_end_matches('/');
        let base = if let Some(rest) = p.strip_prefix("./").or_else(|| p.strip_prefix('/')) {
            rest.to_string()
        } else if p.starts_with("**") {
            p.to_string()
        } else {
            format!("**/{p}")
        };
        if base.is_empty() || base == "**/" {
            continue;
        }
        for g in [base.clone(), format!("{base}/**")] {
            let glob = globset::GlobBuilder::new(&g).literal_separator(true).build().map_err(|e| {
                let why = e.kind().to_string();
                format!("Invalid {what} pattern “{p}”: {}", why.split(';').next().unwrap_or(&why))
            })?;
            b.add(glob);
        }
        any = true;
    }
    if !any {
        return Ok(None);
    }
    b.build().map(Some).map_err(|e| format!("Invalid {what} pattern: {e}"))
}

impl PathFilter {
    pub fn new(include: &str, exclude: &str) -> Result<Self, String> {
        Ok(PathFilter { include: glob_set(include, "include")?, exclude: glob_set(exclude, "exclude")? })
    }

    pub fn is_empty(&self) -> bool {
        self.include.is_none() && self.exclude.is_none()
    }

    /// Whether the file at workspace-relative `rel` is searched.
    pub fn matches(&self, rel: &str) -> bool {
        if let Some(inc) = &self.include {
            if !inc.is_match(rel) {
                return false;
            }
        }
        if let Some(exc) = &self.exclude {
            if exc.is_match(rel) {
                return false;
            }
        }
        true
    }
}

/// Workspace-relative path with `/` separators.
/// A path written into an include / exclude field so that it means just
/// that path: glob characters in it (`app/[slug]`, a Next.js route) are
/// put in classes of one, as VS Code's Find in Folder does.
pub fn escape_glob(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for c in path.chars() {
        if matches!(c, '*' | '?' | '[' | ']' | '{' | '}') {
            out.push('[');
            out.push(c);
            out.push(']');
        } else {
            out.push(c);
        }
    }
    out
}

pub fn rel_path(root: &Path, p: &Path) -> String {
    let r = p.strip_prefix(root).unwrap_or(p).to_string_lossy();
    if std::path::MAIN_SEPARATOR == '/' {
        r.into_owned()
    } else {
        r.replace(std::path::MAIN_SEPARATOR, "/")
    }
}

/// Every file under `root`, ignore files or not (version-control folders
/// aside), sorted. Stops early when `live` turns false.
pub fn walk_all(root: &Path, skip_name: fn(&str) -> bool, live: &(dyn Fn() -> bool + Sync)) -> Vec<PathBuf> {
    let out = parking_lot::Mutex::new(Vec::<PathBuf>::new());
    let mut b = ignore::WalkBuilder::new(root);
    b.hidden(false)
        .git_ignore(false)
        .git_global(false)
        .git_exclude(false)
        .ignore(false)
        .parents(false)
        .require_git(false)
        .follow_links(false)
        .threads(std::thread::available_parallelism().map(|n| n.get().min(8)).unwrap_or(4))
        .filter_entry(|e| !matches!(e.file_name().to_str(), Some(".git" | ".svn" | ".hg" | ".jj" | ".DS_Store")));
    b.build_parallel().run(|| {
        let out = &out;
        Box::new(move |entry| {
            if !live() {
                return ignore::WalkState::Quit;
            }
            let Ok(entry) = entry else { return ignore::WalkState::Continue };
            if !entry.file_type().is_some_and(|t| t.is_file()) {
                return ignore::WalkState::Continue;
            }
            if entry.file_name().to_str().is_none_or(skip_name) {
                return ignore::WalkState::Continue;
            }
            let mut v = out.lock();
            if v.len() < crate::scan::MAX_WORKSPACE_FILES {
                v.push(entry.into_path());
            }
            ignore::WalkState::Continue
        })
    });
    let mut v = out.into_inner();
    v.sort_unstable();
    v
}

// ---------------------------------------------------------------------------
// Matches
// ---------------------------------------------------------------------------

/// One match, as listed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LineMatch {
    /// 0-based line and char column of the match start.
    pub line: u32,
    pub col: u32,
    /// Length of the whole match in chars (it may run over several lines).
    pub len: u32,
    /// The line around the match (leading indentation dropped; `…` where
    /// a long line was cut).
    pub text: String,
    /// The match within `text`, in chars (cut at the line's end).
    pub hl: (u32, u32),
}

/// The matches in one file.
#[derive(Clone, Debug)]
pub struct FileMatches {
    pub path: PathBuf,
    /// Shown path, relative to the workspace.
    pub rel: String,
    /// Position in the searched file list (results stay in that order).
    pub order: usize,
    pub matches: Vec<LineMatch>,
    /// The open buffer's version the matches were found in (`None`: the
    /// file on disk).
    pub version: Option<u64>,
}

/// Byte position `at` moved back onto a char boundary.
fn floor_boundary(s: &str, mut at: usize) -> usize {
    at = at.min(s.len());
    while at > 0 && !s.is_char_boundary(at) {
        at -= 1;
    }
    at
}

fn ceil_boundary(s: &str, mut at: usize) -> usize {
    at = at.min(s.len());
    while at < s.len() && !s.is_char_boundary(at) {
        at += 1;
    }
    at
}

/// The shown text for a match at bytes `[a, b)` of the line `line` (which
/// has no line break), and the match within it in chars.
fn snippet(line: &str, a: usize, b: usize) -> (String, (u32, u32)) {
    let b = b.min(line.len());
    let indent = line.len() - line.trim_start().len();
    // Long lines: start shortly before the match, end a little after.
    let (start, cut_left) = if a > indent + 60 { (floor_boundary(line, a - 40), true) } else { (indent.min(a), false) };
    let end = ceil_boundary(line, start + SNIPPET_BYTES).max(ceil_boundary(line, b));
    let end = end.min(ceil_boundary(line, b.max(start) + SNIPPET_BYTES));
    let mut text = String::with_capacity(end - start + 6);
    if cut_left {
        text.push('…');
    }
    text.push_str(&line[start..end]);
    if end < line.len() {
        text.push('…');
    }
    let off = cut_left as u32;
    let ha = line[start..a.max(start)].chars().count() as u32 + off;
    let hb = ha + line[a.max(start)..b.max(a).min(end)].chars().count() as u32;
    (text, (ha, hb))
}

/// Every match of `re` in `content`, at most `room`; and whether more were
/// left out.
pub fn find_in_text(content: &str, re: &regex::bytes::Regex, room: usize) -> (Vec<LineMatch>, bool) {
    let bytes = content.as_bytes();
    let mut out = Vec::new();
    // Line number and start of the line holding the previous match, counted
    // along as matches come in order.
    let (mut line_no, mut line_start, mut counted_to) = (0u32, 0usize, 0usize);
    // The previous match's start and column, for matches on the same line.
    let mut prev: Option<(usize, u32)> = None;
    for m in re.find_iter(bytes) {
        let (a, b) = (m.start(), m.end());
        if a == b {
            // Empty matches (`^`, `x*`) are not results.
            continue;
        }
        if !content.is_char_boundary(a) || !content.is_char_boundary(b) {
            continue;
        }
        if out.len() >= room {
            return (out, true);
        }
        let newlines = bytes[counted_to..a].iter().filter(|&&c| c == b'\n').count() as u32;
        if newlines > 0 {
            line_no += newlines;
            line_start = counted_to + content[counted_to..a].rfind('\n').map(|i| i + 1).unwrap_or(0);
            prev = None;
        }
        counted_to = a;
        let col = match prev {
            Some((pa, pc)) if pa >= line_start => pc + content[pa..a].chars().count() as u32,
            _ => content[line_start..a].chars().count() as u32,
        };
        prev = Some((a, col));
        let line_end = content[a..].find('\n').map(|i| a + i).unwrap_or(content.len());
        let line = content[line_start..line_end].trim_end_matches('\r');
        let (text, hl) = snippet(line, a - line_start, b.min(line_start + line.len()) - line_start);
        out.push(LineMatch { line: line_no, col, len: content[a..b].chars().count() as u32, text, hl });
    }
    (out, false)
}

// ---------------------------------------------------------------------------
// The background search
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default)]
pub struct Stats {
    pub ms: u64,
    /// Files looked at (after the include / exclude filter).
    pub files_searched: usize,
    /// The search stopped at `MAX_FILES` / `MAX_MATCHES` (or a file's
    /// matches were cut at the latter).
    pub truncated: bool,
    /// It was the file limit that stopped it.
    pub files_limit: bool,
    /// Files over `MAX_FILE_BYTES`, not searched.
    pub too_large: usize,
}

#[derive(Clone, Debug)]
pub enum SearchEvent {
    Batch { generation: u64, files: Vec<FileMatches> },
    Done { generation: u64, stats: Stats },
}

/// One search, handed to a worker thread.
pub struct Job {
    pub query: String,
    pub opts: Options,
    pub root: PathBuf,
    /// The workspace's files (`.gitignore` honoured); with
    /// `opts.include_ignored` the tree is walked again instead.
    pub files: Arc<Vec<PathBuf>>,
    /// Open documents: their text in the editor and its version.
    pub open: HashMap<PathBuf, (Rope, u64)>,
    pub generation: u64,
    pub cancel: Arc<AtomicU64>,
    /// Names never searched (binary formats).
    pub skip_name: fn(&str) -> bool,
}

/// Run `job`, sending batches and a final `Done` through `send` (nothing
/// once a newer search started). The query must compile.
pub fn run_job(job: Job, send: impl Fn(SearchEvent) + Sync) {
    let t0 = Instant::now();
    let generation = job.generation;
    let live = || job.cancel.load(Ordering::Relaxed) == generation;
    let Ok(re) = compile(&job.query, &job.opts) else { return };
    let Ok(filter) = PathFilter::new(&job.opts.include, &job.opts.exclude) else { return };
    let walked;
    let all: &[PathBuf] = if job.opts.include_ignored {
        walked = walk_all(&job.root, job.skip_name, &live);
        &walked
    } else {
        &job.files
    };
    if !live() {
        return;
    }
    // (index in `all`, relative path) of each file searched.
    let todo: Vec<(usize, String)> = all
        .iter()
        .enumerate()
        .filter_map(|(i, p)| {
            let rel = rel_path(&job.root, p);
            (filter.is_empty() || filter.matches(&rel)).then_some((i, rel))
        })
        .collect();
    let next = AtomicUsize::new(0);
    let found = AtomicUsize::new(0);
    let found_files = AtomicUsize::new(0);
    let cut = AtomicBool::new(false);
    let too_large = AtomicUsize::new(0);
    // What was sent (the counters above include what the cap dropped).
    let kept = AtomicUsize::new(0);
    let kept_files = AtomicUsize::new(0);
    let threads = std::thread::available_parallelism().map(|n| n.get().min(8)).unwrap_or(4);
    std::thread::scope(|sc| {
        for _ in 0..threads {
            sc.spawn(|| {
                let mut batch: Vec<FileMatches> = Vec::new();
                let mut flushed = Instant::now();
                loop {
                    if !live() {
                        return;
                    }
                    if found.load(Ordering::Relaxed) >= MAX_MATCHES || found_files.load(Ordering::Relaxed) >= MAX_FILES {
                        if next.load(Ordering::Relaxed) < todo.len() {
                            cut.store(true, Ordering::Relaxed);
                        }
                        break;
                    }
                    let k = next.fetch_add(1, Ordering::Relaxed);
                    let Some((idx, rel)) = todo.get(k) else { break };
                    let path = &all[*idx];
                    let room = MAX_MATCHES.saturating_sub(found.load(Ordering::Relaxed)).max(1);
                    let (matches, more, version) = match job.open.get(path) {
                        Some((rope, v)) => {
                            let text = rope.to_string();
                            let (m, more) = find_in_text(&text, &re, room);
                            (m, more, Some(*v))
                        }
                        None => match search_disk_file(path, &re, room) {
                            DiskResult::Found(m, more) => (m, more, None),
                            DiskResult::TooLarge => {
                                too_large.fetch_add(1, Ordering::Relaxed);
                                continue;
                            }
                            DiskResult::Nothing => continue,
                        },
                    };
                    if more {
                        cut.store(true, Ordering::Relaxed);
                    }
                    if matches.is_empty() {
                        continue;
                    }
                    let mut matches = matches;
                    // Several threads may pass the cap at once: what each
                    // adds is counted, and what lies past the cap dropped.
                    if found_files.fetch_add(1, Ordering::Relaxed) >= MAX_FILES {
                        cut.store(true, Ordering::Relaxed);
                        continue;
                    }
                    let before = found.fetch_add(matches.len(), Ordering::Relaxed);
                    if before >= MAX_MATCHES {
                        cut.store(true, Ordering::Relaxed);
                        continue;
                    }
                    if before + matches.len() > MAX_MATCHES {
                        matches.truncate(MAX_MATCHES - before);
                        cut.store(true, Ordering::Relaxed);
                    }
                    kept.fetch_add(matches.len(), Ordering::Relaxed);
                    kept_files.fetch_add(1, Ordering::Relaxed);
                    batch.push(FileMatches { path: path.clone(), rel: rel.clone(), order: *idx, matches, version });
                    if flushed.elapsed() >= FLUSH_EVERY && live() {
                        send(SearchEvent::Batch { generation, files: std::mem::take(&mut batch) });
                        flushed = Instant::now();
                    }
                }
                if !batch.is_empty() && live() {
                    send(SearchEvent::Batch { generation, files: batch });
                }
            });
        }
    });
    if !live() {
        return;
    }
    let stats = Stats {
        ms: t0.elapsed().as_millis() as u64,
        files_searched: todo.len(),
        truncated: cut.load(Ordering::Relaxed),
        files_limit: found_files.load(Ordering::Relaxed) >= MAX_FILES,
        too_large: too_large.load(Ordering::Relaxed),
    };
    tracing::info!(
        "search {:?}: {} results in {} files in {:.1} ms over {} files",
        job.query,
        kept.load(Ordering::Relaxed),
        kept_files.load(Ordering::Relaxed),
        t0.elapsed().as_secs_f64() * 1e3,
        todo.len()
    );
    send(SearchEvent::Done { generation, stats });
}

enum DiskResult {
    Found(Vec<LineMatch>, bool),
    TooLarge,
    Nothing,
}

fn search_disk_file(path: &Path, re: &regex::bytes::Regex, room: usize) -> DiskResult {
    if crate::imgdecode::is_image_path(path) {
        return DiskResult::Nothing;
    }
    // One open, then the size from the open file.
    let Ok(mut file) = std::fs::File::open(path) else { return DiskResult::Nothing };
    let len = match file.metadata() {
        Ok(m) if m.len() <= MAX_FILE_BYTES => m.len() as usize,
        Ok(_) => return DiskResult::TooLarge,
        Err(_) => return DiskResult::Nothing,
    };
    let mut bytes = Vec::with_capacity(len);
    if std::io::Read::read_to_end(&mut file, &mut bytes).is_err() {
        return DiskResult::Nothing;
    }
    // The whole file at once (the literal prefilter finds candidates at
    // memory speed); lines are only worked out around matches.
    if !re.is_match(&bytes) {
        return DiskResult::Nothing;
    }
    // Not UTF-8, or a NUL byte: not text.
    let Ok(content) = std::str::from_utf8(&bytes) else { return DiskResult::Nothing };
    if content.as_bytes().contains(&0) {
        return DiskResult::Nothing;
    }
    let (m, more) = find_in_text(content, re, room);
    DiskResult::Found(m, more)
}

/// Search one open document again (it was edited while its results were
/// shown).
pub fn search_one(text: &str, query: &str, opts: &Options) -> Vec<LineMatch> {
    match compile(query, opts) {
        Ok(re) => find_in_text(text, &re, MAX_MATCHES).0,
        Err(_) => Vec::new(),
    }
}

// ---------------------------------------------------------------------------
// Replacement
// ---------------------------------------------------------------------------

/// `\n`, `\t` and `\\` in a regex replacement become the characters.
pub fn unescape(template: &str) -> String {
    let mut out = String::with_capacity(template.len());
    let mut it = template.chars().peekable();
    while let Some(c) = it.next() {
        if c == '\\' {
            match it.peek() {
                Some('n') => {
                    out.push('\n');
                    it.next();
                }
                Some('t') => {
                    out.push('\t');
                    it.next();
                }
                Some('\\') => {
                    out.push('\\');
                    it.next();
                }
                _ => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// The replacement for one match: `$1`…`$99`, `$0` / `$&` (the whole
/// match), `${name}` / `${1}`, `$name` for a named group, `$$` for a `$`.
/// A reference to a group that does not exist is kept as typed. (The regex
/// crate's own `expand` reads `$1a` as a group named `1a`.)
pub fn expand(template: &str, caps: &regex::Captures, names: &[Option<&str>]) -> String {
    let group = |i: usize| -> Option<&str> { caps.get(i).map(|m| m.as_str()).or(if i < caps.len() { Some("") } else { None }) };
    let named = |n: &str| -> Option<&str> {
        if names.iter().any(|x| *x == Some(n)) {
            Some(caps.name(n).map(|m| m.as_str()).unwrap_or(""))
        } else {
            None
        }
    };
    let b = template.as_bytes();
    let mut out = String::with_capacity(template.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'$' || i + 1 >= b.len() {
            let ch_end = ceil_boundary(template, i + 1);
            out.push_str(&template[i..ch_end]);
            i = ch_end;
            continue;
        }
        let rest = &template[i + 1..];
        let c = b[i + 1];
        if c == b'$' {
            out.push('$');
            i += 2;
        } else if c == b'&' {
            out.push_str(group(0).unwrap_or(""));
            i += 2;
        } else if c.is_ascii_digit() {
            // Up to two digits, if the group exists (`$12` with 3 groups is
            // `$1` then `2`).
            let two = rest.len() >= 2 && rest.as_bytes()[1].is_ascii_digit();
            let n2 = if two { rest[..2].parse::<usize>().ok() } else { None };
            match n2.filter(|n| *n < caps.len()) {
                Some(n) => {
                    out.push_str(group(n).unwrap_or(""));
                    i += 3;
                }
                None => {
                    let n = (c - b'0') as usize;
                    match group(n) {
                        Some(s) => out.push_str(s),
                        None => out.push_str(&template[i..i + 2]),
                    }
                    i += 2;
                }
            }
        } else if c == b'{' {
            match rest.find('}') {
                Some(close) => {
                    let name = &rest[1..close];
                    let val = match name.parse::<usize>() {
                        Ok(n) => group(n),
                        Err(_) => named(name),
                    };
                    match val {
                        Some(s) => out.push_str(s),
                        None => out.push_str(&template[i..i + 2 + close]),
                    }
                    i += 2 + close;
                }
                None => {
                    out.push('$');
                    i += 1;
                }
            }
        } else if c.is_ascii_alphabetic() || c == b'_' {
            let len = rest.bytes().take_while(|x| x.is_ascii_alphanumeric() || *x == b'_').count();
            let name = &rest[..len];
            match named(name) {
                Some(s) => out.push_str(s),
                None => out.push_str(&template[i..i + 1 + len]),
            }
            i += 1 + len;
        } else {
            out.push('$');
            i += 1;
        }
    }
    out
}

/// Every match of `query` in `text` with what replaces it, as byte ranges.
/// In regex mode the template's `$1` / `${name}` / `\n` are expanded per
/// match; otherwise it is inserted as typed.
pub fn replacements(text: &str, query: &str, opts: &Options, template: &str) -> Result<Vec<(usize, usize, String)>, String> {
    if query.is_empty() {
        return Ok(Vec::new());
    }
    let re = compile_str(query, opts)?;
    let mut out = Vec::new();
    if opts.regex {
        let tpl = unescape(template);
        let names: Vec<Option<&str>> = re.capture_names().collect();
        for caps in re.captures_iter(text) {
            let m = caps.get(0).expect("group 0");
            if m.start() == m.end() {
                continue;
            }
            out.push((m.start(), m.end(), expand(&tpl, &caps, &names)));
        }
    } else {
        for m in re.find_iter(text) {
            if m.start() < m.end() {
                out.push((m.start(), m.end(), template.to_string()));
            }
        }
    }
    Ok(out)
}

/// (line, char column) of each byte offset in `starts` (ascending).
pub fn line_cols(text: &str, starts: &[usize]) -> Vec<(u32, u32)> {
    let mut out = Vec::with_capacity(starts.len());
    let (mut line, mut line_start, mut at) = (0u32, 0usize, 0usize);
    for &s in starts {
        let s = s.min(text.len());
        if s < at {
            // Not ascending: count from the top.
            line = 0;
            line_start = 0;
            at = 0;
        }
        for (i, c) in text[at..s].char_indices() {
            if c == '\n' {
                line += 1;
                line_start = at + i + 1;
            }
        }
        at = s;
        out.push((line, text[line_start..s].chars().count() as u32));
    }
    out
}

/// Byte offsets (ascending) → char offsets, in one pass.
pub fn chars_at(text: &str, bytes: &[usize]) -> Vec<usize> {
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

/// `text` with the byte-range edits (ascending, not overlapping) applied.
pub fn apply(text: &str, edits: &[(usize, usize, String)]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut pos = 0;
    for (a, b, r) in edits {
        out.push_str(&text[pos..*a]);
        out.push_str(r);
        pos = *b;
    }
    out.push_str(&text[pos..]);
    out
}

// ---------------------------------------------------------------------------
// History
// ---------------------------------------------------------------------------

/// Which input a history list belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HistKind {
    Query,
    Replace,
    Include,
    Exclude,
    /// The in-file find bar.
    Find,
}

impl HistKind {
    fn key(self) -> &'static str {
        match self {
            HistKind::Query => "query",
            HistKind::Replace => "replace",
            HistKind::Include => "include",
            HistKind::Exclude => "exclude",
            HistKind::Find => "find",
        }
    }
}

const HISTORY_MAX: usize = 50;

/// Earlier queries of one workspace, oldest first, kept in
/// `<config>/search-history.json` (one entry per workspace).
#[derive(Clone, Debug, Default)]
pub struct History {
    /// The workspace these lists belong to.
    root: Option<PathBuf>,
    lists: HashMap<String, Vec<String>>,
}

#[derive(Serialize, Deserialize, Default)]
struct HistoryFile {
    #[serde(default)]
    workspaces: HashMap<String, HashMap<String, Vec<String>>>,
}

fn history_path() -> PathBuf {
    crate::settings::config_dir().join("search-history.json")
}

fn read_history_file() -> HistoryFile {
    std::fs::read_to_string(history_path()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

impl History {
    /// Load the lists of `root` unless they are the ones held.
    pub fn ensure(&mut self, root: &Path) {
        if self.root.as_deref() == Some(root) {
            return;
        }
        let file = read_history_file();
        self.lists = file.workspaces.get(&root.to_string_lossy().to_string()).cloned().unwrap_or_default();
        self.root = Some(root.to_path_buf());
    }

    pub fn list(&self, kind: HistKind) -> &[String] {
        self.lists.get(kind.key()).map(Vec::as_slice).unwrap_or(&[])
    }

    /// Remember `entry` as the newest (moving it up if it was there) and
    /// save. Returns whether anything changed.
    pub fn push(&mut self, root: &Path, kind: HistKind, entry: &str) -> bool {
        if entry.trim().is_empty() {
            return false;
        }
        self.ensure(root);
        let list = self.lists.entry(kind.key().to_string()).or_default();
        if list.last().is_some_and(|l| l == entry) {
            return false;
        }
        list.retain(|e| e != entry);
        list.push(entry.to_string());
        if list.len() > HISTORY_MAX {
            let extra = list.len() - HISTORY_MAX;
            list.drain(..extra);
        }
        self.save(root);
        true
    }

    fn save(&self, root: &Path) {
        let mut file = read_history_file();
        file.workspaces.insert(root.to_string_lossy().to_string(), self.lists.clone());
        // Keep the file from growing without end.
        if file.workspaces.len() > 60 {
            let mut keys: Vec<String> = file.workspaces.keys().cloned().collect();
            keys.sort();
            for k in keys.into_iter().take(file.workspaces.len() - 60) {
                if k != root.to_string_lossy() {
                    file.workspaces.remove(&k);
                }
            }
        }
        let p = history_path();
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        match serde_json::to_string_pretty(&file) {
            Ok(json) => {
                if let Err(e) = std::fs::write(&p, json) {
                    tracing::warn!("search history: could not save: {e}");
                }
            }
            Err(e) => tracing::warn!("search history: {e}"),
        }
    }
}

/// Walking one field's history with ↑ / ↓: where we are, and what was typed
/// before the walk began (↓ past the newest brings it back).
#[derive(Clone, Debug, Default)]
pub struct HistNav {
    pos: Option<usize>,
    draft: String,
}

impl HistNav {
    /// The text to show after ↑ (`older`) or ↓, or `None` to leave the
    /// field alone.
    pub fn step(&mut self, list: &[String], current: &str, older: bool) -> Option<String> {
        if list.is_empty() {
            return None;
        }
        match (self.pos, older) {
            (None, true) => {
                self.draft = current.to_string();
                // Skip the newest entry if it is what the field already says.
                let mut p = list.len() - 1;
                if list[p] == current && p > 0 {
                    p -= 1;
                } else if list[p] == current {
                    return None;
                }
                self.pos = Some(p);
                Some(list[p].clone())
            }
            (Some(p), true) => {
                if p == 0 {
                    return None;
                }
                self.pos = Some(p - 1);
                Some(list[p - 1].clone())
            }
            (None, false) => None,
            (Some(p), false) => {
                if p + 1 < list.len() {
                    self.pos = Some(p + 1);
                    Some(list[p + 1].clone())
                } else {
                    self.pos = None;
                    Some(std::mem::take(&mut self.draft))
                }
            }
        }
    }

    /// The field was edited: the walk is over.
    pub fn reset(&mut self) {
        self.pos = None;
        self.draft.clear();
    }

    pub fn walking(&self) -> bool {
        self.pos.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts() -> Options {
        Options::default()
    }

    fn found(text: &str, q: &str, o: &Options) -> Vec<(u32, u32, u32)> {
        let re = compile(q, o).unwrap();
        find_in_text(text, &re, 1000).0.into_iter().map(|m| (m.line, m.col, m.len)).collect()
    }

    #[test]
    fn literal_is_case_insensitive_by_default_and_escaped() {
        let t = "Foo foo FOO\nf.o fxo\n";
        assert_eq!(found(t, "foo", &opts()), vec![(0, 0, 3), (0, 4, 3), (0, 8, 3)]);
        assert_eq!(found(t, "f.o", &opts()), vec![(1, 0, 3)]);
        let cs = Options { case_sensitive: true, ..opts() };
        assert_eq!(found(t, "Foo", &cs), vec![(0, 0, 3)]);
    }

    #[test]
    fn whole_word_and_regex() {
        let t = "cursor cursors precursor cursor_x .cursor\n";
        let w = Options { whole_word: true, ..opts() };
        assert_eq!(found(t, "cursor", &w), vec![(0, 0, 6), (0, 35, 6)]);
        // A query starting with punctuation still finds the word after it.
        assert_eq!(found(t, ".cursor", &w), vec![(0, 34, 7)]);
        let r = Options { regex: true, ..opts() };
        assert_eq!(found(t, r"cursor\w+", &r).len(), 2);
        assert_eq!(found("a1 b22 c333\n", r"\d{2,}", &r), vec![(0, 4, 2), (0, 8, 3)]);
        // ^ and $ are per line, CRLF included.
        assert_eq!(found("ab\r\nab\r\n", "b$", &r), vec![(0, 1, 1), (1, 1, 1)]);
        assert_eq!(found("ab\nab\n", "^a", &r), vec![(0, 0, 1), (1, 0, 1)]);
    }

    #[test]
    fn smart_case() {
        let o = Options { smart_case: true, ..opts() };
        assert_eq!(found("foo Foo", "foo", &o).len(), 2);
        assert_eq!(found("foo Foo", "Foo", &o).len(), 1);
    }

    #[test]
    fn invalid_regex_is_explained() {
        let r = Options { regex: true, ..opts() };
        let e = compile("(foo", &r).unwrap_err();
        assert!(e.starts_with("Invalid regular expression: unclosed group"), "{e}");
        assert!(!e.contains('\n'));
        assert!(compile("(foo", &opts()).is_ok());
    }

    #[test]
    fn columns_and_lines_with_unicode_and_many_matches_per_line() {
        let t = "é日x x\n\tx\n";
        assert_eq!(found(t, "x", &opts()), vec![(0, 2, 1), (0, 4, 1), (1, 1, 1)]);
        let re = compile("x", &opts()).unwrap();
        let m = find_in_text(t, &re, 10).0;
        // Indentation is dropped from the shown text; the highlight follows.
        assert_eq!(m[2].text, "x");
        assert_eq!(m[2].hl, (0, 1));
        assert_eq!(m[1].text, "é日x x");
        assert_eq!(m[1].hl, (4, 5));
    }

    #[test]
    fn long_lines_are_cut_around_the_match() {
        let line = format!("{}needle{}", "a".repeat(5000), "b".repeat(5000));
        let re = compile("needle", &opts()).unwrap();
        let m = &find_in_text(&line, &re, 10).0[0];
        assert_eq!(m.col, 5000);
        assert!(m.text.starts_with('…') && m.text.ends_with('…'));
        assert!(m.text.len() < 400);
        let hl: String = m.text.chars().skip(m.hl.0 as usize).take((m.hl.1 - m.hl.0) as usize).collect();
        assert_eq!(hl, "needle");
    }

    #[test]
    fn room_caps_the_matches() {
        let re = compile("a", &opts()).unwrap();
        let (m, more) = find_in_text("aaaa", &re, 3);
        assert_eq!(m.len(), 3);
        assert!(more);
        let (m, more) = find_in_text("aaa", &re, 3);
        assert_eq!(m.len(), 3);
        assert!(!more);
    }

    #[test]
    fn multi_line_regex_match_is_listed_on_its_first_line() {
        let r = Options { regex: true, ..opts() };
        let re = compile(r"foo\nbar", &r).unwrap();
        let m = find_in_text("x\nfoo\nbar\n", &re, 10).0;
        assert_eq!(m.len(), 1);
        assert_eq!((m[0].line, m[0].col, m[0].len), (1, 0, 7));
        assert_eq!(m[0].text, "foo");
        assert_eq!(m[0].hl, (0, 3));
    }

    #[test]
    fn globs_include_exclude_and_folders() {
        let f = PathFilter::new("*.rs", "").unwrap();
        assert!(f.matches("src/main.rs"));
        assert!(f.matches("main.rs"));
        assert!(!f.matches("src/main.ts"));
        let f = PathFilter::new("src, *.md", "src/gen").unwrap();
        assert!(f.matches("src/a.ts"));
        assert!(f.matches("crates/x/src/a.ts"));
        assert!(f.matches("README.md"));
        assert!(!f.matches("lib/a.ts"));
        assert!(!f.matches("src/gen/a.ts"));
        // Anchored at the root.
        let f = PathFilter::new("./crates/app", "").unwrap();
        assert!(f.matches("crates/app/src/main.rs"));
        assert!(!f.matches("x/crates/app/src/main.rs"));
        let f = PathFilter::new("", "**/*.test.ts, node_modules").unwrap();
        assert!(!f.matches("a/b.test.ts"));
        assert!(!f.matches("node_modules/x/y.js"));
        assert!(f.matches("a/b.ts"));
        assert!(PathFilter::new(" , ", "").unwrap().is_empty());
        let e = PathFilter::new("src/{a", "").unwrap_err();
        assert!(e.contains("include"), "{e}");
    }

    #[test]
    fn escaped_folder_names_match_only_themselves() {
        let inc = format!("./{}", escape_glob("app/[slug]/{x}*?"));
        let f = PathFilter::new(&inc, "").unwrap();
        assert!(f.matches("app/[slug]/{x}*?/page.js"), "{inc}");
        assert!(!f.matches("app/s/{x}*?/page.js"));
        let f = PathFilter::new(&format!("./{}", escape_glob("app/[slug]")), "").unwrap();
        assert!(f.matches("app/[slug]/page.js"));
        assert!(!f.matches("app/s.js") && !f.matches("app/s/page.js"));
    }

    #[test]
    fn expand_groups_like_vs_code() {
        let re = regex::Regex::new(r"(?P<key>\w+)=(\d+)").unwrap();
        let caps = re.captures("width=42").unwrap();
        let names: Vec<Option<&str>> = re.capture_names().collect();
        assert_eq!(expand("$2:$1", &caps, &names), "42:width");
        // `$1a` is group 1 then `a`, not a group named `1a`.
        assert_eq!(expand("$1a", &caps, &names), "widtha");
        assert_eq!(expand("${key}_${2}", &caps, &names), "width_42");
        assert_eq!(expand("$key!", &caps, &names), "width!");
        assert_eq!(expand("$0 $& $$1", &caps, &names), "width=42 width=42 $1");
        // Groups that do not exist stay as typed.
        assert_eq!(expand("$7 ${nope} $nope", &caps, &names), "$7 ${nope} $nope");
        assert_eq!(expand("é$1é", &caps, &names), "éwidthé");
        assert_eq!(expand("cost $", &caps, &names), "cost $");
    }

    #[test]
    fn replacements_expand_in_regex_mode_only() {
        let r = Options { regex: true, ..opts() };
        let text = "let a = 1;\nlet b = 22;\n";
        let edits = replacements(text, r"let (\w) = (\d+);", &r, r"const $1 = $2;\t// was let").unwrap();
        assert_eq!(apply(text, &edits), "const a = 1;\t// was let\nconst b = 22;\t// was let\n");
        let edits = replacements("a,b", ",", &r, r"\n").unwrap();
        assert_eq!(apply("a,b", &edits), "a\nb");
        // A literal search inserts the text as typed.
        let edits = replacements("x$1x", "$1", &opts(), "$2\\n").unwrap();
        assert_eq!(apply("x$1x", &edits), "x$2\\nx");
        assert!(replacements("x", "(", &r, "").is_err());
    }

    #[test]
    fn line_cols_and_char_offsets() {
        let t = "ab\né日x\nz";
        assert_eq!(line_cols(t, &[0, 3, t.find('x').unwrap(), t.len() - 1]), vec![(0, 0), (1, 0), (1, 2), (2, 0)]);
        assert_eq!(chars_at(t, &[0, 3, t.find('x').unwrap(), t.len()]), vec![0, 3, 5, 8]);
    }

    #[test]
    fn unescape_keeps_other_backslashes() {
        assert_eq!(unescape(r"a\nb\tc\\n\d"), "a\nb\tc\\n\\d");
    }

    #[test]
    fn history_walk_and_draft() {
        let list: Vec<String> = ["one", "two", "three"].iter().map(|s| s.to_string()).collect();
        let mut n = HistNav::default();
        assert_eq!(n.step(&list, "typed", false), None);
        assert_eq!(n.step(&list, "typed", true).as_deref(), Some("three"));
        assert_eq!(n.step(&list, "three", true).as_deref(), Some("two"));
        assert_eq!(n.step(&list, "two", true).as_deref(), Some("one"));
        assert_eq!(n.step(&list, "one", true), None);
        assert_eq!(n.step(&list, "one", false).as_deref(), Some("two"));
        assert_eq!(n.step(&list, "two", false).as_deref(), Some("three"));
        assert_eq!(n.step(&list, "three", false).as_deref(), Some("typed"));
        assert!(!n.walking());
        // The field already shows the newest entry: ↑ goes past it.
        let mut n = HistNav::default();
        assert_eq!(n.step(&list, "three", true).as_deref(), Some("two"));
    }

    #[test]
    fn history_is_saved_per_workspace() {
        let dir = std::env::temp_dir().join(format!("ide2-search-hist-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // The config dir comes from the environment; this test only uses
        // the in-memory lists and the file format.
        let mut h = History::default();
        h.root = Some(dir.clone());
        let list = h.lists.entry("query".into()).or_default();
        list.extend(["a".to_string(), "b".to_string()]);
        let file = HistoryFile { workspaces: [(dir.to_string_lossy().to_string(), h.lists.clone())].into_iter().collect() };
        let json = serde_json::to_string(&file).unwrap();
        let back: HistoryFile = serde_json::from_str(&json).unwrap();
        assert_eq!(back.workspaces[&dir.to_string_lossy().to_string()]["query"], vec!["a", "b"]);
        assert_eq!(h.list(HistKind::Query), ["a", "b"]);
        assert!(h.list(HistKind::Find).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The streamed search finds what a plain per-line scan finds, in file
    /// order, unsaved buffer text winning over the disk.
    #[test]
    fn search_job_matches_the_per_line_scan_and_prefers_buffers() {
        let dir = std::env::temp_dir().join(format!("ide2-search-job-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        let mut x: u64 = 17;
        let mut rnd = |m: usize| {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (x >> 33) as usize % m.max(1)
        };
        let words = ["Cursor", "cursor", "CURSOR", "cur", "sor", "é", "日本", " ", "\n", "\r\n", "\t", "x", "Ünïcode"];
        let mut files = Vec::new();
        for i in 0..40 {
            let text: String = (0..rnd(200)).map(|_| words[rnd(words.len())]).collect();
            let p = if i % 3 == 0 { dir.join("sub").join(format!("f{i:02}.txt")) } else { dir.join(format!("f{i:02}.txt")) };
            std::fs::write(&p, text).unwrap();
            files.push(p);
        }
        std::fs::write(dir.join("bin.dat"), [0xffu8, 0xfe, b'c', b'u', b'r']).unwrap();
        files.push(dir.join("bin.dat"));
        files.sort();
        let files = Arc::new(files);
        // The per-line scan, the old way: lowercase each line.
        let old = |q: &str, open: &HashMap<PathBuf, (Rope, u64)>| -> Vec<(String, u32, u32)> {
            let ql = q.to_lowercase();
            let mut out = Vec::new();
            for p in files.iter() {
                let text = match open.get(p) {
                    Some((r, _)) => r.to_string(),
                    None => match std::fs::read_to_string(p) {
                        Ok(t) => t,
                        Err(_) => continue,
                    },
                };
                for (ln, line) in text.split('\n').enumerate() {
                    let lower = line.to_lowercase();
                    // Only where lowercasing keeps lengths (the test words do).
                    let mut from = 0;
                    while let Some(i) = lower[from..].find(&ql) {
                        let at = from + i;
                        out.push((rel_path(&dir, p), ln as u32, line[..at].chars().count() as u32));
                        from = at + ql.len().max(1);
                    }
                }
            }
            out
        };
        let run = |q: &str, o: Options, open: HashMap<PathBuf, (Rope, u64)>| -> (Vec<FileMatches>, Stats) {
            let got = parking_lot::Mutex::new((Vec::new(), None));
            let job = Job { query: q.to_string(), opts: o, root: dir.clone(), files: files.clone(), open, generation: 1, cancel: Arc::new(AtomicU64::new(1)), skip_name: |_| false };
            run_job(job, |ev| match ev {
                SearchEvent::Batch { files, .. } => got.lock().0.extend(files),
                SearchEvent::Done { stats, .. } => got.lock().1 = Some(stats),
            });
            let (mut v, s) = got.into_inner();
            v.sort_by_key(|f: &FileMatches| f.order);
            (v, s.expect("done"))
        };
        let flat = |v: &[FileMatches]| -> Vec<(String, u32, u32)> { v.iter().flat_map(|f| f.matches.iter().map(move |m| (f.rel.clone(), m.line, m.col))).collect() };
        for q in ["cursor", "CUR", "sor\t", "é", "x x", "ünï", "zzz"] {
            let (v, stats) = run(q, Options::default(), HashMap::new());
            assert_eq!(flat(&v), old(q, &HashMap::new()), "query {q:?}");
            assert!(!stats.truncated);
            assert_eq!(stats.files_searched, files.len());
        }
        // An open buffer's unsaved text is searched instead of its file.
        let open: HashMap<PathBuf, (Rope, u64)> = [(files[1].clone(), (Rope::from_str("zzz here\nand zzz\n"), 7))].into_iter().collect();
        let (v, _) = run("zzz", Options::default(), open.clone());
        assert_eq!(flat(&v), old("zzz", &open));
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].version, Some(7));
        assert_eq!(v[0].matches.len(), 2);
        // Include / exclude.
        let (v, stats) = run("cursor", Options { include: "sub".into(), ..Options::default() }, HashMap::new());
        assert!(v.iter().all(|f| f.rel.starts_with("sub/")));
        assert_eq!(stats.files_searched, files.iter().filter(|p| p.parent().unwrap().ends_with("sub")).count());
        let (v, _) = run("cursor", Options { exclude: "sub".into(), ..Options::default() }, HashMap::new());
        assert!(v.iter().all(|f| !f.rel.starts_with("sub/")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn search_job_stops_at_the_cap() {
        let dir = std::env::temp_dir().join(format!("ide2-search-cap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut files = Vec::new();
        for i in 0..6 {
            let p = dir.join(format!("f{i}.txt"));
            std::fs::write(&p, "hit\n".repeat(3000)).unwrap();
            files.push(p);
        }
        let got = parking_lot::Mutex::new((0usize, None::<Stats>));
        let job = Job { query: "hit".into(), opts: Options::default(), root: dir.clone(), files: Arc::new(files), open: HashMap::new(), generation: 3, cancel: Arc::new(AtomicU64::new(3)), skip_name: |_| false };
        run_job(job, |ev| match ev {
            SearchEvent::Batch { files, .. } => got.lock().0 += files.iter().map(|f| f.matches.len()).sum::<usize>(),
            SearchEvent::Done { stats, .. } => got.lock().1 = Some(stats),
        });
        let (n, stats) = got.into_inner();
        assert!(stats.unwrap().truncated);
        assert_eq!(n, MAX_MATCHES);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
