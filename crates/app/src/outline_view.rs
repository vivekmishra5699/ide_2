//! Drawing for the Outline view (the active file's symbol tree, and the
//! call hierarchy in its second tab), the breadcrumb drop-down and the
//! group labels of Go to Symbol. Rows are virtualised: only those on
//! screen are laid out. (A child module of `renderer`; the state is
//! `outline_ui.rs`.)

use super::*;
use crate::outline::{kind, Outline};
use crate::outline_ui::{CrumbMenu, OutlineHit, OutlineView, SortBy, CRUMB_ROWS, FILTER_H, HEADER_H, HEADER_TOP, LIST_TOP, ROW_H};

const HEAD_BTN: f32 = 22.0;
const INDENT: f32 = 12.0;

fn inside(mouse: Option<(f32, f32)>, x: f32, y: f32, w: f32, h: f32) -> bool {
    mouse.is_some_and(|(mx, my)| mx >= x && mx < x + w && my >= y && my < y + h)
}

fn alpha(mut c: [f32; 4], a: f32) -> [f32; 4] {
    c[3] = a;
    c
}

/// Codicon and tint of a symbol kind (VS Code's symbol icons, coloured
/// from the syntax palette so the outline reads like the code).
pub(super) fn kind_icon(k: u32, th: &Theme) -> (icons::Icon, [f32; 4]) {
    let ic = |shape: icons::Icon, name: &str| icons::Icon(shape.0, icons::codicon(name).unwrap_or(shape.1));
    match k {
        kind::METHOD => (ic(icons::BRACES, "symbol-method"), th.syntax[6]),
        kind::FUNCTION => (ic(icons::BRACES, "symbol-function"), th.syntax[6]),
        kind::CONSTRUCTOR => (ic(icons::BRACES, "symbol-constructor"), th.syntax[6]),
        kind::CLASS => (ic(icons::HEXAGON, "symbol-class"), th.syntax[23]),
        kind::STRUCT => (ic(icons::HEXAGON, "symbol-structure"), th.syntax[23]),
        kind::INTERFACE => (ic(icons::HEXAGON, "symbol-interface"), th.syntax[23]),
        kind::ENUM => (ic(icons::DIAMOND, "symbol-enum"), th.syntax[23]),
        kind::ENUM_MEMBER => (ic(icons::DIAMOND, "symbol-enum-member"), th.syntax[2]),
        kind::TYPE_PARAMETER => (ic(icons::HEXAGON, "symbol-parameter"), th.syntax[23]),
        kind::FIELD => (ic(icons::DIAMOND, "symbol-field"), th.syntax[14]),
        kind::PROPERTY => (ic(icons::DIAMOND, "symbol-property"), th.syntax[14]),
        kind::KEY => (ic(icons::DIAMOND, "symbol-key"), th.syntax[14]),
        kind::MODULE | 4 => (ic(icons::BOX, "symbol-module"), th.syntax[10]),
        kind::NAMESPACE => (ic(icons::BOX, "symbol-namespace"), th.syntax[10]),
        kind::OBJECT => (ic(icons::BOX, "symbol-object"), th.syntax[10]),
        kind::ARRAY => (ic(icons::BOX, "symbol-array"), th.syntax[10]),
        kind::CONSTANT => (ic(icons::DOT, "symbol-constant"), th.syntax[2]),
        kind::STRING => (ic(icons::DOT, "symbol-string"), th.syntax[19]),
        kind::NUMBER | kind::NULL => (ic(icons::DOT, "symbol-numeric"), th.syntax[12]),
        kind::BOOLEAN => (ic(icons::DOT, "symbol-boolean"), th.syntax[3]),
        kind::FILE => (ic(icons::FILE, "symbol-file"), th.fg_muted),
        _ => (ic(icons::DOT, "symbol-variable"), th.syntax[25]),
    }
}

