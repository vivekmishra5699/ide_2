//! The Source Control view's commit box: a message field that grows with
//! its lines and holds the "write it with Claude" button, the amend banner,
//! and the split commit button (its chevron opens Amend / Undo Last
//! Commit…). Also the Initialize Repository button of a folder that isn't a
//! repository. (A child module of `renderer`.)

use super::*;
use crate::git_ui::GitHit;
use super::hunk_view::on_accent;

const LINE: f32 = 16.0;
const MAX_LINES: usize = 8;
const AI_BTN: f32 = 22.0;
const CHEVRON_W: f32 = 26.0;

fn inside(mouse: Option<(f32, f32)>, x: f32, y: f32, w: f32, h: f32) -> bool {
    mouse.is_some_and(|(mx, my)| mx >= x && mx < x + w && my >= y && my < y + h)
}

impl Renderer {
    /// Draw the commit box from `y`; returns the y below it.
    pub(super) fn draw_commit_box(&mut self, sx: f32, mut y: f32, git: &RepoStatus, panel: &GitPanel, mouse: Option<(f32, f32)>) -> f32 {
        let th = self.theme;
        let pw = self.sidebar_w - sx;
        let fx = sx + space::MD;
        let fw = pw - space::XL;

        if panel.x.amend {
            let bh = 22.0;
            self.quads.push_rrect(fx, y, fw, bh, quad::all(radius::SM), with_alpha(th.git_modified, 0.14));
            self.draw_icon(icons::GIT_COMMIT, fx + 12.0, y + bh * 0.5, 16.0, th.git_modified);
            self.text.draw_text_kind(&self.queue, "Amending the last commit", fx + 26.0, y + 4.0, font_size::SM, th.fg_text, FontKind::UiMedium);
            let xw = 18.0;
            let xx = fx + fw - xw - 2.0;
            let hot = inside(mouse, xx, y + 2.0, xw, xw);
            if hot {
                self.quads.push_rrect(xx, y + 2.0, xw, xw, quad::all(radius::SM), th.bg_active);
            }
            self.draw_icon(icons::X, xx + xw * 0.5, y + bh * 0.5, 16.0, if hot { th.fg_text } else { th.fg_muted });
            self.push_zone(xx, y + 2.0, xw, xw, OverlayHit::GitMore(GitHit::AmendOff));
            y += bh + space::XS;
        }

        // The message: one row per line (up to eight, scrolled to the caret).
        let msg = panel.commit_msg.as_str();
        let starts: Vec<usize> = std::iter::once(0).chain(msg.match_indices('\n').map(|(i, _)| i + 1)).collect();
        let n = starts.len();
        let shown = n.clamp(1, MAX_LINES);
        let fh = (shown as f32 * LINE + 14.0).max(30.0);
        let ai_on = panel.x.ai.is_some();
        let border = if ai_on { th.accent } else if panel.focused { th.border_focus } else { th.border };
        self.quads.push_rrect_border(fx, y, fw, fh, quad::all(radius::SM), th.bg_input, border, 1.0);
        self.push_zone(fx, y, fw - AI_BTN - 4.0, fh, OverlayHit::GitFocusCommit);
        let tx = fx + space::SM;
        let tw = fw - space::SM * 2.0 - AI_BTN;
        if msg.is_empty() {
            let ph = if ai_on { "Claude is writing…" } else { "Message (↵ commit, ⇧↵ new line)" };
            let ph = self.fit_ui(ph, font_size::SM, tw);
            self.text.draw_text_kind(&self.queue, &ph, tx, y + 8.0, font_size::SM, th.fg_faint, FontKind::Ui);
        }
        let mut st = panel.commit_field;
        st.clamp(msg);
        let caret_line = starts.partition_point(|&s| s <= st.cursor).saturating_sub(1);
        let first = caret_line.saturating_sub(MAX_LINES - 1).min(n.saturating_sub(shown));
        if !msg.is_empty() || panel.focused {
            for (row, i) in (first..n).take(MAX_LINES).enumerate() {
                let ls = starts[i];
                let le = if i + 1 < n { starts[i + 1] - 1 } else { msg.len() };
                let line = &msg[ls..le];
                let here = i == caret_line;
                let local = crate::field::FieldState {
                    // Lines without the caret show from their start.
                    cursor: if here { st.cursor - ls } else { 0 },
                    anchor: st.anchor.filter(|_| here).map(|a| a.clamp(ls, le) - ls),
                };
                // The summary line reads as the title; a long one is marked.
                let color = if i == 0 && line.chars().count() > 72 { th.warning } else { th.fg_text };
                self.draw_field_line(tx, y + 7.0 + row as f32 * LINE, tw, LINE, line, local, 12.0, FontKind::Mono, color, panel.focused && here);
            }
        }
        // Write the message with Claude (stop while it writes).
        let (bx, by) = (fx + fw - AI_BTN - 3.0, y + 4.0);
        let hot = inside(mouse, bx, by, AI_BTN, AI_BTN);
        if hot || ai_on {
            self.quads.push_rrect(bx, by, AI_BTN, AI_BTN, quad::all(radius::SM), if hot { th.bg_active } else { th.bg_hover });
        }
        let icon = if ai_on { icons::STOP } else { icons::SPARKLE };
        self.draw_icon(icon, bx + AI_BTN * 0.5, by + AI_BTN * 0.5, 16.0, if ai_on || hot { th.accent } else { th.fg_muted });
        self.push_zone(bx, by, AI_BTN, AI_BTN, OverlayHit::GitMore(GitHit::AiMessage));
        y += fh + space::SM;

        // The split button: commit | ⌄ (other ways to commit).
        let staged_n = git.staged().count();
        let tracked_n = git.unstaged().filter(|e| matches!(e.status, FileStatus::Modified | FileStatus::Deleted)).count();
        let has_msg = !msg.trim().is_empty();
        let can_commit = has_msg && !panel.committing && (staged_n > 0 || tracked_n > 0 || panel.x.amend);
        let btn_h = 26.0;
        let main_w = fw - CHEVRON_W - 1.0;
        let hot = inside(mouse, fx, y, main_w, btn_h);
        let fill = if !can_commit { th.bg_hover } else if hot { th.accent } else { th.accent_soft };
        self.quads.push_rrect(fx, y, main_w, btn_h, Radii4::left(radius::SM), fill);
        let label = if panel.committing {
            "Committing…".to_string()
        } else if panel.x.amend {
            "Amend Last Commit".to_string()
        } else if staged_n > 0 {
            format!("Commit ({staged_n} staged)")
        } else if tracked_n > 0 {
            format!("Commit Tracked ({tracked_n})")
        } else {
            "Commit".to_string()
        };
        let lw = self.text.measure_width(&label, font_size::MD, FontKind::Ui);
        let fg = if !can_commit { th.fg_faint } else if hot { on_accent(th.accent, th.bg_editor) } else { th.accent };
        self.text.draw_text_kind(&self.queue, &label, fx + (main_w - lw) * 0.5, y + 6.0, font_size::MD, fg, FontKind::Ui);
        if can_commit {
            self.push_zone(fx, y, main_w, btn_h, OverlayHit::GitCommit);
        }
        let cx = fx + main_w + 1.0;
        let chot = inside(mouse, cx, y, CHEVRON_W, btn_h);
        self.quads.push_rrect(cx, y, CHEVRON_W, btn_h, Radii4::right(radius::SM), if chot { th.bg_active } else if can_commit { th.accent_soft } else { th.bg_hover });
        self.draw_icon(icons::CHEVRON_DOWN, cx + CHEVRON_W * 0.5, y + btn_h * 0.5, 16.0, if chot { th.fg_text } else { th.fg_muted });
        self.push_zone(cx, y, CHEVRON_W, btn_h, OverlayHit::GitMore(GitHit::CommitMenu));
        y + btn_h
    }

