//! Drawing for the Extensions view: the sidebar list and the detail sheet.
//! (A child module of `renderer`, so it can use the renderer's pipelines
//! and layout helpers directly.)

use super::*;
use crate::ext::market::{self, Category};
use crate::ext_ui::{detail_links, provides_lines, ExtAct, ExtItem, ExtPanel, ExtRow, RowState, ICON_CELL, ICON_GRID};

/// Texture key of the extension icon atlas.
const ICON_ATLAS: u64 = u64::MAX - 7;

const ROW_H: f32 = 64.0;
const HEADER_H: f32 = 30.0;
const MORE_H: f32 = 34.0;
const ICON: f32 = 36.0;
const NOTE_LINE: f32 = 17.0;

/// Texture key of the file icon theme's atlas, and its side in pixels.
const FILE_ICON_ATLAS: u64 = u64::MAX - 8;
const FILE_ATLAS_SIDE: u32 = 1024;
/// Icons are drawn this many logical pixels square.
const FILE_ICON: f32 = 16.0;

/// The active file icon theme and the pictures of it rasterized so far.
pub(super) struct FileIcons {
    theme: crate::ext::icontheme::IconTheme,
    /// Picture file → atlas cell (`None`: it could not be drawn).
    slots: std::collections::HashMap<std::path::PathBuf, Option<u16>>,
    next: u16,
    /// Device pixels per icon the atlas was filled at.
    px: u32,
}

/// A laid-out README: `(extension id, source length, wrap width)` it was
/// made for, and its rows.
pub(super) type ReadmeCache = Option<((String, usize, u32), Vec<(LineStyle, String)>)>;

impl Renderer {
    /// Use `theme` for file and folder icons (`None`: the built-in ones).
    pub fn set_icon_theme(&mut self, theme: Option<crate::ext::icontheme::IconTheme>) {
        self.image.remove(FILE_ICON_ATLAS);
        self.file_icons = theme.map(|theme| FileIcons { theme, slots: Default::default(), next: 0, px: 0 });
    }

    /// Key of the file icon theme in use.
    pub fn icon_theme_key(&self) -> Option<&str> {
        self.file_icons.as_ref().map(|f| f.theme.key.as_str())
    }

    /// Draw the theme's icon for a file, centred on (`cx`, `cy`). False when
    /// no theme is set or it has nothing for this file (the caller then
    /// draws the built-in icon).
    pub(super) fn draw_themed_file_icon(&mut self, name: &str, cx: f32, cy: f32, alpha: f32) -> bool {
        let light = self.theme.is_light;
        let Some(fi) = self.file_icons.as_ref() else { return false };
        let lang = ide_lsp_client::registry::document_language_id_for_path(std::path::Path::new(name));
        let Some(path) = fi.theme.file_icon(name, Some(lang), light).map(std::path::Path::to_path_buf) else { return false };
        self.draw_icon_picture(path, cx, cy, alpha)
    }

    /// Draw the theme's icon for a folder. False as above.
    pub(super) fn draw_themed_folder_icon(&mut self, name: &str, expanded: bool, cx: f32, cy: f32, alpha: f32) -> bool {
        let light = self.theme.is_light;
        let Some(fi) = self.file_icons.as_ref() else { return false };
        let Some(path) = fi.theme.folder_icon(name, expanded, false, light).map(std::path::Path::to_path_buf) else { return false };
        self.draw_icon_picture(path, cx, cy, alpha)
    }

    /// Draw the icon picture `path` (rasterizing it into the atlas the
    /// first time it is needed).
    fn draw_icon_picture(&mut self, path: std::path::PathBuf, cx: f32, cy: f32, alpha: f32) -> bool {
        let px = ((FILE_ICON * self.scale).round() as u32).clamp(8, 128);
        let Some(mut fi) = self.file_icons.take() else { return false };
        let cell = px + 2;
        let per_row = FILE_ATLAS_SIDE / cell;
        // A new display scale (or a lost texture) starts the atlas over.
        if fi.px != px || !self.image.contains(FILE_ICON_ATLAS) {
            fi.px = px;
            fi.slots.clear();
            fi.next = 0;
            self.image.set_levels(&self.device, &self.queue, FILE_ICON_ATLAS, FILE_ATLAS_SIDE, FILE_ATLAS_SIDE, &vec![0u8; (FILE_ATLAS_SIDE * FILE_ATLAS_SIDE * 4) as usize], &[]);
            self.image.pin(FILE_ICON_ATLAS);
        }
        let slot = match fi.slots.get(&path) {
            Some(s) => *s,
            None => {
                let image = std::fs::read(&path).ok().and_then(|b| crate::imgdecode::decode_icon(&b, px));
                let slot = match image {
                    Some((w, h, rgba)) if (fi.next as u32) < per_row * per_row => {
                        let s = fi.next;
                        fi.next += 1;
                        // `decode_icon` may round an SVG one pixel over the
                        // cell: crop to it.
                        let stride = (w * 4) as usize;
                        let (w, h) = (w.min(px), h.min(px));
                        // Centred in its cell, one pixel in from the edges
                        // so neighbours never bleed into it.
                        let x = (s as u32 % per_row) * cell + 1 + (px - w) / 2;
                        let y = (s as u32 / per_row) * cell + 1 + (px - h) / 2;
                        let rows: Vec<u8> = rgba.chunks_exact(stride.max(4)).take(h as usize).flat_map(|r| r[..(w * 4) as usize].to_vec()).collect();
                        self.image.write_sub(&self.queue, FILE_ICON_ATLAS, x, y, w, h, &rows).then_some(s)
                    }
                    _ => None,
                };
                fi.slots.insert(path, slot);
                slot
            }
        };
        let drawn = match slot {
            Some(s) => {
                let side = FILE_ATLAS_SIDE as f32;
                let (ox, oy) = (((s as u32 % per_row) * cell + 1) as f32, ((s as u32 / per_row) * cell + 1) as f32);
                let b = crate::image::Blit {
                    x: (cx - FILE_ICON * 0.5).round(),
                    y: (cy - FILE_ICON * 0.5).round(),
                    w: FILE_ICON,
                    h: FILE_ICON,
                    u0: ox / side,
                    v0: oy / side,
                    u1: (ox + px as f32) / side,
                    v1: (oy + px as f32) / side,
                };
                // Icon fonts were clipped with the text; pictures follow the
                // same horizontal clip (tabs scrolled under a button).
                let b = match self.text.clip_x {
                    Some((x0, x1)) => b.clipped((x0, b.y, (x1 - x0).max(0.0), b.h)),
                    None => Some(b),
                };
                if let Some(b) = b {
                    self.image.push_alpha(FILE_ICON_ATLAS, b, alpha);
                }
                true
            }
            None => false,
        };
        self.file_icons = Some(fi);
        drawn
    }

