//! Source Control, App side: commits through the `git` program (hooks,
//! signing, templates), amend, uncommit, the hunk workflow in the editor
//! (next / previous change, inline expansion, stage / unstage one hunk) and
//! AI-written commit messages. Backend calls are in `git_cli.rs`; the commit
//! box is drawn by `git_view.rs`, expanded hunks by `hunk_view.rs`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

use crate::git_cli::{self, AiMessageJob, CommitOpts, UncommitError};
use crate::hunks::{BlockButton, InlineBlock};
use crate::renderer::OverlayHit;
use crate::{App, BottomTab, ToastKind, UserEvent};

/// Results that come back from worker threads.
#[derive(Debug, Clone)]
pub enum GitEvent {
    /// A commit finished (the outcome itself follows as `GitCommitDone`).
    Committed { output: String, ok: bool, amend: bool },
    /// The last commit's message, for Amend.
    LastMessage(Option<String>),
    Uncommitted { result: Result<String, UncommitError>, forced: bool },
    /// `commit.template` of the repository at `root`.
    Template { root: PathBuf, text: Option<String> },
    /// Stage / unstage of one hunk finished.
    HunkDone { path: PathBuf, result: Result<String, String> },
    /// The AI commit message so far / at the end (`job` = generation).
    AiText { job: u64, text: String },
    AiDone { job: u64, result: Result<String, String> },
    /// Any other git program operation: what, and its outcome.
    Op { what: &'static str, result: Result<String, String>, reload: bool },
    /// Once a minute while auto fetch is on.
    FetchTick,
}

/// Clicks on the Source Control additions and on expanded hunks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GitHit {
    /// The chevron beside the commit button (Amend, Undo Last Commit…).
    CommitMenu,
    /// Write the message with Claude (or stop it).
    AiMessage,
    /// Leave amend mode.
    AmendOff,
    /// "Initialize Repository" in a folder that isn't one.
    InitRepo,
    /// A gutter change marker: expand / collapse that hunk (key: HEAD line).
    HunkToggle(u32),
    /// A button on an expanded hunk (key: its HEAD line).
    Hunk(u32, HunkAct),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HunkAct {
    Stage,
    Unstage,
    Revert,
    Prev,
    Next,
    Close,
}

/// Entries of the commit button's menu (and of the editor's context menu).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GitMenuItem {
    Commit,
    Amend,
    CancelAmend,
    Uncommit,
    GenerateMessage,
    StageHunk,
    ToggleHunk,
}

impl GitMenuItem {
    pub fn label(self) -> &'static str {
        match self {
            GitMenuItem::Commit => "Commit",
            GitMenuItem::Amend => "Amend Last Commit",
            GitMenuItem::CancelAmend => "Cancel Amend",
            GitMenuItem::Uncommit => "Undo Last Commit",
            GitMenuItem::GenerateMessage => "Write Message with Claude",
            GitMenuItem::StageHunk => "Stage / Unstage Change",
            GitMenuItem::ToggleHunk => "Show Change Inline",
        }
    }
}

/// Source Control state beyond the commit box itself (in `GitPanel`).
#[derive(Default)]
pub struct GitExtra {
    /// The next commit replaces the last one.
    pub amend: bool,
    /// What the box held before Amend filled in the last message.
    saved_msg: Option<String>,
    /// The repository whose template was looked up.
    template_root: Option<PathBuf>,
    template: Option<String>,
    /// A commit just went through: the template goes back in the box.
    refill: bool,
    /// AI message writer running, and its generation.
    pub ai: Option<AiMessageJob>,
    ai_job: u64,
    /// Expanded hunks per file, by their first HEAD line.
    expanded: HashMap<PathBuf, Vec<u32>>,
    /// Last background fetch, and whether the minute timer runs.
    last_fetch: Option<Instant>,
    fetch_timer: bool,
    /// A commit (`-a`) or pull waiting for Save All: files wait on their
    /// formatter one by one, and git must see them saved.
    after_save: Option<AfterSave>,
}

/// What runs once Save All has written every file.
pub(crate) enum AfterSave {
    Commit(CommitOpts),
    Pull,
    /// Pull / Sync from the status bar (`App::git_remote`), a stash (`App::git_job`).
    Remote(crate::git::RemoteOp),
    Job(crate::GitJob),
}

/// The block source tag for git hunks on `OpenFile::inline_blocks`.
pub const BLOCK_SOURCE: &str = "git";

/// Ask a yes / no question with a native dialog. Scripted runs answer from
/// `IDE2_TEST_CONFIRM` (`no` refuses; anything else, or unset, agrees).
fn confirm(title: &str, text: &str, yes: &str) -> bool {
    if !crate::dialogs_enabled() || crate::background_launch() {
        return std::env::var("IDE2_TEST_CONFIRM").map(|v| v != "no").unwrap_or(true);
    }
    match rfd::MessageDialog::new()
        .set_title(title)
        .set_description(text)
        .set_level(rfd::MessageLevel::Warning)
        .set_buttons(rfd::MessageButtons::OkCancelCustom(yes.into(), "Cancel".into()))
        .show()
    {
        rfd::MessageDialogResult::Ok => true,
        rfd::MessageDialogResult::Custom(label) => label == yes,
        _ => false,
    }
}

