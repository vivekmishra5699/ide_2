//! Blame, beyond the inline label: a card with the commit when the pointer
//! rests on the inline blame (or a row of the blame column), with Copy SHA
//! and Open Commit (the commit's diff tab); and the blame column — every
//! line's author and age in a column left of the line numbers ("Git:
//! Toggle Blame Column").
//!
//! The renderer reports where blame text landed (`DiffUi::blame_hot`); the
//! pointer over one of those opens the card, built from the commit looked
//! up once (`git2`, a few milliseconds) and cached. The card and the column
//! are drawn by `diff_tab_view.rs`.

use std::path::PathBuf;

use crate::{App, ToastKind};

/// Width of the blame column, in pixels.
pub const COLUMN_W: f32 = 230.0;

/// What the card shows.
#[derive(Clone, Debug, Default)]
pub struct Card {
    pub path: PathBuf,
    pub line: u32,
    /// Where it hangs from (`x`, `y` of the bottom of the blame text).
    pub x: f32,
    pub y: f32,
    pub sha: String,
    pub summary: String,
    /// The message after its first line (trimmed).
    pub body: String,
    pub author: String,
    pub email: String,
    pub when: String,
}

/// The commit `rev` of the repository at `root`, as a card (without its
/// position).
fn commit_card(root: &std::path::Path, rev: &str) -> Option<Card> {
    let repo = git2::Repository::discover(root).ok()?;
    let c = repo.revparse_single(rev).ok()?.peel_to_commit().ok()?;
    let msg = c.message().unwrap_or("").trim().to_string();
    let (summary, body) = match msg.split_once('\n') {
        Some((a, b)) => (a.trim().to_string(), b.trim().to_string()),
        None => (msg.clone(), String::new()),
    };
    let a = c.author();
    let t = a.when();
    Some(Card {
        sha: c.id().to_string(),
        summary,
        body,
        author: a.name().unwrap_or("?").to_string(),
        email: a.email().unwrap_or("").to_string(),
        when: date_time(t.seconds(), t.offset_minutes()),
        ..Default::default()
    })
}

/// `2026-12-02 14:05 +0100` from seconds since the epoch and an offset.
pub fn date_time(secs: i64, offset_min: i32) -> String {
    let local = secs + offset_min as i64 * 60;
    let days = local.div_euclid(86_400);
    let rem = local.rem_euclid(86_400);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    let sign = if offset_min < 0 { '-' } else { '+' };
    let off = offset_min.abs();
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02} {sign}{:02}{:02}", rem / 3600, rem % 3600 / 60, off / 60, off % 60)
}

impl App {
    /// Git: Toggle Blame Column.
    pub(crate) fn toggle_blame_column(&mut self) {
        self.diff_tabs.blame_col = !self.diff_tabs.blame_col;
        if self.diff_tabs.blame_col {
            if self.git.is_none() {
                self.diff_tabs.blame_col = false;
                self.toast(ToastKind::Info, "Not a git repository");
                return;
            }
            self.request_blame();
        }
        self.diff_tabs.blame_card = None;
        self.sync_viewport();
        self.request_redraw();
    }

    /// Pointer moved: open the card over blame text, close it elsewhere.
    pub(crate) fn blame_pointer(&mut self, x: f32, y: f32) {
        let (hot, card_rect) = match self.renderer.as_ref() {
            Some(r) => (r.diff_ui.blame_hot.iter().find(|h| x >= h.0 && x < h.0 + h.2 && y >= h.1 && y < h.1 + h.3).copied(), r.diff_ui.blame_card_rect),
            None => return,
        };
        let over_card = card_rect.is_some_and(|(cx, cy, cw, ch)| x >= cx - 4.0 && x < cx + cw + 4.0 && y >= cy - 8.0 && y < cy + ch + 4.0);
        if over_card && self.diff_tabs.blame_card.is_some() {
            return;
        }
        let Some((hx, hy, _, hh, line)) = hot else {
            if self.diff_tabs.blame_card.take().is_some() {
                self.request_redraw();
            }
            return;
        };
        let path = self.active_file().path.clone();
        if self.diff_tabs.blame_card.as_ref().is_some_and(|c| c.line == line && c.path == path) {
            return;
        }
        let Some(bl) = self.active_file().blame.as_ref().and_then(|b| b.get(line as usize)).cloned() else { return };
        let mut card = if bl.commit.is_empty() {
            Card { summary: "Uncommitted changes".into(), author: "You".into(), ..Default::default() }
        } else if let Some(c) = self.diff_tabs.blame_cache.get(&bl.commit) {
            c.clone()
        } else {
            match commit_card(&self.workspace_root, &bl.commit) {
                Some(c) => {
                    self.diff_tabs.blame_cache.insert(bl.commit.clone(), c.clone());
                    c
                }
                None => Card { sha: bl.commit.clone(), summary: bl.summary.clone(), author: bl.author.clone(), ..Default::default() },
            }
        };
        card.path = path;
        card.line = line;
        card.x = hx;
        card.y = hy + hh;
        self.diff_tabs.blame_card = Some(card);
        self.request_redraw();
    }

    /// Copy SHA / Open Commit on the card.
    pub(crate) fn blame_card_act(&mut self, open: bool) {
        let Some(card) = self.diff_tabs.blame_card.take() else { return };
        if card.sha.is_empty() {
            return;
        }
        if open {
            self.git_job(crate::GitJob::Show { hash: card.sha.chars().take(8).collect() });
        } else {
            self.set_clipboard(&card.sha);
            self.toast(ToastKind::Info, format!("Copied {}", &card.sha[..card.sha.len().min(8)]));
        }
        self.request_redraw();
    }

    /// `STATE blame: …` for scripts.
    pub(crate) fn blame_state_line(&self) -> String {
        let f = self.active_file();
        format!(
            "STATE blame: column={} lines={} card={:?}",
            self.diff_tabs.blame_col,
            f.blame.as_ref().map(|b| b.len()).unwrap_or(0),
            self.diff_tabs.blame_card.as_ref().map(|c| format!("L{} {} {} <{}> {} | {}", c.line + 1, &c.sha[..c.sha.len().min(8)], c.author, c.email, c.when, c.summary)),
        )
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn dates() {
        assert_eq!(super::date_time(0, 0), "1970-01-01 00:00 +0000");
        assert_eq!(super::date_time(1_764_684_300, 60), "2025-12-02 15:05 +0100");
        assert_eq!(super::date_time(951_782_400, -300), "2000-02-28 19:00 -0500");
    }
}
