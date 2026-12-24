//! Git operations that go through the `git` program rather than libgit2, so
//! the user's configuration applies exactly as in a terminal: commit hooks
//! (pre-commit, commit-msg, husky, lint-staged), commit signing
//! (`commit.gpgsign`, `gpg.format=ssh`), `commit.template`, credential
//! helpers. Everything here blocks; callers run it on a worker thread.
//!
//! Also: building the patch that stages or unstages one hunk
//! (`git apply --cached --unidiff-zero`), and the one-shot `claude -p` run
//! that writes a commit message from the staged diff.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::hunks::{self, TextHunk};

/// A `git` command in `root` that can never wait on a terminal prompt.
pub fn git(root: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(root);
    cmd.env("GIT_TERMINAL_PROMPT", "0");
    if std::env::var_os("GIT_SSH_COMMAND").is_none() {
        cmd.env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes");
    }
    // A hook or `git commit` itself must never open an editor.
    cmd.env("GIT_EDITOR", "true");
    cmd.stdin(Stdio::null());
    cmd
}

/// Run `cmd` with `input` on stdin; `(success, stdout + stderr)`.
fn run(mut cmd: Command, input: Option<&[u8]>) -> Result<(bool, String), String> {
    if input.is_some() {
        cmd.stdin(Stdio::piped());
    }
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| format!("Could not run git: {e}"))?;
    if let (Some(data), Some(mut sin)) = (input, child.stdin.take()) {
        let data = data.to_vec();
        // Written from a thread: a large patch must not deadlock against a
        // child that fills its output pipes first.
        std::thread::spawn(move || {
            let _ = sin.write_all(&data);
        });
    }
    let out = child.wait_with_output().map_err(|e| format!("git failed: {e}"))?;
    let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
    let err = String::from_utf8_lossy(&out.stderr);
    if !err.is_empty() {
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&err);
    }
    Ok((out.status.success(), text))
}

/// What a commit asks for.
#[derive(Debug, Clone, Default)]
pub struct CommitOpts {
    pub message: String,
    /// `--amend`: replace the last commit (message and staged changes).
    pub amend: bool,
    /// `-a`: stage every tracked file's changes first (used when nothing is
    /// staged).
    pub all: bool,
}

/// How a commit went: `ok` with the new short id, and everything git and
/// the hooks printed.
#[derive(Debug, Clone)]
pub struct CommitResult {
    pub ok: Result<String, String>,
    pub output: String,
}

/// `git commit -F -`: hooks run, signing and the template's cleanup rules
/// apply.
pub fn commit(root: &Path, opts: &CommitOpts) -> CommitResult {
    let mut cmd = git(root);
    cmd.args(["commit", "-F", "-"]);
    if opts.amend {
        cmd.arg("--amend");
    }
    if opts.all {
        cmd.arg("-a");
    }
    // With a template, a message typed in an editor drops `#` lines; the
    // box was filled from the template, so do the same.
    if template_path(root).is_some() {
        cmd.arg("--cleanup=strip");
    }
    let (ok, output) = match run(cmd, Some(opts.message.as_bytes())) {
        Ok(r) => r,
        Err(e) => return CommitResult { ok: Err(e.clone()), output: e },
    };
    if !ok {
        return CommitResult { ok: Err(failure_summary(&output)), output };
    }
    let id = run({
        let mut c = git(root);
        c.args(["rev-parse", "--short", "HEAD"]);
        c
    }, None)
    .ok()
    .filter(|r| r.0)
    .map(|r| r.1.trim().to_string())
    .unwrap_or_default();
    CommitResult { ok: Ok(id), output }
}

/// The lines worth putting in a toast from a failed commit's output: the
/// hook's own words, not git's boilerplate.
pub fn failure_summary(output: &str) -> String {
    let lines: Vec<&str> = output.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    if lines.is_empty() {
        return "git commit failed".into();
    }
    let lines: Vec<&str> = lines.iter().copied().filter(|l| !l.starts_with("hint:")).collect();
    let picked: Vec<&str> = lines.iter().take(3).copied().collect();
    let mut s = picked.join(" · ");
    if s.chars().count() > 220 {
        s = s.chars().take(217).collect::<String>() + "…";
    }
    s
}