impl App {
    /// Run `f` on a thread; its result comes back as a `GitEvent`.
    fn git_spawn(&self, f: impl FnOnce(&Path) -> GitEvent + Send + 'static) {
        let (root, proxy) = (self.workspace_root.clone(), self.proxy.clone());
        std::thread::spawn(move || {
            let e = f(&root);
            let _ = proxy.send_event(UserEvent::GitMore(e));
        });
    }

    /// Append to the Output tab's "Git" channel.
    pub(crate) fn git_log_output(&mut self, title: &str, text: &str) {
        let i = match self.host.channels.iter().position(|c| c.name == "Git") {
            Some(i) => i,
            None => {
                self.host.channels.push(crate::exthost::Channel { name: "Git".into(), text: String::new() });
                self.host.channels.len() - 1
            }
        };
        let c = &mut self.host.channels[i];
        c.text.push_str(&format!("> {title}\n"));
        c.text.push_str(text.trim_end());
        c.text.push_str("\n\n");
        if c.text.len() > 256 * 1024 {
            let mut cut = c.text.len() - 192 * 1024;
            while !c.text.is_char_boundary(cut) {
                cut += 1;
            }
            c.text.drain(..cut);
        }
    }

    fn git_show_output(&mut self) {
        if let Some(i) = self.host.channels.iter().position(|c| c.name == "Git") {
            self.host.channel = i;
        }
        self.host.output_scroll = 0;
        self.terminal_visible = true;
        self.bottom_tab = BottomTab::Output;
    }

    // ------------------------------------------------------------ commit

    /// Commit with the panel's message through `git commit`: staged changes,
    /// or every tracked change when nothing is staged; `--amend` in amend
    /// mode.
    pub(crate) fn git_commit_cli(&mut self) {
        if self.git.is_none() {
            self.toast(ToastKind::Info, "Not a git repository");
            return;
        }
        if self.git_panel.committing {
            return;
        }
        let msg = self.git_panel.commit_msg.trim().to_string();
        if msg.is_empty() {
            self.toast(ToastKind::Error, "Enter a commit message first");
            return;
        }
        let staged = self.git_status.staged().next().is_some();
        let tracked = self.git_tracked_changes();
        let amend = self.git_panel.x.amend;
        if !staged && !amend && tracked == 0 {
            self.toast(ToastKind::Error, "Nothing to commit — no staged or tracked changes");
            return;
        }
        let all = !staged && !amend;
        if all {
            // `-a` commits what is on disk.
            self.save_all();
        }
        self.git_panel.committing = true;
        let opts = CommitOpts { message: msg, amend, all };
        if all && self.saving_all() {
            // The commit goes when the last file is written (`git_after_save_tick`).
            self.git_panel.x.after_save = Some(AfterSave::Commit(opts));
            self.request_redraw();
            return;
        }
        self.git_spawn_commit(opts);
    }

    fn git_spawn_commit(&mut self, opts: CommitOpts) {
        let (root, proxy) = (self.workspace_root.clone(), self.proxy.clone());
        std::thread::spawn(move || {
            let r = git_cli::commit(&root, &opts);
            let ok = r.ok.is_ok();
            let _ = proxy.send_event(UserEvent::GitMore(GitEvent::Committed { output: r.output, ok, amend: opts.amend }));
            let result = r.ok.map_err(|e| format!("{e} — full output in Output › Git"));
            let _ = proxy.send_event(UserEvent::GitCommitDone { result });
        });
        self.request_redraw();
    }

    /// Changed tracked files (what "Commit Tracked" would take).
    pub(crate) fn git_tracked_changes(&self) -> usize {
        use crate::git::FileStatus;
        self.git_status.unstaged().filter(|e| matches!(e.status, FileStatus::Modified | FileStatus::Deleted)).count()
    }

    /// Enter amend mode: the box gets the last commit's message.
    pub(crate) fn git_amend(&mut self, on: bool) {
        if self.git.is_none() {
            return;
        }
        if !on {
            if self.git_panel.x.amend {
                self.git_panel.x.amend = false;
                self.git_panel.commit_msg = self.git_panel.x.saved_msg.take().unwrap_or_default();
                self.git_panel.commit_field = crate::field::FieldState::at_end(&self.git_panel.commit_msg);
            }
            self.request_redraw();
            return;
        }
        if self.git_status.branch.is_none() {
            return;
        }
        self.git_panel.x.amend = true;
        self.show_sidebar_view(crate::SidebarView::SourceControl);
        self.git_panel.focused = true;
        self.git_spawn(|root| GitEvent::LastMessage(git_cli::last_message(root)));
        self.request_redraw();
    }

    pub(crate) fn git_uncommit(&mut self, force: bool) {
        if self.git.is_none() {
            return;
        }
        self.git_spawn(move |root| GitEvent::Uncommitted { result: git_cli::uncommit(root, force), forced: force });
    }

