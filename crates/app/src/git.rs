//! Git integration: repository status and per-file line diffs. (Commits,
//! hunk staging and other operations that must honour the user's hooks and
//! configuration run the `git` program: `git_cli.rs`.)
//!
//! `git2` is synchronous and status walks can take tens of milliseconds on a
//! large repository, so all libgit2 work runs on one worker thread. The app
//! sends requests over a channel; results come back to the winit thread as
//! `UserEvent`s, mirroring how the LSP and AI bridges work.
//!
//! Two request kinds:
//! * `Refresh` — branch name, ahead/behind, and the working-tree status of
//!   every path (feeds the file tree tints and the status bar).
//! * `DiffFile` — diff the HEAD blob of one file against the *buffer* content
//!   (not the on-disk content, so unsaved edits show immediately) and reduce
//!   it to per-line gutter marks.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use winit::event_loop::EventLoopProxy;

use crate::UserEvent;

/// Working-tree status of one file, reduced to what the UI distinguishes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileStatus {
    Modified,
    Added,
    Deleted,
    Untracked,
    Conflicted,
}

/// One changed path in one area (index or work tree). A file with both staged
/// and unstaged changes appears twice, once per area, which is exactly how the
/// Source Control view lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitEntry {
    pub path: PathBuf,
    pub status: FileStatus,
    pub staged: bool,
}

/// Snapshot of repository-level state for the status bar and tree.
#[derive(Debug, Clone, Default)]
pub struct RepoStatus {
    /// Short branch name, or a short commit id when detached.
    pub branch: Option<String>,
    /// Commits ahead of / behind the upstream, when one exists.
    pub ahead: usize,
    pub behind: usize,
    /// The branch tracks a remote branch (else Sync means "Publish").
    pub has_upstream: bool,
    /// A remote operation in progress ("Pushing…"); set by the app.
    pub busy: Option<&'static str>,
    /// Status per absolute path (work-tree state wins over index state when
    /// both exist). Paths not present are clean. Feeds the tree tints.
    pub files: HashMap<PathBuf, FileStatus>,
    /// Every changed path per area, sorted by path. Feeds the Source Control
    /// view's Staged / Changes lists.
    pub entries: Vec<GitEntry>,
}

impl RepoStatus {
    pub fn staged(&self) -> impl Iterator<Item = &GitEntry> {
        self.entries.iter().filter(|e| e.staged)
    }
    pub fn unstaged(&self) -> impl Iterator<Item = &GitEntry> {
        self.entries.iter().filter(|e| !e.staged)
    }
}

/// Per-line gutter marks for one buffer, 0-based buffer lines.
#[derive(Debug, Clone, Default)]
pub struct LineDiff {
    pub added: Vec<u32>,
    pub modified: Vec<u32>,
    /// Lines *below which* content was deleted (the conventional triangle
    /// position). A deletion at the very top is line 0.
    pub deleted: Vec<u32>,
    /// The changes themselves, top to bottom (navigation, inline
    /// expansion, hunk staging).
    pub hunks: Vec<GutterHunk>,
}

/// One change of a buffer against HEAD.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GutterHunk {
    /// Old side = HEAD, new side = the buffer.
    pub hunk: crate::hunks::TextHunk,
    /// The index already holds this change (the buffer equals the index
    /// here): drawn hollow in the gutter, unstaged by the hunk's button.
    pub staged: bool,
}

impl LineDiff {
    /// Line `line` belongs to a staged change (or sits below a staged
    /// deletion's seam).
    pub fn staged_at(&self, line: u32) -> bool {
        self.hunks.iter().any(|g| g.staged && if g.hunk.new_lines == 0 { line == g.hunk.new_start } else { line >= g.hunk.new_start && line < g.hunk.new_end() })
    }

    /// The hunk at buffer line `line` (a deletion counts on the lines on
    /// both sides of its seam).
    pub fn hunk_at(&self, line: u32) -> Option<&GutterHunk> {
        self.hunks.iter().find(|g| {
            let h = &g.hunk;
            if h.new_lines == 0 {
                line == h.new_start || line + 1 == h.new_start
            } else {
                line >= h.new_start && line < h.new_end()
            }
        })
    }
}

/// `git blame` for one buffer line.
#[derive(Debug, Clone, Default)]
pub struct BlameLine {
    pub author: String,
    /// Short commit id, empty for uncommitted lines.
    pub commit: String,
    /// Commit summary (first line of the message).
    pub summary: String,
    /// Seconds since the epoch of the commit.
    pub time: i64,
}

impl BlameLine {
    /// "alice, 3 days ago • Fix the thing" style label; uncommitted lines
    /// read "You • Uncommitted changes".
    pub fn label(&self, now: i64) -> String {
        if self.commit.is_empty() {
            return "You • Uncommitted changes".into();
        }
        let ago = now - self.time;
        let when = if ago < 60 {
            "just now".to_string()
        } else if ago < 3600 {
            format!("{} min ago", ago / 60)
        } else if ago < 86_400 {
            format!("{} hours ago", ago / 3600)
        } else if ago < 86_400 * 30 {
            format!("{} days ago", ago / 86_400)
        } else if ago < 86_400 * 365 {
            format!("{} months ago", ago / (86_400 * 30))
        } else {
            format!("{} years ago", ago / (86_400 * 365))
        };
        format!("{}, {} • {}", self.author, when, self.summary)
    }
}

