//! Image tabs: opening a picture, decoding it off the UI thread, and the
//! zoom / pan / animation input for the tab that shows it.
//!
//! The tab is an `OpenFile` with `image` set (and an empty, never-edited
//! buffer), so tabs, splits, session restore and the explorer treat it like
//! any other file. Geometry lives in `imageview.rs`; this file is the glue
//! to the app: events in, state changes and texture uploads out.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use winit::event::MouseScrollDelta;
use winit::keyboard::{Key, NamedKey};

use crate::commands::{self, KeyInput};
use crate::imageview::{ImageView, Load, ViewRect, Zoom, ZOOM_STEPS};
use crate::imgdecode::{self, DecodeError, Decoded};
use crate::{App, Handoff, OpenFile, PickKind, UserEvent};

/// How long the zoom must rest before an SVG is rasterized again at the new
/// size.
const SVG_SETTLE: Duration = Duration::from_millis(140);

/// What a toolbar button (or key) asks of an image tab.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ImageAct {
    ZoomIn,
    ZoomOut,
    /// Fit ⇄ 100 %.
    ToggleFit,
    Fit,
    Actual,
    /// The zoom-level list.
    Menu,
    PlayPause,
}

/// A picture decoded on a worker thread.
pub struct LoadedImage {
    pub result: Result<Decoded, DecodeError>,
    pub mtime: Option<std::time::SystemTime>,
    pub bytes: u64,
    /// Keep zoom and position (a reload after the file changed).
    pub keep_view: bool,
}

/// An in-progress drag of the picture: pointer position at the last move.
#[derive(Clone, Copy)]
pub struct ImageDrag {
    pub last: (f32, f32),
}

impl App {
    /// Show `path` as a picture. `preview` marks a preview of a file that
    /// also opens as text (SVG), which gets its own tab beside the source.
    pub(crate) fn open_image(&mut self, path: PathBuf, preview: bool) {
        if !preview {
            self.note_recent(&path);
        }
        let g = self.focused_group();
        let existing = self
            .files
            .iter()
            .position(|f| f.path == path && f.image.is_some() && f.group == g)
            .or_else(|| self.files.iter().position(|f| f.path == path && f.image.is_some()));
        if let Some(idx) = existing {
            self.switch_tab(idx);
            self.request_redraw();
            return;
        }
        let id = self.next_buffer_id;
        self.next_buffer_id += 1;
        let key = self.next_image_key;
        self.next_image_key += 1;
        let mut f = OpenFile::new(path, String::new(), id);
        f.image = Some(Box::new(ImageView::loading(key, preview)));
        f.group = g;
        self.files.push(f);
        self.active_idx = self.files.len() - 1;
        self.start_image_load(self.active_idx, false);
        self.dismiss_overlays();
        self.on_active_file_changed();
        self.save_session();
        self.request_redraw();
    }

    /// Decode tab `idx`'s file on a worker; `ImageLoaded` brings it back.
    fn start_image_load(&mut self, idx: usize, keep_view: bool) {
        let Some(f) = self.files.get_mut(idx) else { return };
        let path = f.path.clone();
        let Some(v) = f.image.as_mut() else { return };
        v.requested = true;
        let key = v.key;
        // An SVG is first rasterized at the display's scale; once the view
        // knows its zoom it asks for exactly what it shows.
        let svg_scale = if keep_view { v.svg_scale } else { self.renderer.as_ref().map(|r| r.scale).unwrap_or(1.0) };
        let proxy = self.proxy.clone();
        let _ = std::thread::Builder::new().name("ide2-image".into()).spawn(move || {
            let meta = std::fs::metadata(&path).ok();
            let result = imgdecode::decode_file(&path, svg_scale);
            let loaded = LoadedImage { result, mtime: meta.as_ref().and_then(|m| m.modified().ok()), bytes: meta.map(|m| m.len()).unwrap_or(0), keep_view };
            let _ = proxy.send_event(UserEvent::ImageLoaded { key, svg_scale, image: Handoff::new(loaded) });
        });
    }