    /// The commit button's chevron: a menu of the other ways to commit.
    pub(crate) fn git_open_commit_menu(&mut self, x: f32, y: f32) {
        let mut items = vec![crate::CtxAction::Git(GitMenuItem::Commit)];
        items.push(crate::CtxAction::Git(if self.git_panel.x.amend { GitMenuItem::CancelAmend } else { GitMenuItem::Amend }));
        items.push(crate::CtxAction::Git(GitMenuItem::Uncommit));
        items.push(crate::CtxAction::Separator);
        items.push(crate::CtxAction::Git(GitMenuItem::GenerateMessage));
        self.ctx_menu = Some(crate::CtxMenu { x, y, items, path: None });
        self.request_redraw();
    }

    pub(crate) fn git_menu(&mut self, item: GitMenuItem) {
        use crate::commands::Command as C;
        match item {
            GitMenuItem::Commit => self.git_commit_cli(),
            GitMenuItem::Amend => self.git_amend(true),
            GitMenuItem::CancelAmend => self.git_amend(false),
            GitMenuItem::Uncommit => self.git_uncommit(false),
            GitMenuItem::GenerateMessage => self.git_ai_message(),
            GitMenuItem::StageHunk => self.run_command(C::GitStageHunk),
            GitMenuItem::ToggleHunk => self.run_command(C::GitToggleHunk),
        }
    }

    pub(crate) fn git_hit(&mut self, h: GitHit, x: f32, y: f32) {
        match h {
            GitHit::CommitMenu => self.git_open_commit_menu(x, y + 10.0),
            GitHit::AiMessage => self.git_ai_message(),
            GitHit::AmendOff => self.git_amend(false),
            GitHit::InitRepo => self.git_init(),
            GitHit::HunkToggle(key) => self.hunk_toggle_key(key),
            GitHit::Hunk(key, act) => self.hunk_act(key, act),
        }
        self.request_redraw();
    }

    /// A fresh status arrived: load the commit template once per repository,
    /// and fetch in the background when it is due.
    pub(crate) fn git_status_arrived(&mut self) {
        let root = self.workspace_root.clone();
        if self.git.is_some() && self.git_panel.x.template_root.as_ref() != Some(&root) {
            self.git_panel.x.template_root = Some(root);
            self.git_spawn(|root| GitEvent::Template { root: root.to_path_buf(), text: git_cli::template(root) });
        }
        if std::mem::take(&mut self.git_panel.x.refill) && self.git_panel.commit_msg.is_empty() {
            if let Some(t) = self.git_panel.x.template.clone() {
                // The caret goes to the end of the summary line.
                self.git_panel.commit_field = crate::field::FieldState { cursor: t.find('\n').unwrap_or(t.len()), anchor: None };
                self.git_panel.commit_msg = t;
            }
        }
        self.git_auto_fetch_tick();
    }

    /// Save All is still writing (a formatter is busy): run `what` once it
    /// is done instead of now. Returns whether it was put off.
    pub(crate) fn git_after_save(&mut self, what: AfterSave) -> bool {
        if !self.saving_all() {
            return false;
        }
        self.git_panel.x.after_save = Some(what);
        self.request_redraw();
        true
    }

    /// Called from `about_to_wait`: a commit or pull waiting for Save All
    /// goes once every file is written (formatters answered or timed out).
    pub(crate) fn git_after_save_tick(&mut self) {
        if self.git_panel.x.after_save.is_none() || self.saving_all() {
            return;
        }
        match self.git_panel.x.after_save.take() {
            Some(AfterSave::Commit(opts)) => self.git_spawn_commit(opts),
            Some(AfterSave::Pull) => self.git_spawn(|root| GitEvent::Op { what: "Pull (rebase)", result: git_cli::pull_rebase(root), reload: true }),
            Some(AfterSave::Remote(op)) => self.git_remote(op),
            Some(AfterSave::Job(job)) => self.git_job(job),
            None => {}
        }
        self.request_redraw();
    }

    /// Background fetch every `git_auto_fetch_minutes` (0 = off). A
    /// thread wakes the app once a minute while it is on (nothing runs
    /// while it is off).
    pub(crate) fn git_auto_fetch_tick(&mut self) {
        let mins = self.user_settings.git_auto_fetch_minutes;
        if mins == 0 || self.git.is_none() || self.git_status.busy.is_some() || !self.git_status.has_upstream {
            return;
        }
        if !self.git_panel.x.fetch_timer {
            self.git_panel.x.fetch_timer = true;
            let proxy = self.proxy.clone();
            let _ = std::thread::Builder::new().name("ide2-git-fetch".into()).spawn(move || loop {
                std::thread::sleep(std::time::Duration::from_secs(60));
                if proxy.send_event(UserEvent::GitMore(GitEvent::FetchTick)).is_err() {
                    return;
                }
            });
        }
        let due = self.git_panel.x.last_fetch.is_none_or(|t| t.elapsed().as_secs() >= mins as u64 * 60);
        if due {
            self.git_panel.x.last_fetch = Some(Instant::now());
            // Quietly: no busy label, no toast; the status refresh shows ↓.
            self.git_spawn(|root| GitEvent::Op { what: "auto-fetch", result: crate::git::git_cmd(root, &["fetch", "--prune", "--quiet"]).map(|_| String::new()), reload: false });
        }
    }

