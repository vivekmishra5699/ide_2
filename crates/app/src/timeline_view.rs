//! Drawing for the Timeline: the strip in the bottom panel (lanes of
//! event markers on a time axis, the playhead, the detail pane), its status
//! bar chip, the hover card and the restore confirmation. A child module
//! of `renderer`, like `ext_view.rs`.

use super::*;
use crate::timeline::{self as tl, Timeline, TlHit, What};

const TOOLBAR_H: f32 = 30.0;
const GUTTER_W: f32 = 92.0;
const AXIS_H: f32 = 22.0;
const MARKER: f32 = 20.0;
const ROW_H: f32 = 21.0;
const LANES: [(&str, icons::Icon); 4] = [("FILES", icons::FILE), ("CLAUDE", icons::SPARKLE), ("RUNS", icons::TERMINAL), ("GIT", icons::GIT_BRANCH)];

/// The strip's layout from the last frame, for input handling.
#[derive(Default)]
pub(super) struct TlCache {
    /// `(x0, y0, x1, y1)`: the area markers are drawn in (lanes + axis).
    axis: Option<(f32, f32, f32, f32)>,
    frame: u64,
    /// Marker under the pointer: anchor `(x, y)` and the events it stands for.
    hover: Option<(f32, f32, usize, usize)>,
}

fn rgb(r: u8, g: u8, b: u8) -> [f32; 4] {
    [r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0, 1.0]
}

fn alpha(c: [f32; 4], a: f32) -> [f32; 4] {
    [c[0], c[1], c[2], c[3] * a]
}

/// Colour and icon of an event.
fn look(ev: &tl::Event) -> ([f32; 4], icons::Icon) {
    let pass = rgb(0x3f, 0xb9, 0x50);
    let fail = rgb(0xf8, 0x51, 0x49);
    match ev.kind {
        tl::Kind::Save => (rgb(0x58, 0xa6, 0xff), icons::SAVE),
        tl::Kind::External => (rgb(0xd2, 0x99, 0x22), icons::LINK_EXTERNAL),
        tl::Kind::Restore => (rgb(0x39, 0xc5, 0xcf), icons::HISTORY),
        tl::Kind::Claude => (rgb(0xd9, 0x77, 0x57), icons::SPARKLE),
        tl::Kind::Terminal => match ev.status {
            tl::Status::Failed(_) => (fail, icons::TERMINAL),
            _ => (rgb(0x8d, 0x96, 0xa0), icons::TERMINAL),
        },
        tl::Kind::Task | tl::Kind::Test => {
            let test = ev.kind == tl::Kind::Test;
            match ev.status {
                tl::Status::Ok => (pass, if test { icons::CHECK_CIRCLE } else { icons::PLAY }),
                tl::Status::Failed(_) => (fail, if test { icons::ERROR } else { icons::PLAY }),
                tl::Status::Running => (rgb(0x56, 0xb6, 0xc2), icons::PLAY),
                tl::Status::None => (rgb(0x8d, 0x96, 0xa0), icons::PLAY),
            }
        }
        tl::Kind::Debug => (rgb(0xbc, 0x8c, 0xff), icons::BUG),
        tl::Kind::Git => {
            let l = ev.label.to_ascii_lowercase();
            let icon = if l.contains("switched") || l.contains("branch") {
                icons::GIT_BRANCH
            } else if l.contains("discard") {
                icons::DISCARD
            } else if l.contains("stash") || l.contains("popped") || l.contains("applied") {
                icons::PACKAGE
            } else if l.contains("pull") || l.contains("sync") {
                icons::REPO_PULL
            } else {
                icons::GIT_COMMIT
            };
            (rgb(0xdb, 0x61, 0xa2), icon)
        }
    }
}

fn status_text(ev: &tl::Event) -> String {
    match (ev.kind, ev.status) {
        (_, tl::Status::Running) => "running".into(),
        (tl::Kind::Terminal | tl::Kind::Task | tl::Kind::Test, tl::Status::Ok) => "exit 0".into(),
        (tl::Kind::Test, tl::Status::Failed(c)) if c >= 0 => format!("failed (exit {c})"),
        (_, tl::Status::Failed(c)) if c >= 0 => format!("exit {c}"),
        (_, tl::Status::Failed(_)) => "failed".into(),
        (tl::Kind::Terminal | tl::Kind::Task | tl::Kind::Test, tl::Status::None) if ev.end.is_some() => "exit status unknown".into(),
        _ => String::new(),
    }
}

/// Tick spacing for a visible span: about one label per 100 px.
fn tick_step(span_ms: i64, width: f32) -> i64 {
    const STEPS: [i64; 20] = [
        1_000, 2_000, 5_000, 10_000, 15_000, 30_000, 60_000, 120_000, 300_000, 600_000, 900_000, 1_800_000, 3_600_000, 7_200_000, 10_800_000, 21_600_000, 43_200_000, 86_400_000, 172_800_000,
        604_800_000,
    ];
    let per_px = span_ms as f64 / width.max(1.0) as f64;
    STEPS.iter().copied().find(|s| *s as f64 / per_px >= 100.0).unwrap_or(604_800_000)
}

impl Renderer {
    /// Left and right edge of the time axis drawn last frame.
    pub fn timeline_axis(&self) -> Option<(f32, f32)> {
        self.tl.axis.filter(|_| self.tl.frame == self.frame).map(|(x0, _, x1, _)| (x0, x1))
    }

    /// The point is over the lanes / axis (where the wheel zooms).
    pub fn timeline_over_axis(&self, x: f32, y: f32) -> bool {
        self.tl.axis.filter(|_| self.tl.frame == self.frame).is_some_and(|(x0, y0, x1, y1)| x >= x0 - GUTTER_W && x < x1 && y >= y0 && y < y1)
    }