enum Request {
    Refresh,
    /// The buffer as a rope (a clone is free; the worker reads it).
    DiffFile { path: PathBuf, content: ide_buffer::ropey::Rope },
    /// Blame the committed version of a file. Result: `GitBlame`.
    Blame { path: PathBuf },
    /// Add paths to the index. Empty = everything (`git add -A`).
    Stage(Vec<PathBuf>),
    /// Reset paths in the index to HEAD. Empty = everything.
    Unstage(Vec<PathBuf>),
    /// Switch to a local branch (safe checkout: refuses to clobber changes).
    Checkout(String),
    /// Create a branch at HEAD and switch to it.
    CreateBranch(String),
    /// Throw away work-tree changes: restore tracked files from the index,
    /// delete untracked ones.
    Discard(Vec<PathBuf>),
    /// Whole-file diff for the diff view: the index (or HEAD) against
    /// `content` (the buffer), or HEAD against the index when `staged`.
    DiffDoc { path: PathBuf, staged: bool, content: Option<String> },
    Shutdown,
}

pub struct GitBridge {
    tx: crossbeam_channel::Sender<Request>,
}

impl Drop for GitBridge {
    fn drop(&mut self) {
        let _ = self.tx.send(Request::Shutdown);
    }
}

impl GitBridge {
    /// Start the worker. Returns `None` when `workspace_root` is not inside a
    /// git repository — callers treat that as "git features off".
    pub fn start(proxy: EventLoopProxy<UserEvent>, workspace_root: &Path) -> Option<Self> {
        // Probe on the caller's thread so a non-repo costs one cheap check
        // and no thread.
        if git2::Repository::discover(workspace_root).is_err() {
            tracing::info!("no git repository at {}", workspace_root.display());
            return None;
        }
        let (tx, rx) = crossbeam_channel::unbounded::<Request>();
        let root = workspace_root.to_path_buf();
        std::thread::Builder::new()
            .name("ide2-git".into())
            .spawn(move || worker(proxy, root, rx))
            .ok()?;
        Some(Self { tx })
    }

    pub fn refresh(&self) {
        let _ = self.tx.send(Request::Refresh);
    }

    /// Queue a gutter diff of `content` (the live buffer) against HEAD.
    /// Only the newest request per file is diffed when they pile up.
    pub fn diff_file(&self, path: PathBuf, content: ide_buffer::ropey::Rope) {
        let _ = self.tx.send(Request::DiffFile { path, content });
    }

    /// Stage the given paths (empty = all changes). A refresh follows.
    pub fn stage(&self, paths: Vec<PathBuf>) {
        let _ = self.tx.send(Request::Stage(paths));
    }

    /// Unstage the given paths (empty = all). A refresh follows.
    pub fn unstage(&self, paths: Vec<PathBuf>) {
        let _ = self.tx.send(Request::Unstage(paths));
    }

    /// Request per-line blame for `path` (HEAD version). Result: `GitBlame`.
    pub fn blame(&self, path: PathBuf) {
        let _ = self.tx.send(Request::Blame { path });
    }

    /// Switch branches. Result: `GitCheckedOut` or `GitError`.
    pub fn checkout(&self, branch: String) {
        let _ = self.tx.send(Request::Checkout(branch));
    }

    /// Create `branch` at HEAD and switch to it.
    pub fn create_branch(&self, branch: String) {
        let _ = self.tx.send(Request::CreateBranch(branch));
    }

    /// Discard work-tree changes to `paths`. A refresh follows; result:
    /// `GitDiscarded`.
    pub fn discard(&self, paths: Vec<PathBuf>) {
        let _ = self.tx.send(Request::Discard(paths));
    }

    /// Build the diff view of `path`. Result: `GitDiffDoc`.
    pub fn diff_doc(&self, path: PathBuf, staged: bool, content: Option<String>) {
        let _ = self.tx.send(Request::DiffDoc { path, staged, content });
    }
}

/// One file's changes laid out for the diff view: every line of the newer
/// side with the removed lines interleaved where they were.
#[derive(Debug, Clone, Default)]
pub struct DiffDoc {
    pub text: String,
    /// Per line: 0 unchanged, 1 added, 2 removed.
    pub kinds: Vec<u8>,
    /// 1-based line numbers on each side (0 = not on that side).
    pub old_no: Vec<u32>,
    pub new_no: Vec<u32>,
}

impl DiffDoc {
    pub fn added(&self) -> usize {
        self.kinds.iter().filter(|&&k| k == 1).count()
    }
    pub fn removed(&self) -> usize {
        self.kinds.iter().filter(|&&k| k == 2).count()
    }
}

/// A changed region of a buffer relative to HEAD (for Revert Change).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hunk {
    /// 0-based first buffer line and line count of the new side.
    pub new_start: u32,
    pub new_lines: u32,
    /// The HEAD text it replaced (each line with its newline).
    pub old_text: String,
}

/// Remote operations, run with the `git` program so the user's credential
/// helpers, SSH agent and hooks apply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteOp {
    Fetch,
    Pull,
    Push,
    /// Pull, then push.
    Sync,
}

impl RemoteOp {
    pub fn busy_label(self) -> &'static str {
        match self {
            RemoteOp::Fetch => "Fetching…",
            RemoteOp::Pull => "Pulling…",
            RemoteOp::Push => "Pushing…",
            RemoteOp::Sync => "Syncing…",
        }
    }
}

pub fn git_cmd(root: &Path, args: &[&str]) -> Result<String, String> {
    let mut cmd = std::process::Command::new("git");
    cmd.arg("-C").arg(root).args(args);
    // Fail instead of waiting for a password prompt nobody can answer.
    cmd.env("GIT_TERMINAL_PROMPT", "0");
    if std::env::var_os("GIT_SSH_COMMAND").is_none() {
        cmd.env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes");
    }
    let out = cmd.output().map_err(|e| format!("Could not run git: {e}"))?;
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    if out.status.success() {
        Ok(text.trim().to_string())
    } else {
        // The most useful line: git's own `fatal:`/`error:`/`hint:` text.
        let msg = text
            .lines()
            .find(|l| l.starts_with("fatal:") || l.starts_with("error:") || l.starts_with("! "))
            .or_else(|| text.lines().find(|l| !l.trim().is_empty()))
            .unwrap_or("failed")
            .trim()
            .to_string();
        Err(msg)
    }
}