    /// A decoded picture arrived: upload it and describe it to its tab.
    pub(crate) fn on_image_loaded(&mut self, key: u64, svg_scale: f32, loaded: LoadedImage) {
        let Some(idx) = self.files.iter().position(|f| f.image.as_ref().is_some_and(|v| v.key == key)) else { return };
        let name = self.files[idx].display_name();
        let LoadedImage { result, mtime, bytes, keep_view } = loaded;
        match result {
            Ok(mut d) => {
                if let (Some(r), Some(first)) = (self.renderer.as_mut(), d.frames.first()) {
                    r.upload_image_levels(key, d.w, d.h, &first.rgba, &d.mips);
                }
                let v = self.files[idx].image.as_mut().expect("image tab");
                v.set_decoded(&mut d, keep_view);
                v.svg_scale = svg_scale;
                v.svg_pending = false;
                v.mtime = mtime;
                v.file_bytes = bytes;
                tracing::debug!("image {name}: {}x{} ({}x{} texture, {} frames, {})", v.w, v.h, v.tex_w, v.tex_h, v.frames.len().max(1), v.format);
            }
            Err(e) => {
                tracing::warn!("image {name}: {e:?}");
                let v = self.files[idx].image.as_mut().expect("image tab");
                // A reload that fails (the file is being rewritten) keeps
                // showing the last good picture.
                if !(keep_view && v.is_ready()) {
                    v.load = Load::Failed(e.message());
                }
                v.mtime = mtime;
            }
        }
        self.request_redraw();
    }

    /// A sharper (or coarser) raster of an SVG arrived.
    pub(crate) fn on_svg_raster(&mut self, key: u64, scale: f32, d: Decoded) {
        let Some(v) = self.files.iter_mut().find_map(|f| f.image.as_mut().filter(|v| v.key == key)) else { return };
        v.svg_pending = false;
        if let (Some(r), Some(first)) = (self.renderer.as_mut(), d.frames.first()) {
            r.upload_image_levels(key, d.w, d.h, &first.rgba, &d.mips);
            v.tex_w = d.w;
            v.tex_h = d.h;
            v.svg_scale = scale;
        }
        self.request_redraw();
    }

    /// Where tab `idx`'s picture is drawn, if the tab is the one showing in
    /// its editor group.
    pub(crate) fn image_rect_of(&self, idx: usize) -> Option<ViewRect> {
        let f = self.files.get(idx)?;
        f.image.as_ref()?;
        if self.group_active_idx(f.group) != Some(idx) {
            return None;
        }
        self.renderer.as_ref().map(|r| r.image_view_rect(f.group))
    }

    /// The active tab's picture and where it is drawn.
    fn active_image(&mut self) -> Option<(&mut ImageView, ViewRect)> {
        let idx = self.active_idx;
        let rect = self.image_rect_of(idx)?;
        let v = self.files.get_mut(idx)?.image.as_mut()?;
        v.is_ready().then_some((&mut **v, rect))
    }

    /// The pointer position, if it is over the active picture's view.
    fn pointer_in(&self, rect: ViewRect) -> Option<(f32, f32)> {
        self.mouse_pos.filter(|&(x, y)| rect.contains(x, y))
    }

    /// Zoom In / Zoom Out / Reset Zoom while a picture has the focus.
    /// Returns false when the active tab is not a picture (the commands then
    /// change the editor font size as usual).
    pub(crate) fn image_zoom_command(&mut self, dir: i32) -> bool {
        if self.active_file().image.is_none() {
            return false;
        }
        self.image_act(self.active_idx, match dir {
            1 => ImageAct::ZoomIn,
            -1 => ImageAct::ZoomOut,
            _ => ImageAct::ToggleFit,
        });
        true
    }

    /// A toolbar button of the picture in tab `idx`.
    pub(crate) fn image_act(&mut self, idx: usize, act: ImageAct) {
        let Some(rect) = self.image_rect_of(idx) else { return };
        if act == ImageAct::Menu {
            self.active_idx = idx;
            self.open_image_zoom_picker();
            return;
        }
        let Some(v) = self.files.get_mut(idx).and_then(|f| f.image.as_mut()).filter(|v| v.is_ready()) else { return };
        match act {
            ImageAct::ZoomIn => v.zoom_step(rect, 1, None),
            ImageAct::ZoomOut => v.zoom_step(rect, -1, None),
            ImageAct::ToggleFit => v.toggle_fit(rect, None),
            ImageAct::Fit => v.zoom_fit(),
            ImageAct::Actual => v.zoom_to(rect, 1.0, None),
            ImageAct::PlayPause => {
                v.playing = !v.playing;
                v.next_frame_at = None;
            }
            ImageAct::Menu => {}
        }
        self.request_redraw();
    }