/// The message of the last commit (for Amend).
pub fn last_message(root: &Path) -> Option<String> {
    let mut c = git(root);
    c.args(["log", "-1", "--format=%B"]);
    match run(c, None) {
        Ok((true, s)) => Some(s.trim_end().to_string()),
        _ => None,
    }
}

/// `commit.template`, resolved (`~` expanded; relative to the work tree).
pub fn template_path(root: &Path) -> Option<PathBuf> {
    let mut c = git(root);
    c.args(["config", "--path", "--get", "commit.template"]);
    let (ok, out) = run(c, None).ok()?;
    let p = out.trim();
    if !ok || p.is_empty() {
        return None;
    }
    let p = PathBuf::from(p);
    Some(if p.is_absolute() { p } else { root.join(p) })
}

/// The commit template's text, if one is configured and readable.
pub fn template(root: &Path) -> Option<String> {
    std::fs::read_to_string(template_path(root)?).ok().filter(|t| !t.trim().is_empty())
}

/// Why Uncommit did not happen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UncommitError {
    /// The commit is on these remote branches; undoing it would rewrite
    /// published history.
    Pushed(Vec<String>),
    Failed(String),
}

/// Undo the last commit, keeping its changes staged (`git reset --soft
/// HEAD~1`; for the first commit of a repository, delete the branch ref).
/// Returns the undone commit's message. Refuses a commit that is on a remote
/// branch unless `force`.
pub fn uncommit(root: &Path, force: bool) -> Result<String, UncommitError> {
    let q = |args: &[&str]| -> Option<String> {
        let mut c = git(root);
        c.args(args);
        run(c, None).ok().filter(|r| r.0).map(|r| r.1)
    };
    if q(&["rev-parse", "--verify", "-q", "HEAD"]).is_none() {
        return Err(UncommitError::Failed("There is no commit to undo".into()));
    }
    if !force {
        let remotes: Vec<String> = q(&["branch", "-r", "--contains", "HEAD"]).unwrap_or_default().lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty() && !l.contains(" -> ")).collect();
        if !remotes.is_empty() {
            return Err(UncommitError::Pushed(remotes));
        }
    }
    let message = last_message(root).unwrap_or_default();
    let has_parent = q(&["rev-parse", "--verify", "-q", "HEAD~1"]).is_some();
    let mut c = git(root);
    if has_parent {
        c.args(["reset", "--soft", "HEAD~1"]);
    } else {
        c.args(["update-ref", "-d", "HEAD"]);
    }
    match run(c, None) {
        Ok((true, _)) => Ok(message),
        Ok((false, out)) => Err(UncommitError::Failed(failure_summary(&out))),
        Err(e) => Err(UncommitError::Failed(e)),
    }
}

/// The file at `rel` in HEAD and in the index (`None` = not there).
pub fn head_and_index(root: &Path, rel: &str) -> (Option<String>, Option<String>) {
    let show = |spec: String| -> Option<String> {
        let mut c = git(root);
        c.args(["show", &spec]);
        run(c, None).ok().filter(|r| r.0).map(|r| r.1)
    };
    (show(format!("HEAD:{rel}")), show(format!(":{rel}")))
}

