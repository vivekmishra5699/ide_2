//! Per-hunk review of Claude's edits in the normal editor.
//!
//! Every file Claude changed in the conversation (the Claude panel's
//! edited-files bar, `chat_extras.rs`) shows each of Claude's changes as an
//! expanded hunk in the editor (`hunks::InlineBlock`, source `"claude"`):
//! the removed lines above, the added lines tinted, Keep / Reject buttons,
//! next / previous, Keep all / Reject all. Keys (⌥⌘↩ keep, ⌥⌘⌫ reject, with
//! ⇧ for the whole file, ⌥F5 / ⇧⌥F5 next / previous) act on the hunk at the
//! caret. Reject puts the hunk's old lines back in the buffer as one undo
//! step (on a dirty buffer too); Keep dismisses it. The bar's counts and
//! its per-file Reject go through the same hunks.
//!
//! Telling Claude's lines from the user's: `base` is the file with Claude's
//! unreviewed changes taken out, `seen` the text it was last reconciled
//! with. The Timeline holds every recorded change to the file since just
//! before Claude's first one (with snapshots before and after): a change
//! made by one of the conversation's turns moves `seen` only; any other
//! (the user's save, a formatter, a shell) is carried into `base` as well
//! (`hunks::rebase`), except where it touches Claude's lines — there it
//! becomes part of Claude's change. The buffer's unsaved edits are carried
//! the same way each time the text changes, so Claude's hunks are
//! `diff_hunks(rebase(base, seen, buffer), buffer)`: the user's own edits
//! elsewhere never show as Claude's. Keep folds a hunk into `base`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use crate::hunks::{self, BlockButton, InlineBlock, TextHunk};
use crate::renderer::OverlayHit;
use crate::timeline::FileState;
use crate::{App, ToastKind};

/// The block source tag on `OpenFile::inline_blocks`.
pub const BLOCK_SOURCE: &str = "claude";

/// Buttons on a hunk (the hunk's index in the active file's review).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReviewHit {
    Keep(u32),
    Reject(u32),
    Next(u32),
    Prev(u32),
    KeepAll,
    RejectAll,
}

#[derive(Default)]
pub struct AgentReview {
    files: HashMap<PathBuf, FileReview>,
    /// Timeline snapshots by hash, as `\n` text (`None`: not UTF-8 text).
    blobs: HashMap<String, Option<Rc<str>>>,
    /// Snapshots asked of the reader thread and not back yet.
    asked: HashSet<String>,
    /// Claude's `Edit` / `MultiEdit` calls under way: tool id → the file
    /// and its replacements `(old, new, all)`, to carry into a buffer with
    /// unsaved edits when the write lands (`agent_review_tool_result`).
    edits_under_way: HashMap<String, (PathBuf, Vec<(String, String, bool)>)>,
}

#[derive(Default)]
struct FileReview {
    rel: String,
    base_ts: i64,
    turns: Vec<u64>,
    /// `(base, seen)` once the first snapshot is in.
    texts: Option<(String, String)>,
    /// Timeline changes folded in, up to this sequence number.
    last_seq: u64,
    /// Why it can't be reviewed hunk by hunk (a snapshot is missing or not
    /// text): the bar falls back to the whole file.
    broken: Option<String>,
    /// What the hunks were computed from: `base` with the text's other
    /// edits carried in, the text's buffer version (`None`: the disk).
    shown_base: String,
    shown_version: Option<u64>,
    hunks: Vec<TextHunk>,
    reviewed: u32,
    ready: bool,
}

/// What `agent_review_changes` found for one file.
struct Pending {
    seq: u64,
    claude: bool,
    before: FileState,
    after: FileState,
}

fn text_of(st: &FileState, blobs: &HashMap<String, Option<Rc<str>>>) -> Result<Option<Rc<str>>, String> {
    match st {
        FileState::Absent => Ok(Some(Rc::from(""))),
        FileState::Unknown => Err("no copy from before Claude's change was recorded".into()),
        FileState::Blob(h) => match blobs.get(h) {
            Some(Some(t)) => Ok(Some(t.clone())),
            Some(None) => Err("its snapshot is not UTF-8 text".into()),
            None => Ok(None),
        },
    }
}

/// `text` with Claude's `Edit` replacements applied as the tool applies
/// them to the file: each `old` must occur exactly once (or `all`). `None`
/// when one doesn't fit (the user's unsaved edits changed that text).
fn apply_replacements(text: &str, edits: &[(String, String, bool)]) -> Option<String> {
    let mut out = text.to_string();
    for (old, new, all) in edits {
        if old.is_empty() {
            return None;
        }
        let n = out.matches(old.as_str()).count();
        if n == 0 || (n > 1 && !all) {
            return None;
        }
        out = if *all { out.replace(old.as_str(), new) } else { out.replacen(old.as_str(), new, 1) };
    }
    Some(out)
}