    /// The status bar's zoom segment: a list of zoom levels.
    pub(crate) fn open_image_zoom_picker(&mut self) {
        let Some((v, rect)) = self.active_image() else { return };
        let current = v.zoom_label(rect);
        let fit_pct = format!("{}%", (v.fit_scale(rect) * 100.0).round() as u32);
        let mut items = vec!["Fit".to_string()];
        let mut details = vec![format!("Whole picture ({fit_pct})")];
        for z in ZOOM_STEPS.iter().filter(|z| (0.1..=32.0).contains(*z)) {
            items.push(format!("{}%", (z * 100.0).round() as u32));
            details.push(if *z == 1.0 { "Actual size".into() } else { String::new() });
        }
        let current = if matches!(v.zoom, Zoom::Fit) { Some("Fit".to_string()) } else { items.contains(&current).then_some(current) };
        self.open_pick(PickKind::ImageZoom, "Zoom level (or type a percentage)…", items, details, current);
    }

    /// A row of the zoom list was chosen (or a percentage typed).
    pub(crate) fn image_zoom_pick(&mut self, item: &str) {
        let Some((v, rect)) = self.active_image() else { return };
        if item.eq_ignore_ascii_case("fit") {
            v.zoom_fit();
        } else if let Ok(pct) = item.trim().trim_end_matches('%').trim().parse::<f32>() {
            if pct > 0.0 {
                v.zoom_to(rect, pct / 100.0, None);
            }
        }
        self.request_redraw();
    }

    /// Wheel / trackpad scroll over the active picture. A mouse wheel zooms
    /// at the pointer; a trackpad scroll moves the picture (pinch zooms);
    /// with Cmd or Ctrl held both zoom.
    pub(crate) fn image_wheel(&mut self, delta: MouseScrollDelta) -> bool {
        let mods = self.modifiers;
        let Some(rect) = self.image_rect_of(self.active_idx) else { return false };
        let Some(anchor) = self.pointer_in(rect) else { return false };
        let Some((v, rect)) = self.active_image() else { return true };
        let zoom_mod = mods.super_key() || mods.control_key();
        match delta {
            MouseScrollDelta::PixelDelta(p) => {
                if zoom_mod {
                    v.zoom_by(rect, (p.y as f32 * 0.01).exp(), Some(anchor));
                } else {
                    v.pan_by(rect, p.x as f32, p.y as f32);
                }
            }
            MouseScrollDelta::LineDelta(dx, dy) => {
                if mods.shift_key() && !zoom_mod {
                    v.pan_by(rect, (dy + dx) * 60.0, 0.0);
                } else if mods.alt_key() && !zoom_mod {
                    v.pan_by(rect, dx * 60.0, dy * 60.0);
                } else {
                    v.zoom_by(rect, 1.2f32.powf(dy.clamp(-4.0, 4.0)), Some(anchor));
                }
            }
        }
        self.request_redraw();
        true
    }

    /// Trackpad pinch: `delta` is the fractional change in size.
    pub(crate) fn image_pinch(&mut self, delta: f64) -> bool {
        let Some(rect) = self.image_rect_of(self.active_idx) else { return false };
        let Some(anchor) = self.pointer_in(rect) else { return false };
        let Some((v, rect)) = self.active_image() else { return true };
        v.zoom_by(rect, (1.0 + delta as f32).clamp(0.5, 2.0), Some(anchor));
        self.request_redraw();
        true
    }

    /// Trackpad "smart zoom" (two-finger double tap): fit ⇄ 100 %.
    pub(crate) fn image_smart_zoom(&mut self) -> bool {
        let Some(rect) = self.image_rect_of(self.active_idx) else { return false };
        let Some(anchor) = self.pointer_in(rect) else { return false };
        let Some((v, rect)) = self.active_image() else { return true };
        v.toggle_fit(rect, Some(anchor));
        self.request_redraw();
        true
    }

