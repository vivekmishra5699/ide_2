//! Drawing the Code Canvas (`canvas.rs`): a child module of the renderer,
//! so it uses the shape, text and image pipelines directly.
//!
//! Semantic zoom, continuous: a tile's body is a thumbnail texture (one texel
//! row per line) when lines are under ~3 px; syntax-coloured bars (quads)
//! above that; the real text once glyphs reach `TEXT_MIN_PX`, cross-fading
//! with the bars. Text is rasterized at whole pixel sizes only (see
//! `canvas_layout::code_font_px`). Everything is culled to the view, and the
//! canvas's layers are scissored to its rect so nothing spills onto the
//! chrome around it.

use super::*;
use crate::canvas::{Anchor, CanvasHit, CanvasState, Card, Deco, FileData, Model, Source, Thumb, ThumbSlot, ATLAS, PLAIN, THUMB_COLS_PER_TEXEL, THUMB_MIPS, THUMB_W};
use crate::canvas_layout::{self as cl, Camera, Level, Rect};

/// Image keys of the thumbnail atlas pages.
const PAGE_KEY: u64 = 0xC0DE_CA57_0000_0000;
/// Most bar quads one frame may push (the shape pipeline is shared).
const BAR_BUDGET: usize = 26_000;
/// Lines-per-pixel band where thumbnails give way to bars.
const TEX_TO_BARS: (f32, f32) = (2.2, 3.4);