/// Run a remote operation (blocking; call from a worker thread). Returns a
/// one-line summary.
pub fn run_remote(root: &Path, op: RemoteOp) -> Result<String, String> {
    let has_upstream = git_cmd(root, &["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"]).is_ok();
    let remotes = git_cmd(root, &["remote"]).unwrap_or_default();
    if remotes.trim().is_empty() {
        return Err("This repository has no remote. Add one with `git remote add origin <url>`.".into());
    }
    let remote = if remotes.lines().any(|r| r.trim() == "origin") { "origin".to_string() } else { remotes.lines().next().unwrap_or("origin").trim().to_string() };
    let push = || -> Result<String, String> {
        if has_upstream {
            git_cmd(root, &["push"])
        } else {
            // First push of a new branch: publish it and track it.
            git_cmd(root, &["push", "-u", &remote, "HEAD"])
        }
    };
    match op {
        RemoteOp::Fetch => git_cmd(root, &["fetch", "--prune"]).map(|_| "Fetched".into()),
        RemoteOp::Pull => {
            if !has_upstream {
                return Err("This branch isn't tracking a remote branch yet; push it first.".into());
            }
            git_cmd(root, &["pull", "--no-edit"]).map(|o| if o.contains("Already up to date") { "Already up to date".into() } else { "Pulled".into() })
        }
        RemoteOp::Push => push().map(|_| if has_upstream { "Pushed".into() } else { format!("Published the branch to {remote}") }),
        RemoteOp::Sync => {
            if has_upstream {
                git_cmd(root, &["pull", "--no-edit"])?;
            }
            push().map(|_| "Synced".into())
        }
    }
}

fn blob_text(repo: &git2::Repository, oid: git2::Oid) -> Option<String> {
    repo.find_blob(oid).ok().map(|b| String::from_utf8_lossy(b.content()).into_owned())
}

fn head_text(repo: &git2::Repository, rel: &Path) -> Option<String> {
    let tree = repo.head().ok()?.peel_to_tree().ok()?;
    let entry = tree.get_path(rel).ok()?;
    blob_text(repo, entry.id())
}

fn index_text(repo: &git2::Repository, rel: &Path) -> Option<String> {
    let index = repo.index().ok()?;
    let e = index.get_path(rel, 0)?;
    blob_text(repo, e.id)
}

/// Line-level diff of two texts as `(kind, old_no, new_no, line)` rows
/// (kind 0 same, 1 added, 2 removed), every line of both sides included.
fn diff_rows(repo: &git2::Repository, old: &str, new: &str) -> Vec<(u8, u32, u32, String)> {
    let mut rows = Vec::new();
    let mut opts = git2::DiffOptions::new();
    // Whole-file context: the view shows the entire file.
    opts.context_lines(1 << 30);
    let old_b = repo.blob(old.as_bytes()).ok().and_then(|o| repo.find_blob(o).ok());
    let new_b = repo.blob(new.as_bytes()).ok().and_then(|o| repo.find_blob(o).ok());
    let any = std::cell::Cell::new(false);
    let rows_cell = std::cell::RefCell::new(&mut rows);
    let _ = repo.diff_blobs(
        old_b.as_ref(),
        None,
        new_b.as_ref(),
        None,
        Some(&mut opts),
        None,
        None,
        None,
        Some(&mut |_d, _h, line| {
            let kind = match line.origin() {
                ' ' => 0,
                '+' => 1,
                '-' => 2,
                _ => return true,
            };
            any.set(true);
            let text = String::from_utf8_lossy(line.content()).trim_end_matches(['\n', '\r']).to_string();
            rows_cell.borrow_mut().push((kind, line.old_lineno().unwrap_or(0), line.new_lineno().unwrap_or(0), text));
            true
        }),
    );
    if !any.get() {
        // Identical sides: show the file as is.
        for (i, l) in new.lines().enumerate() {
            rows.push((0, i as u32 + 1, i as u32 + 1, l.to_string()));
        }
    }
    rows
}

/// The diff view's document for `git show` output: `+` lines added, `-`
/// lines removed (the `+++` / `---` file headers are context).
pub fn diff_doc_for_patch(patch: &str) -> DiffDoc {
    let mut doc = DiffDoc::default();
    for l in patch.lines() {
        let kind = if l.starts_with("+++") || l.starts_with("---") {
            0
        } else if l.starts_with('+') {
            1
        } else if l.starts_with('-') {
            2
        } else {
            0
        };
        doc.text.push_str(l);
        doc.text.push('\n');
        doc.kinds.push(kind);
        doc.old_no.push(0);
        doc.new_no.push(0);
    }
    doc
}

/// One merge conflict in a file (0-based line numbers of its markers).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Conflict {
    /// `<<<<<<<` (current / ours).
    pub start: u32,
    /// `|||||||` (common base, diff3 style), if present.
    pub base: Option<u32>,
    /// `=======`.
    pub mid: u32,
    /// `>>>>>>>` (incoming / theirs).
    pub end: u32,
}

