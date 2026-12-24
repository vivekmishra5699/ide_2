//! Drawing for `tabs.rs`: the ⌃Tab switcher and the Open Recent list (one
//! floating list, two uses), and the pin mark on pinned tabs. A child
//! module of `renderer`, so it uses the renderer's pipelines and helpers.

use super::*;
use crate::tabs::{Popup, PopupHit, PopupKind};

const ROW_H: f32 = 30.0;
const MAX_ROWS: usize = 12;
const HEAD_H: f32 = 30.0;
const INPUT_H: f32 = 40.0;

/// Codicons `pinned` / `pin`; the vector fallback is a small push pin.
pub(super) const PINNED: icons::Icon = icons::Icon(
    &[
        icons::Seg::Closed(&[(9.0, 3.0), (15.0, 3.0), (14.0, 10.0), (17.0, 14.0), (7.0, 14.0), (10.0, 10.0)]),
        icons::Seg::Poly(&[(12.0, 14.0), (12.0, 21.0)]),
    ],
    '\u{eba0}',
);

fn inside(mouse: Option<(f32, f32)>, x: f32, y: f32, w: f32, h: f32) -> bool {
    mouse.is_some_and(|(mx, my)| mx >= x && mx < x + w && my >= y && my < y + h)
}

impl Renderer {
    /// Tab title colours for this frame: red with an error in the file,
    /// amber with a warning, else the explorer's git colour.
    pub(super) fn compute_tab_tints(&mut self, files: &[OpenFile], git: &RepoStatus) {
        let th = self.theme;
        self.tab_tints.clear();
        self.tab_tints.extend(files.iter().map(|f| {
            if !f.is_doc() {
                return None;
            }
            match f.diagnostics.iter().map(|d| d.severity).filter(|&s| s >= 1).min() {
                Some(1) => return Some(th.error),
                Some(2) => return Some(th.warning),
                _ => {}
            }
            match git.files.get(&f.path)? {
                FileStatus::Modified => Some(th.git_modified),
                FileStatus::Added | FileStatus::Untracked => Some(th.git_added),
                FileStatus::Deleted => Some(th.git_deleted),
                FileStatus::Conflicted => Some(th.git_conflict),
            }
        }));
    }

    /// Title colour of tab `i` (receded when it is not the active one).
    pub(super) fn tab_title_color(&self, i: usize, active: bool) -> [f32; 4] {
        let th = self.theme;
        match self.tab_tints.get(i).copied().flatten() {
            Some(c) if active => c,
            Some(c) => mix(c, th.fg_muted, 0.3),
            None if active => th.fg_text,
            None => th.fg_muted,
        }
    }

    /// The colour a test reads back (`STATE tabtints`): `error`, `warning`,
    /// `git`, or nothing.
    pub fn tab_tint_names(&self) -> Vec<(usize, &'static str)> {
        let th = self.theme;
        self.tab_tints
            .iter()
            .enumerate()
            .filter_map(|(i, c)| {
                let c = (*c)?;
                Some((i, if c == th.error { "error" } else if c == th.warning { "warning" } else if c == th.git_modified { "git-modified" } else if c == th.git_added { "git-added" } else { "git" }))
            })
            .collect()
    }

    /// Each tab's `(file index, x0, x1)` in the strips as last laid out.
    pub fn tab_ranges(&self) -> &[(usize, f32, f32)] {
        &self.tab_layout
    }

    /// The switcher / Open Recent list (`self.tab_popup`), centred under
    /// the title bar.
    pub(super) fn draw_tab_popup(&mut self, screen_w: f32, screen_h: f32, mouse: Option<(f32, f32)>) {
        let Some(p) = self.tab_popup.take() else { return };
        self.draw_popup_list(screen_w, screen_h, &p, mouse);
        self.tab_popup = Some(p);
    }