    /// "Initialize Repository" under "Not a git repository".
    pub(super) fn draw_init_repo(&mut self, sx: f32, y: f32, mouse: Option<(f32, f32)>) {
        let th = self.theme;
        let pw = self.sidebar_w - sx;
        let fx = sx + space::MD;
        let fw = pw - space::XL;
        let h = 26.0;
        let hot = inside(mouse, fx, y, fw, h);
        self.quads.push_rrect(fx, y, fw, h, quad::all(radius::SM), if hot { th.accent } else { th.accent_soft });
        let label = "Initialize Repository";
        let lw = self.text.measure_width(label, font_size::MD, FontKind::Ui);
        self.text.draw_text_kind(&self.queue, label, fx + (fw - lw) * 0.5, y + 6.0, font_size::MD, if hot { on_accent(th.accent, th.bg_editor) } else { th.accent }, FontKind::Ui);
        self.push_zone(fx, y, fw, h, OverlayHit::GitMore(GitHit::InitRepo));
        let note = "Track this folder's changes with git.";
        let note = self.fit_ui(note, font_size::SM, fw);
        self.text.draw_text_kind(&self.queue, &note, fx, y + h + space::SM, font_size::SM, th.fg_faint, FontKind::Ui);
    }
}

/// Corner sets for the two halves of a split button.
struct Radii4;

impl Radii4 {
    fn left(r: f32) -> quad::Radii {
        let mut a = quad::all(r);
        a[1] = 0.0;
        a[2] = 0.0;
        a
    }
    fn right(r: f32) -> quad::Radii {
        let mut a = quad::all(r);
        a[0] = 0.0;
        a[3] = 0.0;
        a
    }
}