/// The conflicts in `text`, top to bottom (only complete marker sets).
pub fn find_conflicts(text: &str) -> Vec<Conflict> {
    if !text.contains("<<<<<<<") {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut open: Option<(u32, Option<u32>, Option<u32>)> = None;
    for (i, l) in text.lines().enumerate() {
        let i = i as u32;
        if l.starts_with("<<<<<<<") {
            open = Some((i, None, None));
        } else if l.starts_with("|||||||") {
            if let Some(o) = open.as_mut() {
                o.1 = Some(i);
            }
        } else if l.starts_with("=======") && l.trim_end().len() == 7 {
            if let Some(o) = open.as_mut() {
                o.2 = Some(i);
            }
        } else if l.starts_with(">>>>>>>") {
            if let Some((start, base, Some(mid))) = open.take() {
                out.push(Conflict { start, base, mid, end: i });
            }
        }
    }
    out
}

/// Text that replaces a conflict's lines: `which` 0 current, 1 incoming,
/// 2 both (current first).
pub fn resolve_conflict(lines: &[&str], c: Conflict, which: u8) -> String {
    let cur_end = c.base.unwrap_or(c.mid);
    let current = &lines[(c.start + 1) as usize..cur_end as usize];
    let incoming = &lines[(c.mid + 1) as usize..c.end as usize];
    let pick: Vec<&str> = match which {
        0 => current.to_vec(),
        1 => incoming.to_vec(),
        _ => current.iter().chain(incoming).copied().collect(),
    };
    pick.iter().map(|l| format!("{l}\n")).collect()
}

/// The diff view's document for two texts, without a repository (Claude's
/// proposed edits work in any folder).
pub fn diff_doc_for_texts(old: &str, new: &str) -> DiffDoc {
    let mut doc = DiffDoc::default();
    let mut opts = git2::DiffOptions::new();
    opts.context_lines(1 << 30);
    let mut any = false;
    if let Ok(mut patch) = git2::Patch::from_buffers(old.as_bytes(), None, new.as_bytes(), None, Some(&mut opts)) {
        let _ = patch.print(&mut |_d, _h, line| {
            let kind = match line.origin() {
                ' ' => 0,
                '+' => 1,
                '-' => 2,
                _ => return true,
            };
            any = true;
            doc.text.push_str(String::from_utf8_lossy(line.content()).trim_end_matches(['\n', '\r']));
            doc.text.push('\n');
            doc.kinds.push(kind);
            doc.old_no.push(line.old_lineno().unwrap_or(0));
            doc.new_no.push(line.new_lineno().unwrap_or(0));
            true
        });
    }
    if !any {
        for (i, l) in new.lines().enumerate() {
            doc.text.push_str(l);
            doc.text.push('\n');
            doc.kinds.push(0);
            doc.old_no.push(i as u32 + 1);
            doc.new_no.push(i as u32 + 1);
        }
    }
    doc
}

fn build_diff_doc(repo: &git2::Repository, path: &Path, staged: bool, content: Option<String>) -> Result<DiffDoc, String> {
    let rel = repo_relative(repo, path).ok_or("The file is outside the repository")?;
    let (old, new) = if staged {
        (head_text(repo, &rel).unwrap_or_default(), index_text(repo, &rel).unwrap_or_default())
    } else {
        let base = index_text(repo, &rel).or_else(|| head_text(repo, &rel)).unwrap_or_default();
        let cur = content.or_else(|| std::fs::read(path).ok().map(|b| String::from_utf8_lossy(&b).into_owned())).unwrap_or_default();
        (base, cur)
    };
    let rows = diff_rows(repo, &old, &new);
    let mut doc = DiffDoc::default();
    for (k, o, n, t) in rows {
        doc.text.push_str(&t);
        doc.text.push('\n');
        doc.kinds.push(k);
        doc.old_no.push(o);
        doc.new_no.push(n);
    }
    Ok(doc)
}

/// The changed regions of `content` (the buffer of `path`) against HEAD.
pub fn hunks_against_head(root: &Path, path: &Path, content: &str) -> Vec<Hunk> {
    let Ok(repo) = git2::Repository::discover(root) else { return Vec::new() };
    let Some(rel) = repo_relative(&repo, path) else { return Vec::new() };
    let old = head_text(&repo, &rel).unwrap_or_default();
    let mut opts = git2::DiffOptions::new();
    opts.context_lines(0);
    let (Ok(ob), Ok(nb)) = (repo.blob(old.as_bytes()), repo.blob(content.as_bytes())) else { return Vec::new() };
    let (Ok(ob), Ok(nb)) = (repo.find_blob(ob), repo.find_blob(nb)) else { return Vec::new() };
    let hunks: std::cell::RefCell<Vec<Hunk>> = std::cell::RefCell::new(Vec::new());
    let _ = repo.diff_blobs(
        Some(&ob),
        None,
        Some(&nb),
        None,
        Some(&mut opts),
        None,
        None,
        Some(&mut |_d, h| {
            // A pure deletion's `new_start` is the line before the seam.
            let start = if h.new_lines() == 0 { h.new_start() } else { h.new_start().saturating_sub(1) };
            hunks.borrow_mut().push(Hunk { new_start: start, new_lines: h.new_lines(), old_text: String::new() });
            true
        }),
        Some(&mut |_d, _h, line| {
            if line.origin() == '-' {
                if let Some(h) = hunks.borrow_mut().last_mut() {
                    h.old_text.push_str(&String::from_utf8_lossy(line.content()));
                }
            }
            true
        }),
    );
    hunks.into_inner()
}

fn discard(repo: &git2::Repository, paths: &[PathBuf]) -> Result<usize, git2::Error> {
    let statuses = {
        let mut o = git2::StatusOptions::new();
        o.include_untracked(true).recurse_untracked_dirs(true);
        repo.statuses(Some(&mut o))?
    };
    let workdir = repo.workdir().map(Path::to_path_buf).unwrap_or_default();
    let mut restore: Vec<PathBuf> = Vec::new();
    let mut n = 0;
    for st in statuses.iter() {
        let Some(rel) = st.path().map(PathBuf::from) else { continue };
        let abs = workdir.join(&rel);
        if !paths.is_empty() && !paths.iter().any(|p| p == &abs || abs.starts_with(p)) {
            continue;
        }
        let s = st.status();
        if s.contains(git2::Status::WT_NEW) {
            // Untracked: there is no other version to go back to.
            if abs.is_dir() { std::fs::remove_dir_all(&abs).ok() } else { std::fs::remove_file(&abs).ok() };
            n += 1;
        } else if s.intersects(git2::Status::WT_MODIFIED | git2::Status::WT_DELETED | git2::Status::WT_TYPECHANGE | git2::Status::WT_RENAMED) {
            restore.push(rel);
        }
    }
    if !restore.is_empty() {
        let mut co = git2::build::CheckoutBuilder::new();
        co.force();
        for r in &restore {
            co.path(r);
        }
        repo.checkout_index(None, Some(&mut co))?;
        n += restore.len();
    }
    Ok(n)
}

/// Local branch names (most recently committed first) and the current one.
/// Synchronous: listing refs is a few milliseconds even in large repos.
pub fn list_branches(root: &Path) -> Result<(Vec<String>, Option<String>), git2::Error> {
    let repo = git2::Repository::discover(root)?;
    let current = repo.head().ok().and_then(|h| h.shorthand().map(str::to_string));
    let mut out: Vec<(i64, String)> = Vec::new();
    for b in repo.branches(Some(git2::BranchType::Local))? {
        let (b, _) = b?;
        let Some(name) = b.name()?.map(str::to_string) else { continue };
        let when = b.get().peel_to_commit().map(|c| c.time().seconds()).unwrap_or(0);
        out.push((when, name));
    }
    out.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    Ok((out.into_iter().map(|(_, n)| n).collect(), current))
}

fn checkout_branch(repo: &git2::Repository, name: &str, create: bool) -> Result<(), git2::Error> {
    if create {
        let head = repo.head()?.peel_to_commit()?;
        repo.branch(name, &head, false)?;
    }
    let refname = format!("refs/heads/{name}");
    let obj = repo.revparse_single(&refname)?;
    let mut opts = git2::build::CheckoutBuilder::new();
    opts.safe();
    repo.checkout_tree(&obj, Some(&mut opts))?;
    repo.set_head(&refname)
}

fn blame_file(repo: &git2::Repository, path: &Path) -> Vec<BlameLine> {
    let Some(workdir) = repo.workdir() else { return Vec::new() };
    let Ok(rel) = path.strip_prefix(workdir) else { return Vec::new() };
    let Ok(blame) = repo.blame_file(rel, None) else { return Vec::new() };
    let Ok(text) = std::fs::read_to_string(path) else { return Vec::new() };
    let n = text.lines().count();
    let mut out = Vec::with_capacity(n);
    for line in 1..=n {
        let entry = blame.get_line(line);
        let bl = match entry {
            Some(h) => {
                let oid = h.final_commit_id();
                let commit = repo.find_commit(oid).ok();
                let uncommitted = oid.is_zero();
                BlameLine {
                    author: h.final_signature().name().unwrap_or("?").to_string(),
                    commit: if uncommitted { String::new() } else { oid.to_string()[..8].to_string() },
                    summary: commit
                        .as_ref()
                        .and_then(|c| c.summary().map(|s| s.to_string()))
                        .unwrap_or_default(),
                    time: h.final_signature().when().seconds(),
                }
            }
            None => BlameLine::default(),
        };
        out.push(bl);
    }
    out
}

fn worker(
    proxy: EventLoopProxy<UserEvent>,
    root: PathBuf,
    rx: crossbeam_channel::Receiver<Request>,
) {
    // The Repository is opened once and kept; libgit2 refreshes indexes
    // internally per operation.
    let repo = match git2::Repository::discover(&root) {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!("git open failed: {e}");
            return;
        }
    };

    while let Ok(req) = rx.recv() {
        match req {
            Request::Shutdown => return,
            Request::Refresh => {
                // Coalesce a burst of refreshes into the last one.
                let mut latest_only = ();
                while let Ok(next) = rx.try_recv() {
                    match next {
                        Request::Refresh => latest_only = (),
                        Request::Shutdown => return,
                        other => {
                            handle(&repo, &proxy, other);
                        }
                    }
                }
                let _ = latest_only;
                let status = read_status(&repo);
                let _ = proxy.send_event(UserEvent::GitStatus { status });
            }
            Request::DiffFile { path, content } => {
                // A burst of keystrokes queues a diff each: only the newest
                // text of each file is diffed (others run in order after).
                let mut latest: Vec<(PathBuf, ide_buffer::ropey::Rope)> = vec![(path, content)];
                let mut rest = Vec::new();
                while let Ok(next) = rx.try_recv() {
                    match next {
                        Request::DiffFile { path, content } => match latest.iter_mut().find(|(p, _)| *p == path) {
                            Some(slot) => slot.1 = content,
                            None => latest.push((path, content)),
                        },
                        Request::Shutdown => return,
                        other => rest.push(other),
                    }
                }
                for (path, content) in latest {
                    handle(&repo, &proxy, Request::DiffFile { path, content });
                }
                for other in rest {
                    handle(&repo, &proxy, other);
                }
            }
            other => handle(&repo, &proxy, other),
        }
    }
}