    /// Put an extension's icon (premultiplied RGBA, at most one cell in
    /// size) into atlas cell `slot`.
    pub fn ext_icon_upload(&mut self, slot: u16, w: u32, h: u32, rgba: &[u8]) {
        let side = ICON_GRID * ICON_CELL;
        if !self.image.contains(ICON_ATLAS) {
            self.image.set_levels(&self.device, &self.queue, ICON_ATLAS, side, side, &vec![0u8; (side * side * 4) as usize], &[]);
            self.image.pin(ICON_ATLAS);
            self.ext_icon_sizes.clear();
        }
        let (w, h) = (w.min(ICON_CELL), h.min(ICON_CELL));
        if w == 0 || h == 0 || rgba.len() < (w * h * 4) as usize {
            return;
        }
        let (cx, cy) = ((slot as u32 % ICON_GRID) * ICON_CELL, (slot as u32 / ICON_GRID) * ICON_CELL);
        // The cell may hold an older, larger icon: clear it first.
        self.image.write_sub(&self.queue, ICON_ATLAS, cx, cy, ICON_CELL, ICON_CELL, &vec![0u8; (ICON_CELL * ICON_CELL * 4) as usize]);
        self.image.write_sub(&self.queue, ICON_ATLAS, cx, cy, w, h, rgba);
        self.ext_icon_sizes.insert(slot, (w, h));
    }

    /// An extension's icon fitted into the `size` square at (`x`, `y`), or
    /// a lettered tile when it has none. `clip` = `(top, bottom)` of the
    /// list, so a row scrolled half out is cut cleanly.
    pub(super) fn draw_ext_icon(&mut self, slot: Option<u16>, title: &str, x: f32, y: f32, size: f32, dim: bool) {
        let th = self.theme;
        let known = slot.and_then(|s| self.ext_icon_sizes.get(&s).copied().map(|d| (s, d)));
        match known {
            Some((s, (w, h))) if self.image.contains(ICON_ATLAS) => {
                let side = (ICON_GRID * ICON_CELL) as f32;
                let (cx, cy) = (((s as u32 % ICON_GRID) * ICON_CELL) as f32, ((s as u32 / ICON_GRID) * ICON_CELL) as f32);
                let k = (size / w as f32).min(size / h as f32);
                let (dw, dh) = ((w as f32 * k).round(), (h as f32 * k).round());
                let b = crate::image::Blit { x: (x + (size - dw) * 0.5).round(), y: (y + (size - dh) * 0.5).round(), w: dw, h: dh, u0: cx / side, v0: cy / side, u1: (cx + w as f32) / side, v1: (cy + h as f32) / side };
                self.image.push(ICON_ATLAS, b, false, None);
                if dim {
                    // A wash of the panel colour over a disabled / unusable
                    // extension's icon (drawn with the next layer's shapes
                    // would cover text, so it is left crisp instead).
                }
            }
            _ => {
                self.quads.push_rrect(x, y, size, size, quad::all(radius::MD), if dim { th.bg_hover } else { th.bg_active });
                let letter: String = title.chars().find(|c| c.is_alphanumeric()).map(|c| c.to_uppercase().collect()).unwrap_or_else(|| "?".into());
                let fs = (size * 0.44).round();
                let tw = self.text.measure_width(&letter, fs, FontKind::UiBold);
                self.text.draw_text_kind(&self.queue, &letter, (x + (size - tw) * 0.5).round(), (y + (size - fs * 1.3) * 0.5).round(), fs, if dim { th.fg_faint } else { th.fg_muted }, FontKind::UiBold);
            }
        }
    }

