//! Drawing for the Welcome page and its sheets (`onboarding.rs`): a child
//! module of the renderer.
//!
//! Everything clickable goes through `onb_spot`, which registers the click
//! zone (cut to the part that scrolls) and notes the place for the
//! keyboard, so what Tab reaches is what is drawn.

use super::hunk_view::on_accent;
use super::*;
use crate::ext_compat::Level;
use crate::onboarding::{self as onb, Avail, Cloning, Group, OnbHit, OnbOut, Onboarding, Part, Phase, Sheet, Tone};
use crate::setup_check::State;
use crate::vscode_import::ThemePlan;

const HEAD_H: f32 = 58.0;
const FOOT_H: f32 = 56.0;
const BTN_H: f32 = 28.0;
/// Recent folders on the page; the rest is one click further.
const RECENT: usize = 6;

/// What the drawing of one page or sheet needs everywhere.
#[derive(Clone, Copy)]
struct Cx {
    mouse: Option<(f32, f32)>,
    focus: Option<OnbHit>,
    /// Top and bottom of the part that scrolls, while drawing in it.
    clip: Option<(f32, f32)>,
    /// Off for a page under a sheet: drawn, but nothing reacts.
    live: bool,
}

impl Cx {
    /// Whether anything of a row is in view.
    fn sees(&self, y: f32, h: f32) -> bool {
        self.clip.is_none_or(|(a, b)| y + h > a && y < b)
    }
}

fn clear(c: [f32; 4], a: f32) -> [f32; 4] {
    [c[0], c[1], c[2], c[3] * a]
}

impl Renderer {
    // ------------------------------------------------------------- pieces

    /// Something that can be clicked or reached with Tab. Says whether the
    /// pointer is on it.
    fn onb_spot(&mut self, cx: &Cx, hit: OnbHit, x: f32, y: f32, w: f32, h: f32) -> bool {
        if !cx.live {
            return false;
        }
        self.onb_out.order.push((hit, [x, y, w, h], cx.clip.is_some()));
        let (y0, y1) = cx.clip.map_or((y, y + h), |(a, b)| (y.max(a), (y + h).min(b)));
        if y1 <= y0 {
            return false;
        }
        self.push_zone(x, y0, w, y1 - y0, OverlayHit::Onb(hit));
        cx.mouse.is_some_and(|(mx, my)| mx >= x && mx < x + w && my >= y0 && my < y1)
    }

    /// The keyboard's focus ring.
    fn onb_ring(&mut self, cx: &Cx, hit: OnbHit, x: f32, y: f32, w: f32, h: f32, r: f32) {
        if cx.live && cx.focus == Some(hit) {
            self.quads.push_rrect_border(x - 2.0, y - 2.0, w + 4.0, h + 4.0, quad::all(r + 2.0), [0.0; 4], self.theme.border_focus, 1.5);
        }
    }

    fn onb_text(&mut self, text: &str, x: f32, y: f32, size: f32, color: [f32; 4], kind: FontKind) -> f32 {
        self.text.draw_text_kind(&self.queue, text, x, y, size, color, kind);
        self.text.measure_width(text, size, kind)
    }

    /// Wrapped text; returns the y below it.
    fn onb_para(&mut self, text: &str, x: f32, y: f32, w: f32, size: f32, color: [f32; 4]) -> f32 {
        let lh = (size * 1.4).round();
        let mut y = y;
        for l in self.wrap_ui(text, size, w) {
            self.text.draw_text_kind(&self.queue, &l, x, y, size, color, FontKind::Ui);
            y += lh;
        }
        y
    }

    fn onb_btn_w(&mut self, label: &str) -> f32 {
        self.text.measure_width(label, font_size::SM, FontKind::UiMedium).ceil() + space::XL * 2.0
    }

    #[allow(clippy::too_many_arguments)]
    fn onb_btn(&mut self, cx: &Cx, x: f32, y: f32, label: &str, primary: bool, enabled: bool, hit: OnbHit) -> f32 {
        let th = self.theme;
        let w = self.onb_btn_w(label);
        let hot = enabled && self.onb_spot(cx, hit, x, y, w, BTN_H);
        if !cx.sees(y, BTN_H) {
            return w;
        }
        let (bg, fg) = match (primary, enabled) {
            (_, false) => (th.bg_hover, th.fg_faint),
            (true, true) => (if hot { mix(th.accent, th.fg_text, 0.14) } else { th.accent }, on_accent(th.accent, [0.05, 0.05, 0.07, 1.0])),
            (false, true) => (if hot { th.bg_active } else { th.bg_hover }, th.fg_text),
        };
        if primary && enabled {
            self.quads.push_shadow(x, y + 1.0, w, BTN_H, quad::all(radius::MD), 8.0, -2.0, th.shadow);
            self.raised(x, y, w, BTN_H, quad::all(radius::MD), bg);
        } else {
            self.quads.push_rrect_border(x, y, w, BTN_H, quad::all(radius::MD), bg, th.border, 1.0);
        }
        let tw = w - space::XL * 2.0;
        self.text.draw_text_kind(&self.queue, label, (x + (w - tw) * 0.5).round(), y + 6.0, font_size::SM, fg, FontKind::UiMedium);
        self.onb_ring(cx, hit, x, y, w, BTN_H, radius::MD);
        w
    }

    /// Words that act as a button. Returns the width.
    #[allow(clippy::too_many_arguments)]
    fn onb_link(&mut self, cx: &Cx, x: f32, y: f32, label: &str, size: f32, hit: OnbHit) -> f32 {
        let th = self.theme;
        let w = self.text.measure_width(label, size, FontKind::Ui).ceil();
        let h = (size * 1.4).round();
        let hot = self.onb_spot(cx, hit, x - 4.0, y - 3.0, w + 8.0, h + 6.0);
        if cx.sees(y, h) {
            self.text.draw_text_kind(&self.queue, label, x, y, size, th.accent, FontKind::Ui);
            if hot {
                self.quads.push_rect(x, y + h - 1.0, w, 1.0, th.accent);
            }
            self.onb_ring(cx, hit, x - 2.0, y - 1.0, w + 4.0, h + 2.0, radius::SM);
        }
        w
    }

    fn onb_check(&mut self, x: f32, y: f32, on: bool, enabled: bool) {
        let th = self.theme;
        const S: f32 = 16.0;
        if on && enabled {
            self.raised(x, y, S, S, quad::all(radius::SM), th.accent);
            self.draw_icon(icons::CHECK, x + S * 0.5, y + S * 0.5, 12.0, on_accent(th.accent, th.bg_editor));
        } else {
            let edge = if enabled { th.fg_faint } else { th.border_strong };
            self.quads.push_rrect_border(x, y, S, S, quad::all(radius::SM), if enabled { th.bg_input } else { [0.0; 4] }, edge, 1.0);
        }
    }

    fn onb_tone(&self, t: Tone) -> [f32; 4] {
        let th = self.theme;
        match t {
            Tone::Good => th.git_added,
            Tone::Plain => th.fg_muted,
            Tone::Warn => th.warning,
            Tone::Bad => th.error,
        }
    }