impl App {
    /// The edited-files state of the conversation(s) whose changes are
    /// reviewed: `(file, workspace-relative path, moment before Claude's
    /// first change, Timeline events of the turns)`.
    fn agent_review_sources(&self) -> Vec<(PathBuf, String, i64, Vec<u64>)> {
        self.chat.extra.edits.agent_file_baselines()
    }

    /// The Timeline or the edited-files bar changed: pick up new changes,
    /// drop files no longer listed, refresh what the editor shows.
    pub(crate) fn agent_review_sync(&mut self) {
        let on_screen = self.review_on_screen();
        let sources = self.agent_review_sources();
        let listed: HashSet<&PathBuf> = sources.iter().map(|s| &s.0).collect();
        let gone: Vec<PathBuf> = self.review.files.keys().filter(|p| !listed.contains(p)).cloned().collect();
        for p in &gone {
            self.review.files.remove(p);
            self.agent_review_blocks(p);
        }
        // A view renamed or moved since keeps no block of a file that is
        // no longer reviewed.
        let reviewed: HashSet<PathBuf> = self.review.files.keys().cloned().collect();
        for f in self.files.iter_mut().filter(|_| on_screen) {
            if f.inline_blocks.iter().any(|b| b.source == BLOCK_SOURCE) && !reviewed.contains(&f.path) {
                f.inline_blocks.retain(|b| b.source != BLOCK_SOURCE);
            }
        }
        if self.review.files.is_empty() && sources.is_empty() {
            self.review.blobs.clear();
            return;
        }
        let mut want: Vec<String> = Vec::new();
        let mut touched: Vec<PathBuf> = Vec::new();
        for (path, rel, base_ts, turns) in sources {
            let fr = self.review.files.entry(path.clone()).or_default();
            if fr.base_ts != base_ts || fr.rel != rel {
                *fr = FileReview { rel: rel.clone(), base_ts, ..Default::default() };
            }
            fr.turns = turns;
            if fr.broken.is_some() {
                continue;
            }
            // Changes to the file since just before Claude's first one.
            let mut pending: Vec<Pending> = Vec::new();
            for e in &self.tl.events {
                for c in e.changes.iter().filter(|c| c.path == rel && c.ts > base_ts && c.seq > fr.last_seq) {
                    pending.push(Pending { seq: c.seq, claude: fr.turns.contains(&e.ev.id), before: c.before.clone(), after: c.after.clone() });
                }
            }
            if pending.is_empty() {
                if fr.texts.is_some() && !fr.ready {
                    fr.ready = true;
                    touched.push(path);
                }
                continue;
            }
            pending.sort_by_key(|p| p.seq);
            // Every snapshot needed, or ask for the missing ones.
            let mut missing = false;
            let mut need = |st: &FileState| {
                if let FileState::Blob(h) = st {
                    if !self.review.blobs.contains_key(h) {
                        missing = true;
                        if !self.review.asked.contains(h) {
                            want.push(h.clone());
                        }
                    }
                }
            };
            if fr.texts.is_none() {
                need(&pending[0].before);
            }
            for p in &pending {
                if p.claude {
                    need(&p.before);
                }
                need(&p.after);
            }
            if missing {
                fr.ready = false;
                continue;
            }
            let blobs = &self.review.blobs;
            let fold = |fr: &mut FileReview| -> Result<(), String> {
                if fr.texts.is_none() {
                    let Some(t) = text_of(&pending[0].before, blobs)? else { return Ok(()) };
                    fr.texts = Some((t.to_string(), t.to_string()));
                }
                for p in &pending {
                    let Some((base, seen)) = fr.texts.as_mut() else { break };
                    let after = text_of(&p.after, blobs)?.unwrap_or_else(|| Rc::from(""));
                    if p.claude {
                        let before = text_of(&p.before, blobs)?.unwrap_or_else(|| Rc::from(""));
                        if **seen != *before {
                            *base = hunks::rebase(base, seen, &before);
                        }
                    } else {
                        *base = hunks::rebase(base, seen, &after);
                    }
                    *seen = after.to_string();
                    fr.last_seq = p.seq;
                }
                Ok(())
            };
            if let Err(e) = fold(fr) {
                fr.broken = Some(e);
            }
            fr.ready = fr.broken.is_none();
            touched.push(path);
        }
        if !want.is_empty() {
            self.agent_review_load(want);
        }
        for p in touched {
            self.agent_review_refresh(&p);
        }
        self.agent_review_bar();
    }