    pub(crate) fn git_event(&mut self, e: GitEvent) {
        match e {
            GitEvent::Committed { output, ok, amend } => {
                let title = format!("git commit{}{}", if amend { " --amend" } else { "" }, if ok { "" } else { " (failed)" });
                self.git_log_output(&title, if output.trim().is_empty() { "(no output)" } else { &output });
                if ok {
                    self.git_panel.x.amend = false;
                    self.git_panel.x.saved_msg = None;
                    self.git_panel.x.refill = true;
                    if let Some(g) = self.git.as_ref() {
                        g.refresh();
                    }
                    // Hooks may have rewritten files: clean buffers follow.
                    self.reload_clean_buffers();
                } else {
                    self.git_show_output();
                }
            }
            GitEvent::LastMessage(msg) => {
                if self.git_panel.x.amend {
                    let p = &mut self.git_panel;
                    p.x.saved_msg = Some(std::mem::take(&mut p.commit_msg));
                    p.commit_msg = msg.unwrap_or_default();
                    p.commit_field = crate::field::FieldState::at_end(&p.commit_msg);
                }
            }
            GitEvent::Uncommitted { result, forced } => match result {
                Ok(msg) => {
                    if self.git_panel.commit_msg.trim().is_empty() || self.git_panel.commit_msg == self.git_panel.x.template.clone().unwrap_or_default() {
                        self.git_panel.commit_msg = msg.clone();
                        self.git_panel.commit_field = crate::field::FieldState::at_end(&msg);
                    }
                    let first = msg.lines().next().unwrap_or("").to_string();
                    self.timeline_git(format!("Git: undo commit {first}"), false);
                    self.toast(ToastKind::Success, format!("Undid “{first}”; its changes are staged"));
                    if let Some(g) = self.git.as_ref() {
                        g.refresh();
                    }
                    self.refresh_git_diff();
                }
                Err(UncommitError::Pushed(remotes)) if !forced => {
                    let on = remotes.join(", ");
                    if confirm("Undo a pushed commit?", &format!("The last commit is already on {on}. Undoing it rewrites history others may have; you would have to force-push. Undo it anyway?"), "Undo Commit") {
                        self.git_uncommit(true);
                    } else {
                        self.toast(ToastKind::Info, format!("Kept the commit (it is on {on})"));
                    }
                }
                Err(UncommitError::Pushed(_)) => {}
                Err(UncommitError::Failed(e)) => self.toast(ToastKind::Error, format!("Undo commit failed: {e}")),
            },
            GitEvent::Template { root, text } => {
                if root == self.workspace_root {
                    if let Some(t) = &text {
                        if self.git_panel.commit_msg.is_empty() && !self.git_panel.x.amend {
                            self.git_panel.commit_msg = t.clone();
                            self.git_panel.commit_field = crate::field::FieldState { cursor: t.find('\n').unwrap_or(t.len()), anchor: None };
                        }
                    }
                    self.git_panel.x.template = text;
                }
            }
            GitEvent::HunkDone { path, result } => {
                match result {
                    Ok(_) => {}
                    Err(e) => self.toast(ToastKind::Error, e),
                }
                if let Some(g) = self.git.as_ref() {
                    g.refresh();
                    if let Some(f) = self.files.iter().find(|f| f.path == path && f.is_doc()) {
                        g.diff_file(f.path.clone(), f.editor.buffer.rope().clone());
                    }
                }
            }
            GitEvent::AiText { job, text } => {
                if job == self.git_panel.x.ai_job && self.git_panel.x.ai.is_some() {
                    self.git_panel.commit_msg = text;
                    self.git_panel.commit_field = crate::field::FieldState::at_end(&self.git_panel.commit_msg);
                }
            }
            GitEvent::AiDone { job, result } => {
                if job != self.git_panel.x.ai_job {
                    return;
                }
                self.git_panel.x.ai = None;
                match result {
                    Ok(t) => {
                        self.git_panel.commit_msg = t;
                        self.git_panel.commit_field = crate::field::FieldState::at_end(&self.git_panel.commit_msg);
                    }
                    Err(e) if e == "Cancelled" => {}
                    Err(e) => self.toast(ToastKind::Error, format!("Couldn't write a message: {e}")),
                }
            }
            GitEvent::FetchTick => {
                self.git_auto_fetch_tick();
                return;
            }
            GitEvent::Op { what, result, reload } => {
                match &result {
                    Ok(msg) if !msg.is_empty() => self.toast(ToastKind::Success, msg.clone()),
                    Ok(_) => {}
                    Err(e) if what == "auto-fetch" => tracing::info!("auto-fetch: {e}"),
                    Err(e) => self.toast(ToastKind::Error, format!("{what} failed: {e}")),
                }
                if what == "init" && result.is_ok() {
                    self.git = crate::git::GitBridge::start(self.proxy.clone(), &self.workspace_root);
                    self.git_panel.x.template_root = None;
                }
                if reload {
                    self.reload_clean_buffers();
                }
                self.git_status.busy = None;
                if let Some(g) = self.git.as_ref() {
                    g.refresh();
                }
                self.refresh_git_diff();
            }
        }
        self.request_redraw();
    }