    /// A small label saying how well an extension works here, ending at
    /// `right`. Returns its width. `short`: for a narrow list.
    pub(super) fn compat_badge(&mut self, right: f32, y: f32, level: Level, short: bool) -> f32 {
        let c = self.onb_tone(onb::tone_of(level));
        let label = match level {
            Level::Partial if short => "Partly",
            Level::Broken if short => "Doesn't work",
            l => l.label(),
        };
        let tw = self.text.measure_width(label, font_size::XS, FontKind::Ui).ceil();
        let w = tw + space::SM * 2.0;
        let x = right - w;
        self.quads.push_rrect_border(x, y, w, 17.0, quad::all(radius::SM), clear(c, 0.12), clear(c, 0.35), 1.0);
        self.text.draw_text_kind(&self.queue, label, x + space::SM, y + 1.0, font_size::XS, c, FontKind::Ui);
        w
    }

    fn onb_scrollbar(&mut self, x: f32, top: f32, bottom: f32, scroll: f32, max: f32) {
        if max <= 1.0 {
            return;
        }
        let track = bottom - top;
        let thumb = (track * track / (track + max)).max(28.0);
        let y = top + (track - thumb) * (scroll / max).clamp(0.0, 1.0);
        self.quads.push_rrect(x - 7.0, y + 2.0, 4.0, thumb - 4.0, quad::all(radius::FULL), clear(self.theme.fg_faint, 0.6));
    }

    /// Everything drawn since layer `first` is cut to this box.
    fn onb_clip_since(&mut self, first: usize, x0: f32, y0: f32, x1: f32, y1: f32) {
        let last = self.quads.layer_count() - 1;
        self.pane_clips.push((first, last, (x0, y0, x1, y1)));
        self.begin_layer();
    }

    // ----------------------------------------------------------- the page

    pub(super) fn draw_welcome(&mut self, o: &Onboarding, mouse: Option<(f32, f32)>) {
        let th = self.theme;
        let view = self.canvas_rect();
        self.ext_webview_rects.retain(|&(_, (x, y, w, h))| !crate::canvas_layout::Rect::new(x, y, w, h).intersects(&view));
        self.onb_out = OnbOut { body: (view.y, view.bottom()), ..Default::default() };
        self.begin_layer();
        let first = self.quads.layer_count() - 1;
        self.push_zone(view.x, view.y, view.w, view.h, OverlayHit::Onb(OnbHit::Page));
        self.quads.push_rect(view.x, view.y, view.w, view.h, th.bg_editor);
        let cx = Cx { mouse, focus: o.focus, clip: Some((view.y, view.bottom())), live: o.sheet.is_none() };

        let pad = if view.w > 760.0 { 48.0 } else { 24.0 };
        let cw = (view.w - pad * 2.0).clamp(120.0, 980.0);
        let x0 = view.x + ((view.w - cw) * 0.5).round();
        let two = cw >= 720.0;
        let slide = ((1.0 - o.page_t) * 10.0).round();
        let mut y = view.y + (view.h * 0.08).clamp(28.0, 84.0).round() - o.scroll.round() + slide;

        let head = if o.folder.is_some() { "Welcome" } else { "Welcome to ide_2" };
        self.onb_text(head, x0, y, 24.0, th.fg_text, FontKind::UiBold);
        y += 36.0;
        let sub = match &o.folder {
            Some(f) => format!("{f} is open. Go back to it with Esc, or pick up something else here."),
            None => "Open a folder to start working, or set things up first.".into(),
        };
        y = self.onb_para(&sub, x0, y, cw, font_size::MD, th.fg_muted) + 30.0;

        let lw = if two { (cw * 0.42).round() } else { cw };
        let left_end = self.welcome_left(&cx, o, x0, y, lw);
        let (rx, ry, rw) = if two { (x0 + lw + 48.0, y, cw - lw - 48.0) } else { (x0, left_end + 28.0, cw) };
        let right_end = self.welcome_right(&cx, o, rx, ry, rw);
        y = left_end.max(right_end) + 24.0;

        // ---- Footer ----
        self.quads.push_rect(x0, y, cw, 1.0, th.border);
        y += 16.0;
        let label = "Open the last folder when ide_2 starts";
        let tw = self.text.measure_width(label, font_size::MD, FontKind::Ui);
        self.onb_spot(&cx, OnbHit::Reopen, x0, y - 4.0, tw + 30.0, 26.0);
        self.onb_check(x0, y, o.reopen, true);
        self.onb_text(label, x0 + 26.0, y - 1.0, font_size::MD, th.fg_text, FontKind::Ui);
        self.onb_ring(&cx, OnbHit::Reopen, x0 - 2.0, y - 4.0, tw + 34.0, 24.0, radius::SM);
        y += 18.0 + 32.0;
        self.onb_out.page_max = (y + o.scroll.round() - slide - view.bottom()).max(0.0);
        self.onb_scrollbar(view.right(), view.y, view.bottom(), o.scroll, self.onb_out.page_max);

        // ---- Close ----
        let fixed = Cx { clip: None, ..cx };
        let (bx, by) = (view.right() - 24.0 - space::LG, view.y + space::MD);
        if o.scroll >= 1.0 {
            // Over what scrolled under it.
            self.begin_layer();
            self.quads.push_rrect_border(bx, by, 24.0, 24.0, quad::all(radius::SM), th.bg_editor, th.border, 1.0);
        }
        let hot = self.onb_spot(&fixed, OnbHit::ClosePage, bx, by, 24.0, 24.0);
        if hot {
            self.quads.push_rrect(bx, by, 24.0, 24.0, quad::all(radius::SM), th.bg_active);
        }
        self.draw_icon(icons::X, bx + 12.0, by + 12.0, 13.0, if hot { th.fg_text } else { th.fg_faint });
        self.onb_ring(&fixed, OnbHit::ClosePage, bx, by, 24.0, 24.0, radius::SM);
        self.onb_clip_since(first, view.x, view.y, view.right(), view.bottom());
    }