/// Stage (`stage`) or unstage the change of the buffer `buffer` against
/// HEAD that covers buffer lines `[s, e)` (a seam when empty): a one-hunk
/// patch applied to the index. `rel` is the path inside the repository.
/// Returns a short description, or why it could not be done.
pub fn stage_hunk(root: &Path, rel: &str, buffer: &str, s: u32, e: u32, stage: bool) -> Result<String, String> {
    let (head, index) = head_and_index(root, rel);
    let Some(index) = index else {
        // Not in the index yet (a new file): stage it whole.
        if !stage {
            return Err("This file isn't staged".into());
        }
        let mut c = git(root);
        c.args(["add", "--", rel]);
        return match run(c, None)? {
            (true, _) => Ok("Staged the new file".into()),
            (false, out) => Err(failure_summary(&out)),
        };
    };
    let (a, b, lines): (u32, u32, Vec<String>) = if stage {
        // Index → buffer changes that touch the range: index lines [a, b)
        // become buffer lines [c, d).
        let ib = hunks::diff_hunks(&index, buffer);
        let pick: Vec<&TextHunk> = ib.iter().filter(|h| hunks::ranges_touch(h.new_start, h.new_end(), s, e)).collect();
        let (Some(first), Some(last)) = (pick.first(), pick.last()) else { return Err("Already staged".into()) };
        let (c, d) = (first.new_start, last.new_end());
        let src = hunks::split_lines_keep(buffer);
        (first.old_start, last.old_end(), src[(c as usize).min(src.len())..(d as usize).min(src.len())].iter().map(|l| l.to_string()).collect())
    } else {
        // HEAD → index changes whose index lines, mapped into the buffer,
        // touch the range: index lines [a, b) go back to HEAD's [c, d).
        let head = head.unwrap_or_default();
        let hi = hunks::diff_hunks(&head, &index);
        let ib = hunks::diff_hunks(&index, buffer);
        let pick: Vec<&TextHunk> = hi
            .iter()
            .filter(|h| {
                let (bs, be) = (hunks::map_line(&ib, h.new_start), hunks::map_line(&ib, h.new_end()));
                hunks::ranges_touch(bs, be.max(bs), s, e)
            })
            .collect();
        let (Some(first), Some(last)) = (pick.first(), pick.last()) else { return Err("Nothing staged here".into()) };
        let (c, d) = (first.old_start, last.old_end());
        let src = hunks::split_lines_keep(&head);
        (first.new_start, last.new_end(), src[(c as usize).min(src.len())..(d as usize).min(src.len())].iter().map(|l| l.to_string()).collect())
    };
    let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
    let Some(patch) = hunks::replace_patch(rel, &index, a, b, &refs) else {
        return Err(if stage { "Already staged".into() } else { "Nothing staged here".into() });
    };
    let mut c = git(root);
    c.args(["apply", "--cached", "--unidiff-zero", "--whitespace=nowarn", "-"]);
    match run(c, Some(patch.as_bytes()))? {
        (true, _) => Ok(if stage { "Staged the change".into() } else { "Unstaged the change".into() }),
        (false, out) => Err(failure_summary(&out)),
    }
}

/// `path` relative to the repository's top level, with `/` separators.
pub fn repo_rel(root: &Path, path: &Path) -> Option<String> {
    let mut c = git(root);
    c.args(["rev-parse", "--show-toplevel"]);
    let top = run(c, None).ok().filter(|r| r.0)?.1.trim().to_string();
    let top = PathBuf::from(top);
    let canon = |p: &Path| p.canonicalize().ok();
    let rel = path
        .strip_prefix(&top)
        .ok()
        .map(Path::to_path_buf)
        .or_else(|| {
            let parent = canon(path.parent()?)?;
            let t = canon(&top)?;
            Some(parent.join(path.file_name()?).strip_prefix(&t).ok()?.to_path_buf())
        })?;
    Some(rel.to_string_lossy().replace('\\', "/"))
}

// ---------------------------------------------------------------- branches

pub fn delete_branch(root: &Path, name: &str, force: bool) -> Result<String, String> {
    let mut c = git(root);
    c.args(["branch", if force { "-D" } else { "-d" }, "--", name]);
    match run(c, None)? {
        (true, _) => Ok(format!("Deleted branch {name}")),
        (false, out) => Err(failure_summary(&out)),
    }
}

pub fn rename_branch(root: &Path, from: &str, to: &str) -> Result<String, String> {
    let mut c = git(root);
    c.args(["branch", "-m", "--", from, to]);
    match run(c, None)? {
        (true, _) => Ok(format!("Renamed {from} to {to}")),
        (false, out) => Err(failure_summary(&out)),
    }
}

pub fn init_repo(root: &Path) -> Result<String, String> {
    let mut c = git(root);
    c.arg("init");
    match run(c, None)? {
        (true, _) => Ok("Initialized a git repository".into()),
        (false, out) => Err(failure_summary(&out)),
    }
}