    /// A text button. Returns its width. `primary` fills it with the accent.
    pub(super) fn ext_button(&mut self, x: f32, y: f32, h: f32, label: &str, primary: bool, enabled: bool, mouse: Option<(f32, f32)>, hit: Option<OverlayHit>) -> f32 {
        let th = self.theme;
        let tw = self.text.measure_width(label, font_size::SM, FontKind::UiMedium).ceil();
        let w = tw + space::LG * 2.0;
        let hot = enabled && hit.is_some() && mouse.is_some_and(|(mx, my)| mx >= x && mx < x + w && my >= y && my < y + h);
        let (bg, fg) = match (primary, enabled) {
            (_, false) => (th.bg_hover, th.fg_faint),
            (true, true) => (if hot { mix(th.accent, th.fg_text, 0.14) } else { th.accent }, if super_contrast(th.accent) { [1.0, 1.0, 1.0, 1.0] } else { [0.05, 0.05, 0.07, 1.0] }),
            (false, true) => (if hot { th.bg_active } else { th.bg_hover }, th.fg_text),
        };
        if primary && enabled {
            self.raised(x, y, w, h, quad::all(radius::SM), bg);
        } else {
            self.quads.push_rrect_border(x, y, w, h, quad::all(radius::SM), bg, th.border, 1.0);
        }
        self.text.draw_text_kind(&self.queue, label, (x + (w - tw) * 0.5).round(), (y + (h - 15.0) * 0.5).round(), font_size::SM, fg, FontKind::UiMedium);
        if let (Some(hit), true) = (hit, enabled) {
            self.push_zone(x, y, w, h, hit);
        }
        w
    }

    /// The Extensions sidebar: search box, category chips, and the list.
    pub(super) fn draw_extensions_view(&mut self, sx: f32, screen_h: f32, p: &ExtPanel, mouse: Option<(f32, f32)>) {
        let th = self.theme;
        let right = self.sidebar_w - 1.0;
        let pw = right - sx;
        self.section_label(sx + space::LG, SIDEBAR_TOP + 9.0, "EXTENSIONS");

        // ---- Search box ----
        let fx = sx + space::MD;
        let fw = pw - space::XL;
        let fy = SIDEBAR_TOP + TREE_HEADER_H + space::XS;
        const FIELD_H: f32 = 26.0;
        self.text_field(fx, fy, fw, FIELD_H, &p.query, p.field, "Search the marketplace…", p.focused);
        self.push_zone(fx, fy, fw, FIELD_H, OverlayHit::ExtFocusSearch);

        // ---- Category chips (wrap to a second row in a narrow sidebar) ----
        const CHIP_H: f32 = 20.0;
        let mut cx = fx;
        let mut cy = fy + FIELD_H + space::MD;
        for (i, cat) in Category::ALL.iter().enumerate() {
            let label = cat.label();
            let tw = self.text.measure_width(label, font_size::XS, FontKind::Ui).ceil();
            let cw = tw + space::MD * 2.0;
            if cx + cw > fx + fw && cx > fx {
                cx = fx;
                cy += CHIP_H + space::XS;
            }
            let on = *cat == p.category;
            let hot = mouse.is_some_and(|(mx, my)| mx >= cx && mx < cx + cw && my >= cy && my < cy + CHIP_H);
            let bg = if on { th.accent_soft } else if hot { th.bg_active } else { th.bg_hover };
            self.quads.push_rrect_border(cx, cy, cw, CHIP_H, quad::all(radius::FULL), bg, if on { th.accent } else { th.border }, 1.0);
            self.text.draw_text_kind(&self.queue, label, cx + space::MD, cy + 3.0, font_size::XS, if on { th.fg_text } else { th.fg_muted }, if on { FontKind::UiMedium } else { FontKind::Ui });
            self.push_zone(cx, cy, cw, CHIP_H, OverlayHit::ExtCategory(i as u8));
            cx += cw + space::XS;
        }

        // ---- List ----
        let top = cy + CHIP_H + space::MD;
        let bottom = screen_h - STATUS_BAR_H;
        self.quads.push_rect(sx, top - 1.0, pw, 1.0, th.border);
        self.ext_list_rect = Some((sx, top, pw, bottom - top));
        let prev_clip = self.text.clip_x;
        self.text.clip_x = Some((sx, right - space::XS));
        let mut y = top;
        for (i, item) in p.items.iter().enumerate().skip(p.scroll) {
            let h = match item {
                ExtItem::Header { .. } => HEADER_H,
                ExtItem::Row(_) => ROW_H,
                ExtItem::More => MORE_H,
                ExtItem::Note { text, .. } => self.wrap_ui(text, font_size::SM, pw - space::XL * 2.0).len() as f32 * NOTE_LINE + space::LG * 2.0,
            };
            // Whole items only: text can't be cut at the bottom edge.
            if y + h > bottom {
                break;
            }
            match item {
                ExtItem::Header { title, more } => {
                    self.section_label(sx + space::LG, y + 11.0, &title.to_uppercase());
                    if let Some(cat) = more {
                        let label = "See all";
                        let tw = self.text.measure_width(label, font_size::XS, FontKind::Ui).ceil();
                        let lx = right - space::LG - tw;
                        let hot = mouse.is_some_and(|(mx, my)| mx >= lx - 4.0 && mx < right && my >= y + 4.0 && my < y + HEADER_H);
                        self.text.draw_text_kind(&self.queue, label, lx, y + 10.0, font_size::XS, if hot { th.fg_text } else { th.accent }, FontKind::Ui);
                        let idx = Category::ALL.iter().position(|c| c == cat).unwrap_or(0);
                        self.push_zone(lx - 4.0, y + 4.0, tw + 8.0 + space::LG, HEADER_H - 4.0, OverlayHit::ExtCategory(idx as u8));
                    }
                }
                ExtItem::Row(row) => self.draw_ext_row(i, row, sx, y, pw, mouse, p.detail.as_ref().is_some_and(|d| d.id == row.id)),
                ExtItem::More => {
                    let label = "Load more results";
                    let tw = self.text.measure_width(label, font_size::SM, FontKind::Ui).ceil();
                    let lx = (sx + (pw - tw) * 0.5).round();
                    let hot = mouse.is_some_and(|(mx, my)| mx >= sx && mx < right && my >= y && my < y + MORE_H);
                    if hot {
                        self.quads.push_rect(sx, y, pw, MORE_H, th.bg_hover);
                    }
                    self.text.draw_text_kind(&self.queue, label, lx, y + 9.0, font_size::SM, th.accent, FontKind::Ui);
                    self.push_zone(sx, y, pw, MORE_H, OverlayHit::ExtLoadMore);
                }
                ExtItem::Note { text, error } => {
                    let lines = self.wrap_ui(text, font_size::SM, pw - space::XL * 2.0);
                    for (k, l) in lines.iter().enumerate() {
                        self.text.draw_text_kind(&self.queue, l, sx + space::XL, y + space::LG + k as f32 * NOTE_LINE, font_size::SM, if *error { th.error } else { th.fg_faint }, FontKind::Ui);
                    }
                }
            }
            y += h;
        }
        self.text.clip_x = prev_clip;
        // Position indicator when the list is scrolled.
        let total = p.items.len().max(1) as f32;
        if p.scroll > 0 && bottom - top > 40.0 {
            let track = bottom - top;
            let th_h = (track * (track / (total * ROW_H)).min(1.0)).max(24.0);
            let ty = top + (track - th_h) * (p.scroll as f32 / (total - 1.0).max(1.0)).min(1.0);
            self.quads.push_rrect(right - 5.0, ty, 3.0, th_h, quad::all(1.5), th.scrollbar_thumb);
        }
    }