impl Renderer {
    /// The Outline view in the side bar.
    pub(super) fn draw_outline_view(&mut self, sx: f32, screen_h: f32, v: &OutlineView<'_>, mouse: Option<(f32, f32)>) {
        let th = self.theme;
        let right = self.sidebar_w - 1.0;
        let p = v.panel;
        // Clicks anywhere in the panel give it the keyboard.
        self.push_zone(sx, HEADER_TOP, right - sx, screen_h - STATUS_BAR_H - HEADER_TOP, OverlayHit::Outline(OutlineHit::Panel));

        // ---- Tabs: OUTLINE | CALLS ----
        let mut tx = sx + space::LG;
        for (i, label) in ["OUTLINE", "CALLS"].iter().enumerate() {
            let on = p.tab == i as u8;
            let w = self.text.measure_width(label, font_size::XS, FontKind::UiBold);
            let hot = inside(mouse, tx - 4.0, HEADER_TOP + 4.0, w + 8.0, HEADER_H - 6.0);
            let color = if on { th.fg_text } else if hot { th.fg_muted } else { th.fg_faint };
            self.text.draw_text_kind(&self.queue, label, tx, HEADER_TOP + 9.0, font_size::XS, color, FontKind::UiBold);
            if on {
                self.quads.push_rrect(tx, HEADER_TOP + HEADER_H - 5.0, w, 2.0, quad::all(1.0), th.accent);
            }
            self.push_zone(tx - 4.0, HEADER_TOP + 2.0, w + 8.0, HEADER_H - 4.0, OverlayHit::Outline(OutlineHit::Tab(i as u8)));
            tx += w + space::XL;
        }

        // ---- Header buttons (right): follow cursor, sort, collapse all ----
        let by = HEADER_TOP + (HEADER_H - HEAD_BTN) * 0.5;
        let mut bx = right - space::MD - HEAD_BTN;
        if p.tab == 0 {
            let collapse = icons::COLLAPSE_ALL;
            self.outline_head_btn(bx, by, collapse, false, mouse, OutlineHit::CollapseAll);
            bx -= HEAD_BTN + 2.0;
            let sort_icon = icons::Icon(icons::LIST.0, icons::codicon(match p.sort {
                SortBy::Position => "list-ordered",
                SortBy::Name => "case-sensitive",
                SortBy::Kind => "symbol-class",
            }).unwrap_or(icons::LIST.1));
            self.outline_head_btn(bx, by, sort_icon, p.sort != SortBy::Position, mouse, OutlineHit::Sort);
            bx -= HEAD_BTN + 2.0;
            let follow_icon = icons::Icon(icons::DOT.0, icons::codicon("target").unwrap_or(icons::DOT.1));
            self.outline_head_btn(bx, by, follow_icon, p.follow, mouse, OutlineHit::Follow);
        }

        if p.tab == 1 {
            self.draw_calls(sx, right, screen_h, v, mouse);
            return;
        }

        // ---- Filter box ----
        let fx = sx + space::MD;
        let fw = right - fx - space::MD;
        let fy = HEADER_TOP + HEADER_H + 2.0;
        let border = if p.focused { th.border_focus } else { th.border };
        self.quads.push_rrect_border(fx, fy, fw, FILTER_H, quad::all(radius::SM), th.bg_input, border, 1.0);
        self.draw_icon(icons::FILTER, fx + 13.0, fy + FILTER_H * 0.5, 14.0, th.fg_faint);
        let ty = fy + (FILTER_H - 14.0) * 0.5;
        if p.filter.is_empty() {
            let ph = if p.focused { "Type to filter symbols" } else { "Filter symbols" };
            let shown = self.fit_ui(ph, font_size::SM, fw - 34.0);
            self.text.draw_text_kind(&self.queue, &shown, fx + 26.0, ty, font_size::SM, th.fg_faint, FontKind::Ui);
        }
        if !p.filter.is_empty() || p.focused {
            self.draw_field_line(fx + 26.0, ty, fw - 34.0, 16.0, &p.filter, p.filter_field, 12.0, FontKind::Mono, th.fg_text, p.focused);
        }
        self.push_zone(fx, fy, fw, FILTER_H, OverlayHit::Outline(OutlineHit::Filter));

        // ---- Rows ----
        let top = LIST_TOP;
        let bottom = screen_h - STATUS_BAR_H;
        let Some(o) = v.outline else {
            let msg = if v.unsupported { "The active editor cannot provide outline information." } else { "Reading symbols…" };
            self.outline_message(sx, top, right, msg);
            return;
        };
        if p.rows.is_empty() {
            let msg = if !p.filter.is_empty() { "No symbols match the filter." } else { "No symbols found in this document." };
            self.outline_message(sx, top, right, msg);
            return;
        }
        let row_x = sx + 4.0;
        let row_w = (right - row_x - 4.0).max(0.0);
        let selected_row = p.selected_row();
        // Parents of the first row, pinned over the rows they cover.
        let sticky = p.sticky(o);
        let pinned = sticky.len();
        let end = (p.scroll + p.visible + 1).min(p.rows.len());
        for r in (p.scroll + pinned)..end {
            let y = top + (r - p.scroll) as f32 * ROW_H;
            if y + ROW_H > bottom + ROW_H * 0.5 {
                break;
            }
            self.outline_row(o, r, y, row_x, row_w, right, selected_row == Some(r), mouse, v, false);
        }

        // ---- Sticky parents ----
        if pinned > 0 {
            let band = pinned as f32 * ROW_H;
            for (k, &sym) in sticky.iter().enumerate() {
                let r = p.sym_row.get(sym as usize).copied().unwrap_or(u32::MAX);
                if r == u32::MAX {
                    continue;
                }
                let y = top + k as f32 * ROW_H;
                self.outline_row(o, r as usize, y, row_x, row_w, right, selected_row == Some(r as usize), mouse, v, true);
            }
            // A hairline and a soft shadow: the band floats over the list.
            self.quads.push_rect(sx, top + band, right - sx, 1.0, th.border);
            for k in 0..4 {
                let a = 0.12 - k as f32 * 0.03;
                self.quads.push_rect(sx, top + band + 1.0 + k as f32, right - sx, 1.0, [0.0, 0.0, 0.0, a]);
            }
        }

        // ---- Scroll bar ----
        let shown = p.visible.max(1);
        if p.rows.len() > shown {
            let track = bottom - top;
            let h = (track * shown as f32 / p.rows.len() as f32).max(18.0);
            let y = top + (track - h) * p.scroll as f32 / (p.rows.len() - shown) as f32;
            self.quads.push_rrect(right - 6.0, y, 4.0, h, quad::all(2.0), th.scrollbar_thumb);
        }
    }