fn smooth(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn with_alpha(c: [f32; 4], a: f32) -> [f32; 4] {
    [c[0], c[1], c[2], c[3] * a]
}

/// Whole-pixel rect (crisp edges while the camera moves).
fn snap(r: Rect) -> Rect {
    let (x0, y0) = (r.x.round(), r.y.round());
    Rect::new(x0, y0, (r.right().round() - x0).max(1.0), (r.bottom().round() - y0).max(1.0))
}

/// A label to draw over the map: text, where, size, colour, background.
struct Label {
    text: String,
    sub: Option<String>,
    x: f32,
    y: f32,
    size: f32,
    color: [f32; 4],
    kind: FontKind,
    pill: bool,
    alpha: f32,
}

impl Renderer {
    /// Where the canvas goes: the whole editor area (tab strip and
    /// breadcrumbs included).
    pub fn canvas_rect(&self) -> Rect {
        let (x0, x1) = self.editor_span();
        let y0 = TAB_TOP_Y;
        let y1 = self.editor_area_bottom();
        Rect::new(x0, y0, (x1 - x0).max(1.0), (y1 - y0).max(1.0))
    }

    /// Code font size and cell width at zoom `z` (what text is drawn and
    /// hit-tested with).
    pub(crate) fn canvas_metrics(&mut self, z: f32) -> (f32, f32) {
        let px = cl::code_font_px(z);
        (px, self.text.monospace_char_width(px))
    }

    /// Store a tile's thumbnail in the atlas.
    pub(crate) fn canvas_upload_thumb(&mut self, s: ThumbSlot, t: &Thumb) {
        let key = PAGE_KEY + s.page as u64;
        if !self.image.contains(key) {
            let zero = vec![0u8; (ATLAS * ATLAS * 4) as usize];
            let mips: Vec<Vec<u8>> = (1..=THUMB_MIPS).map(|k| vec![0u8; ((ATLAS >> k) * (ATLAS >> k) * 4) as usize]).collect();
            self.image.set_levels(&self.device, &self.queue, key, ATLAS, ATLAS, &zero, &mips);
            self.image.pin(key);
        }
        for (k, data) in t.levels.iter().enumerate() {
            let k = k as u32;
            self.image.write_sub_level(&self.queue, key, k, s.x >> k, s.y >> k, (THUMB_W >> k).max(1), (t.rows >> k).max(1), data);
        }
    }

    /// Drop the thumbnail atlas textures (the hidden map let go of them).
    pub(crate) fn canvas_free_thumbs(&mut self, pages: u32) {
        for p in 0..pages {
            self.image.remove(PAGE_KEY + p as u64);
        }
        // Dropped textures are released once the device is polled; the
        // editor may not draw again for a while.
        let _ = self.device.poll(wgpu::PollType::Poll);
    }

    /// Scissor for render layer `layer`: the canvas rect for the canvas's
    /// layers, the whole surface otherwise.
    pub(super) fn canvas_scissor<'a>(&self, pass: &mut wgpu::RenderPass<'a>, layer: usize) {
        let (w, h) = (self.config.width.max(1), self.config.height.max(1));
        match self.canvas_clip {
            Some((frame, a, b, r)) if frame == self.frame && layer >= a && layer <= b => {
                let s = self.scale;
                let x0 = ((r.x * s).floor().max(0.0) as u32).min(w - 1);
                let y0 = ((r.y * s).floor().max(0.0) as u32).min(h - 1);
                let x1 = ((r.right() * s).ceil().max(0.0) as u32).clamp(x0 + 1, w);
                let y1 = ((r.bottom() * s).ceil().max(0.0) as u32).clamp(y0 + 1, h);
                pass.set_scissor_rect(x0, y0, x1 - x0, y1 - y0);
            }
            _ => pass.set_scissor_rect(0, 0, w, h),
        }
    }

    /// The overview's camera for a click at (`x`, `y`) on it.
    pub(crate) fn canvas_overview_target(&self, x: f32, y: f32, m: &Model, cam: Camera) -> Option<Camera> {
        let view = self.canvas_rect();
        let o = overview_rect(view, m.layout.bounds)?;
        let b = m.layout.bounds;
        let k = o.w / b.w.max(1.0);
        Some(Camera { cx: b.x + (x - o.x) / k, cy: b.y + (y - o.y) / k, z: cam.z })
    }

    /// The whole canvas. Called in the panel layer, after the editor (which
    /// it covers) and before the bottom panel and side panels.
    pub(super) fn draw_code_canvas(&mut self, c: &CanvasState, mouse: Option<(f32, f32)>) {
        let th = self.theme;
        let view = self.canvas_rect();
        // An extension's web page in an editor tab is a native view above
        // everything drawn here: it is hidden while the map covers it.
        self.ext_webview_rects.retain(|&(_, (x, y, w, h))| !Rect::new(x, y, w, h).intersects(&view));
        self.begin_layer();
        let first_layer = self.quads.layer_count() - 1;
        self.push_zone(view.x, view.y, view.w, view.h, OverlayHit::Canvas(CanvasHit::Body));

        // ---- Ground: near-black, a quiet dot grid, a vignette ----
        let ground = mix(th.bg_title, [0.0, 0.0, 0.0, 1.0], 0.25);
        self.quads.push_rect(view.x, view.y, view.w, view.h, ground);
        let cam = c.cam;
        self.canvas_grid(view, cam);

        let mut labels: Vec<Label> = Vec::new();
        match c.model.as_ref() {
            None => {
                self.canvas_vignette(view);
                self.canvas_empty(view, c);
            }
            Some(m) => {
                self.canvas_map(c, m, view, cam, mouse, &mut labels);
                self.canvas_vignette(view);
                // ---- Labels over the map ----
                self.begin_layer();
                self.canvas_labels(&labels, view);
                // ---- Connectors ----
                self.begin_layer();
                self.canvas_links(c, m, view, cam);
                // ---- Definition cards ----
                self.begin_layer();
                for card in &c.cards {
                    self.canvas_card(c, card, view, cam);
                }
            }
        }
        // ---- Heads-up: title, filter, zoom level, overview ----
        self.begin_layer();
        self.canvas_hud(c, view, mouse);
        let last_layer = self.quads.layer_count() - 1;
        self.canvas_clip = Some((self.frame, first_layer, last_layer, view));
        // What follows (bottom panel, side panels, popups) is unclipped.
        self.begin_layer();
    }

    fn canvas_grid(&mut self, view: Rect, cam: Camera) {
        // Spacing: a power of two in world units, 36–72 px on screen.
        let s = 2f32.powf((36.0 / cam.z).log2().ceil());
        let px = s * cam.z;
        let a = 0.035 + 0.035 * smooth(36.0, 72.0, px);
        let dot = [1.0, 1.0, 1.0, a];
        let vis = cam.visible(view);
        let (gx0, gy0) = ((vis.x / s).floor() as i64, (vis.y / s).floor() as i64);
        let (gx1, gy1) = ((vis.right() / s).ceil() as i64, (vis.bottom() / s).ceil() as i64);
        if (gx1 - gx0) * (gy1 - gy0) > 4000 {
            return;
        }
        for gy in gy0..=gy1 {
            for gx in gx0..=gx1 {
                let (x, y) = cam.to_screen(view, gx as f32 * s, gy as f32 * s);
                if view.contains(x, y) {
                    self.quads.push_rect(x.round(), y.round(), 1.0, 1.0, dot);
                }
            }
        }
    }

    fn canvas_vignette(&mut self, view: Rect) {
        const D: usize = 28;
        for i in 0..D {
            let t = 1.0 - i as f32 / D as f32;
            let c = [0.0, 0.0, 0.0, 0.32 * t * t];
            let o = i as f32;
            self.quads.push_rect(view.x, view.y + o, view.w, 1.0, c);
            self.quads.push_rect(view.x, view.bottom() - 1.0 - o, view.w, 1.0, c);
            self.quads.push_rect(view.x + o, view.y, 1.0, view.h, c);
            self.quads.push_rect(view.right() - 1.0 - o, view.y, 1.0, view.h, c);
        }
    }

    /// Before the layout arrives.
    fn canvas_empty(&mut self, view: Rect, c: &CanvasState) {
        let th = self.theme;
        let (cx, cy) = view.center();
        let title = if c.loading { "Mapping the project…" } else { "Code Canvas" };
        let tw = self.text.measure_width(title, font_size::LG + 2.0, FontKind::UiBold);
        self.text.draw_text_kind(&self.queue, title, (cx - tw * 0.5).round(), (cy - 34.0).round(), font_size::LG + 2.0, th.fg_text, FontKind::UiBold);
        let sub = "Every file as a tile of its real code. Pinch or ⌘-scroll to zoom, drag to pan.";
        let sw = self.text.measure_width(sub, font_size::MD, FontKind::Ui);
        self.text.draw_text_kind(&self.queue, sub, (cx - sw * 0.5).round(), (cy - 6.0).round(), font_size::MD, th.fg_muted, FontKind::Ui);
        if c.loading {
            // An indeterminate bar.
            let (bw, bh) = (220.0, 4.0);
            let (bx, by) = ((cx - bw * 0.5).round(), (cy + 26.0).round());
            self.quads.push_rrect(bx, by, bw, bh, quad::all(2.0), th.bg_hover);
            let t = (self.frame % 90) as f32 / 90.0;
            let seg = bw * 0.3;
            let x = bx + (bw + seg) * t - seg;
            let (a, b) = (x.max(bx), (x + seg).min(bx + bw));
            if b > a {
                self.quads.push_rrect(a, by, b - a, bh, quad::all(2.0), th.accent);
            }
        }
    }

    /// Regions, tiles and their contents.
    fn canvas_map(&mut self, c: &CanvasState, m: &Model, view: Rect, cam: Camera, mouse: Option<(f32, f32)>, labels: &mut Vec<Label>) {
        let th = self.theme;
        let z = cam.z;
        let vis = cam.visible(view).inflate(24.0 / z);
        let _ = mouse;

        // ---- Folder regions: recessed plates, lighter as they nest ----
        let band = cl::REGION_HEAD * z;
        // Folder names placed over the map so far (nothing may cover them).
        let mut placed: Vec<Rect> = Vec::new();
        for r in m.layout.regions.iter() {
            if !r.rect.intersects(&vis) {
                continue;
            }
            let s = snap(cam.rect_to_screen(view, r.rect));
            if s.w < 3.0 || s.h < 3.0 {
                continue;
            }
            let d = r.depth.min(4) as f32;
            // Each top-level folder has a hue of its own (quiet), which its
            // sub-folders keep: "app is the blue one".
            let hue = region_hue(m, r);
            let mut fill = mix(ground_of(&th), th.bg_editor, 0.38 + 0.2 * d);
            if let Some(h) = hue {
                fill = mix(fill, h, 0.045 + 0.012 * d);
            }
            let rad = (22.0 * z).clamp(2.0, 12.0).min(s.w * 0.25);
            self.quads.push_rrect(s.x, s.y, s.w, s.h, quad::all(rad), fill);
            // Recessed: shade under the top lip, light on the bottom one.
            if s.h > 16.0 && s.w > rad * 2.0 + 4.0 {
                let n = (6.0 * z * 8.0).clamp(1.0, 6.0) as usize;
                for k in 0..n {
                    let t = 1.0 - k as f32 / n as f32;
                    self.quads.push_rect(s.x + rad, s.y + k as f32, s.w - rad * 2.0, 1.0, [0.0, 0.0, 0.0, 0.34 * t * t]);
                }
                self.quads.push_rect(s.x + rad, s.bottom() - 1.0, s.w - rad * 2.0, 1.0, [1.0, 1.0, 1.0, 0.045]);
            }
            let edge = match hue {
                Some(h) => with_alpha(h, 0.16 + 0.03 * d),
                None => [1.0, 1.0, 1.0, 0.035 + 0.01 * d],
            };
            self.quads.push_rrect_border(s.x, s.y, s.w, s.h, quad::all(rad), [0.0; 4], edge, 1.0);
            // Its name: in its header band when that is tall enough, else as
            // a pill over the map (placed later, biggest folders first).
            if band >= 20.0 {
                let size = (band * 0.30).round().clamp(12.0, 22.0);
                let x = s.x + (cl::REGION_PAD * z).clamp(8.0, 40.0);
                let y = s.y + ((band - (size * 1.3).round()) * 0.5).round();
                let avail = s.w - (x - s.x) * 2.0;
                if avail > 40.0 {
                    let text = self.fit_ui(&r.label, size, avail);
                    let tw = self.text.measure_width(&text, size, FontKind::UiBold);
                    let sub = (avail - tw > 120.0).then(|| format!("{} file{}", r.files, if r.files == 1 { "" } else { "s" }));
                    labels.push(Label { text, sub, x, y, size, color: if r.depth == 0 { th.fg_text } else { mix(th.fg_muted, th.fg_text, 0.45) }, kind: FontKind::UiBold, pill: false, alpha: 1.0 });
                }
            } else if s.w >= 64.0 && s.h >= 36.0 && r.depth > 0 {
                // Parents come first, so bigger folders win a contested spot.
                let size = if s.w > 360.0 { 13.0 } else { font_size::XS };
                let kind = FontKind::UiBold;
                let text = self.fit_ui(&r.label, size, s.w - 16.0);
                let w = self.text.measure_width(&text, size, kind) + 14.0;
                let h = (size * 1.3).round() + 6.0;
                let (x, y) = ((s.x + 5.0).round(), (s.y + (band - h).max(0.0) * 0.5 + 2.0).round());
                let rect = Rect::new(x, y, w, h);
                if w <= s.w && !placed.iter().any(|p| p.inflate(2.0).intersects(&rect)) && rect.intersects(&view) {
                    placed.push(rect);
                    labels.push(Label { text, sub: None, x: x + 7.0, y: y + 3.0, size, color: if r.depth <= 1 { th.fg_text } else { th.fg_muted }, kind, pill: true, alpha: 1.0 });
                }
            }
        }

        // ---- Tiles ----
        let line_px = cl::LINE_H * z;
        let text_a = cl::text_alpha(z);
        let tex_a = 1.0 - smooth(TEX_TO_BARS.0, TEX_TO_BARS.1, line_px);
        // Bars recede faster than text arrives: no muddle of both.
        let bars_a = (1.0 - tex_a) * (1.0 - text_a).powi(3);
        let cw_world = self.text.monospace_char_width(cl::CODE_PX);
        let homes: Vec<usize> = c.cards.iter().filter_map(|k| k.home).collect();
        let mut budget = BAR_BUDGET;
        let head = cl::TILE_HEAD * z;
        for (i, tile) in m.layout.tiles.iter().enumerate() {
            if !tile.rect.intersects(&vis) {
                continue;
            }
            let deco = c.deco.get(i).cloned().unwrap_or_default();
            let slot = &m.slots[i];
            let s = snap(cam.rect_to_screen(view, tile.rect));
            let dim = if deco.dim { 0.22 } else { 1.0 };
            let selected = c.selected == Some(i);
            let hovered = c.hover == Some(i);
            let tile_bg = mix(th.bg_editor, th.bg_overlay, 0.55);
            if s.w < 4.0 {
                let col = if deco.active { th.accent } else { mix(tile_bg, th.fg_faint, 0.25) };
                self.quads.push_rect(s.x, s.y, s.w, s.h, with_alpha(col, dim));
                continue;
            }
            let rad = (10.0 * z).clamp(1.5, 8.0);
            // Raised card: shadow, body, lit top edge.
            if s.w >= 12.0 {
                let blur = (30.0 * z).clamp(3.0, 16.0);
                self.quads.push_shadow(s.x, s.y + (blur * 0.35).round(), s.w, s.h, quad::all(rad), blur, -1.0, [0.0, 0.0, 0.0, 0.55 * dim]);
            }
            if deco.active {
                let glow = (40.0 * z).clamp(4.0, 18.0);
                self.quads.push_shadow(s.x, s.y, s.w, s.h, quad::all(rad), glow, 1.0, with_alpha(th.accent, 0.45 * dim));
            }
            self.quads.push_rrect(s.x, s.y, s.w, s.h, quad::all(rad), with_alpha(tile_bg, dim.max(0.6)));
            // Header band, tinted by its git state.
            let git_tint = match deco.git {
                Some(FileStatus::Modified) => Some(th.git_modified),
                Some(FileStatus::Added) | Some(FileStatus::Untracked) => Some(th.git_added),
                Some(FileStatus::Deleted) => Some(th.git_deleted),
                Some(FileStatus::Conflicted) => Some(th.git_conflict),
                _ => None,
            };
            let head_px = head.min(s.h);
            if head_px >= 2.0 {
                let mut hb = mix(tile_bg, th.fg_text, 0.045);
                if let Some(g) = git_tint {
                    hb = mix(hb, g, 0.16);
                }
                self.quads.push_rrect(s.x, s.y, s.w, head_px.round(), quad::top(rad), with_alpha(hb, dim.max(0.6)));
                if head_px >= 10.0 {
                    self.quads.push_rect(s.x, (s.y + head_px).round() - 1.0, s.w, 1.0, with_alpha([0.0, 0.0, 0.0, 0.45], dim));
                }
                if let Some(g) = git_tint.filter(|_| s.w >= 8.0) {
                    // A strip down the left edge: the changed file stands out
                    // even far away.
                    let sw = (6.0 * z).clamp(2.0, 4.0).round();
                    self.quads.push_rrect(s.x, s.y, sw, s.h, [rad, 0.0, 0.0, rad], with_alpha(g, 0.9 * dim));
                }
            }
            if s.w > rad * 2.0 + 4.0 {
                self.quads.push_rect(s.x + rad, s.y, s.w - rad * 2.0, 1.0, with_alpha(th.highlight(), dim));
            }

            // ---- Contents ----
            let body = snap(cam.rect_to_screen(view, tile.body()));
            if let Some(d) = slot.data.as_ref().filter(|d| !d.skipped) {
                if tex_a > 0.01 {
                    if let Some(t) = slot.thumb {
                        let cols_px = THUMB_W as f32 * THUMB_COLS_PER_TEXEL * cw_world * z;
                        let w = cols_px.min(body.w);
                        let u = w / cols_px;
                        let rows = tile.body_lines.min(t.rows) as f32;
                        let b = crate::image::Blit {
                            x: body.x,
                            y: body.y,
                            w,
                            h: rows * line_px,
                            u0: t.x as f32 / ATLAS as f32,
                            v0: t.y as f32 / ATLAS as f32,
                            u1: (t.x as f32 + THUMB_W as f32 * u) / ATLAS as f32,
                            v1: (t.y as f32 + rows) / ATLAS as f32,
                        };
                        if let Some(b) = b.clipped((view.x, view.y, view.w, view.h)) {
                            self.image.push_alpha(PAGE_KEY + t.page as u64, b, tex_a * dim);
                        }
                    }
                }
                let top = slot.scroll;
                let rows = tile.body_lines as f32;
                // Search hits: a wash on their lines, ticks on the edge.
                for &h in &deco.hits {
                    let y = body.y + (h as f32 - top) * line_px;
                    if y + line_px < body.y || y > body.bottom() {
                        continue;
                    }
                    let y0 = y.max(body.y);
                    let hh = (y + line_px.max(1.0)).min(body.bottom()) - y0;
                    self.quads.push_rect(body.x - 2.0, y0, body.w + 4.0, hh.max(1.0), with_alpha(th.match_bg, 0.9 * dim));
                    let tw = (4.0 * z * 4.0).clamp(2.0, 4.0);
                    self.quads.push_rect(s.right() - tw - 1.0, y0, tw, hh.max(2.0), with_alpha(th.match_current_bg, dim));
                }
                // No thumbnail (a huge project filled the atlas): coarse bars.
                let bars_a = if slot.thumb.is_none() { bars_a.max(tex_a * 0.8) } else { bars_a };
                if bars_a > 0.01 || text_a > 0.01 {
                    self.canvas_code(d, body, top, rows, z, (bars_a, text_a), dim, &mut budget, view, None);
                }
                // Problems: under their text up close, a tick on the edge
                // further out.
                if line_px >= 2.0 {
                    let cw = if text_a > 0.5 { self.canvas_metrics(z).1 } else { cw_world * z };
                    for &(l, c0, c1, sev) in deco.problems.iter().take(200) {
                        let y = body.y + (l as f32 - top) * line_px;
                        if y < body.y || y + line_px > body.bottom() + 0.5 {
                            continue;
                        }
                        let col = if sev == 1 { th.error } else { th.warning };
                        let tw = (4.0 * z * 4.0).clamp(2.0, 4.0);
                        self.quads.push_rect(s.right() - tw - 1.0, y, tw, line_px.max(2.0), with_alpha(col, dim));
                        if text_a > 0.3 {
                            let line_len = d.line(l as usize).chars().count() as u32;
                            let (a, b) = (c0.min(line_len), c1.min(line_len.max(c0 + 1)));
                            let x0 = (body.x + a as f32 * cw).min(body.right());
                            let x1 = (body.x + b as f32 * cw).min(body.right());
                            let uy = (y + line_px - 2.0).round();
                            // A dotted underline: dashes of 2 px.
                            let mut x = x0;
                            while x < x1 {
                                self.quads.push_rect(x.round(), uy, 2.0_f32.min(x1 - x).max(1.0), 1.5, with_alpha(col, text_a * dim));
                                x += 4.0;
                            }
                        }
                    }
                }
                // Scroll position at reading zoom.
                if text_a > 0.3 && (d.line_count() as f32) > rows + 1.0 {
                    let total = d.line_count() as f32;
                    let th_h = (body.h * rows / total).max(18.0);
                    let ty = body.y + (body.h - th_h) * (top / (total - rows).max(1.0)).clamp(0.0, 1.0);
                    self.quads.push_rrect(s.right() - 6.0, ty, 3.0, th_h, quad::all(1.5), with_alpha(th.scrollbar_thumb, text_a * dim));
                }
                // Mid zoom: the names of what is defined where (gone as
                // soon as the code itself is legible).
                let sym_a = (1.0 - text_a).powi(4);
                if line_px >= 1.0 && s.w >= 150.0 && sym_a > 0.04 {
                    let deep = s.w >= 320.0;
                    // Below the name tag a small tile wears over its top.
                    let mut last_y = if head < 15.0 { s.y + 6.0 } else { f32::MIN };
                    for sym in d.outline.iter().filter(|s| s.depth == 0 || deep) {
                        let y = body.y + (sym.line as f32 - top) * line_px + line_px * 0.5 - 8.0;
                        if y < body.y - 2.0 || y + 16.0 > body.bottom() + 2.0 || y < last_y + 17.0 || y < view.y || y > view.bottom() {
                            continue;
                        }
                        last_y = y;
                        let x = body.x + 2.0 + sym.depth as f32 * 14.0;
                        let color = match sym.label.split(' ').next().unwrap_or("") {
                            "fn" | "def" | "func" => th.syntax[6],
                            "impl" | "trait" | "mod" => th.syntax[10],
                            _ => th.syntax[23],
                        };
                        labels.push(Label { text: sym.label.clone(), sub: None, x, y, size: font_size::XS, color, kind: FontKind::UiMedium, pill: true, alpha: sym_a * dim });
                    }
                }
            } else if slot.data.is_some() && body.h > 14.0 && body.w > 60.0 {
                let msg = "Not shown (large or binary)";
                labels.push(Label { text: msg.into(), sub: None, x: body.x + 4.0, y: body.y + 4.0, size: font_size::XS, color: th.fg_faint, kind: FontKind::Ui, pill: false, alpha: dim });
            } else if slot.data.is_none() && body.h > 4.0 {
                // Still loading: a faint shimmer of where lines will be.
                let n = ((body.h / line_px.max(1.0)) as usize).min(40);
                let step = (body.h / n.max(1) as f32).max(2.0);
                for k in 0..n {
                    let w = body.w * (0.25 + 0.5 * (((k * 7919) % 13) as f32 / 13.0));
                    self.quads.push_rect(body.x, (body.y + k as f32 * step).round(), w, (step * 0.5).max(1.0), [1.0, 1.0, 1.0, 0.025]);
                }
            }

            // ---- Name ----
            if head_px >= 15.0 && s.w >= 60.0 {
                let size = (head_px * 0.40).round().clamp(11.0, 15.0);
                let icon = head_px >= 22.0;
                let mut x = s.x + (12.0 * z).clamp(6.0, 14.0) + if git_tint.is_some() { 4.0 } else { 0.0 };
                let cy = s.y + head_px * 0.5;
                if icon {
                    self.draw_file_icon(&tile.name, x + 8.0, cy, deco.dim.then_some(th.fg_faint));
                    x += 16.0 + space::SM;
                }
                // Badges on the right: problems, git, unsaved, lines shown.
                let mut rx = s.right() - (12.0 * z).clamp(6.0, 14.0);
                rx = self.canvas_badges(&deco, rx, cy, size, dim, text_a > 0.5 && head_px >= 26.0, d_range(slot, tile, text_a));
                let avail = rx - x - space::SM;
                if avail > 20.0 {
                    let name = self.fit_ui(&tile.name, size, avail);
                    let ty = (cy - (size * 1.3).round() * 0.5).round();
                    let color = if deco.active || selected || hovered { th.fg_text } else { mix(th.fg_muted, th.fg_text, 0.55) };
                    self.text.draw_text_kind(&self.queue, &name, x.round(), ty, size, with_alpha(color, dim.max(0.35)), if deco.active { FontKind::UiBold } else { FontKind::UiMedium });
                }
            } else if (s.w >= 58.0 && s.h >= 24.0) || (!c.filter.is_empty() && !deco.dim && s.w >= 4.0) {
                // Too small for its header: a name tag over the tile, below
                // any folder name sitting there (a filter match always has
                // one, however small its tile).
                let size = font_size::XS;
                let room = if deco.dim || c.filter.is_empty() { s.w - 14.0 } else { (s.w - 14.0).max(180.0) };
                let text = self.fit_ui(&tile.name, size, room);
                let w = self.text.measure_width(&text, size, FontKind::UiMedium) + 10.0;
                let h = (size * 1.3).round() + 4.0;
                let mut rect = Rect::new(s.x - 2.0, s.y + 1.0, w, h);
                // Below whatever name already sits there (a few deep).
                for _ in 0..4 {
                    match placed.iter().find(|p| p.intersects(&rect)) {
                        Some(p) => rect.y = p.bottom() + 1.0,
                        None => break,
                    }
                }
                if (rect.bottom() <= s.bottom() || !c.filter.is_empty()) && !placed.iter().any(|p| p.intersects(&rect)) {
                    placed.push(rect);
                    labels.push(Label { text, sub: None, x: rect.x + 5.0, y: rect.y + 2.0, size, color: if deco.active { th.accent } else { th.fg_text }, kind: FontKind::UiMedium, pill: true, alpha: dim.max(0.35) });
                }
            }
            // Problem / unsaved dots far out, where badges don't fit.
            if head_px < 15.0 && s.w >= 6.0 {
                let r = (s.w * 0.06).clamp(1.5, 3.5);
                let mut dx = s.right() - r - 2.0;
                for (on, col) in [(deco.errors > 0, th.error), (deco.errors == 0 && deco.warnings > 0, th.warning), (deco.modified, th.tab_modified)] {
                    if on {
                        self.quads.push_circle(dx, s.y + r + 2.0, r, with_alpha(col, dim.max(0.5)));
                        dx -= r * 2.0 + 2.0;
                    }
                }
            }

            // ---- Outline: selection, hover, links ----
            let ring = if selected {
                Some((with_alpha(th.fg_text, 0.85), 2.0))
            } else if homes.contains(&i) {
                Some((th.accent, 2.0))
            } else if deco.active {
                Some((th.accent, 1.5))
            } else if hovered {
                Some(([1.0, 1.0, 1.0, 0.22], 1.0))
            } else if !c.filter.is_empty() && !deco.dim {
                Some((with_alpha(th.accent, 0.7), 1.0))
            } else {
                None
            };
            if let Some((col, w)) = ring {
                let o = if w > 1.0 { 2.0 } else { 0.0 };
                self.quads.push_rrect_border(s.x - o, s.y - o, s.w + o * 2.0, s.h + o * 2.0, quad::all(rad + o), [0.0; 4], col, w);
            }
        }
    }

    /// Badges in a tile header, right to left from `rx`; returns the x left
    /// of them.
    #[allow(clippy::too_many_arguments)]
    fn canvas_badges(&mut self, d: &Deco, mut rx: f32, cy: f32, size: f32, dim: f32, wide: bool, range: Option<String>) -> f32 {
        let th = self.theme;
        let small = (size - 1.0).max(10.0);
        let chip = |me: &mut Self, rx: &mut f32, text: &str, color: [f32; 4]| {
            let tw = me.text.measure_width(text, small, FontKind::UiMedium);
            let w = tw + 10.0;
            let h = (small * 1.3).round() + 2.0;
            let x = (*rx - w).round();
            let y = (cy - h * 0.5).round();
            me.quads.push_rrect(x, y, w, h, quad::all(h * 0.5), with_alpha(mix(color, [0.0, 0.0, 0.0, 1.0], 0.55), 0.9 * dim));
            me.text.draw_text_kind(&me.queue, text, x + 5.0, y + 1.0, small, with_alpha(color, dim.max(0.4)), FontKind::UiMedium);
            *rx = x - 4.0;
        };
        if d.errors > 0 {
            chip(self, &mut rx, &format!("{}", d.errors), th.error);
        } else if d.warnings > 0 {
            chip(self, &mut rx, &format!("{}", d.warnings), th.warning);
        }
        if !d.hits.is_empty() {
            chip(self, &mut rx, &format!("{} hit{}", d.hits.len(), if d.hits.len() == 1 { "" } else { "s" }), th.match_current_bg);
        }
        let letter = match d.git {
            Some(FileStatus::Modified) => Some(("M", th.git_modified)),
            Some(FileStatus::Added) => Some(("A", th.git_added)),
            Some(FileStatus::Untracked) => Some(("U", th.git_added)),
            Some(FileStatus::Deleted) => Some(("D", th.git_deleted)),
            Some(FileStatus::Conflicted) => Some(("!", th.git_conflict)),
            _ => None,
        };
        if let Some((l, col)) = letter {
            let tw = self.text.measure_width(l, small, FontKind::UiBold);
            rx -= tw;
            self.text.draw_text_kind(&self.queue, l, rx.round(), (cy - (small * 1.3).round() * 0.5).round(), small, with_alpha(col, dim.max(0.4)), FontKind::UiBold);
            rx -= 6.0;
        }
        if d.modified {
            self.quads.push_circle(rx - 4.0, cy, 4.0, with_alpha(th.tab_modified, dim.max(0.4)));
            rx -= 12.0;
        }
        if let (true, Some(r)) = (wide, range) {
            let tw = self.text.measure_width(&r, small, FontKind::Ui);
            rx -= tw;
            self.text.draw_text_kind(&self.queue, &r, rx.round(), (cy - (small * 1.3).round() * 0.5).round(), small, with_alpha(th.fg_faint, dim), FontKind::Ui);
            rx -= 8.0;
        }
        rx
    }

    /// Code lines `top..top+rows` (fractional) of `d` into screen rect
    /// `body`: bars at weight `alpha.0`, text at `alpha.1`. `mark` washes
    /// one line (a card's definition).
    #[allow(clippy::too_many_arguments)]
    fn canvas_code(&mut self, d: &FileData, body: Rect, top: f32, rows: f32, z: f32, alpha: (f32, f32), dim: f32, budget: &mut usize, view: Rect, mark: Option<u32>) {
        let th = self.theme;
        let line_px = cl::LINE_H * z;
        let clip = Rect::new(body.x, body.y.max(view.y), body.w, body.bottom().min(view.bottom()) - body.y.max(view.y));
        if clip.h <= 0.0 || body.right() < view.x || body.x > view.right() {
            return;
        }
        let n = d.line_count() as f32;
        let first = (top + ((clip.y - body.y) / line_px).max(0.0)).floor().max(0.0);
        let last = (top + ((clip.bottom() - body.y) / line_px)).ceil().min(top + rows).min(n);
        if last <= first {
            return;
        }
        if let Some(l) = mark {
            let y = body.y + (l as f32 - top) * line_px;
            if y + line_px > clip.y && y < clip.bottom() {
                let y0 = y.max(clip.y);
                self.quads.push_rect(body.x - 4.0, y0, body.w + 8.0, (y + line_px).min(clip.bottom()) - y0, with_alpha(th.accent_soft, 1.6 * dim));
                self.quads.push_rect(body.x - 4.0, y0, 2.0, (y + line_px).min(clip.bottom()) - y0, with_alpha(th.accent, dim));
            }
        }
        let palette = th.syntax;
        let color_of = |k: u16| if k == PLAIN { th.fg_text } else { palette.get(k as usize).copied().unwrap_or(th.fg_text) };
        // ---- Bars ----
        if alpha.0 > 0.01 {
            let cw = self.text.monospace_char_width(cl::CODE_PX) * z;
            let bh = (line_px * 0.56).max(1.0);
            let r = (bh * 0.5).min(2.0);
            // Far out, nearby runs merge (fewer, calmer shapes).
            let gap = if cw < 1.6 { 2 } else if cw < 3.0 { 1 } else { 0 };
            let right = body.right();
            // Under a pixel a line: draw every n-th, n lines thick.
            let step = (1.0 / line_px).ceil().max(1.0) as usize;
            let bh = bh.max(line_px * step as f32 * 0.6);
            for li in (first as usize..last as usize).step_by(step) {
                if *budget == 0 {
                    break;
                }
                let y = body.y + (li as f32 - top) * line_px + (line_px - bh) * 0.5;
                if y + bh <= clip.y || y >= clip.bottom() {
                    continue;
                }
                let (y0, y1) = (y.max(clip.y), (y + bh).min(clip.bottom()));
                let bars = d.bars_of(li);
                let mut k = 0;
                while k < bars.len() {
                    let mut b = bars[k];
                    // Merge across small gaps; the longest run gives the colour.
                    let mut best = (b.c1 - b.c0, b.kind);
                    while gap > 0 && k + 1 < bars.len() && bars[k + 1].c0 <= b.c1 + gap {
                        k += 1;
                        let nb = bars[k];
                        if nb.c1 - nb.c0 > best.0 {
                            best = (nb.c1 - nb.c0, nb.kind);
                        }
                        b.c1 = nb.c1;
                    }
                    k += 1;
                    let x0 = body.x + b.c0 as f32 * cw;
                    if x0 >= right {
                        break;
                    }
                    let x1 = (body.x + b.c1 as f32 * cw).min(right);
                    let a = if best.1 == 1 { 0.38 } else if best.1 == PLAIN { 0.55 } else { 0.8 };
                    self.quads.push_rrect(x0, y0, (x1 - x0).max(1.0), (y1 - y0).max(1.0), quad::all(r), with_alpha(color_of(best.1), a * alpha.0 * dim));
                    *budget = budget.saturating_sub(1);
                }
            }
        }
        // ---- Text ----
        if alpha.1 > 0.01 {
            let px = cl::code_font_px(z);
            let cw = self.text.monospace_char_width(px);
            let box_h = (px * 1.3).round();
            let (old_x, old_y) = (self.text.clip_x, self.text.clip_y);
            self.text.clip_x = Some((body.x, body.right()));
            self.text.clip_y = Some((clip.y, clip.bottom()));
            let max_cols = (body.w / cw).ceil() as usize + 1;
            for li in first as usize..last as usize {
                let row_y = body.y + (li as f32 - top) * line_px;
                let ty = (row_y + (line_px - box_h) * 0.5).round();
                let line = d.line(li);
                if line.trim().is_empty() {
                    continue;
                }
                let spans = d.spans_of(li);
                let ascii = line.is_ascii();
                let chars: Vec<(usize, char)> = if ascii { Vec::new() } else { line.char_indices().collect() };
                let nchars = if ascii { line.len() } else { chars.len() };
                let byte_at = |c: usize| -> usize {
                    if ascii {
                        c.min(line.len())
                    } else {
                        chars.get(c).map(|p| p.0).unwrap_or(line.len())
                    }
                };
                let emit = |me: &mut Self, a: usize, b: usize, color: [f32; 4]| {
                    let (a, b) = (a.min(max_cols), b.min(max_cols).min(nchars));
                    if a >= b {
                        return;
                    }
                    let seg = &line[byte_at(a)..byte_at(b)];
                    let lead = seg.len() - seg.trim_start().len();
                    let seg_t = seg.trim();
                    if seg_t.is_empty() {
                        return;
                    }
                    let a = a + if ascii { lead } else { seg[..lead].chars().count() };
                    me.text.draw_text_kind(&me.queue, seg_t, body.x + a as f32 * cw, ty, px, color, FontKind::Mono);
                };
                let fg = with_alpha(th.fg_text, alpha.1 * dim);
                let mut col = 0usize;
                for sp in spans {
                    let (s, e) = (sp.start as usize, sp.end as usize);
                    if s >= max_cols {
                        break;
                    }
                    if s > col {
                        emit(self, col, s, fg);
                    }
                    emit(self, s, e, with_alpha(color_of(sp.kind), alpha.1 * dim));
                    col = e.max(col);
                }
                emit(self, col, nchars, fg);
            }
            self.text.clip_x = old_x;
            self.text.clip_y = old_y;
        }
    }

    fn canvas_labels(&mut self, labels: &[Label], view: Rect) {
        let th = self.theme;
        for l in labels {
            if l.alpha <= 0.02 || l.y > view.bottom() || l.y + l.size * 1.4 < view.y {
                continue;
            }
            let tw = self.text.measure_width(&l.text, l.size, l.kind);
            if l.pill {
                let h = (l.size * 1.3).round() + 4.0;
                let (x, y) = ((l.x - 5.0).round(), (l.y - 2.0).round());
                self.quads.push_shadow(x, y + 1.0, tw + 10.0, h, quad::all(h * 0.5), 6.0, -1.0, [0.0, 0.0, 0.0, 0.55 * l.alpha]);
                self.quads.push_rrect_border(x, y, tw + 10.0, h, quad::all(h * 0.5), with_alpha(th.bg_overlay, 0.92 * l.alpha), with_alpha(th.border_strong, l.alpha), 1.0);
            }
            // Keyword dim, name bright (`fn render`).
            let (kw, rest) = match l.text.split_once(' ') {
                Some((k, r)) if l.pill && matches!(k, "fn" | "impl" | "struct" | "enum" | "trait" | "mod" | "class" | "def" | "func" | "interface" | "union" | "macro_rules!") => (Some(k), r),
                _ => (None, l.text.as_str()),
            };
            let mut x = l.x.round();
            if let Some(k) = kw {
                let kt = format!("{k} ");
                self.text.draw_text_kind(&self.queue, &kt, x, l.y.round(), l.size, with_alpha(th.fg_faint, l.alpha), FontKind::Ui);
                x += self.text.measure_width(&kt, l.size, FontKind::Ui);
            }
            self.text.draw_text_kind(&self.queue, rest, x, l.y.round(), l.size, with_alpha(l.color, l.alpha), l.kind);
            if let Some(sub) = l.sub.as_ref() {
                let sx = (l.x + tw + 10.0).round();
                let ss = (l.size * 0.72).round().max(11.0);
                let sy = (l.y + ((l.size - ss) * 1.3 * 0.5)).round() + 1.0;
                self.text.draw_text_kind(&self.queue, sub, sx, sy, ss, with_alpha(th.fg_faint, l.alpha), FontKind::Ui);
            }
        }
    }

    /// Where an anchor (a ⌘-clicked token) is on screen: `(x0, x1, y, line
    /// height, the tile or card it is in)`.
    fn canvas_anchor_pt(&mut self, c: &CanvasState, m: &Model, a: &Anchor, view: Rect, cam: Camera) -> Option<(f32, f32, f32, f32, Rect)> {
        let (body, top, rows, outer) = match a.src {
            Source::Tile(t) => {
                let tile = m.layout.tiles.get(t)?;
                (tile.body(), m.slots.get(t)?.scroll, tile.body_lines as f32, tile.rect)
            }
            Source::Card(id) => {
                let k = c.cards.iter().find(|k| k.id == id)?;
                (k.body(), k.first as f32 + k.scroll, k.rows as f32, k.rect)
            }
        };
        let b = cam.rect_to_screen(view, body);
        let line_px = cl::LINE_H * cam.z;
        let cw = if cl::text_alpha(cam.z) > 0.5 { self.canvas_metrics(cam.z).1 } else { self.text.monospace_char_width(cl::CODE_PX) * cam.z };
        let rel = (a.line as f32 - top).clamp(0.0, rows - 1.0);
        let y = b.y + rel * line_px;
        let x0 = (b.x + a.c0 as f32 * cw).min(b.right());
        let x1 = (b.x + a.c1 as f32 * cw).min(b.right());
        Some((x0, x1, y, line_px, cam.rect_to_screen(view, outer)))
    }

    fn canvas_links(&mut self, c: &CanvasState, m: &Model, view: Rect, cam: Camera) {
        let th = self.theme;
        for card in &c.cards {
            let Some((x0, x1, y, lh, from)) = self.canvas_anchor_pt(c, m, &card.from, view, cam) else { continue };
            // The call: washed and underlined.
            self.quads.push_rrect(x0 - 1.0, y, (x1 - x0 + 2.0).max(2.0), lh, quad::all(2.0), with_alpha(th.accent, 0.20));
            self.quads.push_rect(x0, (y + lh - 2.0).round(), (x1 - x0).max(2.0), 1.5, th.accent);
            let s = cam.rect_to_screen(view, card.rect);
            let body = cam.rect_to_screen(view, card.body());
            let ty = body.y + ((card.line as f32 - card.first as f32 - card.scroll).clamp(0.0, card.rows as f32 - 1.0) + 0.5) * lh;
            // It leaves from the edge of the tile facing the card, level with
            // the call (not across the code of that line).
            let right = s.center().0 >= from.center().0;
            let (ax, ay) = (if right { from.right() + 1.0 } else { from.x - 1.0 }, y + lh * 0.5);
            let (bx, by) = if right { (s.x, ty) } else { (s.right(), ty) };
            let dx = ((bx - ax).abs() * 0.5).max(40.0) * if bx >= ax { 1.0 } else { -1.0 };
            let (p1, p2) = ((ax + dx, ay), (bx - dx, by));
            let len = ((bx - ax).powi(2) + (by - ay).powi(2)).sqrt();
            let n = ((len / 10.0) as usize).clamp(12, 64);
            let pt = |t: f32| {
                let u = 1.0 - t;
                (
                    u * u * u * ax + 3.0 * u * u * t * p1.0 + 3.0 * u * t * t * p2.0 + t * t * t * bx,
                    u * u * u * ay + 3.0 * u * u * t * p1.1 + 3.0 * u * t * t * p2.1 + t * t * t * by,
                )
            };
            let mut prev = pt(0.0);
            for k in 1..=n {
                let p = pt(k as f32 / n as f32);
                self.quads.push_line(prev.0, prev.1, p.0, p.1, 7.0, with_alpha(th.accent, 0.10));
                self.quads.push_line(prev.0, prev.1, p.0, p.1, 2.0, with_alpha(th.accent, 0.95));
                prev = p;
            }
            self.quads.push_circle(ax, ay, 4.0, th.accent);
            self.quads.push_circle(ax, ay, 2.0, th.bg_overlay);
            self.quads.push_circle(bx, by, 3.5, th.accent);
            // The definition's own tile: a dotted line to its line there.
            if let Some(h) = card.home.filter(|&h| card.from.src != Source::Tile(h)) {
                let tile = &m.layout.tiles[h];
                let tb = cam.rect_to_screen(view, tile.body());
                let top = m.slots[h].scroll;
                let hy = tb.y + ((card.line as f32 - top).clamp(0.0, tile.body_lines as f32 - 1.0) + 0.5) * lh;
                let hx = if tb.center().0 < s.center().0 { tb.right() + 4.0 } else { tb.x - 4.0 };
                let (cx, cy) = if hx < s.x { (s.x, s.y + 12.0_f32.min(s.h * 0.5)) } else { (s.right(), s.y + 12.0_f32.min(s.h * 0.5)) };
                let d = ((hx - cx).powi(2) + (hy - cy).powi(2)).sqrt();
                let steps = ((d / 9.0) as usize).min(400);
                for k in 0..steps {
                    let t = k as f32 / steps.max(1) as f32;
                    let (px, py) = (cx + (hx - cx) * t, cy + (hy - cy) * t);
                    if view.contains(px, py) {
                        self.quads.push_circle(px, py, 1.3, with_alpha(th.accent, 0.55));
                    }
                }
                self.quads.push_circle(hx, hy, 3.0, with_alpha(th.accent, 0.8));
            }
        }
    }

    fn canvas_card(&mut self, c: &CanvasState, card: &Card, view: Rect, cam: Camera) {
        let th = self.theme;
        let z = cam.z;
        let s = snap(cam.rect_to_screen(view, card.rect));
        if !s.intersects(&view) || s.w < 3.0 {
            return;
        }
        let rad = (14.0 * z).clamp(2.0, 10.0);
        let hot = c.hot_card == Some(card.id);
        let blur = (60.0 * z).clamp(6.0, 30.0);
        self.quads.push_shadow(s.x, s.y + blur * 0.3, s.w, s.h, quad::all(rad), blur, -2.0, [0.0, 0.0, 0.0, 0.7]);
        let bg = mix(th.bg_overlay, th.fg_text, 0.025);
        self.quads.push_rrect_border(s.x, s.y, s.w, s.h, quad::all(rad), bg, with_alpha(th.accent, if hot { 0.85 } else { 0.5 }), if s.w > 60.0 { 1.0 } else { 0.0 });
        let head = (CARD_HEAD_W * z).min(s.h);
        if head >= 2.0 {
            self.quads.push_rrect(s.x + 1.0, s.y + 1.0, s.w - 2.0, head - 1.0, quad::top(rad), mix(bg, th.accent, 0.10));
            if s.w > rad * 2.0 + 4.0 {
                self.quads.push_rect(s.x + rad, s.y + 1.0, s.w - rad * 2.0, 1.0, th.highlight());
            }
        }
        if head >= 15.0 && s.w > 80.0 {
            let size = (head * 0.38).round().clamp(11.0, 15.0);
            let cy = s.y + head * 0.5;
            let mut x = s.x + (14.0 * z).clamp(6.0, 14.0);
            let ty = (cy - (size * 1.3).round() * 0.5).round();
            let close_w = if head >= 20.0 { 24.0 } else { 0.0 };
            let word = format!("{} ", card.word);
            let ww = self.text.measure_width(&word, size, FontKind::UiBold);
            if ww < s.w * 0.5 {
                self.text.draw_text_kind(&self.queue, &word, x.round(), ty, size, th.fg_text, FontKind::UiBold);
                x += ww + 4.0;
            }
            let avail = s.right() - x - close_w - 12.0;
            if avail > 30.0 {
                let t = self.fit_ui(&card.title, size - 1.0, avail);
                self.text.draw_text_kind(&self.queue, &t, x.round(), ty + 1.0, size - 1.0, th.fg_muted, FontKind::Ui);
            }
            if close_w > 0.0 {
                let cr = cam.rect_to_screen(view, card.close_rect());
                let (bx, by) = (cr.center().0, cr.center().1);
                if hot {
                    self.quads.push_rrect(bx - 11.0, by - 11.0, 22.0, 22.0, quad::all(radius::SM), th.bg_hover);
                }
                self.draw_icon(icons::X, bx, by, 14.0, if hot { th.fg_text } else { th.fg_muted });
            }
        }
        let body = snap(cam.rect_to_screen(view, card.body()));
        match card.data.as_ref() {
            Some(d) => {
                let text_a = cl::text_alpha(z);
                let mut budget = 6000usize;
                self.canvas_code(d, body, card.first as f32 + card.scroll, card.rows as f32, z, ((1.0 - text_a).powi(3), text_a), 1.0, &mut budget, view, Some(card.line));
            }
            None if body.h > 14.0 => {
                self.text.draw_text_kind(&self.queue, "Loading…", body.x.round(), body.y.round(), font_size::SM, th.fg_faint, FontKind::Ui);
            }
            None => {}
        }
    }

    fn canvas_hud(&mut self, c: &CanvasState, view: Rect, mouse: Option<(f32, f32)>) {
        let th = self.theme;
        let hot = |x: f32, y: f32, w: f32, h: f32| mouse.is_some_and(|(mx, my)| mx >= x && mx < x + w && my >= y && my < y + h);
        let pad = 14.0;
        // ---- Title / filter, top left ----
        {
            let (x, y) = ((view.x + pad).round(), (view.y + pad).round());
            let h = 30.0;
            let files = c.model.as_ref().map(|m| m.slots.len()).unwrap_or(0);
            let name = c.model.as_ref().and_then(|m| m.root.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let (main, detail, main_color) = if c.filter.is_empty() && c.filter_focus {
                // ⌘F: an empty field waiting for a name.
                (String::new(), "Type to filter files".to_string(), th.fg_text)
            } else if c.filter.is_empty() {
                let more = if c.model.as_ref().is_some_and(|m| m.truncated) { " shown (the first)" } else { "" };
                (name, format!("{files} files{more} · type to filter"), th.fg_text)
            } else {
                let n = c.matches.len();
                (c.filter.clone(), format!("{n} of {files} file{}", if files == 1 { "" } else { "s" }), if n == 0 { th.error } else { th.fg_text })
            };
            let mw = self.text.measure_width(&main, font_size::MD, FontKind::UiMedium);
            let dw = self.text.measure_width(&detail, font_size::SM, FontKind::Ui);
            let w = (16.0 + space::SM + mw + space::LG + dw + space::LG + 8.0).round();
            self.surface(x, y, w, h, radius::LG, elevation::MED);
            let field = !c.filter.is_empty() || c.filter_focus;
            if field {
                self.quads.push_rrect_border(x, y, w, h, quad::all(radius::LG), [0.0; 4], th.accent, 1.0);
            }
            let icon = if !field { icons::Icon(icons::BOX.0, icons::codicon("map").unwrap_or(icons::BOX.1)) } else { icons::FILTER };
            self.draw_icon(icon, x + 8.0 + 8.0, y + h * 0.5, 16.0, if !field { th.accent } else { th.fg_muted });
            let tx = x + 8.0 + 16.0 + space::SM;
            self.text.draw_text_kind(&self.queue, &main, tx, y + 7.0, font_size::MD, main_color, FontKind::UiMedium);
            if field {
                // A caret after the typed text.
                self.quads.push_rect((tx + mw + 1.0).round(), y + 7.0, 1.5, 17.0, th.accent);
            }
            self.text.draw_text_kind(&self.queue, &detail, tx + mw + space::LG, y + 9.0, font_size::SM, th.fg_faint, FontKind::Ui);
            if c.loading {
                if let Some(m) = c.model.as_ref() {
                    let total = m.slots.len().max(1);
                    let f = m.loaded as f32 / total as f32;
                    self.quads.push_rrect(x + 10.0, y + h - 4.0, (w - 20.0) * f.clamp(0.02, 1.0), 2.0, quad::all(1.0), th.accent);
                }
            }
        }
        // ---- Back to the editor, top right ----
        {
            let label = "Editor";
            let key = "Esc";
            let lw = self.text.measure_width(label, font_size::SM, FontKind::UiMedium);
            let kw = self.text.measure_width(key, font_size::XS, FontKind::Ui);
            let w = (16.0 + space::XS + lw + space::MD + kw + 12.0 + 16.0).round();
            let h = 28.0;
            let (x, y) = ((view.right() - pad - w).round(), (view.y + pad + 1.0).round());
            let is_hot = hot(x, y, w, h);
            self.surface(x, y, w, h, radius::LG, elevation::MED);
            if is_hot {
                self.quads.push_rrect(x + 1.0, y + 1.0, w - 2.0, h - 2.0, quad::all(radius::LG - 1.0), th.bg_hover);
            }
            self.draw_icon(icons::X, x + 10.0 + 8.0, y + h * 0.5, 16.0, if is_hot { th.fg_text } else { th.fg_muted });
            let tx = x + 10.0 + 16.0 + space::XS;
            self.text.draw_text_kind(&self.queue, label, tx, y + 6.0, font_size::SM, th.fg_text, FontKind::UiMedium);
            let kx = tx + lw + space::MD;
            self.quads.push_rrect_border(kx - 4.0, y + 6.0, kw + 8.0, 16.0, quad::all(4.0), th.bg_input, th.border_strong, 1.0);
            self.text.draw_text_kind(&self.queue, key, kx, y + 7.0, font_size::XS, th.fg_muted, FontKind::Ui);
            self.push_zone(x, y, w, h, OverlayHit::Canvas(CanvasHit::Close));
        }
        // ---- Zoom and level, bottom left ----
        {
            let h = 30.0;
            let (x, y) = ((view.x + pad).round(), (view.bottom() - pad - h).round());
            let level = Level::of(c.cam.z);
            let pct = format!("{}%", ((c.cam.z * 100.0).round() as u32).max(1));
            let pw = self.text.measure_width("0000%", font_size::SM, FontKind::UiMedium);
            let names = ["Map", "Files", "Code"];
            let seg_w: Vec<f32> = names.iter().map(|n| self.text.measure_width(n, font_size::SM, FontKind::UiMedium) + 18.0).collect();
            let btn = 26.0;
            let w = (4.0 + seg_w.iter().sum::<f32>() + 8.0 + btn * 3.0 + pw + 10.0).round();
            self.surface(x, y, w, h, radius::LG, elevation::MED);
            let mut sx = x + 4.0;
            for (i, n) in names.iter().enumerate() {
                let on = matches!((i, level), (0, Level::Far) | (1, Level::Mid) | (2, Level::Near));
                if on {
                    self.quads.push_rrect(sx, y + 4.0, seg_w[i], h - 8.0, quad::all(radius::MD), th.accent_soft);
                }
                self.text.draw_text_kind(&self.queue, n, sx + 9.0, y + 7.0, font_size::SM, if on { th.fg_text } else { th.fg_faint }, FontKind::UiMedium);
                sx += seg_w[i];
            }
            sx += 4.0;
            self.quads.push_rect(sx, y + 7.0, 1.0, h - 14.0, th.border_strong);
            sx += 4.0;
            for (icon, hit) in [(icons::ZOOM_OUT, CanvasHit::ZoomOut), (icons::ZOOM_IN, CanvasHit::ZoomIn), (icons::SCREEN_NORMAL, CanvasHit::Fit)] {
                let is_hot = hot(sx, y + 3.0, btn, h - 6.0);
                if is_hot {
                    self.quads.push_rrect(sx, y + 3.0, btn, h - 6.0, quad::all(radius::MD), th.bg_hover);
                }
                self.draw_icon(icon, sx + btn * 0.5, y + h * 0.5, 16.0, if is_hot { th.fg_text } else { th.fg_muted });
                self.push_zone(sx, y + 3.0, btn, h - 6.0, OverlayHit::Canvas(hit));
                sx += btn;
            }
            self.text.draw_text_kind(&self.queue, &pct, sx + 4.0, y + 7.0, font_size::SM, th.fg_muted, FontKind::UiMedium);
        }
        // ---- Overview, bottom right (when zoomed in past the whole map) ----
        if let Some(m) = c.model.as_ref() {
            let vis = c.cam.visible(view);
            let b = m.layout.bounds;
            let whole = vis.x <= b.x && vis.y <= b.y && vis.right() >= b.right() && vis.bottom() >= b.bottom();
            if let (false, Some(o)) = (whole, overview_rect(view, b)) {
                let k = o.w / b.w.max(1.0);
                self.surface(o.x - 6.0, o.y - 6.0, o.w + 12.0, o.h + 12.0, radius::LG, elevation::MED);
                for r in m.layout.regions.iter().filter(|r| r.depth <= 2) {
                    let (rx, ry) = (o.x + (r.rect.x - b.x) * k, o.y + (r.rect.y - b.y) * k);
                    let (rw, rh) = (r.rect.w * k, r.rect.h * k);
                    if rw >= 2.0 && rh >= 2.0 {
                        self.quads.push_rect(rx, ry, rw, rh, [1.0, 1.0, 1.0, 0.035 + 0.02 * r.depth as f32]);
                    }
                }
                for (i, t) in m.layout.tiles.iter().enumerate() {
                    let d = c.deco.get(i);
                    let col = if d.is_some_and(|d| d.active) {
                        th.accent
                    } else if d.is_some_and(|d| d.dim) {
                        [1.0, 1.0, 1.0, 0.05]
                    } else {
                        [1.0, 1.0, 1.0, 0.16]
                    };
                    let (tx, ty) = (o.x + (t.rect.x - b.x) * k, o.y + (t.rect.y - b.y) * k);
                    self.quads.push_rect(tx, ty, (t.rect.w * k).max(1.0), (t.rect.h * k).max(1.0), col);
                }
                // The view.
                let (vx0, vy0) = ((o.x + (vis.x - b.x) * k).max(o.x - 4.0), (o.y + (vis.y - b.y) * k).max(o.y - 4.0));
                let (vx1, vy1) = ((o.x + (vis.right() - b.x) * k).min(o.right() + 4.0), (o.y + (vis.bottom() - b.y) * k).min(o.bottom() + 4.0));
                if vx1 > vx0 && vy1 > vy0 {
                    self.quads.push_rrect_border(vx0, vy0, (vx1 - vx0).max(3.0), (vy1 - vy0).max(3.0), quad::all(2.0), with_alpha(th.accent, 0.12), th.accent, 1.0);
                }
                self.push_zone(o.x - 6.0, o.y - 6.0, o.w + 12.0, o.h + 12.0, OverlayHit::Canvas(CanvasHit::Overview));
            }
        }
        // ---- How to use it, bottom centre, while the whole map shows ----
        let whole = c.model.as_ref().is_none_or(|m| {
            let vis = c.cam.visible(view);
            let b = m.layout.bounds;
            vis.x <= b.x + 1.0 && vis.y <= b.y + 1.0 && vis.right() >= b.right() - 1.0 && vis.bottom() >= b.bottom() - 1.0
        });
        if whole {
            let hint = "Pinch or ⌘-scroll to zoom  ·  drag to pan  ·  ⌘-click a name for its definition  ·  double-click opens  ·  Space: active file";
            let hw = self.text.measure_width(hint, font_size::SM, FontKind::Ui);
            let left_used = 330.0;
            if hw + 40.0 < view.w - left_used * 2.0 {
                let x = (view.x + (view.w - hw) * 0.5).round();
                let y = (view.bottom() - pad - 26.0).round();
                self.quads.push_rrect(x - 12.0, y - 4.0, hw + 24.0, 26.0, quad::all(13.0), with_alpha(th.bg_overlay, 0.75));
                self.text.draw_text_kind(&self.queue, hint, x, y + 1.0, font_size::SM, th.fg_muted, FontKind::Ui);
            }
        }
    }
}

/// The hue of the top-level folder `r` belongs to (none for the root).
fn region_hue(m: &Model, r: &cl::Region) -> Option<[f32; 4]> {
    let mut top = r;
    while let Some(p) = top.parent {
        let pr = &m.layout.regions[p];
        if pr.parent.is_none() {
            break;
        }
        top = pr;
    }
    top.parent?;
    // Quiet, distinct, cool hues (warm ones turn muddy at this strength):
    // blue, violet, teal, cyan, green, indigo.
    const HUES: [[f32; 4]; 6] = [
        [0.36, 0.60, 1.00, 1.0],
        [0.66, 0.50, 1.00, 1.0],
        [0.25, 0.80, 0.72, 1.0],
        [0.35, 0.80, 0.95, 1.0],
        [0.45, 0.82, 0.40, 1.0],
        [0.48, 0.45, 0.98, 1.0],
    ];
    let h = top.label.bytes().fold(0u32, |a, b| a.wrapping_mul(31).wrapping_add(b as u32));
    Some(HUES[(h % HUES.len() as u32) as usize])
}

/// The canvas's own ground colour (a little below the title bar's).
fn ground_of(th: &Theme) -> [f32; 4] {
    mix(th.bg_title, [0.0, 0.0, 0.0, 1.0], 0.25)
}

/// Card header height in world units (`canvas::CARD_HEAD`).
const CARD_HEAD_W: f32 = crate::canvas::CARD_HEAD;

/// "Lines 120–180 of 900" for a tile at reading zoom.
fn d_range(slot: &crate::canvas::Slot, tile: &cl::Tile, text_a: f32) -> Option<String> {
    if text_a < 0.5 || tile.lines <= tile.body_lines {
        return None;
    }
    let a = slot.scroll.floor() as u32 + 1;
    let b = (a + tile.body_lines - 1).min(tile.lines);
    Some(format!("{a}–{b} of {}", tile.lines))
}

/// Where the overview goes, sized to the map's shape.
fn overview_rect(view: Rect, b: Rect) -> Option<Rect> {
    if view.w < 520.0 || view.h < 320.0 || b.w <= 0.0 || b.h <= 0.0 {
        return None;
    }
    let max_w: f32 = 190.0;
    let max_h: f32 = 130.0;
    let k = (max_w / b.w).min(max_h / b.h);
    let (w, h) = ((b.w * k).round(), (b.h * k).round());
    Some(Rect::new((view.right() - 20.0 - w).round(), (view.bottom() - 20.0 - h).round(), w, h))
}