    // ------------------------------------------------------- AI message

    /// Write the commit message with Claude from the staged diff (or the
    /// tracked changes when nothing is staged), streamed into the box. A
    /// second call while it runs cancels it.
    pub(crate) fn git_ai_message(&mut self) {
        if let Some(job) = self.git_panel.x.ai.take() {
            job.cancel();
            self.toast(ToastKind::Info, "Stopped writing the message");
            self.request_redraw();
            return;
        }
        if self.git.is_none() {
            self.toast(ToastKind::Info, "Not a git repository");
            return;
        }
        let staged = self.git_status.staged().next().is_some();
        self.git_panel.x.ai_job += 1;
        let job_id = self.git_panel.x.ai_job;
        let job = AiMessageJob::default();
        let handle = job.clone();
        self.git_panel.x.ai = Some(job);
        let model = self.user_settings.git_ai_model.clone();
        let (root, proxy) = (self.workspace_root.clone(), self.proxy.clone());
        std::thread::spawn(move || {
            let send = |e: GitEvent| {
                let _ = proxy.send_event(UserEvent::GitMore(e));
            };
            let (diff, _cut) = match git_cli::diff_for_message(&root, staged) {
                Ok(d) => d,
                Err(e) => return send(GitEvent::AiDone { job: job_id, result: Err(e) }),
            };
            let recent = git_cli::recent_subjects(&root);
            let p1 = proxy.clone();
            let p2 = proxy.clone();
            let started = git_cli::start_ai_message(
                &handle,
                &root,
                diff,
                recent,
                &model,
                move |text| {
                    let _ = p1.send_event(UserEvent::GitMore(GitEvent::AiText { job: job_id, text }));
                },
                move |result| {
                    let _ = p2.send_event(UserEvent::GitMore(GitEvent::AiDone { job: job_id, result }));
                },
            );
            if let Err(e) = started {
                send(GitEvent::AiDone { job: job_id, result: Err(e) });
            }
        });
        self.show_sidebar_view(crate::SidebarView::SourceControl);
        self.request_redraw();
    }

    // ------------------------------------------------------- repository

    /// Delete Branch… (0: pick one) / Rename Branch… (1: type the current
    /// branch's new name).
    pub(crate) fn git_branch_prompt(&mut self, op: u8) {
        if self.git.is_none() {
            self.toast(ToastKind::Info, "Not a git repository");
            return;
        }
        let (branches, current) = match crate::git::list_branches(&self.workspace_root) {
            Ok(b) => b,
            Err(e) => return self.toast(ToastKind::Error, format!("Could not list branches: {}", e.message())),
        };
        if op == 0 {
            let others: Vec<String> = branches.into_iter().filter(|b| Some(b) != current.as_ref()).collect();
            if others.is_empty() {
                return self.toast(ToastKind::Info, "There is no other branch to delete");
            }
            self.open_pick(crate::PickKind::GitBranch(0), "Delete a branch (not the current one)", others, Vec::new(), None);
        } else {
            let Some(cur) = current else { return };
            self.open_pick(crate::PickKind::GitBranch(1), &format!("New name for {cur}"), Vec::new(), Vec::new(), None);
            if let Some(p) = self.palette.as_mut() {
                p.query = cur.clone();
                p.field = crate::field::FieldState::at_end(&cur);
            }
        }
        self.request_redraw();
    }

    pub(crate) fn git_branch_pick(&mut self, op: u8, item: &str) {
        // Compare with Branch… (`diff_tab.rs`).
        if op == 2 {
            return self.diff_compare_branch(item);
        }
        self.palette = None;
        let name = item.trim().to_string();
        if name.is_empty() {
            return;
        }
        if op == 0 {
            let root = self.workspace_root.clone();
            match git_cli::delete_branch(&root, &name, false) {
                Ok(m) => {
                    self.timeline_git(format!("Git: deleted branch {name}"), false);
                    self.toast(ToastKind::Success, m);
                }
                Err(e) if e.contains("not fully merged") => {
                    if confirm("Delete an unmerged branch?", &format!("{name} has commits that are on no other branch. Delete it anyway? Its commits can only be found through the reflog afterwards."), "Delete Branch") {
                        match git_cli::delete_branch(&root, &name, true) {
                            Ok(m) => self.toast(ToastKind::Success, m),
                            Err(e) => self.toast(ToastKind::Error, e),
                        }
                    }
                }
                Err(e) => self.toast(ToastKind::Error, e),
            }
        } else {
            let Some(cur) = self.git_status.branch.clone() else { return };
            if cur == name {
                return;
            }
            self.git_spawn(move |root| GitEvent::Op { what: "Rename branch", result: git_cli::rename_branch(root, &cur, &name), reload: false });
        }
        if let Some(g) = self.git.as_ref() {
            g.refresh();
        }
        self.request_redraw();
    }