    fn draw_ext_row(&mut self, idx: usize, row: &ExtRow, sx: f32, y: f32, pw: f32, mouse: Option<(f32, f32)>, selected: bool) {
        let th = self.theme;
        let right = sx + pw;
        let hot = mouse.is_some_and(|(mx, my)| mx >= sx && mx < right && my >= y && my < y + ROW_H);
        if selected {
            self.quads.push_rect(sx, y, pw, ROW_H, th.bg_selected);
        } else if hot {
            self.quads.push_rect(sx, y, pw, ROW_H, th.bg_hover);
        }
        self.push_zone(sx, y, pw, ROW_H, OverlayHit::ExtOpen(idx));
        let unusable = row.state == RowState::Unsupported;
        let off = unusable || matches!(row.state, RowState::Installed { enabled: false, .. });
        self.draw_ext_icon(row.icon, &row.title, sx + space::LG, y + 12.0, ICON, off);
        let tx = sx + space::LG + ICON + space::LG;
        let avail = right - space::MD - tx;

        // Line 1: name (+ verified publisher mark), and how well it works
        // here. (Most were never tried; the extension's page says so.)
        let badge = match row.verdict.as_ref().filter(|v| !unusable && v.level != crate::ext_compat::Level::Untested) {
            Some(v) => self.compat_badge(right - space::MD, y + 8.0, v.level, true) + space::MD,
            None => 0.0,
        };
        let title = self.fit_ui(&row.title, font_size::MD, avail - badge - if row.verified { 18.0 } else { 0.0 });
        let title_w = self.text.measure_width(&title, font_size::MD, FontKind::UiMedium);
        self.text.draw_text_kind(&self.queue, &title, tx, y + 8.0, font_size::MD, if off { th.fg_muted } else { th.fg_text }, FontKind::UiMedium);
        if row.verified {
            self.draw_icon(icons::VERIFIED, tx + title_w + 10.0, y + 17.0, 16.0, th.accent);
        }

        // Line 2: what it is — or, when it can't be used, why.
        let line2 = if unusable { &row.tag } else { &row.description };
        let shown = self.fit_ui(line2, font_size::SM, avail);
        self.text.draw_text_kind(&self.queue, &shown, tx, y + 26.0, font_size::SM, if unusable { th.warning } else { th.fg_muted }, FontKind::Ui);

        // Line 3: publisher and downloads on the left, the action on the
        // right.
        const BTN_H: f32 = 18.0;
        let by = y + 42.0;
        let (label, primary, act): (String, bool, Option<ExtAct>) = match &row.state {
            RowState::Available => ("Install".into(), true, Some(ExtAct::Install)),
            // Not offered until it is known to work here.
            RowState::Checking => ("Checking…".into(), false, None),
            RowState::Installing => ("Installing…".into(), false, None),
            RowState::Unsupported => (String::new(), false, None),
            RowState::Installed { update: Some(_), .. } => ("Update".into(), true, Some(ExtAct::Update)),
            RowState::Installed { enabled: false, .. } => ("Disabled".into(), false, None),
            // With code: how it is doing in the extension host.
            RowState::Installed { .. } => (row.note.split(':').next().unwrap_or("").split(',').next().unwrap_or("").to_string(), false, None),
        };
        let mut meta_right = right - space::MD;
        if !label.is_empty() {
            let tw = self.text.measure_width(&label, font_size::XS, FontKind::UiMedium).ceil();
            let bw = tw + space::MD * 2.0;
            let bx = right - space::MD - bw;
            match act {
                Some(act) => {
                    let bhot = mouse.is_some_and(|(mx, my)| mx >= bx && mx < bx + bw && my >= by && my < by + BTN_H);
                    let bg = if bhot { mix(th.accent, th.fg_text, 0.14) } else if primary { th.accent } else { th.bg_active };
                    self.quads.push_rrect(bx, by, bw, BTN_H, quad::all(radius::SM), bg);
                    let fg = if super_contrast(th.accent) { [1.0, 1.0, 1.0, 1.0] } else { [0.05, 0.05, 0.07, 1.0] };
                    self.text.draw_text_kind(&self.queue, &label, bx + space::MD, by + 2.0, font_size::XS, fg, FontKind::UiMedium);
                    self.push_zone(bx, by, bw, BTN_H, OverlayHit::ExtRowAct(idx, act));
                }
                None => {
                    let color = if label.starts_with("Running") {
                        th.git_added
                    } else if label.starts_with("Could not") {
                        th.error
                    } else {
                        th.fg_faint
                    };
                    self.text.draw_text_kind(&self.queue, &label, bx + space::MD, by + 2.0, font_size::XS, color, FontKind::Ui);
                }
            }
            meta_right = bx - space::SM;
        } else if matches!(row.state, RowState::Installed { .. }) {
            self.draw_icon(icons::CHECK, right - space::MD - 8.0, by + BTN_H * 0.5, 16.0, th.git_added);
            meta_right = right - space::MD - 20.0;
        }
        let mut meta = row.publisher.clone();
        if let Some(n) = row.downloads.filter(|n| *n > 0) {
            meta.push_str(&format!("  ·  {} installs", market::short_count(n)));
        }
        let meta = self.fit_ui(&meta, font_size::XS, (meta_right - tx).max(20.0));
        self.text.draw_text_kind(&self.queue, &meta, tx, by + 2.0, font_size::XS, th.fg_faint, FontKind::Ui);
    }