/// `git pull --rebase` / `git push --force-with-lease`.
pub fn pull_rebase(root: &Path) -> Result<String, String> {
    let mut c = git(root);
    c.args(["pull", "--rebase", "--autostash"]);
    match run(c, None)? {
        (true, out) => Ok(if out.contains("up to date") { "Already up to date".into() } else { "Pulled (rebased)".into() }),
        (false, out) => Err(failure_summary(&out)),
    }
}

pub fn force_push(root: &Path) -> Result<String, String> {
    let mut c = git(root);
    c.args(["push", "--force-with-lease"]);
    match run(c, None)? {
        (true, _) => Ok("Force-pushed (with lease)".into()),
        (false, out) => Err(failure_summary(&out)),
    }
}

/// A web link to `rel` lines `[l0, l1]` (1-based) at the current commit on
/// the GitHub / GitLab / Bitbucket remote, if there is one.
pub fn permalink(root: &Path, rel: &str, l0: u32, l1: u32) -> Result<String, String> {
    let q = |args: &[&str]| -> Option<String> {
        let mut c = git(root);
        c.args(args);
        run(c, None).ok().filter(|r| r.0).map(|r| r.1.trim().to_string())
    };
    let remote = q(&["remote", "get-url", "origin"]).or_else(|| {
        let first = q(&["remote"])?.lines().next()?.to_string();
        q(&["remote", "get-url", &first])
    });
    let Some(remote) = remote else { return Err("This repository has no remote".into()) };
    let sha = q(&["rev-parse", "HEAD"]).ok_or("There is no commit yet")?;
    let base = web_base(&remote).ok_or_else(|| format!("Not a GitHub / GitLab / Bitbucket remote: {remote}"))?;
    let lines = if l0 == l1 { format!("L{l0}") } else if base.contains("gitlab") { format!("L{l0}-{l1}") } else { format!("L{l0}-L{l1}") };
    Ok(if base.contains("bitbucket") {
        format!("{base}/src/{sha}/{rel}#lines-{l0}:{l1}")
    } else if base.contains("gitlab") {
        format!("{base}/-/blob/{sha}/{rel}#{lines}")
    } else {
        format!("{base}/blob/{sha}/{rel}#{lines}")
    })
}

/// `https://host/owner/repo` for an `https://`, `ssh://` or scp-style
/// remote URL on a known host.
pub fn web_base(url: &str) -> Option<String> {
    let u = url.trim().trim_end_matches('/').trim_end_matches(".git");
    let (host, path) = if let Some(rest) = u.strip_prefix("https://").or_else(|| u.strip_prefix("http://")) {
        let rest = rest.rsplit_once('@').map(|(_, r)| r).unwrap_or(rest);
        rest.split_once('/')?
    } else if let Some(rest) = u.strip_prefix("ssh://") {
        let rest = rest.split_once('@').map(|(_, r)| r).unwrap_or(rest);
        let (h, p) = rest.split_once('/')?;
        (h.split(':').next()?, p)
    } else {
        let rest = u.split_once('@').map(|(_, r)| r).unwrap_or(u);
        rest.split_once(':')?
    };
    let known = ["github.com", "gitlab.com", "bitbucket.org"];
    if !known.iter().any(|k| host.ends_with(k)) && !host.contains("gitlab") && !host.contains("github") {
        return None;
    }
    Some(format!("https://{host}/{path}"))
}

// ---------------------------------------------------------- AI messages

/// Most of the staged diff a commit message is written from.
pub const AI_DIFF_CAP: usize = 24_000;

/// The staged diff for the message writer (`--cached`, or the tracked
/// changes when nothing is staged), cut to `AI_DIFF_CAP` bytes.
pub fn diff_for_message(root: &Path, staged: bool) -> Result<(String, bool), String> {
    let mut c = git(root);
    c.args(["diff", "--no-color", "--no-ext-diff", "-U3"]);
    if staged {
        c.arg("--cached");
    }
    let (ok, mut out) = run(c, None)?;
    if !ok {
        return Err(failure_summary(&out));
    }
    if out.trim().is_empty() {
        return Err("There are no changes to describe".into());
    }
    let cut = out.len() > AI_DIFF_CAP;
    if cut {
        let mut at = AI_DIFF_CAP;
        while !out.is_char_boundary(at) {
            at -= 1;
        }
        out.truncate(at);
        out.push_str("\n[diff truncated]\n");
    }
    Ok((out, cut))
}