fn handle(repo: &git2::Repository, proxy: &EventLoopProxy<UserEvent>, req: Request) {
    match req {
        Request::DiffFile { path, content } => {
            let mut bytes = Vec::with_capacity(content.len_bytes());
            for c in content.chunks() {
                bytes.extend_from_slice(c.as_bytes());
            }
            let diff = diff_against_head(repo, &path, &bytes);
            let _ = proxy.send_event(UserEvent::GitDiff { path, diff });
        }
        Request::Blame { path } => {
            let lines = blame_file(repo, &path);
            let _ = proxy.send_event(UserEvent::GitBlame { path, lines });
        }
        Request::Stage(paths) => {
            if let Err(e) = stage(repo, &paths) {
                tracing::warn!("git stage failed: {e}");
                let _ = proxy.send_event(UserEvent::GitError {
                    message: format!("Stage failed: {e}"),
                });
            }
            let status = read_status(repo);
            let _ = proxy.send_event(UserEvent::GitStatus { status });
        }
        Request::Unstage(paths) => {
            if let Err(e) = unstage(repo, &paths) {
                tracing::warn!("git unstage failed: {e}");
                let _ = proxy.send_event(UserEvent::GitError {
                    message: format!("Unstage failed: {e}"),
                });
            }
            let status = read_status(repo);
            let _ = proxy.send_event(UserEvent::GitStatus { status });
        }
        Request::Checkout(name) => {
            match checkout_branch(repo, &name, false) {
                Ok(()) => {
                    let _ = proxy.send_event(UserEvent::GitCheckedOut { branch: name });
                }
                Err(e) => {
                    let _ = proxy.send_event(UserEvent::GitError { message: format!("Checkout failed: {}", e.message()) });
                }
            }
            let status = read_status(repo);
            let _ = proxy.send_event(UserEvent::GitStatus { status });
        }
        Request::CreateBranch(name) => {
            match checkout_branch(repo, &name, true) {
                Ok(()) => {
                    let _ = proxy.send_event(UserEvent::GitCheckedOut { branch: name });
                }
                Err(e) => {
                    let _ = proxy.send_event(UserEvent::GitError { message: format!("Create branch failed: {}", e.message()) });
                }
            }
            let status = read_status(repo);
            let _ = proxy.send_event(UserEvent::GitStatus { status });
        }
        Request::Discard(paths) => {
            let result = discard(repo, &paths).map_err(|e| e.message().to_string());
            let _ = proxy.send_event(UserEvent::GitDiscarded { paths, result });
            let status = read_status(repo);
            let _ = proxy.send_event(UserEvent::GitStatus { status });
        }
        Request::DiffDoc { path, staged, content } => {
            let result = build_diff_doc(repo, &path, staged, content);
            let _ = proxy.send_event(UserEvent::GitDiffDoc { path, staged, result });
        }
        Request::Refresh | Request::Shutdown => {}
    }
}