    pub(crate) fn git_init(&mut self) {
        if self.git.is_some() {
            return;
        }
        if self.no_folder() {
            self.toast(ToastKind::Info, "Open a folder first");
            return;
        }
        self.git_spawn(|root| GitEvent::Op { what: "init", result: git_cli::init_repo(root), reload: false });
    }

    /// Pull with rebase / push with lease, with the busy label.
    pub(crate) fn git_remote_extra(&mut self, force_push: bool) {
        if self.git.is_none() || self.git_status.busy.is_some() {
            return;
        }
        if !force_push {
            self.save_all();
        }
        self.git_status.busy = Some(if force_push { "Pushing…" } else { "Pulling…" });
        if !force_push && self.saving_all() {
            self.git_panel.x.after_save = Some(AfterSave::Pull);
            self.request_redraw();
            return;
        }
        if force_push {
            self.git_spawn(|root| GitEvent::Op { what: "Force push", result: git_cli::force_push(root), reload: false });
        } else {
            self.git_spawn(|root| GitEvent::Op { what: "Pull (rebase)", result: git_cli::pull_rebase(root), reload: true });
        }
        self.request_redraw();
    }

    /// Copy a GitHub / GitLab link to the caret line or the selected lines.
    pub(crate) fn git_copy_permalink(&mut self) {
        let f = self.active_file();
        if f.is_view() || self.git.is_none() {
            return;
        }
        let sel = *f.editor.buffer.selections.primary();
        let (l0, _) = f.editor.buffer.offset_to_line_col(sel.start());
        let (mut l1, c1) = f.editor.buffer.offset_to_line_col(sel.end());
        if l1 > l0 && c1 == 0 {
            l1 -= 1;
        }
        let path = f.path.clone();
        let root = self.workspace_root.clone();
        let Some(rel) = git_cli::repo_rel(&root, &path) else { return };
        match git_cli::permalink(&root, &rel, l0 as u32 + 1, l1 as u32 + 1) {
            Ok(url) => {
                // A background test run leaves the owner's clipboard alone.
                if !crate::external_suppressed(format!("clipboard {url}")) {
                    self.set_clipboard(&url);
                }
                self.toast(ToastKind::Info, format!("Copied {url}"));
            }
            Err(e) => self.toast(ToastKind::Error, e),
        }
    }

    // ------------------------------------------------- hunks in the editor

    /// Cursor line of the active text document, if it is one.
    fn caret_line(&self) -> Option<u32> {
        let f = self.active_file();
        if f.is_view() {
            return None;
        }
        Some(f.editor.buffer.offset_to_line_col(f.editor.buffer.selections.primary().head).0 as u32)
    }

    /// Move the caret to the next (`dir > 0`) or previous change against
    /// HEAD in the active file, wrapping at the ends. Returns whether it
    /// moved. (Vim's `]c` / `[c` call this too.)
    pub fn goto_change(&mut self, dir: i32) -> bool {
        // A diff tab moves between its own changes (`diff_tab.rs`).
        if self.diff_tab_goto_change(dir) {
            return true;
        }
        let Some(line) = self.caret_line() else { return false };
        let target = {
            let f = self.active_file();
            let last = f.editor.buffer.line_count().saturating_sub(1) as u32;
            let starts: Vec<u32> = f.git_diff.hunks.iter().map(|g| g.hunk.new_start.min(last)).collect();
            if starts.is_empty() {
                None
            } else {
                let cur = f.git_diff.hunks.iter().position(|g| g.hunk.new_lines > 0 && line >= g.hunk.new_start && line < g.hunk.new_end());
                let n = starts.len();
                let i = if dir > 0 {
                    match cur {
                        Some(i) => (i + 1) % n,
                        None => starts.iter().position(|&s| s > line).unwrap_or(0),
                    }
                } else {
                    match cur {
                        Some(i) => (i + n - 1) % n,
                        None => starts.iter().rposition(|&s| s < line).unwrap_or(n - 1),
                    }
                };
                Some(starts[i])
            }
        };
        let Some(t) = target else {
            self.toast(ToastKind::Info, "No changes in this file");
            return false;
        };
        self.goto_line_col(t, 0);
        let f = self.active_file_mut();
        f.editor.scroll_cursor(ide_editor::editor::ScrollTo::Center);
        self.request_redraw();
        true
    }

    /// Show / hide the change at the caret inline (⌘').
    pub(crate) fn hunk_toggle_at_cursor(&mut self) {
        let Some(line) = self.caret_line() else { return };
        let key = self.active_file().git_diff.hunk_at(line).map(|g| g.hunk.old_start);
        match key {
            Some(k) => self.hunk_toggle_key(k),
            None => self.toast(ToastKind::Info, "No change at the cursor"),
        }
    }