/// The binary used for one-shot Claude runs (`IDE2_CLAUDE_BIN` overrides,
/// so tests can use a stub).
pub fn claude_bin() -> String {
    std::env::var("IDE2_CLAUDE_BIN").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "claude".into())
}

const MESSAGE_PROMPT: &str = "Write a git commit message for the diff below. First line: an imperative summary of at most 72 characters, no trailing period. If the change needs more explanation, add a blank line and a short body wrapped at 72 columns that says what changed and why. Match the style of these recent commit subjects if they show one. Reply with the commit message only: no quotes, no code fences, no preamble.";

/// A message writer: made first (so it can be cancelled before the process
/// even starts), then handed to `start_ai_message`. `cancel()` kills it.
#[derive(Clone, Default)]
pub struct AiMessageJob {
    child: std::sync::Arc<std::sync::Mutex<Option<std::process::Child>>>,
    cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl AiMessageJob {
    pub fn cancel(&self) {
        self.cancelled.store(true, std::sync::atomic::Ordering::SeqCst);
        if let Some(mut c) = self.child.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
    fn is_cancelled(&self) -> bool {
        self.cancelled.load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// Start `claude -p` on the diff with a small model; `on_text` receives the
/// message as it streams (each call: the text so far), `on_done` the final
/// result. Both run on the job's thread.
pub fn start_ai_message(
    job: &AiMessageJob,
    root: &Path,
    diff: String,
    recent: String,
    model: &str,
    on_text: impl Fn(String) + Send + 'static,
    on_done: impl FnOnce(Result<String, String>) + Send + 'static,
) -> Result<(), String> {
    if job.is_cancelled() {
        return Err("Cancelled".into());
    }
    let mut cmd = Command::new(claude_bin());
    cmd.args([
        "-p",
        "--model",
        model,
        "--output-format",
        "stream-json",
        "--verbose",
        "--include-partial-messages",
        "--no-session-persistence",
        "--strict-mcp-config",
        "--tools",
        "",
        "--system-prompt",
        "You write git commit messages. You never use tools.",
    ])
    .current_dir(root)
    .env_remove("CLAUDECODE")
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| format!("Could not start {}: {e}", claude_bin()))?;
    let prompt = format!("{MESSAGE_PROMPT}\n\nRecent commit subjects:\n{recent}\n\nDiff:\n{diff}");
    if let Some(mut sin) = child.stdin.take() {
        std::thread::spawn(move || {
            let _ = sin.write_all(prompt.as_bytes());
        });
    }
    let stdout = child.stdout.take().ok_or("no stdout")?;
    let mut stderr = child.stderr.take();
    *job.child.lock().unwrap_or_else(|e| e.into_inner()) = Some(child);
    let job = job.clone();
    std::thread::Builder::new()
        .name("ide2-ai-commit".into())
        .spawn(move || {
            use std::io::BufRead;
            let mut text = String::new();
            let mut final_text: Option<String> = None;
            let mut error: Option<String> = None;
            for line in std::io::BufReader::new(stdout).lines().map_while(Result::ok) {
                let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) else { continue };
                match v["type"].as_str().unwrap_or("") {
                    "stream_event" => {
                        let ev = &v["event"];
                        if ev["type"] == "content_block_delta" && ev["delta"]["type"] == "text_delta" {
                            text.push_str(ev["delta"]["text"].as_str().unwrap_or(""));
                            on_text(clean_message(&text));
                        }
                    }
                    "result" => {
                        if v["is_error"].as_bool().unwrap_or(false) {
                            error = Some(v["result"].as_str().unwrap_or("Claude failed").to_string());
                        } else if let Some(r) = v["result"].as_str() {
                            final_text = Some(r.to_string());
                        }
                    }
                    _ => {}
                }
            }
            let mut err_text = String::new();
            if let Some(e) = stderr.as_mut() {
                let _ = e.read_to_string(&mut err_text);
            }
            let reaped = job.child.lock().unwrap_or_else(|e| e.into_inner()).take().map(|mut c| c.wait().ok());
            let result = if job.is_cancelled() || reaped.is_none() {
                Err("Cancelled".into())
            } else if let Some(e) = error {
                Err(e)
            } else {
                let t = clean_message(final_text.as_deref().unwrap_or(&text));
                if t.is_empty() {
                    Err(err_text.lines().find(|l| !l.trim().is_empty()).unwrap_or("Claude returned no message").trim().to_string())
                } else {
                    Ok(t)
                }
            };
            on_done(result);
        })
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// The model's reply as a commit message: no code fences or quotes around
/// it, no trailing blank lines.
pub fn clean_message(s: &str) -> String {
    let mut t = s.trim();
    if let Some(rest) = t.strip_prefix("```") {
        t = rest.split_once('\n').map(|(_, r)| r).unwrap_or("");
        t = t.trim_end().trim_end_matches("```").trim();
    }
    if t.len() > 1 && t.starts_with('"') && t.ends_with('"') {
        t = &t[1..t.len() - 1];
    }
    t.to_string()
}

/// Recent commit subjects, for the message writer to match their style.
pub fn recent_subjects(root: &Path) -> String {
    let mut c = git(root);
    c.args(["log", "-8", "--format=%s"]);
    run(c, None).ok().filter(|r| r.0).map(|r| r.1).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sh(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git").arg("-C").arg(dir).args(args).env("GIT_CONFIG_NOSYSTEM", "1").output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn repo(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ide2-gitcli-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        sh(&dir, &["init", "-q", "-b", "main"]);
        sh(&dir, &["config", "user.name", "t"]);
        sh(&dir, &["config", "user.email", "t@t"]);
        sh(&dir, &["config", "commit.gpgsign", "false"]);
        dir
    }

    #[test]
    fn commit_amend_uncommit_round_trip() {
        let dir = repo("commit");
        std::fs::write(dir.join("a.txt"), "one\n").unwrap();
        sh(&dir, &["add", "a.txt"]);
        let r = commit(&dir, &CommitOpts { message: "first".into(), ..Default::default() });
        assert!(r.ok.is_ok(), "{r:?}");
        // Nothing staged: `-a` takes the tracked change.
        std::fs::write(dir.join("a.txt"), "two\n").unwrap();
        let r = commit(&dir, &CommitOpts { message: "second".into(), all: true, ..Default::default() });
        assert!(r.ok.is_ok(), "{r:?}");
        assert_eq!(last_message(&dir).as_deref(), Some("second"));
        let r = commit(&dir, &CommitOpts { message: "second, amended".into(), amend: true, ..Default::default() });
        assert!(r.ok.is_ok(), "{r:?}");
        assert_eq!(sh(&dir, &["rev-list", "--count", "HEAD"]).trim(), "2");
        assert_eq!(uncommit(&dir, false), Ok("second, amended".into()));
        assert_eq!(sh(&dir, &["diff", "--cached", "--name-only"]).trim(), "a.txt");
        // The first commit: the branch goes back to unborn.
        assert_eq!(uncommit(&dir, false), Ok("first".into()));
        assert!(matches!(uncommit(&dir, false), Err(UncommitError::Failed(_))));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn failing_hook_output_is_returned() {
        let dir = repo("hook");
        let hook = dir.join(".git/hooks/pre-commit");
        std::fs::write(&hook, "#!/bin/sh\necho 'lint: 2 problems in a.txt' >&2\nexit 1\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        std::fs::write(dir.join("a.txt"), "x\n").unwrap();
        sh(&dir, &["add", "a.txt"]);
        let r = commit(&dir, &CommitOpts { message: "m".into(), ..Default::default() });
        assert_eq!(r.ok, Err("lint: 2 problems in a.txt".into()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stage_and_unstage_one_hunk() {
        let dir = repo("hunk");
        let base: String = (1..=12).map(|i| format!("line {i}\n")).collect();
        std::fs::write(dir.join("f.txt"), &base).unwrap();
        sh(&dir, &["add", "f.txt"]);
        sh(&dir, &["commit", "-qm", "init"]);
        // Two separate changes: line 2 edited, a line inserted after 9.
        let buf = base.replace("line 2\n", "line two\n").replace("line 9\n", "line 9\nnew line\n");
        std::fs::write(dir.join("f.txt"), &buf).unwrap();
        // Stage only the second change (buffer lines [9, 10)).
        stage_hunk(&dir, "f.txt", &buf, 9, 10, true).unwrap();
        let cached = sh(&dir, &["diff", "--cached"]);
        assert!(cached.contains("+new line") && !cached.contains("line two"), "{cached}");
        // Stage the first as well, then unstage the second again.
        stage_hunk(&dir, "f.txt", &buf, 1, 2, true).unwrap();
        stage_hunk(&dir, "f.txt", &buf, 9, 10, false).unwrap();
        let cached = sh(&dir, &["diff", "--cached"]);
        assert!(cached.contains("+line two") && !cached.contains("new line"), "{cached}");
        // A deletion (line 5 removed) is staged at its seam.
        let buf2 = buf.replace("line 5\n", "");
        stage_hunk(&dir, "f.txt", &buf2, 4, 4, true).unwrap();
        assert!(sh(&dir, &["diff", "--cached"]).contains("-line 5"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn staging_one_hunk_of_a_crlf_file_keeps_crlf() {
        let dir = repo("hunk-crlf");
        std::fs::write(dir.join(".gitattributes"), "* -text\n").unwrap();
        let base: String = (1..=6).map(|i| format!("line {i}\r\n")).collect();
        std::fs::write(dir.join("w.txt"), &base).unwrap();
        sh(&dir, &["add", "."]);
        sh(&dir, &["commit", "-qm", "init"]);
        // The buffer as it goes to disk (`text_for_save`): CRLF.
        let buf = base.replace("line 2\r\n", "line two\r\n").replace("line 5\r\n", "line five\r\n");
        stage_hunk(&dir, "w.txt", &buf, 1, 2, true).unwrap();
        let cached = sh(&dir, &["diff", "--cached", "--numstat"]);
        assert!(cached.starts_with("1\t1\tw.txt"), "only line 2 staged: {cached}");
        let index = sh(&dir, &["show", ":w.txt"]);
        assert_eq!(index, base.replace("line 2\r\n", "line two\r\n"), "the index keeps CRLF");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn message_diff_is_capped() {
        let dir = repo("cap");
        std::fs::write(dir.join("big.txt"), "x\n").unwrap();
        sh(&dir, &["add", "big.txt"]);
        sh(&dir, &["commit", "-qm", "init"]);
        let big: String = (0..5000).map(|i| format!("line number {i}\n")).collect();
        std::fs::write(dir.join("big.txt"), &big).unwrap();
        sh(&dir, &["add", "big.txt"]);
        let (d, cut) = diff_for_message(&dir, true).unwrap();
        assert!(cut);
        assert!(d.len() <= AI_DIFF_CAP + 40 && d.ends_with("[diff truncated]\n"));
        // Nothing staged: the tracked changes are described instead.
        assert!(diff_for_message(&dir, false).is_err(), "no unstaged changes");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn web_links() {
        assert_eq!(web_base("git@github.com:owner/repo.git").as_deref(), Some("https://github.com/owner/repo"));
        assert_eq!(web_base("https://gitlab.com/g/sub/p.git").as_deref(), Some("https://gitlab.com/g/sub/p"));
        assert_eq!(web_base("ssh://git@github.com:22/o/r").as_deref(), Some("https://github.com/o/r"));
        assert_eq!(web_base("/srv/git/bare.git"), None);
        assert_eq!(clean_message("```\nFix it\n```"), "Fix it");
        assert_eq!(failure_summary("hint: x\nerror: a\nb\nc\nd\n"), "error: a · b · c");
    }
}