    /// Start and Recent. Returns the y below them.
    fn welcome_left(&mut self, cx: &Cx, o: &Onboarding, x: f32, y: f32, w: f32) -> f32 {
        let th = self.theme;
        let mut y = y;
        self.section_label(x, y, "START");
        y += 24.0;
        let k = &o.keys;
        let rows = [
            (icons::FOLDER_OPEN, "Open Folder…", k.open_folder.clone(), OnbHit::OpenFolder),
            (icons::CLOUD_DOWNLOAD, "Clone Repository…", k.clone.clone(), OnbHit::Clone),
            (icons::NEW_FILE, "New File", k.new_file.clone(), OnbHit::NewFile),
            (icons::GO_TO_FILE, "Open File…", k.open_file.clone(), OnbHit::OpenFile),
        ];
        const ROW: f32 = 32.0;
        for (icon, label, keys, hit) in rows {
            let hot = self.onb_spot(cx, hit, x - 8.0, y, w + 16.0, ROW);
            if hot {
                self.quads.push_rrect(x - 8.0, y, w + 16.0, ROW, quad::all(radius::MD), th.bg_hover);
            }
            self.draw_icon(icon, x + 8.0, y + ROW * 0.5, 16.0, th.accent);
            self.onb_text(label, x + 28.0, y + 7.0, font_size::MD, th.fg_text, FontKind::Ui);
            if let Some(keys) = keys {
                let kw = self.text.measure_width(&keys, font_size::SM, FontKind::Ui);
                self.onb_text(&keys, x + w - kw, y + 8.0, font_size::SM, th.fg_faint, FontKind::Ui);
            }
            self.onb_ring(cx, hit, x - 8.0, y, w + 16.0, ROW, radius::MD);
            y += ROW;
        }
        y += 24.0;
        self.section_label(x, y, "RECENT");
        y += 24.0;
        if o.recent.is_empty() {
            return self.onb_para("Folders you open are listed here.", x, y, w, font_size::MD, th.fg_faint) + 6.0;
        }
        for (i, (path, there)) in o.recent.iter().take(RECENT).enumerate() {
            const ROW: f32 = 28.0;
            let hit = OnbHit::Recent(i);
            let hot = self.onb_spot(cx, hit, x - 8.0, y, w + 16.0, ROW);
            if hot {
                self.quads.push_rrect(x - 8.0, y, w + 16.0, ROW, quad::all(radius::MD), th.bg_hover);
            }
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.display().to_string());
            let name = self.fit_ui(&name, font_size::MD, w * 0.6);
            let nw = self.onb_text(&name, x, y + 5.0, font_size::MD, if *there { th.fg_text } else { th.fg_faint }, FontKind::UiMedium);
            let place = if *there { path.parent().map(crate::tabs::tilde).unwrap_or_default() } else { "moved or deleted".into() };
            let room = w - nw - space::LG;
            if room > 40.0 {
                let place = self.fit_ui(&place, font_size::SM, room);
                self.onb_text(&place, x + nw + space::LG, y + 6.0, font_size::SM, th.fg_faint, FontKind::Ui);
            }
            self.onb_ring(cx, hit, x - 8.0, y, w + 16.0, ROW, radius::MD);
            y += ROW;
        }
        if o.recent.len() > RECENT {
            y += 6.0;
            self.onb_link(cx, x, y, &format!("Show all {}", o.recent.len()), font_size::SM, OnbHit::MoreRecent);
            y += 20.0;
        }
        y
    }

    /// The cards. Returns the y below them.
    fn welcome_right(&mut self, cx: &Cx, o: &Onboarding, x: f32, y: f32, w: f32) -> f32 {
        let th = self.theme;
        let mut y = y;
        self.section_label(x, y, "SET UP");
        y += 26.0;
        if let Some((src, plan)) = o.import.plan().filter(|_| o.import.any()) {
            let title = format!("Import from {}", src.name);
            let line = match (o.import.phase, &o.import.before) {
                (Phase::Running, _) => ("Importing…".to_string(), th.fg_muted),
                (_, Some(from)) => (format!("Imported from {from} before. You can do it again."), th.fg_muted),
                _ => (format!("Found {}.", onb::plan_summary(plan)), th.fg_muted),
            };
            y = self.welcome_card(cx, OnbHit::Import, x, y, w, icons::PACKAGE, &title, &line.0, line.1) + 12.0;
        }
        let missing: Vec<&str> = o.setup.missing().iter().map(|c| c.id.title()).collect();
        let (text, color) = if let Some((id, _)) = &o.setup.job {
            (format!("Installing {}…", id.title()), th.fg_muted)
        } else if o.setup.looking(false) {
            ("Looking at what is installed…".into(), th.fg_muted)
        } else if missing.is_empty() {
            ("Everything ide_2 needs is installed.".into(), th.git_added)
        } else {
            (format!("Not set up yet: {}", missing.join(", ")), th.warning)
        };
        y = self.welcome_card(cx, OnbHit::Setup, x, y, w, icons::CHECK_CIRCLE, "Setup check", &text, color) + 12.0;

        // ---- Theme ----
        const SWATCH_H: f32 = 62.0;
        let n = crate::settings::THEMES.len();
        let gap = 12.0;
        let per = if w < 380.0 { 2 } else { n };
        let sw = ((w - 32.0 - gap * (per as f32 - 1.0)) / per as f32).floor();
        let rows = n.div_ceil(per);
        let h = 44.0 + rows as f32 * (SWATCH_H + 28.0) + 6.0;
        self.quads.push_shadow(x, y + 2.0, w, h, quad::all(radius::LG), 14.0, -4.0, th.shadow);
        self.quads.push_rrect_border(x, y, w, h, quad::all(radius::LG), th.bg_overlay, th.border, 1.0);
        self.quads.push_rect(x + radius::LG, y + 1.0, w - radius::LG * 2.0, 1.0, th.highlight());
        self.onb_text("Theme", x + 16.0, y + 13.0, font_size::MD, th.fg_text, FontKind::UiMedium);
        for (i, (id, label)) in crate::settings::THEMES.iter().enumerate() {
            let sx = x + 16.0 + (i % per) as f32 * (sw + gap);
            let sy = y + 42.0 + (i / per) as f32 * (SWATCH_H + 28.0);
            let on = o.theme == *id;
            let hot = self.onb_spot(cx, OnbHit::Theme(i), sx, sy, sw, SWATCH_H + 22.0);
            self.theme_swatch(sx, sy, sw, SWATCH_H, id, on, hot);
            let short = label.split(" (").next().unwrap_or(label);
            let tw = self.text.measure_width(short, font_size::SM, FontKind::Ui);
            self.onb_text(short, (sx + (sw - tw) * 0.5).round(), sy + SWATCH_H + 5.0, font_size::SM, if on || hot { th.fg_text } else { th.fg_muted }, FontKind::Ui);
            self.onb_ring(cx, OnbHit::Theme(i), sx - 1.0, sy - 1.0, sw + 2.0, SWATCH_H + 2.0, radius::MD);
        }
        let more = "More themes…";
        let mw = self.text.measure_width(more, font_size::SM, FontKind::Ui).ceil();
        self.onb_link(cx, x + w - 16.0 - mw, y + 14.0, more, font_size::SM, OnbHit::MoreThemes);
        y += h + 28.0;

        self.section_label(x, y, "LEARN");
        y += 24.0;
        for (icon, label, hit) in [(icons::BOOK, "Getting started", OnbHit::Guide), (icons::KEYBOARD, "Keyboard shortcuts", OnbHit::Shortcuts), (icons::HISTORY, "What's new", OnbHit::Notes)] {
            let hot = self.onb_spot(cx, hit, x - 8.0, y, w + 16.0, 28.0);
            if hot {
                self.quads.push_rrect(x - 8.0, y, w + 16.0, 28.0, quad::all(radius::MD), th.bg_hover);
            }
            self.draw_icon(icon, x + 8.0, y + 14.0, 16.0, th.fg_muted);
            self.onb_text(label, x + 28.0, y + 5.0, font_size::MD, th.fg_text, FontKind::Ui);
            self.onb_ring(cx, hit, x - 8.0, y, w + 16.0, 28.0, radius::MD);
            y += 28.0;
        }
        y
    }

    #[allow(clippy::too_many_arguments)]
    fn welcome_card(&mut self, cx: &Cx, hit: OnbHit, x: f32, y: f32, w: f32, icon: icons::Icon, title: &str, text: &str, color: [f32; 4]) -> f32 {
        let th = self.theme;
        let tx = x + 46.0;
        let tw = w - 46.0 - 40.0;
        let lines = self.wrap_ui(text, font_size::SM, tw);
        let h = 14.0 + 20.0 + lines.len() as f32 * 17.0 + 13.0;
        let hot = self.onb_spot(cx, hit, x, y, w, h);
        self.quads.push_shadow(x, y + 2.0, w, h, quad::all(radius::LG), if hot { 20.0 } else { 14.0 }, -4.0, th.shadow);
        self.quads.push_rrect_border(x, y, w, h, quad::all(radius::LG), th.bg_overlay, if hot { th.border_strong } else { th.border }, 1.0);
        if hot {
            self.quads.push_rrect(x, y, w, h, quad::all(radius::LG), th.bg_hover);
        }
        self.quads.push_rect(x + radius::LG, y + 1.0, w - radius::LG * 2.0, 1.0, th.highlight());
        self.draw_icon(icon, x + 24.0, y + 24.0, 16.0, th.accent);
        let title = self.fit_ui(title, font_size::MD, tw);
        self.onb_text(&title, tx, y + 14.0, font_size::MD, th.fg_text, FontKind::UiMedium);
        for (i, l) in lines.iter().enumerate() {
            self.onb_text(l, tx, y + 34.0 + i as f32 * 17.0, font_size::SM, color, FontKind::Ui);
        }
        self.draw_icon(icons::CHEVRON_RIGHT, x + w - 20.0, y + h * 0.5, 14.0, if hot { th.fg_text } else { th.fg_faint });
        self.onb_ring(cx, hit, x, y, w, h, radius::LG);
        y + h
    }

    /// A window in miniature, in another theme's colours.
    #[allow(clippy::too_many_arguments)]
    fn theme_swatch(&mut self, x: f32, y: f32, w: f32, h: f32, id: &str, on: bool, hot: bool) {
        let me = self.theme;
        let t = Theme::from_name(id);
        let edge = if on { me.accent } else if hot { me.fg_faint } else { me.border_strong };
        self.quads.push_rrect_border(x, y, w, h, quad::all(radius::MD), t.bg_editor, edge, if on { 2.0 } else { 1.0 });
        let e = if on { 2.0 } else { 1.0 };
        let side = (w * 0.24).round();
        let mut left = quad::all(radius::MD - e);
        left[1] = 0.0;
        left[2] = 0.0;
        self.quads.push_rrect(x + e, y + e, side, h - e * 2.0, left, t.bg_sidebar);
        self.quads.push_rect(x + e + side, y + e, 1.0, h - e * 2.0, t.border);
        for i in 0..4 {
            let lw = side * [0.55, 0.7, 0.45, 0.6][i];
            self.quads.push_rrect(x + e + 5.0, y + 10.0 + i as f32 * 9.0, (lw - 4.0).max(4.0), 3.0, quad::all(1.5), if i == 1 { t.fg_text } else { t.fg_faint });
        }
        let cx = x + e + side + 9.0;
        let room = w - side - 18.0;
        // Lines of code: (indent, pieces as (width, colour)).
        let kw = t.syntax_of("keyword");
        let st = t.syntax_of("string");
        let fun = t.syntax_of("function");
        let co = t.syntax_of("comment");
        let lines: [(f32, &[(f32, [f32; 4])]); 5] = [
            (0.0, &[(0.18, kw), (0.32, fun)]),
            (0.1, &[(0.55, co)]),
            (0.1, &[(0.14, kw), (0.2, t.fg_text), (0.28, st)]),
            (0.1, &[(0.3, fun), (0.18, t.fg_text)]),
            (0.0, &[(0.08, t.fg_text)]),
        ];
        for (i, (indent, parts)) in lines.iter().enumerate() {
            let mut px = cx + indent * room;
            for (pw, c) in parts.iter() {
                self.quads.push_rrect(px, y + 10.0 + i as f32 * 9.0, pw * room, 3.0, quad::all(1.5), *c);
                px += pw * room + 4.0;
            }
        }
    }

    // ------------------------------------------------------------- sheets

    /// The open sheet, over everything but the palette and menus.
    pub(super) fn draw_onb_sheet(&mut self, o: &Onboarding, screen_w: f32, screen_h: f32, mouse: Option<(f32, f32)>) {
        let Some(sheet) = o.sheet else { return };
        let th = self.theme;
        let page_max = self.onb_out.page_max;
        self.onb_out = OnbOut { page_max, ..Default::default() };
        let scrim = if th.is_light { srgb(0x1b, 0x1f, 0x26, 0x3d) } else { srgb(0x00, 0x00, 0x00, 0x8c) };
        self.quads.push_rect(0.0, 0.0, screen_w, screen_h, clear(scrim, o.sheet_t));
        self.push_zone(0.0, 0.0, screen_w, screen_h, OverlayHit::Onb(OnbHit::Backdrop));
        let (want_w, title) = match sheet {
            Sheet::Clone => (560.0, "Clone Repository".to_string()),
            Sheet::Import => (700.0, format!("Import from {}", o.import.plan().map_or("VS Code", |(s, _)| s.name.as_str()))),
            Sheet::Setup => (700.0, "Setup Check".into()),
            Sheet::About => (440.0, String::new()),
        };
        let pw = f32::min(want_w, screen_w - 32.0).round();
        let inner = pw - space::XXL * 2.0;
        // What the body holds decides the height; what doesn't fit scrolls.
        let rows = match sheet {
            Sheet::Import => self.import_rows(o, inner),
            Sheet::Setup => self.setup_rows(o, inner),
            _ => Vec::new(),
        };
        let body = match sheet {
            Sheet::Clone => self.clone_body_h(&o.clone, inner),
            Sheet::About => 236.0,
            _ => rows.iter().map(|r| r.h).sum::<f32>() + space::MD * 2.0,
        };
        let head = if sheet == Sheet::About { 0.0 } else { HEAD_H };
        let ph = (head + body + FOOT_H).min(screen_h - 48.0).max(220.0).round();
        let px = ((screen_w - pw) * 0.5).round();
        let py = (((screen_h - ph) * 0.42).max(24.0) + (1.0 - o.sheet_t) * 12.0).round();
        self.surface(px, py, pw, ph, radius::LG, elevation::HIGH);
        self.push_zone(px, py, pw, ph, OverlayHit::Onb(OnbHit::Consume));
        let cx = Cx { mouse, focus: o.focus, clip: None, live: true };
        if head > 0.0 {
            self.onb_text(&title, px + space::XXL, py + 18.0, font_size::LG + 2.0, th.fg_text, FontKind::UiBold);
            if sheet == Sheet::Import {
                self.import_sources(&cx, o, px + pw - 52.0, py + 15.0);
            }
            self.quads.push_rect(px + 1.0, py + head - 1.0, pw - 2.0, 1.0, th.border);
        }
        self.overlay_close_button(px, py + 7.0, pw, OverlayHit::Onb(OnbHit::CloseSheet), mouse);

        let (top, bottom) = (py + head, py + ph - FOOT_H);
        self.onb_out.body = (top, bottom);
        self.onb_out.sheet_max = (body - (bottom - top)).max(0.0);
        let bx = px + space::XXL;
        self.begin_layer();
        let first = self.quads.layer_count() - 1;
        let inside = Cx { clip: Some((top, bottom)), ..cx };
        let y0 = top - o.sheet_scroll.min(self.onb_out.sheet_max).round();
        match sheet {
            Sheet::Clone => self.clone_body(&inside, &o.clone, bx, y0, inner),
            Sheet::About => self.about_body(o, bx, y0, inner),
            _ => self.draw_rows(&inside, &rows, bx, y0 + space::MD, inner),
        }
        self.onb_clip_since(first, px, top, px + pw, bottom);
        self.onb_scrollbar(px + pw, top, bottom, o.sheet_scroll, self.onb_out.sheet_max);

        // ---- Footer ----
        self.quads.push_rect(px + 1.0, bottom, pw - 2.0, 1.0, th.border);
        let fy = bottom + 14.0;
        let mut right = px + pw - space::XXL;
        let mut button = |me: &mut Self, label: &str, primary: bool, enabled: bool, hit: OnbHit| {
            right -= me.onb_btn_w(label);
            me.onb_btn(&cx, right, fy, label, primary, enabled, hit);
            right -= space::MD;
        };
        let mut note = String::new();
        match sheet {
            Sheet::Clone => {
                let c = &o.clone;
                if c.done.is_some() {
                    button(self, "Open", true, true, OnbHit::CloneOpen);
                    button(self, "Open in New Window", false, true, OnbHit::CloneOpenNew);
                } else if c.running {
                    button(self, "Stop", false, true, OnbHit::CloneStop);
                    note = "You can close this. Cloning goes on.".into();
                } else {
                    button(self, "Clone", true, c.ready(), OnbHit::CloneGo);
                    button(self, "Cancel", false, true, OnbHit::CloseSheet);
                }
            }
            Sheet::Import => match o.import.phase {
                Phase::Choose => {
                    let any = o.import.any() && !o.import.nothing_chosen();
                    if o.import.any() {
                        button(self, "Import", true, any, OnbHit::ImpGo);
                        button(self, "Cancel", false, true, OnbHit::CloseSheet);
                        note = "A copy of your settings.json is kept.".into();
                    } else {
                        button(self, "Close", false, true, OnbHit::CloseSheet);
                    }
                }
                Phase::Running => {
                    button(self, "Close", false, true, OnbHit::CloseSheet);
                    note = "You can close this. The import goes on.".into();
                }
                Phase::Done => button(self, "Done", true, true, OnbHit::CloseSheet),
            },
            Sheet::Setup => {
                button(self, "Done", true, true, OnbHit::CloseSheet);
                button(self, "Check Again", false, !o.setup.looking(true) && o.setup.job.is_none(), OnbHit::Recheck);
            }
            Sheet::About => {
                button(self, "Copy Details", true, true, OnbHit::CopyInfo);
                button(self, "Report an Issue", false, true, OnbHit::Report);
                button(self, "What's New", false, true, OnbHit::Notes);
            }
        }
        if !note.is_empty() {
            let note = self.fit_ui(&note, font_size::SM, (right - px - space::XXL).max(20.0));
            self.onb_text(&note, px + space::XXL, fy + 6.0, font_size::SM, th.fg_faint, FontKind::Ui);
        }
    }

    // -------------------------------------------------------------- clone

    /// Lines under the folder field: what will happen, or what went wrong.
    fn clone_lines(&mut self, c: &Cloning, w: f32) -> (Vec<String>, Tone) {
        let (text, tone) = if let Some(d) = &c.done {
            (format!("Cloned into {}.{}", crate::tabs::tilde(d), if c.submodules { " It has submodules: get them with \u{201c}git submodule update --init\u{201d}." } else { "" }), Tone::Good)
        } else if let Some((e, _)) = &c.error {
            (e.clone(), Tone::Bad)
        } else if let Some(p) = &c.problem {
            (p.clone(), Tone::Warn)
        } else if let Some(d) = c.dest() {
            (format!("Creates {}", crate::tabs::tilde(&d)), Tone::Plain)
        } else {
            (String::new(), Tone::Plain)
        };
        (self.wrap_ui(&text, font_size::SM, w), tone)
    }

    fn clone_body_h(&mut self, c: &Cloning, w: f32) -> f32 {
        if c.done.is_some() {
            return 20.0 + self.clone_lines(c, w - 28.0).0.len().max(1) as f32 * 17.0 + 24.0;
        }
        let lines = self.clone_lines(c, w).0.len().max(1) as f32;
        20.0 + 20.0 + 32.0 + 24.0 + 12.0 + 20.0 + 32.0 + 8.0 + lines * 17.0 + if c.running { 34.0 } else { 0.0 } + if c.error.as_ref().is_some_and(|e| e.1) { 40.0 } else { 0.0 } + 18.0
    }

    fn clone_body(&mut self, cx: &Cx, c: &Cloning, x: f32, y: f32, w: f32) {
        let th = self.theme;
        let mut y = y + 20.0;
        if c.done.is_some() {
            self.draw_icon(icons::CHECK_CIRCLE, x + 8.0, y + 8.0, 16.0, th.git_added);
            for l in self.clone_lines(c, w - 28.0).0 {
                self.onb_text(&l, x + 28.0, y, font_size::SM, th.fg_text, FontKind::Ui);
                y += 17.0;
            }
            return;
        }
        let field = |me: &mut Self, x: f32, y: f32, w: f32, text: &str, f: FieldState, empty: &str, hit: OnbHit| {
            let on = cx.focus == Some(hit) && !c.running;
            me.onb_spot(cx, hit, x, y, w, 32.0);
            me.quads.push_rrect_border(x, y, w, 32.0, quad::all(radius::MD), th.bg_input, if on { th.border_focus } else { th.border_strong }, 1.0);
            if text.is_empty() {
                me.onb_text(empty, x + 10.0, y + 7.0, font_size::MD, th.fg_faint, FontKind::Ui);
            }
            me.draw_field_line(x + 10.0, y + 8.0, w - 20.0, 17.0, text, f, font_size::MD, FontKind::Ui, if c.running { th.fg_muted } else { th.fg_text }, on);
        };
        self.onb_text("Repository", x, y, font_size::SM, th.fg_muted, FontKind::UiMedium);
        y += 20.0;
        field(self, x, y, w, &c.url, c.url_field, "https://github.com/owner/repository", OnbHit::CloneUrl);
        y += 32.0 + 6.0;
        let (hint, color) = match &c.repo {
            Some(Err(e)) => (e.clone(), th.warning),
            _ => ("An https or ssh address, or owner/repository for GitHub.".to_string(), th.fg_faint),
        };
        let hint = self.fit_ui(&hint, font_size::SM, w);
        self.onb_text(&hint, x, y, font_size::SM, color, FontKind::Ui);
        y += 18.0 + 12.0;
        self.onb_text("Clone into", x, y, font_size::SM, th.fg_muted, FontKind::UiMedium);
        y += 20.0;
        let bw = self.onb_btn_w("Browse…");
        field(self, x, y, w - bw - space::MD, &c.dir, c.dir_field, "~/projects", OnbHit::CloneDir);
        self.onb_btn(cx, x + w - bw, y + 2.0, "Browse…", false, !c.running, OnbHit::CloneBrowse);
        y += 32.0 + 8.0;
        let (lines, tone) = self.clone_lines(c, w);
        let color = if tone == Tone::Plain { th.fg_muted } else { self.onb_tone(tone) };
        for l in &lines {
            self.onb_text(l, x, y, font_size::SM, color, FontKind::Ui);
            y += 17.0;
        }
        if lines.is_empty() {
            y += 17.0;
        }
        if c.error.as_ref().is_some_and(|e| e.1) {
            self.onb_btn(cx, x, y + 8.0, "Clone in Terminal", false, true, OnbHit::CloneTerminal);
        }
        if let (true, Some(p)) = (c.running, &c.progress) {
            y += 10.0;
            self.onb_bar(x, y, w, p.part);
            self.onb_text(&p.text, x, y + 9.0, font_size::SM, th.fg_muted, FontKind::Ui);
        }
    }

    /// A progress bar; without a known part it is a quiet full track.
    fn onb_bar(&mut self, x: f32, y: f32, w: f32, part: Option<f32>) {
        let th = self.theme;
        self.quads.push_rrect(x, y, w, 4.0, quad::all(2.0), th.bg_active);
        if let Some(p) = part {
            self.quads.push_rrect(x, y, (w * p.clamp(0.0, 1.0)).max(4.0), 4.0, quad::all(2.0), th.accent);
        }
    }

    // -------------------------------------------------------------- about

    fn about_body(&mut self, o: &Onboarding, x: f32, y: f32, w: f32) {
        let th = self.theme;
        let mut y = y + 30.0;
        self.onb_text("ide_2", x, y, 24.0, th.fg_text, FontKind::UiBold);
        y += 36.0;
        self.onb_text("A native code editor for the Mac.", x, y, font_size::MD, th.fg_muted, FontKind::Ui);
        y += 38.0;
        for (k, v) in &o.info {
            // The list itself is in what Copy Details copies.
            let v = if k == "Extensions" && v != "none" { format!("{} on", v.split(", ").count()) } else { v.clone() };
            self.onb_text(k, x, y, font_size::MD, th.fg_faint, FontKind::Ui);
            let v = self.fit_ui(&v, font_size::MD, w - 110.0);
            self.onb_text(&v, x + 110.0, y, font_size::MD, th.fg_text, FontKind::Ui);
            y += 26.0;
        }
    }

    // -------------------------------------------------- rows of the lists

    fn import_sources(&mut self, cx: &Cx, o: &Onboarding, right: f32, y: f32) {
        let th = self.theme;
        let Some(found) = o.import.found.as_ref().filter(|f| f.len() > 1 && o.import.phase == Phase::Choose) else { return };
        let mut x = right;
        for (i, (s, _)) in found.iter().enumerate().rev() {
            let tw = self.text.measure_width(&s.name, font_size::SM, FontKind::Ui).ceil();
            let w = tw + space::LG * 2.0;
            x -= w;
            let on = i == o.import.source;
            let hot = self.onb_spot(cx, OnbHit::ImpSource(i), x, y, w, 26.0);
            self.quads.push_rrect_border(x, y, w, 26.0, quad::all(radius::MD), if on { th.bg_selected } else if hot { th.bg_active } else { th.bg_hover }, if on { th.border_focus } else { th.border }, 1.0);
            self.onb_text(&s.name, x + space::LG, y + 5.0, font_size::SM, if on { th.fg_text } else { th.fg_muted }, FontKind::Ui);
            self.onb_ring(cx, OnbHit::ImpSource(i), x, y, w, 26.0, radius::MD);
            x -= space::SM;
        }
    }

    fn import_rows(&mut self, o: &Onboarding, w: f32) -> Vec<Row> {
        let im = &o.import;
        let mut rows = Vec::new();
        let sub_w = w - 28.0;
        if im.phase != Phase::Choose {
            if im.phase == Phase::Running {
                let (done, all) = (im.installed.len(), im.installed.len() + im.installing.len());
                rows.push(Row { h: 44.0, kind: RowKind::Bar(format!("Installing extensions: {done} of {all}"), done as f32 / all.max(1) as f32) });
            }
            for (ok, text) in &im.report {
                rows.push(self.status_row(if *ok { Mark::Good } else { Mark::Warn }, text, "", None, w));
            }
            let names: Vec<(String, String)> = im.plan().map(|(_, p)| p.extensions.iter().map(|e| (e.id.to_ascii_lowercase(), e.title.clone())).collect()).unwrap_or_default();
            let mut ids: Vec<&String> = im.installed.keys().chain(im.installing.iter()).collect();
            ids.sort();
            if !ids.is_empty() {
                rows.push(Row { h: 36.0, kind: RowKind::Heading("EXTENSIONS".into(), None) });
            }
            for id in ids {
                let title = names.iter().find(|(i, _)| i == id).map_or(id.as_str(), |(_, t)| t);
                rows.push(match im.installed.get(id) {
                    None => self.status_row(Mark::Busy, title, "Installing…", None, w),
                    Some(Ok(())) => self.status_row(Mark::Good, title, "", None, w),
                    Some(Err(e)) => self.status_row(Mark::Warn, title, e, None, w),
                });
            }
            return rows;
        }
        let Some((_, plan)) = im.plan() else {
            let text = if im.found.is_none() { "Looking for other editors…" } else { "No VS Code, Cursor, Windsurf or VSCodium settings were found on this Mac." };
            rows.push(self.note_row(text, w));
            return rows;
        };
        // ---- Parts ----
        let part = |me: &mut Self, p: Part, title: String, sub: String, link: Option<(&'static str, OnbHit)>, enabled: bool| {
            let sub = me.wrap_ui(&sub, font_size::SM, sub_w - if link.is_some() { 110.0 } else { 0.0 });
            Row { h: 34.0 + sub.len() as f32 * 17.0, kind: RowKind::Tick { hit: OnbHit::ImpPart(p), on: im.parts.contains(&p) && enabled, enabled, title, sub, badge: None, link } }
        };
        if im.has(Part::Settings) {
            let (changes, same) = (&o.changes.0, o.changes.1);
            let mut sub = match (changes.len(), same) {
                (0, _) => "All the same as yours already.".to_string(),
                (n, 0) => format!("{n} {} yours.", if n == 1 { "changes one of" } else { "change" }),
                (n, s) => format!("{n} {}, {s} {} the same already.", if n == 1 { "is different" } else { "are different" }, if s == 1 { "is" } else { "are" }),
            };
            if !plan.ext_settings.is_empty() {
                sub.push_str(" Settings of your extensions come along with them.");
            }
            let link = if im.details { "Hide details" } else { "Show details" };
            rows.push(part(self, Part::Settings, "Settings".into(), sub, Some((link, OnbHit::ImpDetails)), true));
            if im.details {
                for (name, old, new) in changes {
                    rows.push(Row { h: 22.0, kind: RowKind::Change(name.clone(), old.clone(), new.clone()) });
                }
                if !plan.unmapped.is_empty() {
                    rows.push(self.note_row(&format!("No counterpart here: {}.", crate::vscode_import::some_of(&plan.unmapped, 12)), w));
                }
            }
        }
        if let Some((name, tp)) = &plan.theme {
            let (sub, ok) = match tp {
                ThemePlan::BuiltIn { exact: true, .. } => ("Built in.".to_string(), true),
                ThemePlan::BuiltIn { id, .. } => (format!("{} is the closest built-in theme.", crate::settings::THEMES.iter().find(|(t, _)| t == id).map_or(*id, |(_, l)| l.split(" (").next().unwrap_or(l))), true),
                ThemePlan::Extension { ext, .. } if im.missing(ext) && !o.here.contains(&ext.to_ascii_lowercase()) => (format!("Its extension, {ext}, is not on Open VSX."), false),
                ThemePlan::Extension { ext, .. } if o.here.contains(&ext.to_ascii_lowercase()) => ("Its extension is installed already.".to_string(), true),
                ThemePlan::Extension { ext, .. } => (format!("Installs {ext} for it."), true),
            };
            rows.push(part(self, Part::Theme, format!("Theme: {name}"), sub, None, ok));
        }
        if let Some((name, ext, _)) = &plan.icon_theme {
            let gone = im.missing(ext) && !o.here.contains(&ext.to_ascii_lowercase());
            let sub = if gone {
                format!("Its extension, {ext}, is not on Open VSX.")
            } else if o.here.contains(&ext.to_ascii_lowercase()) {
                "Its extension is installed already.".to_string()
            } else {
                format!("Installs {ext} for it.")
            };
            rows.push(part(self, Part::Icons, format!("File icons: {name}"), sub, None, !gone));
        }
        if plan.keybindings > 0 {
            rows.push(part(self, Part::Keys, "Keyboard shortcuts".into(), format!("{} of your own. ide_2 already uses VS Code's usual ones.", plan.keybindings), None, true));
        }
        if !plan.snippets.is_empty() {
            let langs: Vec<String> = plan.snippets.iter().map(|s| s.name.trim_end_matches(".json").trim_end_matches(".code-snippets").to_string()).collect();
            rows.push(part(self, Part::Snippets, "Snippets".into(), format!("{} in {}.", plan.snippet_count(), crate::vscode_import::some_of(&langs, 6)), None, true));
        }
        if let Some(t) = &plan.theme_unknown {
            rows.push(self.note_row(&format!("The theme {t} isn't in any installed extension, so it can't be brought over."), w));
        }
        for p in &plan.problems {
            rows.push(self.note_row(p, w));
        }
        // ---- Extensions ----
        if !plan.extensions.is_empty() {
            rows.push(Row { h: 40.0, kind: RowKind::Heading("EXTENSIONS".into(), Some(("Select all", OnbHit::ImpAll))) });
            rows.push(self.note_row("They are installed from Open VSX, which is asked whether it has them. The ones known to work here are ticked.", w));
        }
        for (i, e) in plan.extensions.iter().enumerate() {
            let id = e.id.to_ascii_lowercase();
            let here = o.here.contains(&id);
            let gone = im.missing(&e.id);
            let told = e.verdict.as_ref().is_some_and(|v| matches!(v.level, Level::BuiltIn | Level::Broken) && !v.note.is_empty());
            let mut sub = match &e.verdict {
                Some(v) if !v.note.is_empty() => v.note.clone(),
                _ => e.id.clone(),
            };
            if here {
                sub = "Installed already.".into();
            } else if gone {
                // What is built in, or why it can't work, says more.
                if !told {
                    sub = "Not on Open VSX, so it can't be installed here.".into();
                }
            } else if matches!(im.avail.get(&id), Some(Avail::Unknown)) {
                sub.push_str(" (Open VSX could not be reached.)");
            }
            let sub = self.wrap_ui(&sub, font_size::SM, sub_w - 120.0);
            let badge = e.verdict.as_ref().filter(|_| !gone || told).map(|v| v.level);
            rows.push(Row { h: 34.0 + sub.len() as f32 * 17.0, kind: RowKind::Tick { hit: OnbHit::ImpExt(i), on: im.exts.contains(&i), enabled: !here && !gone, title: e.title.clone(), sub, badge, link: None } });
        }
        rows
    }

    fn setup_rows(&mut self, o: &Onboarding, w: f32) -> Vec<Row> {
        let mut rows = Vec::new();
        let s = &o.setup;
        for (group, name) in [(Group::Essential, "ESSENTIALS".to_string()), (Group::Project, format!("USED IN {}", o.folder.as_deref().unwrap_or("THIS FOLDER").to_uppercase())), (Group::Other, "OPTIONAL".to_string())] {
            let mine: Vec<_> = s.rows.iter().filter(|r| r.group == group).collect();
            if mine.is_empty() {
                continue;
            }
            rows.push(Row { h: 34.0, kind: RowKind::Heading(name, None) });
            for r in mine {
                let title = r.id.title();
                let job = s.job.as_ref().filter(|(id, _)| *id == r.id);
                rows.push(match (&r.state, job) {
                    (_, Some((_, line))) => self.status_row(Mark::Busy, title, &first_of(line, 90), Some(("Stop", OnbHit::StopFix, true)), w),
                    (State::Checking, _) => self.status_row(Mark::Busy, title, "Looking…", None, w),
                    (State::Ok(v), _) => self.status_row(Mark::Good, title, v, None, w),
                    (State::Missing(why, fix), _) => {
                        let mut sub = why.clone();
                        if group != Group::Other || r.failed.is_some() {
                            sub = format!("{}. {}", sub.trim_end_matches('.'), r.id.why());
                        }
                        if let Some(f) = fix {
                            sub = format!("{sub}\n{}", f.explain());
                        }
                        if let Some(e) = &r.failed {
                            sub = format!("That did not work: {e}\n{sub}");
                        }
                        let button = fix.as_ref().map(|f| (f.label(), OnbHit::Fix(r.id), s.job.is_none()));
                        self.status_row(if group == Group::Other { Mark::None } else { Mark::Warn }, title, &sub, button, w)
                    }
                });
            }
        }
        rows
    }

    fn note_row(&mut self, text: &str, w: f32) -> Row {
        let lines = self.wrap_ui(text, font_size::SM, w);
        Row { h: lines.len() as f32 * 17.0 + 12.0, kind: RowKind::Note(lines) }
    }

    fn status_row(&mut self, mark: Mark, title: &str, sub: &str, button: Option<(&'static str, OnbHit, bool)>, w: f32) -> Row {
        let bw = button.map_or(0.0, |(l, ..)| self.onb_btn_w(l) + space::XL);
        let title = self.wrap_ui(title, font_size::MD, w - 28.0 - bw);
        let sub: Vec<String> = sub.lines().filter(|l| !l.trim().is_empty()).flat_map(|l| self.wrap_ui(l, font_size::SM, w - 28.0 - bw)).collect();
        let h = 16.0 + title.len() as f32 * 18.0 + sub.len() as f32 * 17.0;
        Row { h: h.max(if button.is_some() { BTN_H + 12.0 } else { 0.0 }), kind: RowKind::Status { mark, title, sub, button } }
    }

    fn draw_rows(&mut self, cx: &Cx, rows: &[Row], x: f32, y: f32, w: f32) {
        let th = self.theme;
        let mut y = y;
        for r in rows {
            let seen = cx.sees(y, r.h);
            match &r.kind {
                RowKind::Heading(text, link) => {
                    let ty = y + r.h - 24.0;
                    if seen {
                        self.section_label(x, ty, text);
                    }
                    if let Some((label, hit)) = link {
                        let lw = self.text.measure_width(label, font_size::SM, FontKind::Ui).ceil();
                        self.onb_link(cx, x + w - lw, ty - 1.0, label, font_size::SM, *hit);
                    }
                }
                RowKind::Note(lines) if seen => {
                    for (i, l) in lines.iter().enumerate() {
                        self.onb_text(l, x, y + 4.0 + i as f32 * 17.0, font_size::SM, th.fg_faint, FontKind::Ui);
                    }
                }
                RowKind::Change(name, old, new) if seen => {
                    let col = (w * 0.44).round();
                    let name = self.fit_ui(name, font_size::SM, col - 40.0);
                    self.onb_text(&name, x + 28.0, y + 2.0, font_size::SM, th.fg_muted, FontKind::Ui);
                    let mut vx = x + col;
                    if !old.is_empty() {
                        let old = self.fit_ui(old, font_size::SM, w * 0.2);
                        vx += self.onb_text(&old, vx, y + 2.0, font_size::SM, th.fg_faint, FontKind::Ui) + 8.0;
                        vx += self.onb_text("→", vx, y + 2.0, font_size::SM, th.fg_faint, FontKind::Ui) + 8.0;
                    }
                    let new = self.fit_ui(new, font_size::SM, (x + w - vx).max(30.0));
                    self.onb_text(&new, vx, y + 2.0, font_size::SM, th.fg_text, FontKind::Ui);
                }
                RowKind::Bar(text, part) if seen => {
                    self.onb_text(text, x, y + 4.0, font_size::SM, th.fg_muted, FontKind::Ui);
                    self.onb_bar(x, y + 26.0, w, Some(*part));
                }
                RowKind::Tick { hit, on, enabled, title, sub, badge, link } => {
                    let hot = *enabled && self.onb_spot(cx, *hit, x - 8.0, y, w + 16.0, r.h - 2.0);
                    if seen {
                        if hot {
                            self.quads.push_rrect(x - 8.0, y, w + 16.0, r.h - 2.0, quad::all(radius::MD), th.bg_hover);
                        }
                        self.onb_check(x, y + 7.0, *on, *enabled);
                        let bw = badge.map_or(0.0, |b| self.compat_badge(x + w, y + 7.0, b, false) + space::MD);
                        let title = self.fit_ui(title, font_size::MD, w - 28.0 - bw - if link.is_some() { 100.0 } else { 0.0 });
                        self.onb_text(&title, x + 28.0, y + 5.0, font_size::MD, if *enabled { th.fg_text } else { th.fg_faint }, FontKind::UiMedium);
                        for (i, l) in sub.iter().enumerate() {
                            self.onb_text(l, x + 28.0, y + 25.0 + i as f32 * 17.0, font_size::SM, if *enabled { th.fg_muted } else { th.fg_faint }, FontKind::Ui);
                        }
                        self.onb_ring(cx, *hit, x - 6.0, y + 2.0, w + 12.0, r.h - 6.0, radius::MD);
                    }
                    if let Some((label, hit)) = link {
                        let lw = self.text.measure_width(label, font_size::SM, FontKind::Ui).ceil();
                        self.onb_link(cx, x + w - lw, y + 7.0, label, font_size::SM, *hit);
                    }
                }
                RowKind::Status { mark, title, sub, button } => {
                    if seen {
                        let (icon, color) = match mark {
                            Mark::Good => (icons::CHECK_CIRCLE, th.git_added),
                            Mark::Warn => (icons::ALERT_TRIANGLE, th.warning),
                            Mark::Busy => (icons::SYNC, th.fg_muted),
                            Mark::None => (icons::MINUS, th.fg_faint),
                        };
                        self.draw_icon(icon, x + 8.0, y + 15.0, 16.0, color);
                        let mut ty = y + 6.0;
                        for l in title {
                            self.onb_text(l, x + 28.0, ty, font_size::MD, th.fg_text, if sub.is_empty() { FontKind::Ui } else { FontKind::UiMedium });
                            ty += 18.0;
                        }
                        for l in sub {
                            self.onb_text(l, x + 28.0, ty + 1.0, font_size::SM, th.fg_muted, FontKind::Ui);
                            ty += 17.0;
                        }
                    }
                    if let Some((label, hit, enabled)) = button {
                        let bw = self.onb_btn_w(label);
                        self.onb_btn(cx, x + w - bw, y + 6.0, label, false, *enabled, *hit);
                    }
                }
                _ => {}
            }
            y += r.h;
        }
    }

    /// Under the explorer's header when no folder is open.
    pub(super) fn draw_no_folder(&mut self, sx: f32, y: f32, mouse: Option<(f32, f32)>) {
        let th = self.theme;
        let x = sx + space::LG;
        let w = self.sidebar_w - x - space::LG;
        if w < 60.0 {
            return;
        }
        let y = self.onb_para("No folder is open.", x, y + space::MD, w, font_size::MD, th.fg_muted) + space::MD;
        for (i, (label, hit, primary)) in [("Open Folder", OnbHit::OpenFolder, true), ("Clone Repository", OnbHit::Clone, false)].into_iter().enumerate() {
            let by = y + i as f32 * (BTN_H + space::MD);
            let hot = mouse.is_some_and(|(mx, my)| mx >= x && mx < x + w && my >= by && my < by + BTN_H);
            let fg = if primary {
                self.raised(x, by, w, BTN_H, quad::all(radius::SM), if hot { mix(th.accent, th.fg_text, 0.14) } else { th.accent });
                on_accent(th.accent, th.bg_editor)
            } else {
                self.quads.push_rrect_border(x, by, w, BTN_H, quad::all(radius::SM), if hot { th.bg_active } else { th.bg_hover }, th.border, 1.0);
                th.fg_text
            };
            let label = self.fit_ui(label, font_size::MD, w - space::MD);
            let tw = self.text.measure_width(&label, font_size::MD, FontKind::Ui);
            self.onb_text(&label, (x + (w - tw) * 0.5).round(), by + 5.0, font_size::MD, fg, FontKind::Ui);
            self.push_zone(x, by, w, BTN_H, OverlayHit::Onb(hit));
        }
    }
}

/// The start of a program's output line.
fn first_of(line: &str, n: usize) -> String {
    let t: String = line.trim().chars().take(n).collect();
    if t.is_empty() { "Working…".into() } else { t }
}

/// One row of a sheet's list, with its height.
struct Row {
    h: f32,
    kind: RowKind,
}

#[derive(Clone, Copy)]
enum Mark {
    Good,
    Warn,
    Busy,
    None,
}

enum RowKind {
    Heading(String, Option<(&'static str, OnbHit)>),
    Note(Vec<String>),
    /// A setting: name, old value, new value.
    Change(String, String, String),
    Bar(String, f32),
    Tick { hit: OnbHit, on: bool, enabled: bool, title: String, sub: Vec<String>, badge: Option<Level>, link: Option<(&'static str, OnbHit)> },
    Status { mark: Mark, title: Vec<String>, sub: Vec<String>, button: Option<(&'static str, OnbHit, bool)> },
}