    /// Left button pressed on the active picture: start dragging it; a
    /// double click toggles between the whole picture and 100 %.
    pub(crate) fn image_mouse_down(&mut self, x: f32, y: f32) -> bool {
        self.focus_editor();
        const MULTI_CLICK_MS: u128 = 400;
        const SLOP: f32 = 4.0;
        let now = Instant::now();
        let double = matches!(self.last_click, Some((t, lx, ly, 1)) if now.duration_since(t).as_millis() <= MULTI_CLICK_MS && (lx - x).abs() <= SLOP && (ly - y).abs() <= SLOP);
        self.last_click = Some((now, x, y, if double { 2 } else { 1 }));
        let Some((v, rect)) = self.active_image() else { return true };
        if double {
            v.toggle_fit(rect, Some((x, y)));
            self.image_drag = None;
        } else {
            self.image_drag = Some(ImageDrag { last: (x, y) });
        }
        self.request_redraw();
        true
    }

    /// Pointer moved with the button held on a picture.
    pub(crate) fn image_drag_to(&mut self, x: f32, y: f32) {
        let Some(drag) = self.image_drag else { return };
        let Some((v, rect)) = self.active_image() else { return };
        v.pan_by(rect, x - drag.last.0, y - drag.last.1);
        self.image_drag = Some(ImageDrag { last: (x, y) });
        // A press that became a drag is not half of a double-click.
        self.last_click = None;
        self.request_redraw();
    }

    /// Whether the pointer shows a hand over the active picture (it can be
    /// dragged), and whether a drag is under way.
    pub(crate) fn image_cursor(&self) -> Option<(bool, bool)> {
        let idx = self.active_idx;
        let rect = self.image_rect_of(idx)?;
        let v = self.files[idx].image.as_ref()?;
        Some((v.is_ready() && v.can_pan(rect), self.image_drag.is_some()))
    }

    /// A key press while a picture has the focus. `None` lets the caller
    /// carry on (nothing here wants the key).
    pub(crate) fn image_key(&mut self, ev: &KeyInput) -> Option<bool> {
        self.active_file().image.as_ref()?;
        // Shortcuts (⌘W, ⌘P, ⌘=, …) work as everywhere — except the ones
        // that only make sense for text.
        if let Some(cmd) = commands::lookup(ev, self.modifiers) {
            use commands::Command as C;
            if matches!(cmd, C::Find | C::Replace | C::FindNext | C::FindPrev | C::GoToLine | C::GoToSymbol) {
                return Some(false);
            }
            self.run_command(cmd);
            return Some(true);
        }
        let mods = self.modifiers;
        if mods.super_key() || mods.control_key() {
            return Some(false);
        }
        let idx = self.active_idx;
        let step = if mods.shift_key() { 200.0 } else { 40.0 };
        let pan = |app: &mut App, dx: f32, dy: f32| {
            if let Some((v, rect)) = app.active_image() {
                v.pan_by(rect, dx, dy);
            }
        };
        match &ev.logical_key {
            Key::Named(NamedKey::ArrowLeft) => pan(self, step, 0.0),
            Key::Named(NamedKey::ArrowRight) => pan(self, -step, 0.0),
            Key::Named(NamedKey::ArrowUp) => pan(self, 0.0, step),
            Key::Named(NamedKey::ArrowDown) => pan(self, 0.0, -step),
            Key::Named(NamedKey::Space) => self.image_act(idx, ImageAct::PlayPause),
            Key::Character(c) => match c.as_str() {
                "+" | "=" => self.image_act(idx, ImageAct::ZoomIn),
                "-" | "_" => self.image_act(idx, ImageAct::ZoomOut),
                "0" | "f" | "F" => self.image_act(idx, ImageAct::Fit),
                "1" => self.image_act(idx, ImageAct::Actual),
                _ => return Some(false),
            },
            // Typing has nowhere to go in a picture.
            _ => return Some(false),
        }
        self.request_redraw();
        Some(true)
    }