    fn outline_message(&mut self, sx: f32, top: f32, right: f32, msg: &str) {
        let th = self.theme;
        let lines = self.wrap_ui(msg, font_size::SM, right - sx - space::XL * 2.0);
        for (i, l) in lines.iter().enumerate() {
            self.text.draw_text_kind(&self.queue, l, sx + space::XL, top + 8.0 + i as f32 * 18.0, font_size::SM, th.fg_faint, FontKind::Ui);
        }
    }

    fn outline_head_btn(&mut self, x: f32, y: f32, icon: icons::Icon, on: bool, mouse: Option<(f32, f32)>, hit: OutlineHit) {
        let th = self.theme;
        let hot = inside(mouse, x, y, HEAD_BTN, HEAD_BTN);
        if on {
            self.quads.push_rrect(x, y, HEAD_BTN, HEAD_BTN, quad::all(radius::SM), th.accent_soft);
        } else if hot {
            self.quads.push_rrect(x, y, HEAD_BTN, HEAD_BTN, quad::all(radius::SM), th.bg_active);
        }
        self.draw_icon(icon, x + HEAD_BTN * 0.5, y + HEAD_BTN * 0.5, 16.0, if on { th.accent } else if hot { th.fg_text } else { th.fg_muted });
        self.push_zone(x, y, HEAD_BTN, HEAD_BTN, OverlayHit::Outline(hit));
    }