    /// Read snapshots from the Timeline's store off the UI thread.
    fn agent_review_load(&mut self, hashes: Vec<String>) {
        let dir = crate::timeline::store::workspace_dir(&crate::settings::config_dir(), &self.workspace_root);
        self.review.asked.extend(hashes.iter().cloned());
        let proxy = self.proxy.clone();
        let _ = std::thread::Builder::new().name("ide2-review-blobs".into()).spawn(move || {
            let store = crate::timeline::store::Store::blobs_only(&dir);
            let out: Vec<(String, Option<String>)> = hashes
                .into_iter()
                .map(|h| {
                    let text = store.get_blob(&h).and_then(|b| String::from_utf8(b).ok()).map(|t| ide_buffer::normalize_line_endings(&t).into_owned());
                    (h, text)
                })
                .collect();
            let _ = proxy.send_event(crate::UserEvent::Assist(crate::inline_assist::AssistEvent::Blobs(out)));
        });
    }

    pub(crate) fn agent_review_blobs(&mut self, blobs: Vec<(String, Option<String>)>) {
        for (h, t) in blobs {
            self.review.asked.remove(&h);
            self.review.blobs.insert(h, t.map(Rc::from));
        }
        self.agent_review_sync();
        self.request_redraw();
    }

    /// Before a frame: a reviewed file's text changed (typing, undo, a
    /// reload) since its hunks were worked out.
    pub(crate) fn agent_review_before_render(&mut self) {
        if self.review.files.is_empty() {
            return;
        }
        let stale: Vec<PathBuf> = self
            .review
            .files
            .iter()
            .filter(|(p, fr)| fr.ready && self.review_view(p).map(|i| self.files[i].editor.buffer.version()) != fr.shown_version)
            .map(|(p, _)| p.clone())
            .collect();
        if stale.is_empty() {
            return;
        }
        for p in &stale {
            self.agent_review_refresh_edited(p);
        }
        self.agent_review_bar();
    }

    /// `path`'s buffer was loaded again from disk, or took Claude's change
    /// while it had unsaved typing: Claude's own next change arrives that
    /// way before the Timeline files it under its turn — refreshed here
    /// without touching "n of m reviewed" (not an edit by hand).
    pub(crate) fn agent_review_reloaded(&mut self, path: &Path) {
        if self.review.files.get(path).is_some_and(|fr| fr.ready) {
            self.agent_review_refresh(path);
            self.agent_review_bar();
        }
    }

    /// Refresh after the text changed by hand (typing, undo / redo, a
    /// reload): Claude's changes are the same ones, so "n of m reviewed"
    /// keeps its total — an undone Reject is to review again, a change
    /// typed away by hand counts as reviewed.
    fn agent_review_refresh_edited(&mut self, path: &Path) {
        let before = self.review.files.get(path).map(|fr| fr.hunks.len());
        self.agent_review_refresh(path);
        if let (Some(n0), Some(fr)) = (before, self.review.files.get_mut(path)) {
            let n1 = fr.hunks.len();
            fr.reviewed = (fr.reviewed as i64 + n0 as i64 - n1 as i64).max(0) as u32;
        }
    }

    /// The review in `self.review` is the conversation on screen's (not a
    /// background one's, handled through `threads.rs`).
    fn review_on_screen(&self) -> bool {
        !self.threads_bg() && self.threads.front == self.threads.active
    }

    /// The first open view of `path`.
    fn review_view(&self, path: &Path) -> Option<usize> {
        // The focused view first (a split shows the file twice).
        let a = self.active_idx;
        if self.files.get(a).is_some_and(|f| f.is_doc() && !f.untitled && f.path == path) {
            return Some(a);
        }
        self.files.iter().position(|f| f.is_doc() && !f.untitled && f.path == path)
    }

    /// Work out `path`'s hunks against the text now (its buffer, else the
    /// disk as the Timeline last saw it) and redraw its blocks.
    fn agent_review_refresh(&mut self, path: &Path) {
        let view = self.review_view(path);
        let Some(fr) = self.review.files.get_mut(path) else { return };
        let Some((base, seen)) = fr.texts.as_ref() else { return };
        let (now, version) = match view {
            Some(i) => (self.files[i].editor.buffer.text(), Some(self.files[i].editor.buffer.version())),
            None => (seen.clone(), None),
        };
        fr.shown_base = hunks::rebase(base, seen, &now);
        fr.hunks = hunks::diff_hunks(&fr.shown_base, &now);
        fr.shown_version = version;
        self.agent_review_blocks(path);
    }