    /// Per-wake-up upkeep of the pictures on screen: advance animations,
    /// re-rasterize SVGs whose zoom has settled, re-decode a picture whose
    /// texture was evicted. Returns when to wake up next.
    pub(crate) fn tick_images(&mut self, now: Instant) -> Option<Instant> {
        let mut wake: Option<Instant> = None;
        let mut redraw = false;
        let device_scale = self.renderer.as_ref().map(|r| r.scale).unwrap_or(1.0);
        for idx in 0..self.files.len() {
            if self.files[idx].image.is_none() {
                continue;
            }
            // Only pictures that are showing do any work.
            let Some(rect) = self.image_rect_of(idx) else {
                if let Some(v) = self.files[idx].image.as_mut() {
                    v.next_frame_at = None;
                }
                continue;
            };
            let key = self.files[idx].image.as_ref().map(|v| v.key).unwrap_or(0);
            let have_texture = self.renderer.as_ref().is_some_and(|r| r.has_image(key));
            let v = self.files[idx].image.as_mut().expect("image tab");
            // A view made without loading (the second view of a split).
            if matches!(v.load, Load::Loading) && !v.requested {
                self.start_image_load(idx, false);
                redraw = true;
                continue;
            }
            if !v.is_ready() {
                continue;
            }
            if !have_texture {
                // Its texture made room for others while the tab was hidden.
                v.load = Load::Loading;
                self.start_image_load(idx, true);
                redraw = true;
                continue;
            }
            if v.tick(now) {
                redraw = true;
            }
            if v.frame_dirty {
                v.frame_dirty = false;
                let (w, h) = (v.tex_w, v.tex_h);
                if let (Some(r), Some(frame)) = (self.renderer.as_mut(), v.frames.get(v.frame)) {
                    r.update_image(key, w, h, &frame.rgba);
                }
            }
            if let Some(t) = v.next_frame_at.filter(|_| v.playing) {
                wake = Some(wake.map_or(t, |w| w.min(t)));
            }
            // SVG: once the zoom rests, draw it again at the size shown.
            if !v.svg_pending {
                if let (Some(want), Some(svg)) = (v.svg_wanted_scale(rect, device_scale), v.svg.clone()) {
                    let due = v.zoom_changed.map(|t| t + SVG_SETTLE).unwrap_or(now);
                    if now >= due {
                        v.svg_pending = true;
                        v.zoom_changed = None;
                        let proxy = self.proxy.clone();
                        let _ = std::thread::Builder::new().name("ide2-svg".into()).spawn(move || {
                            let d = svg.decoded(want);
                            let _ = proxy.send_event(UserEvent::SvgRaster { key, scale: want, image: Handoff::new(d) });
                        });
                    } else {
                        wake = Some(wake.map_or(due, |w| w.min(due)));
                    }
                }
            }
        }
        if redraw {
            self.request_redraw();
        }
        wake
    }

    /// A file changed on disk: reload the pictures showing it.
    pub(crate) fn reload_images_for(&mut self, path: &Path) {
        for idx in 0..self.files.len() {
            let f = &self.files[idx];
            let Some(v) = f.image.as_ref() else { continue };
            if f.path != path || matches!(v.load, Load::Loading) {
                continue;
            }
            let mtime = std::fs::metadata(path).ok().and_then(|m| m.modified().ok());
            if mtime.is_some() && mtime == v.mtime {
                continue;
            }
            self.start_image_load(idx, true);
        }
    }

    /// The picture of a closed tab is no longer needed on the GPU.
    pub(crate) fn release_image(&mut self, f: &OpenFile) {
        if let (Some(v), Some(r)) = (f.image.as_ref(), self.renderer.as_mut()) {
            r.remove_image(v.key);
        }
    }

    /// "Open Preview" for an SVG being edited: the picture in its own tab.
    pub(crate) fn open_svg_preview(&mut self) {
        let f = self.active_file();
        if f.is_view() || f.untitled || !imgdecode::is_svg_path(&f.path) {
            return;
        }
        let path = f.path.clone();
        self.open_image(path, true);
    }

    /// Test hook: one line describing the active picture.
    pub(crate) fn image_state_line(&self) -> Option<String> {
        let idx = self.active_idx;
        let v = self.files.get(idx)?.image.as_ref()?;
        let state = match &v.load {
            Load::Loading => "loading".to_string(),
            Load::Failed(e) => format!("failed: {e}"),
            Load::Ready => "ready".to_string(),
        };
        let rect = self.image_rect_of(idx);
        let layout = rect.map(|r| v.layout(r));
        Some(format!(
            "{state} {}x{} tex={}x{} fmt={} alpha={} frames={} frame={} playing={} zoom={} fit={} layout={:?} view={:?} svg_scale={:.3}",
            v.w,
            v.h,
            v.tex_w,
            v.tex_h,
            v.format,
            v.has_alpha,
            v.frames.len().max(1),
            v.frame,
            v.playing,
            rect.map(|r| v.zoom_label(r)).unwrap_or_default(),
            matches!(v.zoom, Zoom::Fit),
            layout.map(|l| (l.x, l.y, l.w.round(), l.h.round())),
            rect.map(|r| (r.x, r.y, r.w, r.h)),
            v.svg_scale,
        ))
    }
}