    /// The sheet for one extension: header with actions, what it adds here,
    /// its README, and marketplace facts.
    pub(super) fn draw_ext_detail(&mut self, screen_w: f32, screen_h: f32, p: &ExtPanel, reg: &crate::ext::Registry, mouse: Option<(f32, f32)>) {
        let Some(d) = p.detail.as_ref() else { return };
        let th = self.theme;
        let scrim = if th.is_light { srgb(0x1b, 0x1f, 0x26, 0x3d) } else { srgb(0x00, 0x00, 0x00, 0x8c) };
        let pw = 880.0f32.min(screen_w - 48.0).max(420.0);
        let ph = 680.0f32.min(screen_h - 48.0).max(300.0);
        let px = ((screen_w - pw) / 2.0).round();
        let py = ((screen_h - ph) / 2.0).max(24.0).round();
        self.quads.push_rect(0.0, 0.0, screen_w, screen_h, scrim);
        self.push_zone(0.0, 0.0, screen_w, screen_h, OverlayHit::ExtDetailClose);
        self.surface(px, py, pw, ph, radius::LG, elevation::HIGH);
        self.push_zone(px, py, pw, ph, OverlayHit::Consume);
        self.overlay_close_button(px, py + 4.0, pw, OverlayHit::ExtDetailClose, mouse);

        let row = p.detail_row(reg);
        let title = row.as_ref().map(|r| r.title.clone()).or_else(|| d.manifest.as_ref().map(|m| m.display_name.clone())).unwrap_or_else(|| d.id.clone());

        // ---- Header ----
        const HEAD_H: f32 = 132.0;
        const BIG: f32 = 72.0;
        let ix = px + space::XXL;
        let iy = py + space::XXL;
        self.draw_ext_icon(row.as_ref().and_then(|r| r.icon), &title, ix, iy, BIG, false);
        let tx = ix + BIG + space::XL;
        let text_r = px + pw - 56.0;
        let shown = self.fit_ui(&title, font_size::LG + 5.0, text_r - tx - 24.0);
        let tw = self.text.measure_width(&shown, font_size::LG + 5.0, FontKind::UiBold);
        self.text.draw_text_kind(&self.queue, &shown, tx, iy - 2.0, font_size::LG + 5.0, th.fg_text, FontKind::UiBold);
        if row.as_ref().is_some_and(|r| r.verified) {
            self.draw_icon(icons::VERIFIED, tx + tw + 12.0, iy + 11.0, 16.0, th.accent);
        }
        // Publisher · version · published.
        let mut facts: Vec<String> = Vec::new();
        if let Some(r) = &row {
            if !r.publisher.is_empty() {
                facts.push(r.publisher.clone());
            }
            if !r.version.is_empty() {
                facts.push(format!("v{}", r.version));
            }
            if let Some(n) = r.downloads.filter(|n| *n > 0) {
                facts.push(format!("{} installs", market::short_count(n)));
            }
            if let Some(star) = r.rating {
                let n = d.details.as_ref().map(|x| x.review_count).unwrap_or(0);
                facts.push(if n > 0 { format!("★ {star:.1} ({n})") } else { format!("★ {star:.1}") });
            }
        }
        if let Some(x) = &d.details {
            if let Some(l) = &x.license {
                facts.push(l.clone());
            }
            if let Some(b) = x.size_bytes {
                facts.push(crate::imageview::human_size(b));
            }
        }
        let facts = self.fit_ui(&facts.join("   ·   "), font_size::SM, text_r - tx);
        self.text.draw_text_kind(&self.queue, &facts, tx, iy + 28.0, font_size::SM, th.fg_muted, FontKind::Ui);
        // Buttons.
        const BTN_H: f32 = 26.0;
        let by = iy + 52.0;
        let mut bx = tx;
        let state = row.as_ref().map(|r| r.state.clone());
        let mut btn = |me: &mut Self, label: &str, primary: bool, act: Option<ExtAct>| {
            let w = me.ext_button(bx, by, BTN_H, label, primary, act.is_some(), mouse, act.map(OverlayHit::ExtDetailAct));
            bx += w + space::MD;
        };
        match state {
            Some(RowState::Available) if row.as_ref().and_then(|r| r.verdict.as_ref()).is_some_and(crate::ext_compat::warn_before_install) => btn(self, "Install Anyway", false, Some(ExtAct::InstallAnyway)),
            Some(RowState::Available) => btn(self, "Install", true, Some(ExtAct::Install)),
            Some(RowState::Checking) => btn(self, "Checking…", false, None),
            Some(RowState::Installing) => btn(self, "Installing…", false, None),
            Some(RowState::Unsupported) => btn(self, "Not available in ide_2", false, None),
            Some(RowState::Installed { enabled, update }) => {
                if let Some(v) = update {
                    btn(self, &format!("Update to {v}"), true, Some(ExtAct::Update));
                }
                let has_themes = d.manifest.as_ref().is_some_and(|m| !m.themes.is_empty());
                if enabled && has_themes {
                    btn(self, "Set Colour Theme", true, Some(ExtAct::PickTheme));
                }
                if enabled && d.manifest.as_ref().is_some_and(|m| !m.icon_themes.is_empty()) {
                    btn(self, "Set File Icon Theme", !has_themes, Some(ExtAct::PickIconTheme));
                }
                btn(self, if enabled { "Disable" } else { "Enable" }, false, Some(if enabled { ExtAct::Disable } else { ExtAct::Enable }));
                btn(self, "Uninstall", false, Some(ExtAct::Uninstall));
            }
            None => {}
        }
        if let Some(desc) = row.as_ref().map(|r| r.description.clone()).filter(|s| !s.is_empty()) {
            let shown = self.fit_ui(&desc, font_size::MD, px + pw - space::XXL - ix);
            self.text.draw_text_kind(&self.queue, &shown, ix, iy + BIG + space::LG + 2.0, font_size::MD, th.fg_muted, FontKind::Ui);
        }
        self.quads.push_rect(px + 1.0, py + HEAD_H, pw - 2.0, 1.0, th.border);

        // ---- Body: main column and facts column ----
        const SIDE_W: f32 = 220.0;
        let body_top = py + HEAD_H + 1.0;
        let body_bottom = py + ph - space::LG;
        let side_x = px + pw - SIDE_W;
        let wide = pw >= 640.0;
        let main_x = px + space::XXL;
        let main_r = if wide { side_x - space::XL } else { px + pw - space::XXL };
        let main_w = main_r - main_x;
        if wide {
            self.quads.push_rect(side_x, body_top, 1.0, ph - HEAD_H - 2.0, th.border);
        }
        let mut y = body_top + space::XL;

        if let Some(err) = &d.error {
            for l in self.wrap_ui(err, font_size::MD, main_w) {
                self.text.draw_text_kind(&self.queue, &l, main_x, y, font_size::MD, th.error, FontKind::Ui);
                y += 19.0;
            }
            y += space::LG;
        }

        // "In ide_2": what the extension's parts do here.
        match &d.manifest {
            Some(m) => {
                let mut lines = provides_lines(m);
                // How it is doing in the extension host right now.
                if let Some(note) = p.host_notes.get(&m.id).filter(|_| reg.get(&m.id).is_some_and(|e| e.enabled)) {
                    lines.push((!note.starts_with("Could not") && !note.contains("without"), format!("Extension host: {note}")));
                }
                let verdict = row.as_ref().and_then(|r| r.verdict.clone());
                if !lines.is_empty() || verdict.is_some() {
                    let wrapped: Vec<(bool, Vec<String>)> = lines.iter().map(|(ok, t)| (*ok, self.wrap_ui(t, font_size::SM, main_w - 60.0))).collect();
                    // How well it works here comes first.
                    let said = verdict.as_ref().filter(|v| !v.note.is_empty()).map(|v| self.wrap_ui(&v.note, font_size::SM, main_w - space::LG * 2.0)).unwrap_or_default();
                    let said_h = if said.is_empty() { 0.0 } else { said.len() as f32 * 18.0 + 8.0 };
                    let box_h = wrapped.iter().map(|(_, l)| l.len() as f32 * 18.0 + 4.0).sum::<f32>() + 44.0 + said_h;
                    self.quads.push_rrect_border(main_x, y, main_w, box_h, quad::all(radius::MD), th.bg_code_block, th.border, 1.0);
                    self.section_label(main_x + space::LG, y + 12.0, "IN IDE_2");
                    if let Some(v) = &verdict {
                        self.compat_badge(main_x + main_w - space::LG, y + 10.0, v.level, false);
                    }
                    let mut ly = y + 34.0;
                    for l in &said {
                        self.text.draw_text_kind(&self.queue, l, main_x + space::LG, ly, font_size::SM, th.fg_text, FontKind::Ui);
                        ly += 18.0;
                    }
                    ly += if said.is_empty() { 0.0 } else { 8.0 };
                    for (ok, ls) in &wrapped {
                        self.draw_icon(if *ok { icons::CHECK } else { icons::X }, main_x + space::LG + 8.0, ly + 8.0, 16.0, if *ok { th.git_added } else { th.fg_faint });
                        for l in ls {
                            self.text.draw_text_kind(&self.queue, l, main_x + space::LG + 24.0, ly, font_size::SM, if *ok { th.fg_text } else { th.fg_muted }, FontKind::Ui);
                            ly += 18.0;
                        }
                        ly += 4.0;
                    }
                    y += box_h + space::XL;
                }
            }
            None if d.error.is_none() => {
                self.text.draw_text_kind(&self.queue, "Checking what this extension contains…", main_x, y, font_size::SM, th.fg_faint, FontKind::Ui);
                y += 28.0;
            }
            None => {}
        }

        // README.
        self.ext_readme_rect = Some((main_x, y, main_w, body_bottom - y));
        match &d.readme {
            Some(text) => {
                let key = (d.id.clone(), text.len(), main_w as u32);
                if self.ext_readme.as_ref().is_none_or(|(k, _)| *k != key) {
                    let adv = self.ui_advances(POPUP_TEXT_SIZE + 1.0);
                    let char_w = self.text.monospace_char_width(POPUP_TEXT_SIZE);
                    let mut md = Vec::new();
                    render_markdown(text, ChatRole::Assistant, main_w - 4.0, &adv, ((main_w / char_w) as usize).max(8), &mut md);
                    let mut rows: Vec<(LineStyle, String)> = Vec::new();
                    for l in md.into_iter().filter(|l| !(l.style == LineStyle::Quote && l.text.starts_with("```"))) {
                        // Air above a heading and around code, so sections
                        // read as sections.
                        let prev = rows.last().map(|(s, t)| (*s, t.trim().is_empty()));
                        let boundary = match prev {
                            Some((_, true)) | None => false,
                            Some((ps, false)) => l.style == LineStyle::Heading || (ps == LineStyle::Code) != (l.style == LineStyle::Code),
                        };
                        if boundary && !l.text.trim().is_empty() {
                            rows.push((LineStyle::Plain, String::new()));
                        }
                        rows.push((l.style, l.text));
                    }
                    self.ext_readme = Some((key, rows));
                }
                let rows = self.ext_readme.as_ref().map(|(_, r)| r.clone()).unwrap_or_default();
                const LINE: f32 = 19.0;
                let fit = ((body_bottom - y) / LINE).floor().max(0.0) as usize;
                let max_scroll = rows.len().saturating_sub(fit);
                self.ext_readme_max = max_scroll;
                let start = d.scroll.min(max_scroll);
                let prev = self.text.clip_x;
                self.text.clip_x = Some((main_x, main_r));
                let mut ry = y;
                for (st, t) in rows.iter().skip(start).take(fit) {
                    let is_rule = *st == LineStyle::Quote && t.starts_with('─');
                    match st {
                        _ if is_rule => self.quads.push_rect(main_x, (ry + LINE * 0.5).round(), main_w, 1.0, th.border),
                        LineStyle::Code | LineStyle::Table => {
                            self.quads.push_rect(main_x, ry, main_w, LINE, th.bg_code_block);
                            self.text.draw_text(&self.queue, t, main_x + space::MD, ry + 2.0, POPUP_TEXT_SIZE, th.fg_text);
                        }
                        LineStyle::Heading => self.draw_rich_line(t, main_x, ry, POPUP_TEXT_SIZE + 2.0, th.fg_text, FontKind::UiBold, LINE),
                        LineStyle::Quote => self.draw_rich_line(t, main_x, ry, POPUP_TEXT_SIZE + 1.0, th.fg_faint, FontKind::Ui, LINE),
                        _ => self.draw_rich_line(t, main_x, ry, POPUP_TEXT_SIZE + 1.0, th.fg_muted, FontKind::Ui, LINE),
                    }
                    ry += LINE;
                }
                self.text.clip_x = prev;
                if max_scroll > 0 {
                    let track = body_bottom - y;
                    let thumb = (track * fit as f32 / rows.len() as f32).max(24.0);
                    let ty = y + (track - thumb) * start as f32 / max_scroll as f32;
                    self.quads.push_rrect(main_r + 4.0, ty, 3.0, thumb, quad::all(1.5), th.scrollbar_thumb);
                }
            }
            None => {
                let note = if d.readme_failed { "This extension has no README." } else { "Loading the README…" };
                self.text.draw_text_kind(&self.queue, note, main_x, y, font_size::SM, th.fg_faint, FontKind::Ui);
            }
        }

        // ---- Facts column ----
        if wide {
            let fx = side_x + space::XL;
            let fw = SIDE_W - space::XL * 2.0;
            let mut fy = body_top + space::XL;
            let group = |me: &mut Self, label: &str, fy: &mut f32| {
                me.section_label(fx, *fy, label);
                *fy += 20.0;
            };
            let cats: Vec<String> = d.details.as_ref().map(|x| x.categories.clone()).or_else(|| d.manifest.as_ref().map(|m| m.categories.clone())).unwrap_or_default();
            let chips = |me: &mut Self, words: &[String], fy: &mut f32| {
                let (mut cx, mut cy) = (fx, *fy);
                for w in words.iter().take(14) {
                    let tw = me.text.measure_width(w, font_size::XS, FontKind::Ui).ceil().min(fw - space::MD * 2.0);
                    let cw = tw + space::MD * 2.0;
                    if cx + cw > fx + fw && cx > fx {
                        cx = fx;
                        cy += 24.0;
                    }
                    me.quads.push_rrect_border(cx, cy, cw, 20.0, quad::all(radius::FULL), th.bg_hover, th.border, 1.0);
                    let shown = me.fit_ui(w, font_size::XS, tw + 1.0);
                    me.text.draw_text_kind(&me.queue, &shown, cx + space::MD, cy + 3.0, font_size::XS, th.fg_muted, FontKind::Ui);
                    cx += cw + space::XS;
                }
                *fy = cy + 20.0 + space::XL;
            };
            if !cats.is_empty() {
                group(self, "CATEGORIES", &mut fy);
                chips(self, &cats, &mut fy);
            }
            let tags: Vec<String> = d.details.as_ref().map(|x| x.tags.clone()).unwrap_or_default();
            if !tags.is_empty() && fy < body_bottom - 160.0 {
                group(self, "TAGS", &mut fy);
                chips(self, &tags, &mut fy);
            }
            let links = detail_links(d);
            if !links.is_empty() && fy < body_bottom - 60.0 {
                group(self, "LINKS", &mut fy);
                for (i, (label, _)) in links.iter().enumerate() {
                    let tw = self.text.measure_width(label, font_size::SM, FontKind::Ui).ceil();
                    let hot = mouse.is_some_and(|(mx, my)| mx >= fx && mx < fx + tw + 24.0 && my >= fy - 2.0 && my < fy + 18.0);
                    self.text.draw_text_kind(&self.queue, label, fx, fy, font_size::SM, if hot { th.fg_text } else { th.accent }, FontKind::Ui);
                    self.draw_icon(icons::LINK_EXTERNAL, fx + tw + 12.0, fy + 8.0, 16.0, if hot { th.fg_text } else { th.fg_faint });
                    self.push_zone(fx, fy - 2.0, tw + 24.0, 20.0, OverlayHit::ExtLink(i as u8));
                    fy += 22.0;
                }
                fy += space::LG;
            }
            if let Some(date) = d.details.as_ref().map(|x| x.published.clone()).filter(|s| !s.is_empty()) {
                if fy < body_bottom - 40.0 {
                    group(self, "LAST RELEASED", &mut fy);
                    self.text.draw_text_kind(&self.queue, &date, fx, fy, font_size::SM, th.fg_muted, FontKind::Ui);
                }
            }
        }
    }

    /// Whether the point is over the Extensions list (wheel scrolls it).
    pub fn in_ext_list(&self, x: f32, y: f32) -> bool {
        self.ext_list_rect.is_some_and(|(rx, ry, rw, rh)| x >= rx && x < rx + rw && y >= ry && y < ry + rh)
    }

    /// Furthest the open detail sheet's README can scroll, in rows.
    pub fn ext_readme_max_scroll(&self) -> usize {
        self.ext_readme_max
    }
}

/// White text reads on this fill (else dark text does).
fn super_contrast(fill: [f32; 4]) -> bool {
    crate::ext::vstheme::contrast(fill, [1.0, 1.0, 1.0, 1.0]) >= 2.6
}