    /// One symbol row: guides, triangle, kind icon, name, detail, problems.
    #[allow(clippy::too_many_arguments)]
    fn outline_row(&mut self, o: &Outline, r: usize, y: f32, row_x: f32, row_w: f32, right: f32, selected: bool, mouse: Option<(f32, f32)>, v: &OutlineView<'_>, sticky: bool) {
        let th = self.theme;
        let p = v.panel;
        let Some(row) = p.rows.get(r).copied() else { return };
        let Some(sym) = o.symbols.get(row.sym as usize) else { return };
        let hot = inside(mouse, row_x, y, row_w, ROW_H);
        if selected && p.focused {
            self.quads.push_rrect_border(row_x, y, row_w, ROW_H, quad::all(radius::SM), th.bg_selected, th.border_focus, 1.0);
        } else if selected {
            self.quads.push_rrect(row_x, y, row_w, ROW_H, quad::all(radius::SM), th.bg_selected);
        } else if hot {
            self.quads.push_rrect(row_x, y, row_w, ROW_H, quad::all(radius::SM), th.bg_hover);
        }
        let base = row_x + 6.0;
        if !sticky {
            for d in 1..=row.depth {
                let gx = base + d as f32 * INDENT - 5.0;
                self.quads.push_rect(gx, y, 1.0, ROW_H, th.indent_guide);
            }
        }
        let ix = base + row.depth as f32 * INDENT;
        let cy = y + ROW_H * 0.5;
        if row.has_children {
            let ch = if row.expanded { icons::CHEVRON_DOWN } else { icons::CHEVRON_RIGHT };
            self.draw_icon(ch, ix + 5.0, cy, 10.0, if hot { th.fg_muted } else { th.fg_faint });
        }
        let (icon, tint) = kind_icon(sym.kind, &th);
        let icon_x = ix + 14.0;
        self.draw_icon(icon, icon_x + 8.0, cy, 16.0, tint);
        let label_x = icon_x + 16.0 + space::SM;
        // Problems inside: a count at the right, the name tinted.
        let (count, ptint) = if row.errors > 0 {
            (row.errors, Some(th.error))
        } else if row.warnings > 0 {
            (row.warnings, Some(th.warning))
        } else {
            (0, None)
        };
        let mut avail = right - label_x - space::MD;
        if let Some(c) = ptint {
            let text = if count > 99 { "99+".to_string() } else { count.to_string() };
            let tw = self.text.measure_width(&text, font_size::XS, FontKind::UiMedium);
            let bw = (tw + 8.0).max(16.0);
            let bx = right - space::MD - bw;
            self.quads.push_rrect(bx, y + 3.0, bw, ROW_H - 6.0, quad::all(radius::FULL), alpha(c, 0.18));
            self.text.draw_text_kind(&self.queue, &text, bx + (bw - tw) * 0.5, y + 4.0, font_size::XS, c, FontKind::UiMedium);
            avail -= bw + space::SM;
        }
        let filtering = !p.filter.is_empty();
        let name_color = match ptint {
            Some(c) => c,
            None if filtering && !row.matched => th.fg_faint,
            None if selected || hot => th.fg_text,
            None => mix(th.fg_text, th.fg_muted, 0.25),
        };
        let name = self.fit_ui(&sym.name, font_size::MD, avail.max(20.0));
        let nw = self.text.measure_width(&name, font_size::MD, FontKind::Ui);
        self.text.draw_text_kind(&self.queue, &name, label_x, y + 3.0, font_size::MD, name_color, FontKind::Ui);
        // A test or suite: after the name, the state its gutter mark shows
        // (a beaker until it has run; passed, failed, running, skipped
        // after). Run marks decide what is a test when the file has them.
        use crate::test_ui::MarkState;
        let mark = match v.marks {
            // (Its first line, or its name's: a server may start a
            // decorated function at the decorator.)
            Some(pv) => [sym.start.0, sym.sel.0]
                .iter()
                .find_map(|l| pv.marks.binary_search_by_key(l, |m| m.line).ok())
                .map(|i| pv.marks[i])
                .filter(|m| m.kind != crate::runnables::RKind::Main)
                .map(|m| (m.state, m.kind)),
            None if sym.test => Some((MarkState::Idle, crate::runnables::RKind::Test)),
            None => None,
        };
        if let Some((state, kind)) = mark {
            let tx = label_x + nw + 6.0;
            if tx + 14.0 < label_x + avail {
                let (icon, color) = match state {
                    MarkState::Idle => (icons::Icon(icons::DOT.0, icons::codicon("beaker").unwrap_or('\0')), alpha(th.git_added, 0.75)),
                    s => self.test_state_icon(s, kind, false),
                };
                self.draw_icon(icon, tx + 6.0, cy, 12.0, color);
            }
        }
        let dx = label_x + nw + if mark.is_some() { 22.0 } else { 8.0 };
        if !sym.detail.is_empty() && dx + 30.0 < label_x + avail {
            let d = self.fit_ui(&sym.detail, font_size::SM, label_x + avail - dx);
            self.text.draw_text_kind(&self.queue, &d, dx, y + 4.0, font_size::SM, th.fg_faint, FontKind::Ui);
        }
        self.push_zone(row_x, y, row_w, ROW_H, OverlayHit::Outline(OutlineHit::Row(r as u32)));
        if row.has_children {
            // The triangle wins over the row under it.
            self.push_zone(ix - 2.0, y, 14.0, ROW_H, OverlayHit::Outline(OutlineHit::Twisty(r as u32)));
        }
    }