    /// Put `path`'s hunks on its open views as blocks (or take them off).
    fn agent_review_blocks(&mut self, path: &Path) {
        use crate::commands::Command as C;
        // A conversation in the background (`threads.rs`) never touches the
        // editor: the hunks shown are the conversation in view's. (Also
        // while one is only borrowed into `App::chat` by `threads_as`: a
        // parked conversation's recount must not take blocks off a file the
        // one in view reviews.)
        if !self.review_on_screen() {
            return;
        }
        let show = self.user_settings.claude_review_in_editor;
        let (k_keep, k_reject, k_prev, k_next) = (C::AgentKeepHunk.shortcut(), C::AgentRejectHunk.shortcut(), C::AgentPrevHunk.shortcut(), C::AgentNextHunk.shortcut());
        let review = self.review.files.get(path).filter(|fr| fr.ready);
        for f in self.files.iter_mut().filter(|f| f.is_doc() && !f.untitled && f.path == path) {
            f.inline_blocks.retain(|b| b.source != BLOCK_SOURCE);
            let Some(fr) = review.filter(|_| show) else { continue };
            let buf = &f.editor.buffer;
            let line_text = |l: u32| buf.line(l as usize).map(|s| s.trim_end_matches(['\n', '\r']).to_string()).unwrap_or_default();
            let total = fr.hunks.len();
            for (i, h) in fr.hunks.iter().enumerate() {
                let mut b = InlineBlock::for_hunk(h, &line_text);
                b.source = BLOCK_SOURCE;
                let hit = |r: ReviewHit| OverlayHit::Review(r);
                let i = i as u32;
                b.buttons = vec![
                    BlockButton { label: "Keep".into(), key: k_keep.clone(), hit: hit(ReviewHit::Keep(i)), primary: true },
                    BlockButton { label: format!("Reject{}", k_reject.as_deref().map(|k| format!("  {k}")).unwrap_or_default()), key: None, hit: hit(ReviewHit::Reject(i)), primary: false },
                    BlockButton { label: "↑".into(), key: k_prev.clone(), hit: hit(ReviewHit::Prev(i)), primary: false },
                    BlockButton { label: "↓".into(), key: k_next.clone(), hit: hit(ReviewHit::Next(i)), primary: false },
                    BlockButton { label: "Keep all".into(), key: None, hit: hit(ReviewHit::KeepAll), primary: false },
                    BlockButton { label: "Reject all".into(), key: None, hit: hit(ReviewHit::RejectAll), primary: false },
                ];
                let mut note = format!("Claude · {} of {total}", i + 1);
                if h.old_lines > 0 {
                    note.push_str(&format!("  −{}", h.old_lines));
                }
                if h.new_lines > 0 {
                    note.push_str(&format!("  +{}", h.new_lines));
                }
                b.note = note;
                f.inline_blocks.push(b);
            }
            f.inline_blocks.sort_by_key(|b| b.anchor);
        }
        self.request_redraw();
    }

    /// The bar's counts from the hunks: lines still to review, "n of m
    /// reviewed"; a file with nothing left to review leaves the bar.
    pub(crate) fn agent_review_bar(&mut self) {
        let mut done: Vec<PathBuf> = Vec::new();
        for f in self.chat.extra.edits.files.iter_mut() {
            let Some(fr) = self.review.files.get(&f.path).filter(|fr| fr.ready && fr.broken.is_none()) else {
                f.review = None;
                continue;
            };
            if f.created {
                // A new file: Reject deletes it (the Timeline's restore); its
                // counts stay the Timeline's.
                f.review = Some((fr.reviewed, fr.reviewed + fr.hunks.len() as u32));
                continue;
            }
            if fr.hunks.is_empty() {
                done.push(f.path.clone());
                continue;
            }
            f.added = fr.hunks.iter().map(|h| h.new_lines).sum();
            f.removed = fr.hunks.iter().map(|h| h.old_lines).sum();
            f.review = Some((fr.reviewed, fr.reviewed + fr.hunks.len() as u32));
        }
        if !done.is_empty() {
            self.chat.extra.edits.files.retain(|f| !done.contains(&f.path));
            for p in &done {
                self.review.files.remove(p);
                self.agent_review_blocks(p);
            }
        }
        self.request_redraw();
    }

    // ---- acting on hunks ----

    /// The reviewed hunk at the caret of the active file: `(path, index)`.
    fn review_at_caret(&self) -> Option<(PathBuf, usize)> {
        let f = self.active_file();
        if !f.is_doc() || f.untitled {
            return None;
        }
        let fr = self.review.files.get(&f.path).filter(|fr| fr.ready)?;
        let line = f.editor.buffer.offset_to_line_col(f.editor.buffer.selections.primary().head).0 as u32;
        let i = fr.hunks.iter().position(|h| if h.new_lines == 0 { line == h.new_start || line + 1 == h.new_start } else { line >= h.new_start && line < h.new_end() })?;
        Some((f.path.clone(), i))
    }