    fn hunk_toggle_key(&mut self, key: u32) {
        let path = self.active_file().path.clone();
        let list = self.git_panel.x.expanded.entry(path.clone()).or_default();
        if let Some(i) = list.iter().position(|&k| k == key) {
            list.remove(i);
        } else {
            list.push(key);
        }
        self.hunks_rebuild(&path);
        self.sync_viewport();
        self.request_redraw();
    }

    /// Rebuild the inline blocks of `path`'s open views from its hunks and
    /// which of them are expanded.
    pub(crate) fn hunks_rebuild(&mut self, path: &Path) {
        let keys = self.git_panel.x.expanded.get(path).cloned().unwrap_or_default();
        let mut alive: Vec<u32> = Vec::new();
        use crate::commands::Command as C;
        let (k_stage, k_prev, k_next) = (C::GitStageHunk.shortcut(), C::GitPrevChange.shortcut(), C::GitNextChange.shortcut());
        for f in self.files.iter_mut().filter(|f| f.path == path && f.is_doc()) {
            f.inline_blocks.retain(|b| b.source != BLOCK_SOURCE);
            if keys.is_empty() {
                continue;
            }
            let buf = &f.editor.buffer;
            let line_text = |l: u32| buf.line(l as usize).map(|s| s.trim_end_matches(['\n', '\r']).to_string()).unwrap_or_default();
            let total = f.git_diff.hunks.len();
            for (i, g) in f.git_diff.hunks.iter().enumerate() {
                let key = g.hunk.old_start;
                if !keys.contains(&key) {
                    continue;
                }
                alive.push(key);
                let mut b = InlineBlock::for_hunk(&g.hunk, &line_text);
                b.source = BLOCK_SOURCE;
                let hit = |a: HunkAct| OverlayHit::GitMore(GitHit::Hunk(key, a));
                b.buttons = vec![
                    if g.staged {
                        BlockButton { label: "Unstage".into(), key: k_stage.clone(), hit: hit(HunkAct::Unstage), primary: true }
                    } else {
                        BlockButton { label: "Stage".into(), key: k_stage.clone(), hit: hit(HunkAct::Stage), primary: true }
                    },
                    BlockButton { label: "Revert".into(), key: None, hit: hit(HunkAct::Revert), primary: false },
                    BlockButton { label: "↑".into(), key: k_prev.clone(), hit: hit(HunkAct::Prev), primary: false },
                    BlockButton { label: "↓".into(), key: k_next.clone(), hit: hit(HunkAct::Next), primary: false },
                    BlockButton { label: "✕".into(), key: None, hit: hit(HunkAct::Close), primary: false },
                ];
                let mut note = format!("{} of {total}", i + 1);
                if g.hunk.old_lines > 0 {
                    note.push_str(&format!("  −{}", g.hunk.old_lines));
                }
                if g.hunk.new_lines > 0 {
                    note.push_str(&format!("  +{}", g.hunk.new_lines));
                }
                if g.staged {
                    note.push_str("  · staged");
                }
                b.note = note;
                f.inline_blocks.push(b);
            }
            f.inline_blocks.sort_by_key(|b| b.anchor);
        }
        // Hunks that went away (reverted, committed) stay collapsed.
        if let Some(list) = self.git_panel.x.expanded.get_mut(path) {
            list.retain(|k| alive.contains(k));
        }
    }

    /// A button on an expanded hunk.
    fn hunk_act(&mut self, key: u32, act: HunkAct) {
        let Some(g) = self.active_file().git_diff.hunks.iter().find(|g| g.hunk.old_start == key).cloned() else { return };
        match act {
            HunkAct::Stage | HunkAct::Unstage => self.hunk_stage(&g, act == HunkAct::Stage),
            HunkAct::Revert => {
                let line = g.hunk.new_start.min(self.active_file().editor.buffer.line_count().saturating_sub(1) as u32);
                self.goto_line_col(line, 0);
                self.git_revert_change();
            }
            HunkAct::Prev | HunkAct::Next => {
                // The expansion moves along with the caret.
                let line = g.hunk.new_start.min(self.active_file().editor.buffer.line_count().saturating_sub(1) as u32);
                self.goto_line_col(line, 0);
                if self.goto_change(if act == HunkAct::Next { 1 } else { -1 }) {
                    let path = self.active_file().path.clone();
                    let here = self.caret_line().and_then(|l| self.active_file().git_diff.hunk_at(l).map(|g| g.hunk.old_start));
                    let list = self.git_panel.x.expanded.entry(path.clone()).or_default();
                    list.retain(|&k| k != key);
                    if let Some(h) = here {
                        if !list.contains(&h) {
                            list.push(h);
                        }
                    }
                    self.hunks_rebuild(&path);
                    self.sync_viewport();
                }
            }
            HunkAct::Close => self.hunk_toggle_key(key),
        }
    }