    /// The CALLS tab: direction toggle and the lazily expanded tree.
    fn draw_calls(&mut self, sx: f32, right: f32, screen_h: f32, v: &OutlineView<'_>, mouse: Option<(f32, f32)>) {
        let th = self.theme;
        let c = v.calls;
        // Segmented control: Incoming | Outgoing.
        let fx = sx + space::MD;
        let fy = HEADER_TOP + HEADER_H + 2.0;
        let fw = right - fx - space::MD;
        self.quads.push_rrect_border(fx, fy, fw, FILTER_H, quad::all(radius::SM), th.bg_input, th.border, 1.0);
        let half = fw * 0.5;
        for (i, label) in ["Incoming calls", "Outgoing calls"].iter().enumerate() {
            let on = (i == 0) != c.outgoing;
            let x = fx + i as f32 * half;
            if on {
                self.raised(x + 2.0, fy + 2.0, half - 4.0, FILTER_H - 4.0, quad::all(radius::SM), th.bg_active);
            }
            let w = self.text.measure_width(label, font_size::SM, FontKind::Ui);
            self.text.draw_text_kind(&self.queue, label, x + (half - w) * 0.5, fy + 5.0, font_size::SM, if on { th.fg_text } else { th.fg_muted }, FontKind::Ui);
            if !on {
                self.push_zone(x, fy, half, FILTER_H, OverlayHit::Outline(OutlineHit::CallsDirection));
            }
        }
        let top = LIST_TOP;
        if c.rows.is_empty() {
            let msg = if c.status.is_empty() { "Put the caret on a function and run Show Call Hierarchy (⇧⌥H)." } else { c.status.as_str() };
            self.outline_message(sx, top, right, msg);
            return;
        }
        let bottom = screen_h - STATUS_BAR_H;
        let row_x = sx + 4.0;
        let row_w = (right - row_x - 4.0).max(0.0);
        let visible = v.panel.visible;
        for (k, &node) in c.rows.iter().enumerate().skip(c.scroll).take(visible + 1) {
            let y = top + (k - c.scroll) as f32 * ROW_H;
            if y + ROW_H > bottom + ROW_H * 0.5 {
                break;
            }
            let n = &c.nodes[node];
            let hot = inside(mouse, row_x, y, row_w, ROW_H);
            let sel = c.selected == Some(node);
            if sel && v.panel.focused {
                self.quads.push_rrect_border(row_x, y, row_w, ROW_H, quad::all(radius::SM), th.bg_selected, th.border_focus, 1.0);
            } else if sel {
                self.quads.push_rrect(row_x, y, row_w, ROW_H, quad::all(radius::SM), th.bg_selected);
            } else if hot {
                self.quads.push_rrect(row_x, y, row_w, ROW_H, quad::all(radius::SM), th.bg_hover);
            }
            let base = row_x + 6.0;
            for d in 1..=n.depth {
                self.quads.push_rect(base + d as f32 * INDENT - 5.0, y, 1.0, ROW_H, th.indent_guide);
            }
            let ix = base + n.depth as f32 * INDENT;
            let cy = y + ROW_H * 0.5;
            let leaf = n.children.as_ref().is_some_and(|ch| ch.is_empty());
            if !leaf {
                let ch = if n.expanded { icons::CHEVRON_DOWN } else { icons::CHEVRON_RIGHT };
                self.draw_icon(ch, ix + 5.0, cy, 10.0, if hot { th.fg_muted } else { th.fg_faint });
            }
            let (icon, tint) = kind_icon(n.kind, &th);
            self.draw_icon(icon, ix + 22.0, cy, 16.0, tint);
            let lx = ix + 30.0 + space::SM;
            let avail = right - lx - space::MD;
            let label = if n.loading { format!("{} …", n.name) } else { n.name.clone() };
            let name = self.fit_ui(&label, font_size::MD, avail * 0.6);
            let nw = self.text.measure_width(&name, font_size::MD, FontKind::Ui);
            self.text.draw_text_kind(&self.queue, &name, lx, y + 3.0, font_size::MD, if sel || hot { th.fg_text } else { mix(th.fg_text, th.fg_muted, 0.25) }, FontKind::Ui);
            let dx = lx + nw + 8.0;
            if dx + 30.0 < right - space::MD {
                let d = self.fit_ui(&n.detail, font_size::SM, right - space::MD - dx);
                self.text.draw_text_kind(&self.queue, &d, dx, y + 4.0, font_size::SM, th.fg_faint, FontKind::Ui);
            }
            self.push_zone(row_x, y, row_w, ROW_H, OverlayHit::Outline(OutlineHit::CallRow(k as u32)));
            if !leaf {
                self.push_zone(ix - 2.0, y, 14.0, ROW_H, OverlayHit::Outline(OutlineHit::CallTwisty(k as u32)));
            }
        }
    }