fn stage(repo: &git2::Repository, paths: &[PathBuf]) -> Result<(), git2::Error> {
    let mut index = repo.index()?;
    if paths.is_empty() {
        // `git add -A`: adds, updates and removes.
        index.add_all(["*"].iter(), git2::IndexAddOption::DEFAULT, None)?;
        index.update_all(["*"].iter(), None)?;
    } else {
        for p in paths {
            let Some(rel) = repo_relative(repo, p) else { continue };
            // A deleted file must be removed from the index, not added.
            if p.exists() {
                index.add_path(&rel)?;
            } else {
                index.remove_path(&rel)?;
            }
        }
    }
    index.write()
}

fn unstage(repo: &git2::Repository, paths: &[PathBuf]) -> Result<(), git2::Error> {
    // `git reset -- <paths>`: index entries go back to HEAD's version. On an
    // unborn branch there is no HEAD; removing from the index is the reset.
    let head = repo.head().ok().and_then(|h| h.peel(git2::ObjectType::Commit).ok());
    match head {
        Some(commit) => {
            if paths.is_empty() {
                repo.reset_default(Some(&commit), ["*"].iter())?;
            } else {
                let rels: Vec<PathBuf> = paths
                    .iter()
                    .filter_map(|p| repo_relative(repo, p))
                    .collect();
                repo.reset_default(Some(&commit), rels.iter())?;
            }
        }
        None => {
            let mut index = repo.index()?;
            if paths.is_empty() {
                index.clear()?;
            } else {
                for p in paths {
                    if let Some(rel) = repo_relative(repo, p) {
                        let _ = index.remove_path(&rel);
                    }
                }
            }
            index.write()?;
        }
    }
    Ok(())
}

/// `path` relative to the repository's work tree, tolerant of symlinked
/// prefixes (`/var` vs `/private/var` on macOS): both sides are canonicalized
/// before stripping, falling back to the raw paths for files that don't exist
/// yet.
fn repo_relative(repo: &git2::Repository, path: &Path) -> Option<PathBuf> {
    let workdir = repo.workdir()?;
    if let Ok(r) = path.strip_prefix(workdir) {
        return Some(r.to_path_buf());
    }
    let canon_dir = workdir.canonicalize().ok()?;
    // The file may be unsaved/new, so canonicalize its parent and re-attach
    // the file name rather than requiring the file itself to exist.
    let canon_path = match path.canonicalize() {
        Ok(p) => p,
        Err(_) => path
            .parent()
            .and_then(|d| d.canonicalize().ok())?
            .join(path.file_name()?),
    };
    canon_path.strip_prefix(&canon_dir).ok().map(Path::to_path_buf)
}