    /// Stage or unstage the change at the caret (the command toggles: a
    /// staged change is unstaged). `and_next` moves on to the next change.
    pub(crate) fn hunk_stage_at_cursor(&mut self, and_next: bool) {
        let Some(line) = self.caret_line() else { return };
        let Some(g) = self.active_file().git_diff.hunk_at(line).cloned() else {
            self.toast(ToastKind::Info, "No change at the cursor");
            return;
        };
        self.hunk_stage(&g, !g.staged);
        if and_next {
            self.goto_change(1);
        }
    }

    fn hunk_stage(&mut self, g: &crate::git::GutterHunk, stage: bool) {
        if self.git.is_none() {
            return;
        }
        let f = self.active_file();
        let path = f.path.clone();
        // As the file is on disk (its own line endings), which is what the
        // gutter's hunks and the index compare against.
        let text = f.editor.buffer.text_for_save();
        let (s, e) = (g.hunk.new_start, g.hunk.new_end());
        let what = if stage { "Stage change" } else { "Unstage change" };
        self.timeline_git(format!("Git: {} in {}", what.to_lowercase(), path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()), false);
        self.git_spawn(move |root| {
            let result = match git_cli::repo_rel(root, &path) {
                Some(rel) => git_cli::stage_hunk(root, &rel, &text, s, e, stage),
                None => Err("The file is outside the repository".into()),
            };
            GitEvent::HunkDone { path, result }
        });
    }

    /// `STATE git…` lines for scripted tests.
    pub(crate) fn git_state_lines(&self) -> Vec<String> {
        let f = self.active_file();
        let hunks: Vec<String> = f
            .git_diff
            .hunks
            .iter()
            .map(|g| format!("{}+{}/-{}{}", g.hunk.new_start + 1, g.hunk.new_lines, g.hunk.old_lines, if g.staged { "S" } else { "" }))
            .collect();
        let blocks: Vec<String> = f.inline_blocks.iter().map(|b| format!("{}@{}:{}rows[{}]", b.source, b.anchor + 1, b.rows(), b.buttons.iter().map(|x| x.label.as_str()).collect::<Vec<_>>().join(","))).collect();
        vec![
            format!(
                "STATE gitpanel: msg={:?} amend={} committing={} ai={} staged={} tracked={} ahead={} behind={} fetched={}",
                self.git_panel.commit_msg,
                self.git_panel.x.amend,
                self.git_panel.committing,
                self.git_panel.x.ai.is_some(),
                self.git_status.staged().count(),
                self.git_tracked_changes(),
                self.git_status.ahead,
                self.git_status.behind,
                self.git_panel.x.last_fetch.is_some(),
            ),
            format!("STATE hunks: {} [{}] blocks=[{}] viewport_rows={}", f.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(), hunks.join(" "), blocks.join(" "), f.editor.viewport.height_rows),
        ]
    }

    /// Test hooks: `git:amend`, `git:uncommit`, `git:ai`, `git:expand`,
    /// `git:next`, `git:prev`, `git:stage`, `git:stagenext`,
    /// `git:hunk:N:ACT` (N = 1-based hunk, ACT stage|unstage|revert|next|prev|close),
    /// `git:output`.
    pub(crate) fn git_test_hook(&mut self, rest: &str) {
        match rest {
            "amend" => self.git_amend(true),
            "amendoff" => self.git_amend(false),
            "uncommit" => self.git_uncommit(false),
            "ai" => self.git_ai_message(),
            "commit" => self.git_commit_cli(),
            "expand" => self.hunk_toggle_at_cursor(),
            "next" => {
                self.goto_change(1);
            }
            "prev" => {
                self.goto_change(-1);
            }
            "stage" => self.hunk_stage_at_cursor(false),
            "stagenext" => self.hunk_stage_at_cursor(true),
            "permalink" => self.git_copy_permalink(),
            "output" => {
                let text = self.host.channels.iter().find(|c| c.name == "Git").map(|c| c.text.clone()).unwrap_or_default();
                for l in text.lines() {
                    eprintln!("GITOUT {l}");
                }
            }
            _ => {
                if let Some(spec) = rest.strip_prefix("hunk:") {
                    let (n, act) = spec.split_once(':').unwrap_or((spec, "stage"));
                    let n: usize = n.parse().unwrap_or(1);
                    let key = self.active_file().git_diff.hunks.get(n.saturating_sub(1)).map(|g| g.hunk.old_start);
                    let act = match act {
                        "unstage" => HunkAct::Unstage,
                        "revert" => HunkAct::Revert,
                        "next" => HunkAct::Next,
                        "prev" => HunkAct::Prev,
                        "close" => HunkAct::Close,
                        "toggle" => {
                            if let Some(k) = key {
                                self.hunk_toggle_key(k);
                            }
                            return;
                        }
                        _ => HunkAct::Stage,
                    };
                    match key {
                        Some(k) => self.hunk_act(k, act),
                        None => eprintln!("SCRIPT ! no hunk {n}"),
                    }
                } else {
                    eprintln!("SCRIPT ! unknown git hook {rest:?}");
                }
            }
        }
        self.request_redraw();
    }
}