    /// The breadcrumb drop-down: the segment's siblings under it.
    pub(super) fn draw_crumb_menu(&mut self, screen_w: f32, screen_h: f32, m: &CrumbMenu, mouse: Option<(f32, f32)>) {
        let th = self.theme;
        const ROW: f32 = 24.0;
        let shown = m.items.len().min(CRUMB_ROWS);
        let widest = m.items.iter().map(|i| i.label.chars().count() + if i.detail.is_empty() { 0 } else { i.detail.chars().count().min(28) + 2 }).max().unwrap_or(10) as f32;
        let width = (widest * 7.4 + 64.0).clamp(220.0, 440.0).min(screen_w - 8.0);
        let height = shown as f32 * ROW + space::SM * 2.0;
        let px = m.x.min(screen_w - width - 4.0).max(4.0);
        let py = m.y.min(screen_h - height - 4.0).max(4.0);
        self.floating.push((px, py, width, height));
        self.push_zone(0.0, 0.0, screen_w, screen_h, OverlayHit::Outline(OutlineHit::CrumbBackdrop));
        self.surface(px, py, width, height, radius::MD, elevation::MED);
        self.push_zone(px, py, width, height, OverlayHit::Consume);
        let mut y = py + space::SM;
        for (i, item) in m.items.iter().enumerate().skip(m.scroll).take(shown) {
            let hot = inside(mouse, px, y, width, ROW);
            let sel = i == m.selected;
            if sel {
                self.quads.push_rrect(px + space::XS, y, width - space::SM, ROW, quad::all(radius::SM), th.bg_selected);
            } else if hot {
                self.quads.push_rrect(px + space::XS, y, width - space::SM, ROW, quad::all(radius::SM), th.bg_hover);
            }
            let ix = px + space::LG;
            let cy = y + ROW * 0.5;
            match item.kind {
                0 => self.draw_file_icon(&item.label, ix + 8.0, cy, None),
                1 => {
                    let tint = mix(th.fg_muted, th.accent, 0.45);
                    if !self.draw_themed_folder_icon(&item.label, false, ix + 8.0, cy, 1.0) {
                        self.draw_icon(icons::FOLDER, ix + 8.0, cy, 16.0, tint);
                    }
                }
                k => {
                    let (icon, tint) = kind_icon(k, &th);
                    self.draw_icon(icon, ix + 8.0, cy, 16.0, tint);
                }
            }
            let lx = ix + 16.0 + space::SM;
            let avail = px + width - space::LG - lx;
            let label = self.fit_ui(&item.label, font_size::MD, avail * if item.detail.is_empty() { 1.0 } else { 0.62 });
            let lw = self.text.measure_width(&label, font_size::MD, if item.current { FontKind::UiMedium } else { FontKind::Ui });
            self.text.draw_text_kind(&self.queue, &label, lx, y + 4.0, font_size::MD, if sel || hot || item.current { th.fg_text } else { th.fg_muted }, if item.current { FontKind::UiMedium } else { FontKind::Ui });
            if !item.detail.is_empty() && lx + lw + 40.0 < px + width {
                let d = self.fit_ui(&item.detail, font_size::SM, px + width - space::LG - (lx + lw + 8.0));
                self.text.draw_text_kind(&self.queue, &d, lx + lw + 8.0, y + 5.0, font_size::SM, th.fg_faint, FontKind::Ui);
            }
            self.push_zone(px, y, width, ROW, OverlayHit::Outline(OutlineHit::CrumbItem(i as u16)));
            y += ROW;
        }
        // More below / above: a thin scroll thumb.
        if m.items.len() > shown {
            let track = height - space::SM * 2.0;
            let h = (track * shown as f32 / m.items.len() as f32).max(14.0);
            let ty = py + space::SM + (track - h) * m.scroll as f32 / (m.items.len() - shown) as f32;
            self.quads.push_rrect(px + width - 6.0, ty, 3.0, h, quad::all(1.5), th.scrollbar_thumb);
        }
    }

    /// Go to Symbol, grouped by kind (`:`): the group's name and count on
    /// its first row, a separator above it.
    pub(super) fn draw_symbol_group_label(&mut self, px: f32, row_y: f32, panel_w: f32, label: &str, separator: bool) {
        let th = self.theme;
        if separator {
            self.quads.push_rect(px + space::LG, row_y, panel_w - space::LG * 2.0, 1.0, th.border);
        }
        let w = self.text.measure_width(label, font_size::SM, FontKind::Ui);
        self.text.draw_text_kind(&self.queue, label, px + panel_w - space::XXL - w, row_y + 6.0, font_size::SM, th.fg_faint, FontKind::Ui);
    }
}
