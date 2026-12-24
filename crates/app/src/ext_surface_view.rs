//! Drawing for what extensions add to the window: their activity-bar
//! icons, the side-bar container with its views (trees; webviews are
//! native views placed over the area reserved here), and their buttons in
//! the title bar. (A child module of `renderer`.)

use super::*;
use crate::ext_surface::{Button, Surface};

const VIEW_TABS_H: f32 = 26.0;
const TITLE_BTN: f32 = 24.0;

impl Renderer {
    /// `text` cut with an ellipsis to fit `max_w`.
    fn fit_surface(&mut self, text: &str, max_w: f32, size: f32, kind: FontKind) -> String {
        if max_w <= 0.0 {
            return String::new();
        }
        if self.text.measure_width(text, size, kind) <= max_w {
            return text.to_string();
        }
        let chars: Vec<char> = text.chars().collect();
        let (mut lo, mut hi) = (0usize, chars.len());
        while lo < hi {
            let mid = (lo + hi + 1) / 2;
            let s: String = chars[..mid].iter().collect::<String>() + "…";
            if self.text.measure_width(&s, size, kind) <= max_w {
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        chars[..lo].iter().collect::<String>() + "…"
    }

    /// An extension's icon: its picture, a codicon (`$(name)`), or a
    /// lettered tile, centred on (`cx`, `cy`).
    fn draw_surface_icon(&mut self, slot: Option<u16>, icon: &str, title: &str, cx: f32, cy: f32, size: f32, color: [f32; 4]) {
        if slot.is_some() {
            self.draw_ext_icon(slot, title, (cx - size * 0.5).round(), (cy - size * 0.5).round(), size, false);
            return;
        }
        let name = icon.strip_prefix("$(").and_then(|s| s.strip_suffix(')')).map(|s| s.split('~').next().unwrap_or(s));
        if let Some(ch) = name.and_then(icons::codicon) {
            // Codicons are drawn on a 16 px grid: other sizes blur.
            let px = if size >= 22.0 { 24.0 } else { 16.0 };
            self.draw_glyph(FontKind::Icons, ch, cx, cy, px, color);
            return;
        }
        self.draw_ext_icon(None, title, (cx - size * 0.5).round(), (cy - size * 0.5).round(), size, false);
    }

    /// Extensions' containers in the activity bar, from `y` down to
    /// `bottom` (those that do not fit are left out).
    pub(super) fn draw_ext_activity(&mut self, mut y: f32, bottom: f32, surface: &Surface, showing: bool, mouse: Option<(f32, f32)>) {
        const BTN: f32 = 40.0;
        let th = self.theme;
        let bx = (ACTIVITY_W - BTN) * 0.5;
        for (i, c) in surface.containers.iter().enumerate() {
            if y + BTN > bottom {
                break;
            }
            let active = showing && surface.active_container.as_deref() == Some(c.id.as_str());
            let hot = mouse.is_some_and(|(mx, my)| mx >= 0.0 && mx < ACTIVITY_W && my >= y && my < y + BTN);
            if hot && !active {
                self.quads.push_rrect(bx, y, BTN, BTN, quad::all(radius::MD), th.bg_hover);
            }
            if active {
                self.quads.push_rrect(0.0, y + 6.0, 2.0, BTN - 12.0, quad::all(1.0), th.accent);
            }
            let tint = if active || hot { th.fg_text } else { th.fg_muted };
            self.draw_surface_icon(c.slot, &c.icon, &c.title, ACTIVITY_W * 0.5, y + BTN * 0.5, 22.0, tint);
            self.push_zone(0.0, y, ACTIVITY_W, BTN, OverlayHit::ActivityExt(i));
            y += BTN + space::XS;
        }
    }

    /// A row of small icon buttons whose right edge is `right`; returns the
    /// left edge of the row.
    fn draw_surface_buttons(&mut self, buttons: &[(usize, &Button)], right: f32, y: f32, row_h: f32, view: bool, mouse: Option<(f32, f32)>) -> f32 {
        let th = self.theme;
        let mut x = right - buttons.len() as f32 * (TITLE_BTN + 2.0);
        let left = x;
        for (idx, b) in buttons {
            let by = y + (row_h - TITLE_BTN + 2.0) * 0.5;
            let hot = mouse.is_some_and(|(mx, my)| mx >= x && mx < x + TITLE_BTN && my >= by && my < by + TITLE_BTN - 2.0);
            if hot {
                self.quads.push_rrect(x, by, TITLE_BTN, TITLE_BTN - 2.0, quad::all(radius::SM), th.bg_hover);
            }
            self.draw_surface_icon(b.slot, &b.icon, &b.title, x + TITLE_BTN * 0.5, y + row_h * 0.5, 16.0, if hot { th.fg_text } else { th.fg_muted });
            self.push_zone(x, by, TITLE_BTN, TITLE_BTN - 2.0, if view { OverlayHit::ExtViewBtn(*idx) } else { OverlayHit::ExtTitleBtn(*idx) });
            x += TITLE_BTN + 2.0;
        }
        left
    }

    /// Extensions' `editor/title` buttons, in the title bar left of the
    /// layout toggles (`right` = where those start).
    pub(super) fn draw_ext_title_buttons(&mut self, surface: &Surface, right: f32, mouse: Option<(f32, f32)>) {
        if surface.title_buttons.is_empty() {
            return;
        }
        let list: Vec<(usize, &Button)> = surface.title_buttons.iter().enumerate().take(8).collect();
        let left = self.draw_surface_buttons(&list, right - space::SM, 0.0, MENU_BAR_H, false, mouse);
        // The name of the one under the pointer, beside the row.
        if let Some((mx, my)) = mouse {
            if my < MENU_BAR_H && mx >= left && mx < right {
                let i = ((mx - left) / (TITLE_BTN + 2.0)) as usize;
                if let Some((_, b)) = list.get(i) {
                    let th = self.theme;
                    let tw = self.text.measure_width(&b.title, font_size::SM, FontKind::Ui);
                    self.text.draw_text_kind(&self.queue, &b.title, (left - tw - space::MD).round(), ((MENU_BAR_H - font_size::SM * 1.3) * 0.5).round(), font_size::SM, th.fg_muted, FontKind::Ui);
                }
            }
        }
    }

    /// The side bar while it shows an extension's container.
    pub(super) fn draw_ext_container(&mut self, sx: f32, h: f32, surface: &Surface, mouse: Option<(f32, f32)>) {
        let th = self.theme;
        let Some(c) = surface.active() else { return };
        let right = self.sidebar_w - 1.0;
        let w = (right - sx).max(0.0);
        let bottom = h - STATUS_BAR_H;
        let title = self.fit_surface(&c.title.to_uppercase(), w - space::LG * 2.0 - 60.0, font_size::XS, FontKind::UiBold);
        self.section_label(sx + space::LG, SIDEBAR_TOP + 9.0, &title);
        let views = surface.views_of(&c.id);
        let current = surface.current_view(&c.id);
        let mut top = SIDEBAR_TOP + TREE_HEADER_H;
        // The header carries the current view's buttons.
        if let Some(v) = current {
            let buttons = surface.buttons_of(&v.id);
            if !buttons.is_empty() {
                let shown: Vec<(usize, &Button)> = buttons.into_iter().take(5).collect();
                self.draw_surface_buttons(&shown, right - space::SM, SIDEBAR_TOP, TREE_HEADER_H, true, mouse);
            }
        }
        // Several views: their names in a row, the one shown underlined.
        if views.len() > 1 {
            let mut x = sx + space::LG;
            for (i, v) in views.iter().enumerate() {
                let name = if v.name.is_empty() { v.id.clone() } else { v.name.clone() };
                let name = self.fit_surface(&name, 120.0, font_size::SM, FontKind::Ui);
                let tw = self.text.measure_width(&name, font_size::SM, FontKind::Ui).ceil();
                if x + tw > right - space::SM {
                    break;
                }
                let on = current.is_some_and(|c| c.id == v.id);
                let hot = mouse.is_some_and(|(mx, my)| mx >= x - 4.0 && mx < x + tw + 4.0 && my >= top && my < top + VIEW_TABS_H);
                self.text.draw_text_kind(&self.queue, &name, x, (top + (VIEW_TABS_H - font_size::SM * 1.3) * 0.5).round(), font_size::SM, if on || hot { th.fg_text } else { th.fg_muted }, FontKind::Ui);
                if on {
                    self.quads.push_rect(x, top + VIEW_TABS_H - 2.0, tw, 2.0, th.accent);
                }
                self.push_zone(x - 4.0, top, tw + 8.0, VIEW_TABS_H, OverlayHit::ExtViewTab(i));
                x += tw + space::LG;
            }
            self.quads.push_rect(sx, top + VIEW_TABS_H - 1.0, w, 1.0, th.border);
            top += VIEW_TABS_H;
        }
        let body = (sx, top, w, (bottom - top).max(0.0));
        let Some(v) = current else {
            self.text.draw_text_kind(&self.queue, "This extension has nothing to show here yet.", sx + space::LG, top + space::MD, font_size::SM, th.fg_faint, FontKind::Ui);
            return;
        };
        if v.webview {
            match surface.web_of_view(&v.id) {
                Some(id) => self.ext_webview_rects.push((id, body)),
                None => {
                    let note = if v.ready { "Loading…".to_string() } else { format!("Waiting for {} to start…", v.extension) };
                    self.text.draw_text_kind(&self.queue, &note, sx + space::LG, top + space::MD, font_size::SM, th.fg_faint, FontKind::Ui);
                }
            }
            return;
        }
        // ---- A tree ----
        self.ext_tree_rect = Some(body);
        let Some(tree) = surface.trees.get(&v.id) else {
            let note = if v.ready { "Loading…".to_string() } else { format!("Waiting for {} to start…", v.extension) };
            self.text.draw_text_kind(&self.queue, &note, sx + space::LG, top + space::MD, font_size::SM, th.fg_faint, FontKind::Ui);
            return;
        };
        let mut y = top + 2.0;
        if !tree.message.is_empty() {
            for line in self.wrap_ui(&tree.message, font_size::SM, w - space::LG * 2.0).into_iter().take(6) {
                self.text.draw_text_kind(&self.queue, &line, sx + space::LG, y + 3.0, font_size::SM, th.fg_muted, FontKind::Ui);
                y += 18.0;
            }
            y += 4.0;
        }
        if tree.rows.is_empty() && tree.message.is_empty() {
            self.text.draw_text_kind(&self.queue, "Nothing to show.", sx + space::LG, y + 3.0, font_size::SM, th.fg_faint, FontKind::Ui);
            return;
        }
        let chevron_right = icons::codicon("chevron-right");
        let chevron_down = icons::codicon("chevron-down");
        for (i, r) in tree.rows.iter().enumerate().skip(tree.scroll) {
            if y + TREE_ROW_H > bottom {
                break;
            }
            let hot = mouse.is_some_and(|(mx, my)| mx >= sx && mx < right && my >= y && my < y + TREE_ROW_H);
            let selected = tree.selected == Some(r.handle);
            if selected {
                self.quads.push_rect(sx, y, w, TREE_ROW_H, th.bg_selected);
            } else if hot {
                self.quads.push_rect(sx, y, w, TREE_ROW_H, th.bg_hover);
            }
            let cy = y + TREE_ROW_H * 0.5;
            let mut x = sx + space::SM + r.depth as f32 * 14.0;
            self.push_zone(sx, y, w, TREE_ROW_H, OverlayHit::ExtTreeRow(i));
            if r.expandable {
                if let Some(ch) = if r.expanded { chevron_down } else { chevron_right } {
                    self.draw_glyph(FontKind::Icons, ch, x + 8.0, cy, 16.0, th.fg_muted);
                }
                self.push_zone(x, y, 16.0, TREE_ROW_H, OverlayHit::ExtTreeTwistie(i));
            }
            x += 18.0;
            if r.slot.is_some() || r.icon.starts_with("$(") {
                self.draw_surface_icon(r.slot, &r.icon, &r.label, x + 8.0, cy, 16.0, th.fg_muted);
                x += 22.0;
            }
            let text_y = (y + (TREE_ROW_H - font_size::SM * 1.3) * 0.5).round();
            let label = self.fit_surface(&r.label, right - x - space::SM, font_size::SM, FontKind::Ui);
            self.text.draw_text_kind(&self.queue, &label, x, text_y, font_size::SM, th.fg_text, FontKind::Ui);
            if !r.description.is_empty() {
                let lw = self.text.measure_width(&label, font_size::SM, FontKind::Ui);
                let dx = x + lw + space::SM;
                let desc = self.fit_surface(&r.description, right - dx - space::SM, font_size::XS, FontKind::Ui);
                if !desc.is_empty() {
                    self.text.draw_text_kind(&self.queue, &desc, dx, text_y + 1.0, font_size::XS, th.fg_faint, FontKind::Ui);
                }
            }
            y += TREE_ROW_H;
        }
    }

    /// The editor area of a webview panel's tab: the native view goes over
    /// it; until then it is the editor's own colour.
    pub(super) fn draw_webview_tab(&mut self, id: u32, group: usize) {
        let rect = self.image_view_rect(group);
        self.quads.push_rect(rect.x, rect.y, rect.w, rect.h, self.theme.bg_editor);
        self.ext_webview_rects.push((id, (rect.x, rect.y, rect.w, rect.h)));
    }
}