    /// The keys and commands: keep / reject the hunk at the caret, all of
    /// the file's, next / previous.
    pub(crate) fn agent_review_command(&mut self, act: &str) {
        let path = self.active_file().path.clone();
        // Only the file's own text (a diff tab of it moves between the
        // diff's changes, whose lines are not the file's).
        let doc = self.active_file().is_doc() && !self.active_file().untitled;
        let reviewed = doc && self.review.files.get(&path).is_some_and(|fr| fr.ready && !fr.hunks.is_empty());
        if !reviewed {
            // ⌥F5 / ⇧⌥F5 with nothing of Claude's here: the next / previous
            // change of any kind (git's, or a diff tab's).
            match act {
                "next" => {
                    self.goto_change(1);
                }
                "prev" => {
                    self.goto_change(-1);
                }
                _ => self.toast(ToastKind::Info, "No changes of Claude's to review in this file"),
            }
            return;
        }
        match act {
            "keep" | "reject" => match self.review_at_caret() {
                Some((p, i)) => {
                    if act == "keep" {
                        self.agent_review_keep(&p, &[i]);
                    } else {
                        self.agent_review_reject(&p, &[i]);
                    }
                    self.agent_review_goto(&p, 1, true);
                }
                None => self.toast(ToastKind::Info, "No change of Claude's at the cursor (⌥F5 goes to the next one)"),
            },
            "keepall" => self.agent_review_all(&path, true),
            "rejectall" => self.agent_review_all(&path, false),
            "next" => self.agent_review_goto(&path, 1, false),
            "prev" => self.agent_review_goto(&path, -1, false),
            _ => {}
        }
    }

    fn agent_review_all(&mut self, path: &Path, keep: bool) {
        let n = self.review.files.get(path).map(|fr| fr.hunks.len()).unwrap_or(0);
        let all: Vec<usize> = (0..n).collect();
        if keep {
            self.agent_review_keep(path, &all);
        } else {
            self.agent_review_reject(path, &all);
        }
    }

    /// Move the caret to the next (`dir > 0`) or previous hunk of `path`
    /// (wrapping). `from_kept`: the hunk at the caret just went away.
    fn agent_review_goto(&mut self, path: &Path, dir: i32, from_kept: bool) {
        let Some(fr) = self.review.files.get(path) else { return };
        if fr.hunks.is_empty() {
            return;
        }
        let f = self.active_file();
        if f.path != path {
            return;
        }
        let line = f.editor.buffer.offset_to_line_col(f.editor.buffer.selections.primary().head).0 as u32;
        let starts: Vec<u32> = fr.hunks.iter().map(|h| h.new_start).collect();
        let n = starts.len();
        let i = if dir > 0 {
            starts.iter().position(|&s| if from_kept { s >= line } else { s > line }).unwrap_or(0)
        } else {
            starts.iter().rposition(|&s| s < line).unwrap_or(n - 1)
        };
        let last = f.editor.buffer.line_count().saturating_sub(1) as u32;
        self.goto_line_col(starts[i].min(last), 0);
        self.active_file_mut().editor.scroll_cursor(ide_editor::editor::ScrollTo::Center);
        self.request_redraw();
    }

    /// Keep hunks `idx` of `path`: they become part of the text Claude's
    /// changes are measured from.
    fn agent_review_keep(&mut self, path: &Path, idx: &[usize]) {
        self.agent_review_refresh_if_stale(path);
        let view = self.review_view(path);
        let Some(seen) = self.review.files.get(path).and_then(|fr| fr.texts.as_ref()).map(|t| t.1.clone()) else { return };
        let now = match view {
            Some(i) => self.files[i].editor.buffer.text(),
            None => seen.clone(),
        };
        let Some(fr) = self.review.files.get_mut(path) else { return };
        let mut shown = fr.shown_base.clone();
        let mut kept = 0;
        // Bottom up: line numbers of the hunks above stay valid.
        let mut sorted: Vec<usize> = idx.iter().copied().filter(|&i| i < fr.hunks.len()).collect();
        sorted.sort_unstable();
        for &i in sorted.iter().rev() {
            let h = &fr.hunks[i];
            shown = hunks::splice_lines(&shown, h.old_start, h.old_end(), &hunks::lines_of(&now, h.new_start, h.new_end()));
            kept += 1;
        }
        // Back to `seen`'s terms: the buffer's unsaved edits come out again.
        let base = hunks::rebase(&shown, &now, &seen);
        if let Some((b, _)) = fr.texts.as_mut() {
            *b = base;
        }
        fr.reviewed += kept;
        self.agent_review_refresh(path);
        self.agent_review_bar();
    }