fn read_status(repo: &git2::Repository) -> RepoStatus {
    let mut out = RepoStatus::default();

    // Branch, or short id when detached.
    if let Ok(head) = repo.head() {
        out.branch = head
            .shorthand()
            .map(str::to_string)
            .or_else(|| head.target().map(|oid| oid.to_string()[..7].to_string()));
    } else {
        // Unborn branch (fresh repo): name it from the symbolic ref.
        if let Ok(r) = repo.find_reference("HEAD") {
            out.branch = r
                .symbolic_target()
                .and_then(|s| s.strip_prefix("refs/heads/"))
                .map(str::to_string);
        }
    }

    // Ahead/behind the upstream, when there is one.
    if let (Ok(head), Ok(upstream)) = (
        repo.revparse_single("HEAD"),
        repo.revparse_single("@{upstream}"),
    ) {
        out.has_upstream = true;
        if let Ok((a, b)) = repo.graph_ahead_behind(head.id(), upstream.id()) {
            out.ahead = a;
            out.behind = b;
        }
    }

    let workdir = match repo.workdir() {
        Some(w) => w.to_path_buf(),
        None => return out,
    };

    let mut opts = git2::StatusOptions::new();
    // An untracked directory is one entry (as `git status` shows it), not one
    // per file inside — otherwise a stray `target/` inflates the count.
    opts.include_untracked(true)
        .recurse_untracked_dirs(false)
        .exclude_submodules(true);
    let Ok(statuses) = repo.statuses(Some(&mut opts)) else {
        return out;
    };
    for entry in statuses.iter() {
        let Some(rel) = entry.path() else { continue };
        let s = entry.status();
        let abs = workdir.join(rel);

        // Index (staged) side.
        let staged = if s.is_index_new() {
            Some(FileStatus::Added)
        } else if s.is_index_deleted() {
            Some(FileStatus::Deleted)
        } else if s.is_index_modified() || s.is_index_renamed() || s.is_index_typechange() {
            Some(FileStatus::Modified)
        } else {
            None
        };
        // Work-tree (unstaged) side.
        let unstaged = if s.is_conflicted() {
            Some(FileStatus::Conflicted)
        } else if s.is_wt_new() {
            Some(FileStatus::Untracked)
        } else if s.is_wt_deleted() {
            Some(FileStatus::Deleted)
        } else if s.is_wt_modified() || s.is_wt_renamed() || s.is_wt_typechange() {
            Some(FileStatus::Modified)
        } else {
            None
        };

        if let Some(k) = staged {
            out.entries.push(GitEntry {
                path: abs.clone(),
                status: k,
                staged: true,
            });
        }
        if let Some(k) = unstaged {
            out.entries.push(GitEntry {
                path: abs.clone(),
                status: k,
                staged: false,
            });
        }
        // Tree tint: the work-tree state is what the user is looking at.
        if let Some(k) = unstaged.or(staged) {
            out.files.insert(abs, k);
        }
    }
    out.entries.sort_by(|a, b| a.path.cmp(&b.path));
    out
}

/// Diff `content` against the file's blob at HEAD and reduce hunks to gutter
/// marks. A file absent from HEAD (new/untracked) marks every line added.
/// Each hunk is also checked against the index: one the index already
/// holds is "staged".
fn diff_against_head(repo: &git2::Repository, path: &Path, content: &[u8]) -> LineDiff {
    let mut diff = LineDiff::default();

    let Some(rel) = repo_relative(repo, path) else {
        tracing::debug!("git: {} is outside the work tree", path.display());
        return diff;
    };

    let head_entry = repo.head().ok().and_then(|h| h.peel_to_tree().ok()).and_then(|t| t.get_path(&rel).ok()).map(|e| e.id());
    let index_entry = repo.index().ok().and_then(|mut i| {
        // Another program (`git add`, `git apply --cached`) may have
        // rewritten the index since it was last read.
        let _ = i.read(false);
        i.get_path(&rel, 0).map(|e| e.id)
    });
    let new = String::from_utf8_lossy(content);

    let Some(head_oid) = head_entry else {
        // Not in HEAD: the whole buffer is new.
        let lines = content.iter().filter(|&&b| b == b'\n').count() + 1;
        diff.added = (0..lines as u32).collect();
        let staged = index_entry.and_then(|o| blob_text(repo, o)).is_some_and(|t| t == new);
        diff.hunks.push(GutterHunk { hunk: crate::hunks::TextHunk { new_lines: lines as u32, ..Default::default() }, staged });
        return diff;
    };
    let old = blob_text(repo, head_oid).unwrap_or_default();
    // In memory (it used to write a blob into the object database per
    // keystroke, left for `git gc`).
    let hunks = crate::hunks::diff_hunks(&old, &new);
    // Changes the index holds: where the buffer differs from the index,
    // the change is (at least partly) unstaged.
    let unstaged = match index_entry {
        Some(i) if i != head_oid => blob_text(repo, i).map(|t| crate::hunks::diff_hunks(&t, &new)),
        _ => None,
    };
    for h in hunks {
        // A hunk with both removals and additions marks its lines
        // "modified"; additions alone are "added"; removals alone leave a
        // deletion marker on the line below the seam (`new_start`).
        if h.new_lines == 0 {
            diff.deleted.push(h.new_start);
        } else if h.old_lines > 0 {
            diff.modified.extend(h.new_start..h.new_end());
        } else {
            diff.added.extend(h.new_start..h.new_end());
        }
        let staged = unstaged.as_ref().is_some_and(|ib| !ib.iter().any(|u| crate::hunks::ranges_touch(u.new_start, u.new_end(), h.new_start, h.new_end())));
        diff.hunks.push(GutterHunk { hunk: h, staged });
    }
    // The renderer looks these up with `binary_search`; hunks arrive in
    // order but be explicit rather than rely on it.
    diff.added.sort_unstable();
    diff.modified.sort_unstable();
    diff.deleted.sort_unstable();
    diff
}

#[cfg(test)]
mod tests {
    #[test]
    fn conflicts_are_found_and_resolved() {
        let t = "a\n<<<<<<< HEAD\nmine\n=======\ntheirs\n>>>>>>> feature\nz\n";
        let c = super::find_conflicts(t);
        assert_eq!(c, vec![super::Conflict { start: 1, base: None, mid: 3, end: 5 }]);
        let lines: Vec<&str> = t.lines().collect();
        assert_eq!(super::resolve_conflict(&lines, c[0], 0), "mine\n");
        assert_eq!(super::resolve_conflict(&lines, c[0], 1), "theirs\n");
        assert_eq!(super::resolve_conflict(&lines, c[0], 2), "mine\ntheirs\n");
    }

    #[test]
    fn diff_of_two_texts_marks_added_and_removed_lines() {
        let d = super::diff_doc_for_texts("a\nb\nc\n", "a\nB\nc\nd\n");
        assert_eq!(d.text, "a\nb\nB\nc\nd\n");
        assert_eq!(d.kinds, vec![0, 2, 1, 0, 1]);
    }

    use super::*;