    fn draw_popup_list(&mut self, screen_w: f32, screen_h: f32, p: &Popup, mouse: Option<(f32, f32)>) {
        let th = self.theme;
        let recent = p.kind == PopupKind::Recent;
        let w = 600.0f32.min(screen_w - 40.0);
        let shown = p.matches.len().min(MAX_ROWS);
        let top_h = if recent { INPUT_H } else { HEAD_H };
        let body_h = shown.max(1) as f32 * ROW_H + space::MD;
        let h = top_h + body_h + if recent { 24.0 } else { 0.0 };
        let x = ((screen_w - w) * 0.5).max(space::XL).round();
        let y = (TITLE_BAR_H + 44.0).min(screen_h * 0.2).round();

        if recent {
            // Modal, like the palette: the rest of the window recedes.
            let scrim = if th.is_light { srgb(0x1b, 0x1f, 0x26, 0x3d) } else { srgb(0x00, 0x00, 0x00, 0x80) };
            self.quads.push_rect(0.0, 0.0, screen_w, screen_h, scrim);
        }
        self.push_zone(0.0, 0.0, screen_w, screen_h, OverlayHit::TabPopup(PopupHit::Backdrop));
        self.floating.push((x, y, w, h));
        self.surface(x, y, w, h, radius::LG, elevation::HIGH);
        self.push_zone(x, y, w, h, OverlayHit::TabPopup(PopupHit::Body));

        // Head: what the list is, and how to use it.
        if recent {
            self.draw_icon(icons::SEARCH, x + space::XL + 7.0, y + INPUT_H * 0.5, 15.0, th.fg_faint);
            let qx = x + 44.0;
            if p.query.is_empty() {
                self.text.draw_text_kind(&self.queue, "Open a recent folder…", qx, y + 12.0, font_size::LG, th.fg_faint, FontKind::Ui);
            }
            let field = FieldState::at_end(&p.query);
            self.draw_field_line(qx, y + 11.0, (w - 60.0).max(40.0), 20.0, &p.query, field, 14.0, FontKind::Ui, th.fg_text, true);
        } else {
            self.text.draw_text_kind(&self.queue, "Recently used", x + space::LG, y + 9.0, font_size::SM, th.fg_muted, FontKind::UiMedium);
            let hint = "⌃⇥ next   ⌃⇧⇥ back   release ⌃ to open";
            let hw = self.text.measure_width(hint, font_size::XS, FontKind::Ui);
            self.text.draw_text_kind(&self.queue, hint, x + w - space::LG - hw, y + 10.0, font_size::XS, th.fg_faint, FontKind::Ui);
        }
        self.quads.push_rect(x + 1.0, y + top_h, w - 2.0, 1.0, th.border);

        let rows_top = y + top_h + space::XS;
        let start = if p.selected >= MAX_ROWS { p.selected + 1 - MAX_ROWS } else { 0 };
        if p.matches.is_empty() {
            self.text.draw_text_kind(&self.queue, "No matching folders", x + space::LG, rows_top + 8.0, font_size::MD, th.fg_faint, FontKind::Ui);
        }
        for (k, m) in (start..p.matches.len()).take(MAX_ROWS).enumerate() {
            let Some(row) = p.rows.get(p.matches[m]) else { continue };
            let ry = rows_top + k as f32 * ROW_H;
            let rx = x + space::SM;
            let rw = w - space::SM * 2.0;
            let hot = inside(mouse, rx, ry, rw, ROW_H);
            if m == p.selected {
                self.quads.push_rrect(rx, ry, rw, ROW_H, quad::all(radius::SM), th.bg_selected);
            } else if hot {
                self.quads.push_rrect(rx, ry, rw, ROW_H, quad::all(radius::SM), th.bg_hover);
            }
            self.push_zone(rx, ry, rw, ROW_H, OverlayHit::TabPopup(PopupHit::Row(m)));
            let cy = ry + ROW_H * 0.5;
            // 16 px icon slot.
            let icon_cx = rx + space::MD + 8.0;
            if row.folder {
                self.draw_icon(icons::FOLDER, icon_cx, cy, 15.0, if row.dim { th.fg_faint } else { th.fg_muted });
            } else {
                self.draw_file_icon(&row.name, icon_cx, cy, None);
            }
            let name_x = icon_cx + 8.0 + space::MD;
            // Right end: remove (Open Recent), pin, unsaved dot.
            let mut right = rx + rw - space::MD;
            if recent && (hot || m == p.selected) {
                let bx = right - 20.0;
                let over = inside(mouse, bx, cy - 10.0, 20.0, 20.0);
                if over {
                    self.quads.push_rrect(bx, cy - 10.0, 20.0, 20.0, quad::all(radius::SM), th.bg_active);
                }
                self.draw_icon(icons::X, bx + 10.0, cy, 11.0, if over { th.fg_text } else { th.fg_faint });
                self.push_zone(bx, cy - 10.0, 20.0, 20.0, OverlayHit::TabPopup(PopupHit::Remove(m)));
                right = bx - space::SM;
            }
            if row.dirty {
                self.quads.push_circle(right - 5.0, cy, 3.5, th.tab_modified);
                right -= 10.0 + space::SM;
            }
            if row.pinned {
                self.draw_icon(PINNED, right - 7.0, cy, 13.0, th.fg_faint);
                right -= 14.0 + space::SM;
            }
            let name_color = if row.dim { th.fg_faint } else { th.fg_text };
            let kind = if row.preview { FontKind::UiItalic } else { FontKind::Ui };
            let name = self.fit_ui(&row.name, font_size::MD, (right - name_x).max(20.0));
            self.text.draw_text_kind(&self.queue, &name, name_x, ry + 8.0, font_size::MD, name_color, kind);
            let nw = self.text.measure_width(&name, font_size::MD, kind);
            let dx = name_x + nw + space::MD;
            if !row.detail.is_empty() && right - dx > 30.0 {
                let detail = self.fit_ui(&row.detail, font_size::SM, right - dx);
                self.text.draw_text_kind(&self.queue, &detail, dx, ry + 9.0, font_size::SM, th.fg_faint, FontKind::Ui);
            }
        }
        if recent {
            let fy = y + h - 22.0;
            self.quads.push_rect(x + 1.0, fy - 2.0, w - 2.0, 1.0, th.border);
            let hint = "↩ open   ⌘↩ new window   ⌘⌫ remove   esc close";
            self.text.draw_text_kind(&self.queue, hint, x + space::LG, fy + 3.0, font_size::XS, th.fg_faint, FontKind::Ui);
        }
    }
}