    /// Reject hunks `idx` of `path`: their old lines go back into the buffer
    /// as one undo step. (A file that is not open is rewritten on disk.)
    fn agent_review_reject(&mut self, path: &Path, idx: &[usize]) {
        self.agent_review_refresh_if_stale(path);
        let Some(fr) = self.review.files.get(path) else { return };
        let mut chosen: Vec<TextHunk> = idx.iter().filter_map(|&i| fr.hunks.get(i).cloned()).collect();
        if chosen.is_empty() {
            return;
        }
        chosen.sort_by_key(|h| h.new_start);
        let n = chosen.len() as u32;
        match self.review_view(path) {
            Some(i) => {
                let buf = &mut self.files[i].editor.buffer;
                let off = |buf: &ide_buffer::Buffer, line: u32| buf.line_col_to_offset(line as usize, 0).unwrap_or(buf.len_chars());
                let caret = off(buf, chosen[0].new_start);
                buf.undo_boundary();
                buf.begin_transaction();
                for h in chosen.iter().rev() {
                    let (a, b) = (off(buf, h.new_start), off(buf, h.new_end()));
                    buf.replace(a, b, &h.old_text);
                }
                buf.end_transaction();
                buf.undo_boundary();
                let caret = caret.min(self.files[i].editor.buffer.len_chars());
                self.files[i].editor.move_cursor_to(caret);
                self.agent_review_after_edit(i);
            }
            None => {
                if let Err(e) = self.agent_review_write_closed(path, &chosen) {
                    self.toast(ToastKind::Error, format!("Could not reject: {e}"));
                    return;
                }
            }
        }
        if let Some(fr) = self.review.files.get_mut(path) {
            fr.reviewed += n;
        }
        self.agent_review_refresh(path);
        self.agent_review_bar();
    }

    /// The edit path's follow-ups (language servers, git gutter, the
    /// other view of a split) for an edit made in view `i`.
    fn agent_review_after_edit(&mut self, i: usize) {
        let prev = self.active_idx;
        self.active_idx = i;
        self.sync_lsp_after_edit();
        self.active_idx = prev.min(self.files.len().saturating_sub(1));
        self.sync_twins();
    }

    fn agent_review_refresh_if_stale(&mut self, path: &Path) {
        let v = self.review_view(path).map(|i| self.files[i].editor.buffer.version());
        if self.review.files.get(path).is_some_and(|fr| fr.shown_version != v) {
            self.agent_review_refresh_edited(path);
        }
    }

    /// Reject in a file that is not open: rewrite it on disk without the
    /// hunks (its own line endings and encoding), recorded as a save.
    fn agent_review_write_closed(&mut self, path: &Path, chosen: &[TextHunk]) -> Result<(), String> {
        let (disk, enc) = crate::encoding::read_text_file(path, None).map_err(|e| format!("{e:?}"))?;
        let le = ide_buffer::LineEnding::detect(&disk).unwrap_or_default();
        let text = ide_buffer::normalize_line_endings(&disk).into_owned();
        // The disk may have moved on since the Timeline last looked.
        let fr = self.review.files.get(path).ok_or("not reviewed")?;
        let (base, seen) = fr.texts.as_ref().ok_or("not ready")?;
        let mut new = text.clone();
        if text == *seen {
            for h in chosen.iter().rev() {
                new = hunks::splice_lines(&new, h.new_start, h.new_end(), &h.old_text);
            }
        } else {
            // Work the hunks out again against what is there now; reject
            // all of them (the bar's per-file Reject is the only caller).
            new = hunks::rebase(base, seen, &text);
        }
        let bytes = crate::encoding::encode(&ide_buffer::with_line_ending(&new, le), enc);
        std::fs::write(path, &bytes).map_err(|e| e.to_string())?;
        self.timeline_saved(path, &bytes);
        Ok(())
    }

    /// Claude's tool call started: remember an `Edit` / `MultiEdit`'s
    /// replacements (the write lands with its result).
    pub(crate) fn agent_review_tool(&mut self, id: &str, name: &str, input: &serde_json::Value) {
        let Some(p) = input["file_path"].as_str() else { return };
        let path = if Path::new(p).is_absolute() { PathBuf::from(p) } else { self.workspace_root.join(p) };
        let one = |v: &serde_json::Value| -> Option<(String, String, bool)> {
            Some((v["old_string"].as_str()?.replace("\r\n", "\n"), v["new_string"].as_str()?.replace("\r\n", "\n"), v["replace_all"].as_bool().unwrap_or(false)))
        };
        let edits: Vec<(String, String, bool)> = match name {
            "Edit" => one(input).into_iter().collect(),
            "MultiEdit" => input["edits"].as_array().map(|a| a.iter().filter_map(one).collect()).unwrap_or_default(),
            _ => return,
        };
        if !edits.is_empty() {
            self.review.edits_under_way.insert(id.to_string(), (path, edits));
        }
    }