    fn repo_with(name: &str, file: &str, text: &str) -> (PathBuf, git2::Repository) {
        let dir = std::env::temp_dir().join(format!("ide2-git-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let repo = git2::Repository::init(&dir).unwrap();
        std::fs::write(dir.join(file), text).unwrap();
        {
            let mut idx = repo.index().unwrap();
            idx.add_path(Path::new(file)).unwrap();
            idx.write().unwrap();
            let tree = repo.find_tree(idx.write_tree().unwrap()).unwrap();
            let sig = git2::Signature::now("t", "t@t").unwrap();
            repo.commit(Some("HEAD"), &sig, &sig, "init", &tree, &[]).unwrap();
        }
        (dir, repo)
    }

    #[test]
    fn diff_doc_interleaves_removed_lines() {
        let (dir, repo) = repo_with("doc", "a.txt", "one\ntwo\nthree\n");
        let doc = build_diff_doc(&repo, &dir.join("a.txt"), false, Some("one\nTWO\nthree\nfour\n".into())).unwrap();
        assert_eq!(doc.text, "one\ntwo\nTWO\nthree\nfour\n");
        assert_eq!(doc.kinds, vec![0, 2, 1, 0, 1]);
        assert_eq!(doc.old_no, vec![1, 2, 0, 3, 0]);
        assert_eq!(doc.new_no, vec![1, 0, 2, 3, 4]);
        assert_eq!((doc.added(), doc.removed()), (2, 1));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hunks_and_discard() {
        let (dir, repo) = repo_with("discard", "a.txt", "one\ntwo\nthree\n");
        let hs = hunks_against_head(&dir, &dir.join("a.txt"), "one\nTWO\nthree\n");
        assert_eq!(hs, vec![Hunk { new_start: 1, new_lines: 1, old_text: "two\n".into() }]);
        let hs = hunks_against_head(&dir, &dir.join("a.txt"), "one\nthree\n");
        assert_eq!(hs, vec![Hunk { new_start: 1, new_lines: 0, old_text: "two\n".into() }]);
        std::fs::write(dir.join("a.txt"), "changed\n").unwrap();
        std::fs::write(dir.join("new.txt"), "x").unwrap();
        assert_eq!(discard(&repo, &[]).unwrap(), 2);
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "one\ntwo\nthree\n");
        assert!(!dir.join("new.txt").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Build a throwaway repo with one committed file, then diff edited
    /// buffer content against it and check the gutter classification.
    #[test]
    fn diff_classifies_added_modified_deleted() {
        let dir = std::env::temp_dir().join(format!("ide2-git-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let repo = git2::Repository::init(&dir).unwrap();

        let file = dir.join("a.txt");
        // Changes are spaced apart so each is its own hunk; adjacent edits
        // merge into one hunk (as in any diff tool) and classify as modified.
        std::fs::write(&file, "one\ntwo\nthree\nfour\nfive\nsix\n").unwrap();
        {
            let mut idx = repo.index().unwrap();
            idx.add_path(Path::new("a.txt")).unwrap();
            idx.write().unwrap();
            let tree_id = idx.write_tree().unwrap();
            let tree = repo.find_tree(tree_id).unwrap();
            let sig = git2::Signature::now("t", "t@t").unwrap();
            repo.commit(Some("HEAD"), &sig, &sig, "init", &tree, &[]).unwrap();
        }

        // "two" changed, "four" removed, a line appended at the end.
        let edited = "one\nTWO\nthree\nfive\nsix\nseven\n";
        let d = diff_against_head(&repo, &file, edited.as_bytes());

        assert_eq!(d.modified, vec![1], "changed line is 'modified'");
        assert_eq!(d.added, vec![5], "appended line is 'added'");
        // "four" sat between three(2) and five(3): the wedge sits at line 3.
        assert_eq!(d.deleted, vec![3], "removal is marked below the seam");

        // A file not in HEAD is entirely new.
        let fresh = dir.join("b.txt");
        let d2 = diff_against_head(&repo, &fresh, b"x\ny\n");
        assert_eq!(d2.added, vec![0, 1, 2]);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn status_reports_branch_and_untracked() {
        let dir = std::env::temp_dir().join(format!("ide2-git-status-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let repo = git2::Repository::init(&dir).unwrap();
        std::fs::write(dir.join("new.rs"), "fn main() {}\n").unwrap();

        let st = read_status(&repo);
        // Fresh repo: HEAD is unborn but the symbolic ref still names a branch.
        assert!(st.branch.is_some(), "branch name is resolved on an unborn HEAD");
        let entry = st
            .files
            .iter()
            .find(|(p, _)| p.ends_with("new.rs"))
            .map(|(_, s)| *s);
        assert_eq!(entry, Some(FileStatus::Untracked));

        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod branch_tests {
    use super::*;

    #[test]
    fn create_list_and_switch_branches() {
        let dir = std::env::temp_dir().join(format!("ide2-branch-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let repo = git2::Repository::init(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "one\n").unwrap();
        let mut idx = repo.index().unwrap();
        idx.add_path(Path::new("a.txt")).unwrap();
        idx.write().unwrap();
        let tree = repo.find_tree(idx.write_tree().unwrap()).unwrap();
        let sig = git2::Signature::now("t", "t@example.com").unwrap();
        repo.commit(Some("HEAD"), &sig, &sig, "init", &tree, &[]).unwrap();
        let first = repo.head().unwrap().shorthand().unwrap().to_string();

        checkout_branch(&repo, "feature/x", true).unwrap();
        let (branches, current) = list_branches(&dir).unwrap();
        assert!(branches.contains(&"feature/x".to_string()));
        assert!(branches.contains(&first));
        assert_eq!(current.as_deref(), Some("feature/x"));

        checkout_branch(&repo, &first, false).unwrap();
        assert_eq!(list_branches(&dir).unwrap().1.as_deref(), Some(first.as_str()));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