    /// `text` cut with an ellipsis to fit `max_w` (binary search: labels
    /// here can be long prompts).
    fn tl_fit(&mut self, text: &str, size: f32, kind: FontKind, max_w: f32) -> String {
        if self.text.measure_width(text, size, kind) <= max_w {
            return text.to_string();
        }
        let chars: Vec<char> = text.chars().collect();
        let (mut lo, mut hi) = (0usize, chars.len());
        while lo < hi {
            let mid = (lo + hi + 1) / 2;
            let cand: String = chars[..mid].iter().collect::<String>() + "…";
            if self.text.measure_width(&cand, size, kind) <= max_w {
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        chars[..lo].iter().collect::<String>() + "…"
    }

    /// A small raised text button; returns its width.
    fn tl_button(&mut self, x: f32, y: f32, label: &str, icon: Option<icons::Icon>, primary: bool, hit: TlHit, mouse: Option<(f32, f32)>) -> f32 {
        let th = self.theme;
        let h = 22.0;
        let tw = self.text.measure_width(label, font_size::SM, FontKind::UiMedium);
        let w = (tw + space::MD * 2.0 + if icon.is_some() { 16.0 + space::XS } else { 0.0 }).round();
        let hot = mouse.is_some_and(|(mx, my)| mx >= x && mx < x + w && my >= y && my < y + h);
        let fill = if primary {
            if hot { mix(th.accent, [1.0, 1.0, 1.0, 1.0], 0.12) } else { th.accent }
        } else if hot {
            mix(th.bg_overlay, th.fg_text, 0.10)
        } else {
            th.bg_overlay
        };
        if !primary {
            self.quads.push_rrect_border(x, y, w, h, quad::all(radius::SM), fill, th.border_strong, 1.0);
            self.quads.push_rect(x + radius::SM, y + 1.0, w - radius::SM * 2.0, 1.0, th.highlight());
        } else {
            self.raised(x, y, w, h, quad::all(radius::SM), fill);
        }
        let fg = if primary { rgb(0x01, 0x04, 0x09) } else { th.fg_text };
        let mut tx = x + space::MD;
        if let Some(ic) = icon {
            self.draw_icon(ic, tx + 8.0, y + h * 0.5, 16.0, fg);
            tx += 16.0 + space::XS;
        }
        self.text.draw_text_kind(&self.queue, label, tx, y + 3.0, font_size::SM, fg, FontKind::UiMedium);
        self.push_zone(x, y, w, h, OverlayHit::Timeline(hit));
        w
    }

    /// A square icon button (22 px); returns its width.
    fn tl_icon_button(&mut self, x: f32, y: f32, icon: icons::Icon, hit: TlHit, mouse: Option<(f32, f32)>) -> f32 {
        let th = self.theme;
        let s = 22.0;
        let hot = mouse.is_some_and(|(mx, my)| mx >= x && mx < x + s && my >= y && my < y + s);
        if hot {
            self.quads.push_rrect(x, y, s, s, quad::all(radius::SM), th.bg_active);
        }
        self.draw_icon(icon, x + s * 0.5, y + s * 0.5, 16.0, if hot { th.fg_text } else { th.fg_muted });
        self.push_zone(x, y, s, s, OverlayHit::Timeline(hit));
        s
    }

    /// The Timeline tab of the bottom panel.
    pub(super) fn draw_timeline(&mut self, x: f32, y: f32, w: f32, h: f32, t: &Timeline, mouse: Option<(f32, f32)>) {
        let th = self.theme;
        let now = tl::now_ms();
        self.tl.frame = self.frame;
        self.tl.hover = None;
        self.tl.axis = None;
        let outer_clip = self.text.clip_x;
        self.text.clip_x = Some((x, x + w));

        // ---- Toolbar ----
        self.quads.push_rect(x, y, w, TOOLBAR_H, mix(th.bg_terminal, th.fg_text, 0.03));
        self.quads.push_rect(x, y + TOOLBAR_H - 1.0, w, 1.0, th.border);
        let ty = y + 4.0;
        let mut rx = x + w - space::MD;
        // Right: zoom, fit, now.
        rx -= 22.0;
        self.tl_icon_button(rx, ty, icons::ZOOM_IN, TlHit::ZoomIn, mouse);
        rx -= 22.0 + space::XXS;
        self.tl_icon_button(rx, ty, icons::ZOOM_OUT, TlHit::ZoomOut, mouse);
        let fw = self.text.measure_width("Fit", font_size::SM, FontKind::UiMedium) + space::MD * 2.0;
        rx -= fw.round() + space::XS;
        self.tl_button(rx, ty, "Fit", None, false, TlHit::Fit, mouse);
        let span_label = {
            let s = t.span / 1000;
            if s < 120 { format!("{s} s") } else if s < 7200 { format!("{} min", s / 60) } else if s < 172_800 { format!("{} h", s / 3600) } else { format!("{} days", s / 86_400) }
        };
        let sw = self.text.measure_width(&span_label, font_size::SM, FontKind::Ui);
        rx -= sw + space::MD;
        self.text.draw_text_kind(&self.queue, &span_label, rx, ty + 3.0, font_size::SM, th.fg_faint, FontKind::Ui);
        // Left: where the playhead is and what differs.
        let mut lx = x + space::MD;
        self.draw_icon(icons::HISTORY, lx + 8.0, ty + 11.0, 16.0, if t.playhead.is_some() { th.accent } else { th.fg_muted });
        lx += 16.0 + space::SM;
        match t.playhead {
            None => {
                let hint = if t.disabled {
                    "Timeline recording is off (Settings → Files → Timeline)".to_string()
                } else if t.events.is_empty() {
                    "Timeline — nothing recorded yet".to_string()
                } else {
                    "Now · drag on the timeline (or click a marker) to see the workspace at that moment".to_string()
                };
                let shown = self.tl_fit(&hint, font_size::SM, FontKind::Ui, (rx - lx - space::LG).max(10.0));
                self.text.draw_text_kind(&self.queue, &shown, lx, ty + 3.0, font_size::SM, th.fg_muted, FontKind::Ui);
            }
            Some(ts) => {
                let when = tl::fmt_when(ts, now);
                // Just before / after the selected event reads better than
                // two identical clock times.
                let edge = t.selected_meta().and_then(|m| {
                    if ts == Timeline::before_ts(m) {
                        Some("just before")
                    } else if ts == Timeline::after_ts(m) {
                        Some("just after")
                    } else {
                        None
                    }
                });
                let n = t.preview.as_ref().map(|p| p.rows.len());
                let diff = match n {
                    None => "…".to_string(),
                    Some(0) => "same as now".to_string(),
                    Some(1) => "1 file differs from now".to_string(),
                    Some(n) => format!("{n} files differ from now"),
                };
                // The buttons keep their room; the text gives way.
                let button_w = |r: &mut Self, l: &str| r.text.measure_width(l, font_size::SM, FontKind::UiMedium) + space::MD * 2.0 + 16.0 + space::XS + space::SM;
                let reserve = if n.unwrap_or(0) > 0 { button_w(self, "Restore…") } else { 0.0 } + button_w(self, "Back to now");
                let room = (rx - lx - reserve - space::LG).max(40.0);
                let full = match edge {
                    Some(e) => format!("Viewing {when}, {e} the selected event"),
                    None => format!("Viewing {when}"),
                };
                let full_w = self.text.measure_width(&full, font_size::SM, FontKind::UiMedium);
                let diff_w = self.text.measure_width(&diff, font_size::SM, FontKind::Ui);
                let label = if full_w + space::MD + diff_w <= room { full } else { format!("Viewing {when}") };
                let label = self.tl_fit(&label, font_size::SM, FontKind::UiMedium, room);
                self.text.draw_text_kind(&self.queue, &label, lx, ty + 3.0, font_size::SM, th.fg_text, FontKind::UiMedium);
                let used = self.text.measure_width(&label, font_size::SM, FontKind::UiMedium) + space::MD;
                if used + diff_w <= room {
                    self.text.draw_text_kind(&self.queue, &diff, lx + used, ty + 3.0, font_size::SM, th.fg_muted, FontKind::Ui);
                    lx += used + diff_w + space::LG;
                } else {
                    lx += used + space::XS;
                }
                if n.unwrap_or(0) > 0 {
                    // The long label when there is room for it.
                    let label = if lx + button_w(self, "Restore workspace to here…") + 110.0 < rx { "Restore workspace to here…" } else { "Restore…" };
                    if lx + button_w(self, label) < rx {
                        lx += self.tl_button(lx, ty, label, Some(icons::HISTORY), true, TlHit::RestoreAll, mouse) + space::SM;
                    }
                }
                if lx + 110.0 < rx {
                    self.tl_button(lx, ty, "Back to now", Some(icons::ARROW_RIGHT), false, TlHit::Now, mouse);
                }
            }
        }

        // ---- Body: lanes and axis on the left, details on the right ----
        let body_y = y + TOOLBAR_H;
        let body_h = (h - TOOLBAR_H).max(0.0);
        let detail_w = if w >= 600.0 { (w * 0.36).clamp(250.0, 440.0).round() } else { 0.0 };
        let lanes_x = x + GUTTER_W;
        let axis_x0 = lanes_x + 14.0;
        let axis_x1 = x + w - detail_w - 18.0;
        let lane_h = ((body_h - AXIS_H - 8.0) / 4.0).floor().clamp(18.0, 44.0);
        let lanes_y = body_y + 4.0;
        let axis_y = lanes_y + lane_h * 4.0;
        let (start, end) = t.view(now);
        let span = (end - start).max(1) as f64;
        let xs = |ts: i64| -> f32 { (axis_x0 as f64 + (ts - start) as f64 / span * (axis_x1 - axis_x0) as f64).round() as f32 };
        self.tl.axis = Some((axis_x0, lanes_y, axis_x1, axis_y + AXIS_H));
        // Pressing anywhere on the lanes puts the playhead there.
        self.push_zone(lanes_x, lanes_y, axis_x1 - lanes_x + 10.0, axis_y + AXIS_H - lanes_y, OverlayHit::Timeline(TlHit::Axis));

        // Lane stripes and labels.
        for (i, (name, icon)) in LANES.iter().enumerate() {
            let ly = lanes_y + i as f32 * lane_h;
            if i % 2 == 0 {
                self.quads.push_rect(lanes_x, ly, axis_x1 + 10.0 - lanes_x, lane_h, alpha(th.fg_text, 0.025));
            }
            self.draw_icon(*icon, x + space::LG + 8.0, ly + lane_h * 0.5, 16.0, th.fg_faint);
            self.text.draw_text_kind(&self.queue, name, x + space::LG + 16.0 + space::SM, ly + (lane_h - 14.0) * 0.5, font_size::XS, th.fg_faint, FontKind::UiBold);
        }
        self.quads.push_rect(lanes_x, lanes_y, 1.0, axis_y - lanes_y, th.border);

        // Where the playhead's time label will sit (tick labels make room).
        let pill = t.playhead.map(|ts| {
            let px = xs(ts);
            let lw = self.text.measure_width(&tl::fmt_clock(ts, true), font_size::XS, FontKind::UiBold) + space::MD * 2.0;
            let lx0 = (px - lw * 0.5).clamp(lanes_x + 2.0, axis_x1 + 8.0 - lw).round();
            (lx0, lx0 + lw.round())
        });
        // Ticks, grid and day boundaries.
        let step = tick_step(end - start, axis_x1 - axis_x0);
        let off = tl::local(start).offset * 1000;
        let mut tick = ((start + off).div_euclid(step) + 1) * step - off;
        let mut last_label_r = f32::MIN;
        self.quads.push_rect(lanes_x, axis_y, axis_x1 + 10.0 - lanes_x, 1.0, th.border);
        while tick < end {
            let tx = xs(tick);
            let is_midnight = tl::midnight(tick) == tick;
            self.quads.push_rect(tx, lanes_y, 1.0, axis_y - lanes_y, if is_midnight { alpha(th.fg_muted, 0.35) } else { alpha(th.border, 0.9) });
            self.quads.push_rect(tx, axis_y, 1.0, 4.0, th.fg_faint);
            let label = if step >= 86_400_000 || is_midnight { tl::fmt_day(tick, now) } else { tl::fmt_clock(tick, step < 60_000) };
            let lw = self.text.measure_width(&label, font_size::XS, FontKind::Ui);
            let lx0 = (tx - lw * 0.5).round();
            let under_pill = pill.is_some_and(|(a, b)| lx0 < b + 4.0 && lx0 + lw > a - 4.0);
            if !under_pill && lx0 > last_label_r + 8.0 && lx0 > lanes_x && lx0 + lw < axis_x1 + 10.0 {
                self.text.draw_text_kind(&self.queue, &label, lx0, axis_y + 5.0, font_size::XS, if is_midnight { th.fg_muted } else { th.fg_faint }, if is_midnight { FontKind::UiMedium } else { FontKind::Ui });
                last_label_r = lx0 + lw;
            }
            tick += step;
        }
        // "now".
        let now_x = xs(now);
        if now_x >= axis_x0 && now_x <= axis_x1 + 10.0 {
            self.quads.push_rect(now_x, lanes_y, 1.0, axis_y - lanes_y + 4.0, alpha(th.fg_text, 0.45));
        }

        // ---- Markers ----
        let mut hover: Option<(f32, f32, usize, usize)> = None;
        let selected = t.selected;
        for lane in 0..4 {
            let cy = (lanes_y + lane as f32 * lane_h + lane_h * 0.5).round();
            // Spans first (Claude turns, tasks, debug sessions).
            for m in t.events.iter().filter(|m| m.ev.kind.lane() == lane && matches!(m.ev.kind, tl::Kind::Claude | tl::Kind::Terminal | tl::Kind::Task | tl::Kind::Test | tl::Kind::Debug)) {
                let end_ts = match m.ev.status {
                    tl::Status::Running => Some(now),
                    _ => m.ev.end.or_else(|| m.changes.iter().map(|c| c.ts).max()),
                };
                let Some(e) = end_ts.filter(|&e| e > m.ev.ts) else { continue };
                let (a, b) = (xs(m.ev.ts).max(axis_x0 - 6.0), xs(e).min(axis_x1 + 6.0));
                if b - a >= MARKER + 4.0 && b > axis_x0 - 6.0 && a < axis_x1 + 6.0 {
                    let (c, _) = look(&m.ev);
                    self.quads.push_rrect(a, cy - 2.0, b - a, 4.0, quad::all(2.0), alpha(c, 0.45));
                }
            }
            // Markers, grouped when they would overlap.
            let items: Vec<(usize, f32)> = t.events.iter().enumerate().filter(|(_, m)| m.ev.kind.lane() == lane).map(|(i, m)| (i, xs(m.ev.ts))).filter(|(_, mx)| *mx >= axis_x0 - MARKER && *mx <= axis_x1 + MARKER).collect();
            let mut groups: Vec<Vec<(usize, f32)>> = Vec::new();
            for it in items {
                match groups.last_mut() {
                    Some(g) if it.1 - g.last().map(|l| l.1).unwrap_or(f32::MIN) < MARKER + 3.0 => g.push(it),
                    _ => groups.push(vec![it]),
                }
            }
            for g in groups {
                let (first, last) = (g[0].0, g[g.len() - 1].0);
                let mx = (g.iter().map(|i| i.1).sum::<f32>() / g.len() as f32).round();
                let hot = mouse.is_some_and(|(px, py)| (px - mx).abs() <= MARKER * 0.5 + 2.0 && (py - cy).abs() <= MARKER * 0.5 + 2.0);
                if hot {
                    hover = Some((mx, cy - MARKER * 0.5, first, last));
                }
                if g.len() == 1 {
                    let m = &t.events[first];
                    let (c, icon) = look(&m.ev);
                    let is_sel = selected == Some(m.ev.id);
                    let r = MARKER * 0.5;
                    if is_sel {
                        self.quads.push_shadow(mx - r - 3.0, cy - r - 3.0, MARKER + 6.0, MARKER + 6.0, quad::all(r + 3.0), 6.0, 0.0, alpha(th.accent, 0.55));
                    }
                    self.quads.push_shadow(mx - r, cy - r + 1.0, MARKER, MARKER, quad::all(r), 4.0, 0.0, th.shadow);
                    let fill = if hot || is_sel { mix(th.bg_overlay, c, 0.28) } else { mix(th.bg_terminal, c, 0.14) };
                    self.quads.push_rrect_border(mx - r, cy - r, MARKER, MARKER, quad::all(r), fill, if is_sel { th.accent } else { alpha(c, 0.9) }, if is_sel { 2.0 } else { 1.0 });
                    self.draw_icon(icon, mx, cy, 16.0, c);
                    self.push_zone(mx - r - 2.0, cy - r - 2.0, MARKER + 4.0, MARKER + 4.0, OverlayHit::Timeline(TlHit::Marker(first as u32)));
                } else {
                    let label = g.len().to_string();
                    let lw = self.text.measure_width(&label, font_size::XS, FontKind::UiBold);
                    let pw = (lw + 16.0 + space::SM * 2.0 + space::XXS).max(MARKER + 8.0).round();
                    let (c, icon) = look(&t.events[last].ev);
                    let px = (mx - pw * 0.5).round();
                    self.quads.push_shadow(px, cy - MARKER * 0.5 + 1.0, pw, MARKER, quad::all(MARKER * 0.5), 4.0, 0.0, th.shadow);
                    let fill = if hot { mix(th.bg_overlay, c, 0.28) } else { mix(th.bg_terminal, c, 0.14) };
                    self.quads.push_rrect_border(px, cy - MARKER * 0.5, pw, MARKER, quad::all(MARKER * 0.5), fill, alpha(c, 0.9), 1.0);
                    self.draw_icon(icon, px + space::SM + 7.0, cy, 16.0, c);
                    self.text.draw_text_kind(&self.queue, &label, px + space::SM + 16.0, cy - 8.0, font_size::XS, th.fg_text, FontKind::UiBold);
                    self.push_zone(px - 2.0, cy - MARKER * 0.5 - 2.0, pw + 4.0, MARKER + 4.0, OverlayHit::Timeline(TlHit::Cluster(first as u32, last as u32)));
                }
            }
        }
        self.tl.hover = hover;

        // ---- Playhead ----
        if let Some(ts) = t.playhead {
            let px = xs(ts);
            if px >= axis_x0 - 1.0 && px <= axis_x1 + 10.0 {
                // What comes after the playhead hasn't happened yet, as
                // far as the preview goes.
                let shade_r = (axis_x1 + 10.0).min(x + w - detail_w);
                if shade_r > px + 1.0 {
                    self.quads.push_rect(px + 1.0, lanes_y, shade_r - px - 1.0, axis_y - lanes_y, [0.0, 0.0, 0.0, if th.is_light { 0.10 } else { 0.38 }]);
                }
                self.quads.push_rect(px - 1.0, lanes_y, 2.0, axis_y - lanes_y + 2.0, th.accent);
                // Knob at the top.
                self.quads.push_shadow(px - 6.0, lanes_y - 2.0, 12.0, 10.0, quad::all(3.0), 4.0, 0.0, th.shadow);
                self.quads.push_rrect(px - 6.0, lanes_y - 3.0, 12.0, 9.0, quad::all(3.0), th.accent);
                // Its time, on the axis.
                let label = tl::fmt_clock(ts, true);
                let lw = self.text.measure_width(&label, font_size::XS, FontKind::UiBold) + space::MD * 2.0;
                let lx0 = (px - lw * 0.5).clamp(lanes_x + 2.0, axis_x1 + 8.0 - lw).round();
                self.raised(lx0, axis_y + 2.0, lw.round(), 17.0, quad::all(radius::SM), th.accent);
                self.text.draw_text_kind(&self.queue, &label, lx0 + space::MD, axis_y + 3.0, font_size::XS, rgb(0x01, 0x04, 0x09), FontKind::UiBold);
            }
        }

        // ---- Empty state ----
        if t.events.is_empty() {
            let cx0 = lanes_x + space::XL;
            let cw = (axis_x1 - cx0 - space::XL).max(120.0);
            let card_h = (lane_h * 4.0 - 16.0).max(60.0);
            let cy0 = lanes_y + 8.0;
            self.surface(cx0, cy0, cw, card_h, radius::MD, elevation::LOW);
            let mut yy = cy0 + space::MD;
            let title = if t.disabled { "Timeline recording is off" } else { "The Timeline records everything that happens in this folder" };
            // A narrow panel (browser and Claude open beside it): cut short.
            let title = self.tl_fit(title, font_size::MD, FontKind::UiBold, cw - space::LG * 2.0);
            self.text.draw_text_kind(&self.queue, &title, cx0 + space::LG, yy, font_size::MD, th.fg_text, FontKind::UiBold);
            yy += 20.0;
            let body = if t.disabled {
                "Turn it on in Settings → Files → Timeline. It records saves, Claude's edits, outside changes, commands, tasks, debug sessions and git operations.".to_string()
            } else {
                "Saves, Claude's edits (one marker per prompt), changes made outside the editor, terminal commands with their exit status, tasks and tests, debug sessions and git operations — in order. Drag the playhead back to see the workspace at any moment, then restore one file or everything. Save a file or ask Claude for a change to begin.".to_string()
            };
            for line in self.wrap_ui(&body, font_size::SM, cw - space::LG * 2.0) {
                if yy + 16.0 > cy0 + card_h - 16.0 {
                    break;
                }
                self.text.draw_text_kind(&self.queue, &line, cx0 + space::LG, yy, font_size::SM, th.fg_muted, FontKind::Ui);
                yy += 16.0;
            }
            if !t.disabled {
                let status = match t.baseline {
                    Some((n, s)) if s > 0 => format!("Workspace snapshot ready: {} files ({s} too big or binary, not covered)", n - s),
                    Some((n, _)) => format!("Workspace snapshot ready: {n} files can be restored to how they were when the folder opened"),
                    None => "Taking a snapshot of the workspace so the first change of every file can be undone…".to_string(),
                };
                let shown = self.tl_fit(&status, font_size::XS, FontKind::Ui, cw - space::LG * 2.0);
                self.text.draw_text_kind(&self.queue, &shown, cx0 + space::LG, cy0 + card_h - 18.0, font_size::XS, th.fg_faint, FontKind::Ui);
            }
        }

        // ---- Detail pane ----
        if detail_w > 0.0 {
            self.draw_timeline_details(x + w - detail_w, body_y, detail_w, body_h, t, mouse);
        }
        self.text.clip_x = outer_clip;
    }

    /// The right-hand pane: the selected event and its files, then what
    /// differs at the playhead.
    fn draw_timeline_details(&mut self, x: f32, y: f32, w: f32, h: f32, t: &Timeline, mouse: Option<(f32, f32)>) {
        let th = self.theme;
        let now = tl::now_ms();
        let bg = mix(th.bg_terminal, th.fg_text, 0.035);
        self.quads.push_rect(x, y, w, h, bg);
        self.quads.push_rect(x, y, 1.0, h, th.border);
        self.edge_shadow(x, y, h, 1, 6.0);
        self.text.clip_x = Some((x, x + w - space::SM));
        let pad = space::LG;
        let mut yy = y + space::SM;
        let bottom = y + h - space::XS;
        let row_hot = |ry: f32| mouse.is_some_and(|(mx, my)| mx >= x && mx < x + w && my >= ry && my < ry + ROW_H);

        // The selected event.
        if let Some(m) = t.selected_meta() {
            let (c, icon) = look(&m.ev);
            self.draw_icon(icon, x + pad + 8.0, yy + 10.0, 16.0, c);
            let label = self.tl_fit(&m.ev.label, font_size::MD, FontKind::UiMedium, w - pad * 2.0 - 24.0);
            self.text.draw_text_kind(&self.queue, &label, x + pad + 16.0 + space::SM, yy + 2.0, font_size::MD, th.fg_text, FontKind::UiMedium);
            yy += 22.0;
            let mut meta = vec![tl::fmt_when(m.ev.ts, now), m.ev.kind.name().to_string()];
            let st = status_text(&m.ev);
            if !st.is_empty() {
                meta.push(st);
            }
            if let Some(e) = m.ev.end.filter(|e| *e > m.ev.ts) {
                meta.push(tl::fmt_duration(e - m.ev.ts));
            }
            let files = Timeline::event_files(m);
            meta.push(match files.len() {
                0 => "no file changes".into(),
                1 => "1 file".into(),
                n => format!("{n} files"),
            });
            let meta = meta.join(" · ");
            // Before / After on the right of the meta line.
            let bw = self.text.measure_width("After", font_size::SM, FontKind::UiMedium) + space::MD * 2.0 + 20.0;
            let bw2 = self.text.measure_width("Before", font_size::SM, FontKind::UiMedium) + space::MD * 2.0 + 20.0;
            let buttons_x = x + w - pad - bw - bw2 - space::XS;
            let shown = self.tl_fit(&meta, font_size::SM, FontKind::Ui, buttons_x - x - pad - space::SM);
            self.text.draw_text_kind(&self.queue, &shown, x + pad, yy + 3.0, font_size::SM, th.fg_muted, FontKind::Ui);
            let w1 = self.tl_button(buttons_x, yy, "Before", Some(icons::CHEVRON_LEFT), false, TlHit::Before, mouse);
            self.tl_button(buttons_x + w1 + space::XS, yy, "After", Some(icons::CHEVRON_RIGHT), false, TlHit::After, mouse);
            yy += 26.0;
            // Its files (click: then ↔ now). With the playhead set, they
            // share the room with what differs at the playhead.
            let differ = t.preview.as_ref().map(|p| p.rows.len()).unwrap_or(0);
            let rows_left = ((bottom - yy - 34.0) / ROW_H).floor().max(1.0) as usize;
            let mut shown_n = if t.playhead.is_some() && differ > 0 { files.len().min((rows_left / 2).max(1)) } else { files.len().min(rows_left) };
            let more = files.len() > shown_n;
            if more && shown_n > 1 {
                shown_n -= 1;
            }
            for (i, (p, a, r)) in files.iter().enumerate().take(shown_n) {
                if yy + ROW_H > bottom {
                    break;
                }
                if row_hot(yy) {
                    self.quads.push_rrect(x + space::XS, yy, w - space::XS * 2.0, ROW_H, quad::all(radius::SM), th.bg_hover);
                }
                self.tl_file_row(x + pad, yy, w - pad * 2.0, p, *a, *r, None, false);
                self.push_zone(x, yy, w, ROW_H, OverlayHit::Timeline(TlHit::EventFile(i as u32)));
                yy += ROW_H;
            }
            if files.len() > shown_n {
                let names: Vec<&str> = files[shown_n..].iter().map(|(p, _, _)| p.rsplit('/').next().unwrap_or(p)).collect();
                let rest = self.tl_fit(&format!("+{}: {}", names.len(), names.join(", ")), font_size::XS, FontKind::Ui, w - pad * 2.0 - 24.0);
                self.text.draw_text_kind(&self.queue, &rest, x + pad + 24.0, yy + 3.0, font_size::XS, th.fg_faint, FontKind::Ui);
                yy += ROW_H;
            }
            yy += space::XS;
            self.quads.push_rect(x + pad, yy, w - pad * 2.0, 1.0, th.border);
            yy += space::SM;
        }

        // The workspace at the playhead.
        match (t.playhead, t.preview.as_ref()) {
            (Some(ts), Some(p)) => {
                let head = if p.rows.is_empty() { format!("AT {} · SAME AS NOW", tl::fmt_when(ts, now).to_uppercase()) } else { format!("AT {} · {} FROM NOW", tl::fmt_when(ts, now).to_uppercase(), if p.rows.len() == 1 { "1 FILE DIFFERS".to_string() } else { format!("{} FILES DIFFER", p.rows.len()) }) };
                self.section_label(x + pad, yy + 1.0, &head);
                yy += 18.0;
                let fit = ((bottom - yy) / ROW_H).floor().max(0.0) as usize;
                let show = if p.rows.len() <= fit { p.rows.len() } else { fit.saturating_sub(1) };
                for (i, r) in p.rows.iter().enumerate().take(show) {
                    let hot = row_hot(yy);
                    if hot {
                        self.quads.push_rrect(x + space::XS, yy, w - space::XS * 2.0, ROW_H, quad::all(radius::SM), th.bg_hover);
                    }
                    let note = match r.what {
                        What::Modified if r.approx => Some(("from last commit", th.fg_faint)),
                        What::Modified => None,
                        What::DeletedSince => Some(("deleted since", th.git_deleted)),
                        What::CreatedSince => Some(("didn't exist", th.git_added)),
                        What::Unknown => Some(("no copy from then", th.warning)),
                    };
                    let restore_w = if r.what == What::Unknown { 0.0 } else { 26.0 };
                    self.tl_file_row(x + pad, yy, w - pad * 2.0 - restore_w, &r.path, r.added, r.removed, note, r.what == What::Unknown);
                    self.push_zone(x, yy, w - restore_w - pad, ROW_H, OverlayHit::Timeline(TlHit::PreviewFile(i as u32)));
                    if restore_w > 0.0 {
                        let bx = x + w - pad - 22.0;
                        self.tl_icon_button(bx, yy, icons::DISCARD, TlHit::RestoreFile(i as u32), mouse);
                    }
                    yy += ROW_H;
                }
                if p.rows.len() > show {
                    let names: Vec<&str> = p.rows[show..].iter().map(|r| r.path.rsplit('/').next().unwrap_or(&r.path)).collect();
                    let rest = self.tl_fit(&format!("+{}: {}", names.len(), names.join(", ")), font_size::XS, FontKind::Ui, w - pad * 2.0 - 24.0);
                    self.text.draw_text_kind(&self.queue, &rest, x + pad + 24.0, yy + 3.0, font_size::XS, th.fg_faint, FontKind::Ui);
                }
            }
            (Some(_), None) => {
                self.text.draw_text_kind(&self.queue, "Working out what differs…", x + pad, yy + 2.0, font_size::SM, th.fg_faint, FontKind::Ui);
            }
            (None, _) => {
                if t.selected.is_none() {
                    self.section_label(x + pad, yy + 2.0, "HOW TO USE IT");
                    yy += 20.0;
                    let text = "Hover a marker to see what happened; click it to list the files it changed (click a file for then ↔ now). Drag anywhere on the lanes to move the playhead back: the files that differ from now are listed here, and the active file opens as a read-only preview of that moment. Wheel zooms, sideways scroll pans.";
                    for line in self.wrap_ui(text, font_size::SM, w - pad * 2.0) {
                        if yy + 16.0 > bottom {
                            break;
                        }
                        self.text.draw_text_kind(&self.queue, &line, x + pad, yy, font_size::SM, th.fg_muted, FontKind::Ui);
                        yy += 16.0;
                    }
                } else {
                    self.text.draw_text_kind(&self.queue, "Drag the playhead, or use Before / After, to compare with now.", x + pad, yy + 2.0, font_size::SM, th.fg_faint, FontKind::Ui);
                }
            }
        }
        if let Some(b) = &t.busy {
            self.text.draw_text_kind(&self.queue, b, x + pad, bottom - 16.0, font_size::SM, th.accent, FontKind::UiMedium);
        }
    }

    /// One file line: icon, name, folder, a note, and `+a −r` on the right.
    fn tl_file_row(&mut self, x: f32, y: f32, w: f32, path: &str, added: u32, removed: u32, note: Option<(&str, [f32; 4])>, dim: bool) {
        let th = self.theme;
        let (dir, name) = match path.rsplit_once('/') {
            Some((d, n)) => (d, n),
            None => ("", path),
        };
        self.draw_file_icon(name, x + 8.0, y + ROW_H * 0.5, if dim { Some(th.fg_faint) } else { None });
        let mut right = x + w;
        if !dim && (added > 0 || removed > 0) {
            let rm = format!("−{removed}");
            let rw = self.text.measure_width(&rm, font_size::XS, FontKind::Mono);
            self.text.draw_text_kind(&self.queue, &rm, right - rw, y + 4.0, font_size::XS, th.git_deleted, FontKind::Mono);
            right -= rw + space::SM;
            let ad = format!("+{added}");
            let aw = self.text.measure_width(&ad, font_size::XS, FontKind::Mono);
            self.text.draw_text_kind(&self.queue, &ad, right - aw, y + 4.0, font_size::XS, th.git_added, FontKind::Mono);
            right -= aw + space::SM;
        }
        if let Some((n, c)) = note {
            let nw = self.text.measure_width(n, font_size::XS, FontKind::Ui);
            self.text.draw_text_kind(&self.queue, n, right - nw, y + 4.0, font_size::XS, c, FontKind::Ui);
            right -= nw + space::SM;
        }
        let nx = x + 16.0 + space::SM;
        let avail = (right - nx - space::SM).max(10.0);
        let shown = self.tl_fit(name, font_size::SM, FontKind::Ui, avail);
        self.text.draw_text_kind(&self.queue, &shown, nx, y + 3.0, font_size::SM, if dim { th.fg_faint } else { th.fg_text }, FontKind::Ui);
        let used = self.text.measure_width(&shown, font_size::SM, FontKind::Ui);
        if !dir.is_empty() && used + 40.0 < avail {
            let d = self.tl_fit(dir, font_size::XS, FontKind::Ui, avail - used - space::SM);
            self.text.draw_text_kind(&self.queue, &d, nx + used + space::SM, y + 4.0, font_size::XS, th.fg_faint, FontKind::Ui);
        }
    }

    /// Status bar chip: the clock (and the moment being viewed); click
    /// opens the strip. Returns the x after it.
    pub(super) fn draw_timeline_chip(&mut self, lx: f32, sb_y: f32, text_y: f32, cy: f32, t: &Timeline, mouse: Option<(f32, f32)>) -> f32 {
        if t.disabled {
            return lx;
        }
        let th = self.theme;
        // Events since local midnight (newest last: count from the end).
        let m0 = tl::midnight(tl::now_ms());
        let n = t.events.len() - t.events.partition_point(|m| m.ev.ts < m0);
        let label = match t.playhead {
            Some(ts) => format!("Viewing {}", tl::fmt_clock(ts, false)),
            None if n > 0 => n.to_string(),
            None => String::new(),
        };
        let tw = if label.is_empty() { 0.0 } else { self.text.measure_width(&label, font_size::SM, FontKind::Ui) + space::XS };
        let seg_x = lx - space::XS;
        let seg_w = 16.0 + tw + space::XS * 2.0;
        if mouse.is_some_and(|(mx, my)| my >= sb_y && mx >= seg_x && mx < seg_x + seg_w) {
            self.quads.push_rect(seg_x, sb_y + 1.0, seg_w, STATUS_BAR_H - 1.0, th.bg_hover);
        }
        let tint = if t.playhead.is_some() { th.accent } else { th.fg_muted };
        self.draw_icon(icons::HISTORY, lx + 8.0, cy, 16.0, tint);
        if !label.is_empty() {
            self.text.draw_text_kind(&self.queue, &label, lx + 16.0 + space::XS, text_y, font_size::SM, if t.playhead.is_some() { th.accent } else { th.fg_status_text }, FontKind::Ui);
        }
        self.push_zone(seg_x, sb_y, seg_w, STATUS_BAR_H, OverlayHit::Timeline(TlHit::Chip));
        lx + 16.0 + tw + 14.0
    }

    /// The card shown over a hovered marker.
    pub(super) fn draw_timeline_float(&mut self, t: &Timeline, w: f32, h: f32, mouse: Option<(f32, f32)>) {
        let _ = mouse;
        let Some((ax, ay, first, last)) = self.tl.hover.filter(|_| self.tl.frame == self.frame) else { return };
        if t.dragging || t.confirm.is_some() || first >= t.events.len() || last >= t.events.len() {
            return;
        }
        let th = self.theme;
        let now = tl::now_ms();
        let card_w = 360.0f32.min(w - 16.0);
        let inner = card_w - space::LG * 2.0;
        // (text, colour, kind, icon)
        let mut lines: Vec<(String, [f32; 4], FontKind, Option<(icons::Icon, [f32; 4])>)> = Vec::new();
        if first == last {
            let m = &t.events[first];
            let (c, icon) = look(&m.ev);
            lines.push((self.tl_fit(&m.ev.label, font_size::MD, FontKind::UiMedium, inner - 24.0), th.fg_text, FontKind::UiMedium, Some((icon, c))));
            let mut meta = vec![tl::fmt_when(m.ev.ts, now), m.ev.kind.name().to_string()];
            let st = status_text(&m.ev);
            if !st.is_empty() {
                meta.push(st);
            }
            if let Some(e) = m.ev.end.filter(|e| *e > m.ev.ts) {
                meta.push(tl::fmt_duration(e - m.ev.ts));
            }
            lines.push((meta.join(" · "), th.fg_muted, FontKind::Ui, None));
            if !m.ev.detail.is_empty() && m.ev.kind != tl::Kind::Claude {
                lines.push((self.tl_fit(&m.ev.detail, font_size::SM, FontKind::Ui, inner), th.fg_faint, FontKind::Ui, None));
            }
            let files = Timeline::event_files(m);
            if files.is_empty() {
                lines.push(("No file changes".into(), th.fg_faint, FontKind::Ui, None));
            }
            for (p, a, r) in files.iter().take(4) {
                let s = format!("{p}  +{a} −{r}");
                lines.push((self.tl_fit(&s, font_size::SM, FontKind::Ui, inner), th.fg_text, FontKind::Ui, None));
            }
            if files.len() > 4 {
                lines.push((format!("and {} more", files.len() - 4), th.fg_faint, FontKind::Ui, None));
            }
            lines.push(("Click to select · the playhead moves just after it".into(), th.fg_faint, FontKind::Ui, None));
        } else {
            let n = last - first + 1;
            lines.push((format!("{n} events, {} – {}", tl::fmt_when(t.events[first].ev.ts, now), tl::fmt_clock(t.events[last].ev.ts, true)), th.fg_text, FontKind::UiMedium, None));
            for m in t.events[first..=last].iter().take(5) {
                let (c, icon) = look(&m.ev);
                lines.push((self.tl_fit(&m.ev.label, font_size::SM, FontKind::Ui, inner - 24.0), th.fg_muted, FontKind::Ui, Some((icon, c))));
            }
            if n > 5 {
                lines.push((format!("and {} more", n - 5), th.fg_faint, FontKind::Ui, None));
            }
            lines.push(("Click to zoom in on them".into(), th.fg_faint, FontKind::Ui, None));
        }
        let card_h = space::MD * 2.0 + lines.len() as f32 * 19.0;
        let cx = (ax - card_w * 0.5).clamp(8.0, w - card_w - 8.0).round();
        let cy = if ay - card_h - 8.0 > 8.0 { (ay - card_h - 8.0).round() } else { (ay + MARKER + 8.0).min(h - card_h - 8.0).round() };
        self.surface(cx, cy, card_w, card_h, radius::MD, elevation::MED);
        let mut yy = cy + space::MD;
        for (text, color, kind, icon) in lines {
            let mut tx = cx + space::LG;
            if let Some((ic, c)) = icon {
                self.draw_icon(ic, tx + 8.0, yy + 9.0, 16.0, c);
                tx += 16.0 + space::SM;
            }
            let size = if kind == FontKind::UiMedium { font_size::MD } else { font_size::SM };
            self.text.draw_text_kind(&self.queue, &text, tx, yy + 1.0, size, color, kind);
            yy += 19.0;
        }
    }

    /// "Restore workspace to 14:02?": everything that will change, then
    /// Cancel / Restore.
    pub(super) fn draw_timeline_confirm(&mut self, t: &Timeline, w: f32, h: f32, mouse: Option<(f32, f32)>) {
        let Some(plan) = t.confirm.as_ref() else { return };
        let th = self.theme;
        let now = tl::now_ms();
        // Dim everything; the dialog is modal.
        self.quads.push_rect(0.0, 0.0, w, h, [0.0, 0.0, 0.0, 0.45]);
        self.push_zone(0.0, 0.0, w, h, OverlayHit::Consume);
        let when = tl::fmt_when(plan.ts, now);
        let title = match plan.only.as_deref() {
            Some([one]) => format!("Restore {} to {when}?", one.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()),
            _ => format!("Restore the workspace to {when}?"),
        };
        let restorable = plan.rows.iter().filter(|r| r.what != What::Unknown).count();
        let card_w = 560.0f32.min(w - 32.0);
        let max_rows = (((h * 0.6) - 150.0) / ROW_H).floor().max(3.0) as usize;
        let shown = plan.rows.len().min(max_rows);
        let notes: Vec<(String, [f32; 4])> = {
            let mut v = Vec::new();
            if !plan.dirty.is_empty() {
                v.push((format!("Unsaved edits in {} will be replaced.", plan.dirty.join(", ")), th.warning));
            }
            let unknown = plan.rows.iter().filter(|r| r.what == What::Unknown).count();
            if unknown > 0 {
                v.push((format!("{unknown} file{} can't be restored: no copy from that moment was recorded.", if unknown == 1 { "" } else { "s" }), th.warning));
            }
            if plan.rows.iter().any(|r| r.approx && r.what != What::Unknown) {
                v.push(("Files marked “from last commit” go back to their committed version (edits made before the Timeline saw them weren't captured).".into(), th.fg_muted));
            }
            if plan.only.is_none() {
                v.push(("Not covered, left as they are: binary files, files over 2 MB, and ignored folders (build output, node_modules).".into(), th.fg_faint));
            }
            v.push(("The restore is recorded on the Timeline: drag past its marker to undo it.".into(), th.fg_faint));
            v
        };
        let mut note_lines: Vec<(String, [f32; 4])> = Vec::new();
        for (n, c) in &notes {
            for l in self.wrap_ui(n, font_size::SM, card_w - space::XL * 2.0) {
                note_lines.push((l, *c));
            }
        }
        let card_h = 56.0 + shown as f32 * ROW_H + if plan.rows.len() > shown { 18.0 } else { 0.0 } + space::MD + note_lines.len() as f32 * 17.0 + 52.0;
        let cx = ((w - card_w) * 0.5).round();
        let cy = ((h - card_h) * 0.42).round().max(16.0);
        self.surface(cx, cy, card_w, card_h, radius::LG, elevation::HIGH);
        let mut yy = cy + space::LG;
        self.draw_icon(icons::HISTORY, cx + space::XL + 8.0, yy + 10.0, 16.0, th.accent);
        self.text.draw_text_kind(&self.queue, &title, cx + space::XL + 16.0 + space::SM, yy + 1.0, font_size::LG, th.fg_text, FontKind::UiBold);
        yy += 26.0;
        let sub = format!("{restorable} file{} will change:", if restorable == 1 { "" } else { "s" });
        self.text.draw_text_kind(&self.queue, &sub, cx + space::XL, yy, font_size::SM, th.fg_muted, FontKind::Ui);
        yy += 22.0;
        let list_x = cx + space::XL;
        let list_w = card_w - space::XL * 2.0;
        self.quads.push_rrect(list_x - space::XS, yy - 2.0, list_w + space::XS * 2.0, shown as f32 * ROW_H + 4.0, quad::all(radius::SM), alpha(th.bg_terminal, 0.8));
        for r in plan.rows.iter().take(shown) {
            let (note, c) = match r.what {
                What::Modified if r.approx => ("goes back (from last commit)", th.fg_muted),
                What::Modified => ("goes back", th.fg_muted),
                What::DeletedSince => ("re-created", th.git_added),
                What::CreatedSince => ("deleted", th.git_deleted),
                What::Unknown => ("can't restore", th.warning),
            };
            self.tl_file_row(list_x + space::XS, yy, list_w - space::SM, &r.path, r.removed, r.added, Some((note, c)), r.what == What::Unknown);
            yy += ROW_H;
        }
        if plan.rows.len() > shown {
            self.text.draw_text_kind(&self.queue, &format!("and {} more", plan.rows.len() - shown), list_x + 24.0, yy + 2.0, font_size::XS, th.fg_faint, FontKind::Ui);
            yy += 18.0;
        }
        yy += space::MD;
        for (l, c) in note_lines {
            self.text.draw_text_kind(&self.queue, &l, cx + space::XL, yy, font_size::SM, c, FontKind::Ui);
            yy += 17.0;
        }
        // Buttons, right-aligned.
        let by = cy + card_h - 22.0 - space::LG;
        let ok = if restorable == 1 { "Restore 1 file".to_string() } else { format!("Restore {restorable} files") };
        let okw = self.text.measure_width(&ok, font_size::SM, FontKind::UiMedium) + space::MD * 2.0 + 20.0;
        let cancel_w = self.text.measure_width("Cancel", font_size::SM, FontKind::UiMedium) + space::MD * 2.0;
        let okx = (cx + card_w - space::XL - okw).round();
        self.tl_button(okx, by, &ok, Some(icons::HISTORY), true, TlHit::ConfirmYes, mouse);
        self.tl_button((okx - space::SM - cancel_w).round(), by, "Cancel", None, false, TlHit::ConfirmNo, mouse);
        self.text.draw_text_kind(&self.queue, "↩ restore · esc cancel", cx + space::XL, by + 4.0, font_size::XS, th.fg_faint, FontKind::Ui);
    }
}