    /// Claude's tool call ended. A file it edited on disk that is open with
    /// unsaved edits is not reloaded (that would throw the typing away):
    /// Claude's replacements go into the buffer as well, as one undo step,
    /// so the buffer holds both, Claude's hunks show for review, and a save
    /// keeps them (it used to write the buffer without Claude's change). If
    /// the replacement no longer fits the unsaved text, the user is told.
    pub(crate) fn agent_review_tool_result(&mut self, id: &str, is_error: bool) {
        let Some((path, edits)) = self.review.edits_under_way.remove(id) else { return };
        if is_error {
            return;
        }
        let Some(i) = self.files.iter().position(|f| f.is_doc() && !f.untitled && f.path == path && f.editor.buffer.is_modified()) else { return };
        let Ok((disk, _)) = crate::encoding::read_text_file(&path, Some(self.files[i].encoding)) else { return };
        let buf = &self.files[i].editor.buffer;
        if buf.matches_disk(&disk) || buf.disk_is_saved(&disk) {
            return;
        }
        let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let now = buf.text();
        let Some(merged) = apply_replacements(&now, &edits) else {
            self.toast(ToastKind::Error, format!("Claude changed {name} on disk, but your unsaved edits there overlap its change: saving would overwrite it. Reload File from Disk takes Claude's version."));
            return;
        };
        let buf = &mut self.files[i].editor.buffer;
        // One ranged edit (common prefix and suffix kept), carets moved
        // with the text.
        let (cv, tv): (Vec<char>, Vec<char>) = (now.chars().collect(), merged.chars().collect());
        let mut p = 0;
        while p < cv.len() && p < tv.len() && cv[p] == tv[p] {
            p += 1;
        }
        let mut q = 0;
        while q < cv.len() - p && q < tv.len() - p && cv[cv.len() - 1 - q] == tv[tv.len() - 1 - q] {
            q += 1;
        }
        let ins: String = tv[p..tv.len() - q].iter().collect();
        let (x0, old_end, new_end) = (p, cv.len() - q, tv.len() - q);
        let sels: Vec<ide_buffer::selection::Selection> = buf.selections.all().to_vec();
        buf.undo_boundary();
        buf.replace(x0, old_end, &ins);
        buf.undo_boundary();
        let shift = |o: usize| if o >= old_end { o + new_end - old_end } else if o > x0 { x0 + (o - x0).min(new_end - x0) } else { o };
        buf.selections.set_all(sels.into_iter().map(|s| ide_buffer::selection::Selection::new(shift(s.anchor), shift(s.head))).collect());
        // What is on disk now is Claude's version: the buffer is that plus
        // the user's typing (still unsaved), not a conflict.
        buf.set_saved_state(ide_buffer::Buffer::from_text(ide_buffer::BufferId(0), &disk).saved_state());
        self.agent_review_after_edit(i);
        for f in self.files.iter_mut().filter(|f| f.is_doc() && f.path == path) {
            f.editor.buffer.set_saved_state(ide_buffer::Buffer::from_text(ide_buffer::BufferId(0), &disk).saved_state());
        }
        self.agent_review_reloaded(&path);
        self.toast(ToastKind::Info, format!("Claude's change to {name} was added to your unsaved edits there (⌥⌘⌫ rejects it)"));
    }

    /// The edited-files bar's per-file Reject: reject all of the file's
    /// remaining hunks (the user's own edits stay). When the buffer had no
    /// unsaved edits it is written to disk, as the bar's Reject always did.
    /// False when the file can't be reviewed by hunks (no snapshot yet):
    /// the caller restores the whole file instead.
    pub(crate) fn agent_review_reject_file(&mut self, path: &Path) -> bool {
        self.agent_review_refresh_if_stale(path);
        let Some(fr) = self.review.files.get(path).filter(|fr| fr.ready && fr.broken.is_none()) else { return false };
        let n = fr.hunks.len();
        if n == 0 {
            return true;
        }
        let view = self.review_view(path);
        let clean = view.map(|i| !self.files[i].editor.buffer.is_modified());
        self.agent_review_reject(path, &(0..n).collect::<Vec<_>>());
        if let (Some(i), Some(true)) = (view, clean) {
            self.agent_review_save_view(i);
        }
        true
    }

    /// Write view `i`'s buffer as it is (no formatting: only the rejected
    /// lines changed), as a save.
    fn agent_review_save_view(&mut self, i: usize) {
        let f = &self.files[i];
        let bytes = crate::encoding::encode(&f.editor.buffer.text_for_save(), f.encoding);
        let path = f.path.clone();
        match std::fs::write(&path, &bytes) {
            Ok(()) => {
                for f in self.files.iter_mut().filter(|f| f.is_doc() && f.path == path) {
                    f.editor.buffer.mark_saved();
                }
                self.timeline_saved(&path, &bytes);
            }
            Err(e) => self.toast(ToastKind::Error, format!("Could not save {}: {e}", path.display())),
        }
    }

    pub(crate) fn agent_review_hit(&mut self, hit: ReviewHit) {
        let path = self.active_file().path.clone();
        match hit {
            ReviewHit::Keep(i) => {
                self.agent_review_keep(&path, &[i as usize]);
            }
            ReviewHit::Reject(i) => {
                self.agent_review_reject(&path, &[i as usize]);
            }
            ReviewHit::Next(i) | ReviewHit::Prev(i) => {
                if let Some(h) = self.review.files.get(&path).and_then(|fr| fr.hunks.get(i as usize)) {
                    let line = h.new_start.min(self.active_file().editor.buffer.line_count().saturating_sub(1) as u32);
                    self.goto_line_col(line, 0);
                }
                self.agent_review_goto(&path, if matches!(hit, ReviewHit::Next(_)) { 1 } else { -1 }, false);
            }
            ReviewHit::KeepAll => self.agent_review_all(&path, true),
            ReviewHit::RejectAll => self.agent_review_all(&path, false),
        }
        self.sync_viewport();
        self.request_redraw();
    }

    /// The setting changed: show or hide the blocks.
    pub(crate) fn agent_review_setting_changed(&mut self) {
        let paths: Vec<PathBuf> = self.review.files.keys().cloned().collect();
        for p in paths {
            self.agent_review_blocks(&p);
        }
    }

    // ---- test harness ----

    /// `cmd review:…`: `keep` / `reject` / `keepall` / `rejectall` / `next`
    /// / `prev` (as the keys), `hit:N:keep|reject` (a button of hunk N,
    /// 1-based), `setting:on|off`.
    pub(crate) fn agent_review_hook(&mut self, rest: &str) {
        let parts: Vec<&str> = rest.split(':').collect();
        match parts.as_slice() {
            ["hit", n, act] => {
                let i = n.parse::<u32>().unwrap_or(1).saturating_sub(1);
                self.agent_review_hit(if *act == "keep" { ReviewHit::Keep(i) } else { ReviewHit::Reject(i) });
            }
            ["setting", v] => {
                self.user_settings.claude_review_in_editor = *v == "on";
                self.agent_review_setting_changed();
            }
            [act] => self.agent_review_command(act),
            _ => eprintln!("SCRIPT ! unknown review hook {rest:?}"),
        }
        self.request_redraw();
    }

    /// `STATE review …` lines for `dump`.
    pub(crate) fn agent_review_state_lines(&self) -> Vec<String> {
        let mut paths: Vec<&PathBuf> = self.review.files.keys().collect();
        paths.sort();
        let mut out = Vec::new();
        for p in paths {
            let fr = &self.review.files[p];
            let hunks: Vec<String> = fr.hunks.iter().map(|h| format!("{}+{}/-{}", h.new_start + 1, h.new_lines, h.old_lines)).collect();
            let blocks = self.files.iter().filter(|f| f.is_doc() && &f.path == p).map(|f| f.inline_blocks.iter().filter(|b| b.source == BLOCK_SOURCE).count().to_string()).collect::<Vec<_>>().join("/");
            out.push(format!(
                "STATE review {}: ready={} broken={:?} hunks=[{}] reviewed={} blocks={} seq={}",
                fr.rel,
                fr.ready,
                fr.broken,
                hunks.join(" "),
                fr.reviewed,
                if blocks.is_empty() { "-".into() } else { blocks },
                fr.last_seq
            ));
        }
        if out.is_empty() {
            out.push(format!("STATE review: none (setting={})", self.user_settings.claude_review_in_editor));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replacements_apply_like_the_edit_tool() {
        let t = "a = 1\nb = 2\nmine\n";
        let e = |o: &str, n: &str, all: bool| (o.to_string(), n.to_string(), all);
        assert_eq!(apply_replacements(t, &[e("a = 1", "a = 10", false)]).as_deref(), Some("a = 10\nb = 2\nmine\n"));
        // Several in order (MultiEdit).
        assert_eq!(apply_replacements(t, &[e("a = 1", "a = 10", false), e("b = 2", "b = 20", false)]).as_deref(), Some("a = 10\nb = 20\nmine\n"));
        // Not there any more (the user changed it): refused.
        assert_eq!(apply_replacements(t, &[e("c = 3", "c = 30", false)]), None);
        // Twice without replace_all: refused, as the tool refuses.
        assert_eq!(apply_replacements("x\nx\n", &[e("x", "y", false)]), None);
        assert_eq!(apply_replacements("x\nx\n", &[e("x", "y", true)]).as_deref(), Some("y\ny\n"));
        assert_eq!(apply_replacements(t, &[e("", "z", false)]), None);
    }
}
