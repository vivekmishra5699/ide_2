//! Drawing for the profiler (`profiler.rs`): the heat strip in the gutter
//! and the wash behind hot lines, marks on the scrollbar and minimap, the
//! Run / Run with Profiler buttons above the code, and the Hot Spots tab.

use super::*;
use crate::profile_data::Trend;
use crate::profiler::{HeatView, HotMode, HotSpotsView, ProfHit, RowKind, RunBar};

/// The heat ramp, cool to hot: indigo, magenta, coral, orange, yellow —
/// light enough at its cool end to read on the black theme, and none of
/// the gutter's other colours (git green/blue, breakpoint red) at a glance.
const RAMP: [[f32; 3]; 5] = [[0.40, 0.36, 0.86], [0.74, 0.34, 0.76], [0.96, 0.40, 0.40], [1.00, 0.60, 0.22], [1.00, 0.87, 0.40]];

pub(super) fn heat_color(t: f32) -> [f32; 4] {
    let t = t.clamp(0.0, 1.0) * (RAMP.len() - 1) as f32;
    let i = (t.floor() as usize).min(RAMP.len() - 2);
    let f = t - i as f32;
    let (a, b) = (RAMP[i], RAMP[i + 1]);
    [a[0] + (b[0] - a[0]) * f, a[1] + (b[1] - a[1]) * f, a[2] + (b[2] - a[2]) * f, 1.0]
}

/// Heat strip: x offset in the gutter and width (left of the diagnostic
/// dots and breakpoints; git marks are on the gutter's right edge).
const STRIP_X: f32 = 1.0;
const STRIP_W: f32 = 4.0;
const ROW: f32 = 22.0;
const HEAD: f32 = 32.0;

impl Renderer {
    /// The strip and wash for the rows on screen: `rows` is (buffer line,
    /// row top, first row of its line).
    pub(super) fn draw_heat_rows(&mut self, heat: &HeatView, rows: &[(u32, f32, bool)], gutter_x: f32, ed_right: f32) {
        if heat.marks.is_empty() {
            return;
        }
        let lh = line_height();
        for &(line, y, _) in rows {
            let Ok(i) = heat.marks.binary_search_by_key(&line, |m| m.line) else { continue };
            let m = heat.marks[i];
            let x = gutter_x + STRIP_X;
            if m.own >= 0.0 {
                // Solid: time spent on the line itself.
                let c = heat_color(m.own);
                self.quads.push_rect(x, y, STRIP_W, lh - 1.0, with_alpha(c, 0.55 + 0.45 * m.own.max(0.25)));
                if m.own >= 0.33 {
                    // The line's text sits on a faint glow of its heat.
                    let a = if self.theme.is_light { 0.05 + 0.08 * m.own } else { 0.035 + 0.075 * m.own };
                    self.quads.push_rect(gutter_x + self.gutter_w(), y, (ed_right - gutter_x - self.gutter_w()).max(0.0), lh, with_alpha(c, a));
                }
            } else if m.calls >= 0.0 {
                // Hollow: the time went into functions the line called.
                let c = with_alpha(heat_color(m.calls), 0.85);
                self.quads.push_rect(x, y, 1.0, lh, c);
                self.quads.push_rect(x + STRIP_W - 1.0, y, 1.0, lh, c);
            }
        }
    }

    /// Hot lines marked along the scrollbar, so they can be found in a
    /// long file.
    pub(super) fn draw_heat_scrollbar(&mut self, heat: &HeatView, scroll_total: u32, total_lines: u32, right_open: bool) {
        let Some(l) = self.scrollbar_layout(scroll_total, right_open) else { return };
        let total = total_lines.max(1) as f32;
        let mut marks: Vec<_> = heat.marks.iter().filter(|m| m.own >= 0.0 || m.calls >= 0.33).collect();
        // Hottest drawn last, on top.
        marks.sort_by(|a, b| a.own.max(a.calls * 0.5).total_cmp(&b.own.max(b.calls * 0.5)));
        let mh = (l.track_h / total).clamp(2.0, 6.0).round();
        for m in marks {
            let y = (l.top + m.line as f32 / total * l.track_h).round().min(l.top + l.track_h - mh);
            if m.own >= 0.0 {
                self.quads.push_rect(l.x + 1.0, y, 3.0, mh, with_alpha(heat_color(m.own), 0.6 + 0.4 * m.own));
            } else {
                self.quads.push_rect(l.x + 1.0, y, 1.0, mh, with_alpha(heat_color(m.calls), 0.7));
            }
        }
    }

    /// The minimap: a heat bar at its left edge and a wash on hot rows.
    pub(super) fn draw_heat_minimap(&mut self, heat: &HeatView, active: &OpenFile, right_open: bool, total_lines: u32) {
        let Some(l) = self.minimap_layout(right_open) else { return };
        let (first, last) = Self::minimap_line_range(&l, active, total_lines);
        let start = heat.marks.partition_point(|m| m.line < first);
        for m in heat.marks[start..].iter().take_while(|m| m.line < last) {
            if m.own < 0.0 {
                continue;
            }
            let y = l.top + (m.line - first) as f32 * MINIMAP_ROW_H;
            let c = heat_color(m.own);
            self.quads.push_rect(l.x + 1.0, y, l.w - 1.0, MINIMAP_ROW_H, with_alpha(c, 0.08 + 0.22 * m.own));
            self.quads.push_rect(l.x + 1.0, y, 3.0, MINIMAP_ROW_H, with_alpha(c, 0.9));
        }
    }

    /// Run and Run with Profiler at the right end of the breadcrumb strip.
    /// Returns the tooltip of the one under the pointer.
    pub(super) fn draw_run_buttons(&mut self, rb: RunBar, ed_right: f32, mouse: Option<(f32, f32)>) -> Option<(f32, f32, String)> {
        let th = self.theme;
        let strip_y = self.ed_tab_y() + TAB_H;
        let h = 20.0;
        let y = (strip_y + (BREADCRUMB_H - h) * 0.5).round();
        let prof_label = if rb.busy { "Profiling…" } else { "Profile" };
        let widths = self.run_button_widths(rb);
        let total = widths[0] + space::XS + widths[1];
        let x0 = self.run_buttons_left(rb, ed_right)?;
        // Opaque under the buttons, fading in from the left, so long
        // breadcrumbs pass under them.
        let bg = th.bg_editor;
        self.quads.push_rect(x0 - space::XS, strip_y, total + space::XS * 2.0, BREADCRUMB_H - 1.0, bg);
        for k in 0..12 {
            let a = (k as f32 + 1.0) / 13.0;
            self.quads.push_rect(x0 - space::XS - 12.0 + k as f32, strip_y, 1.0, BREADCRUMB_H - 1.0, with_alpha(bg, a));
        }
        let mut tip = None;
        let mut x = x0;
        for (k, w) in widths.iter().enumerate() {
            let profile = k == 1;
            let hot = mouse.is_some_and(|(mx, my)| mx >= x && mx < x + w && my >= y && my < y + h);
            let fill = if hot { th.bg_active } else { mix(th.bg_editor, th.fg_text, 0.06) };
            self.quads.push_shadow(x, y + 1.0, *w, h, quad::all(radius::SM), 3.0, 0.0, th.shadow);
            self.raised(x, y, *w, h, quad::all(radius::SM), fill);
            let (icon, label, tint) = if profile {
                let tint = if !rb.profilable { th.fg_faint } else if rb.busy { heat_color(0.8) } else { heat_color(0.72) };
                (icons::FLAME, prof_label, tint)
            } else {
                (icons::PLAY, "Run", th.git_added)
            };
            self.draw_icon(icon, x + space::SM + 8.0, y + h * 0.5, 16.0, tint);
            let fg = if profile && !rb.profilable { th.fg_faint } else if hot { th.fg_text } else { th.fg_muted };
            self.text.draw_text_kind(&self.queue, label, x + space::SM + 16.0 + space::XS, y + 3.0, font_size::SM, fg, FontKind::Ui);
            self.push_zone(x, y, *w, h, OverlayHit::Profile(if profile { ProfHit::RunProfiled } else { ProfHit::RunFile }));
            if hot {
                let key = |c: crate::commands::Command| c.shortcut().map(|s| format!(" ({s})")).unwrap_or_default();
                let md = if !profile {
                    format!("**Run**{}\n\nRuns this file in a terminal tab. ⌥-click to give it arguments (Run with Arguments…).", key(crate::commands::Command::Run))
                } else if !rb.profilable {
                    format!("**Run with Profiler**{}\n\nNot available for this language yet: the profiler works with Python, Node.js (JavaScript, TypeScript) and Bun programs.", key(crate::commands::Command::RunWithProfiler))
                } else {
                    format!("**Run with Profiler**{}\n\nRuns this file with a sampling profiler, then shades each line by the time spent on it and ranks the hottest lines and functions in Hot Spots. ⌥-click to give it arguments.", key(crate::commands::Command::RunWithProfiler))
                };
                tip = Some(((x + w - 320.0).max(self.ed().0 + self.gutter_w()), y + h + 4.0, md));
            }
            x += w + space::XS;
        }
        tip
    }

    fn run_button_widths(&mut self, rb: RunBar) -> [f32; 2] {
        let prof_label = if rb.busy { "Profiling…" } else { "Profile" };
        ["Run", prof_label].map(|l| (space::SM + 16.0 + space::XS + self.text.measure_width(l, font_size::SM, FontKind::Ui) + space::MD).round())
    }

    /// Where the Run / Profile buttons start, or `None` when the editor is
    /// too narrow for them (the breadcrumbs stop short of them).
    pub(super) fn run_buttons_left(&mut self, rb: RunBar, ed_right: f32) -> Option<f32> {
        let w = self.run_button_widths(rb);
        let x0 = (ed_right - SCROLLBAR_W - space::MD - (w[0] + space::XS + w[1])).round();
        (x0 >= self.ed().0 + self.gutter_w() + 160.0).then_some(x0)
    }

    /// A small raised button in the Hot Spots header; returns its width.
    fn hs_button(&mut self, x: f32, y: f32, icon: Option<icons::Icon>, label: &str, on: bool, hit: ProfHit, mouse: Option<(f32, f32)>) -> f32 {
        let th = self.theme;
        let lw = if label.is_empty() { 0.0 } else { self.text.measure_width(label, font_size::SM, FontKind::Ui) };
        let w = (space::SM + if icon.is_some() { 16.0 } else { 0.0 } + if icon.is_some() && lw > 0.0 { space::XS } else { 0.0 } + lw + space::SM).round();
        let h = 20.0;
        let hot = mouse.is_some_and(|(mx, my)| mx >= x && mx < x + w && my >= y && my < y + h);
        let fill = if on { mix(th.bg_terminal, th.accent, 0.22) } else if hot { th.bg_active } else { mix(th.bg_terminal, th.fg_text, 0.06) };
        self.raised(x, y, w, h, quad::all(radius::SM), fill);
        let fg = if on || hot { th.fg_text } else { th.fg_muted };
        let mut tx = x + space::SM;
        if let Some(i) = icon {
            self.draw_icon(i, tx + 8.0, y + h * 0.5, 16.0, fg);
            tx += 16.0 + space::XS;
        }
        if lw > 0.0 {
            self.text.draw_text_kind(&self.queue, label, tx, y + 3.0, font_size::SM, fg, FontKind::Ui);
        }
        self.push_zone(x, y, w, h, OverlayHit::Profile(hit));
        w
    }

    /// The Hot Spots tab.
    pub(super) fn draw_hot_spots(&mut self, x: f32, y: f32, w: f32, h: f32, view: Option<&HotSpotsView>, mouse: Option<(f32, f32)>) {
        let th = self.theme;
        let Some(v) = view else { return };
        let p = v.p;
        if p.current.is_none() {
            self.draw_hot_spots_empty(x, y, w, v, mouse);
            return;
        }
        // ---- Header: what ran, the change from last time, controls ----
        self.quads.push_rect(x, y, w, HEAD, mix(th.bg_terminal, th.fg_text, 0.025));
        self.quads.push_rect(x, y + HEAD - 1.0, w, 1.0, th.border);
        let by = y + ((HEAD - 20.0) * 0.5).round();
        // Controls, right to left, as many as fit in a narrow panel (the
        // browser and Claude panels beside it): never left of the panel.
        let mut rx = x + w - space::MD;
        let floor = x + space::SM;
        let bw = self.measure_hs_button(Some(icons::TRASH), "");
        if rx - bw >= floor {
            rx -= bw;
            self.hs_button(rx, by, Some(icons::TRASH), "", false, ProfHit::Clear, mouse);
        }
        let bw = self.measure_hs_button(Some(icons::REFRESH), "Run again");
        if rx - bw - space::XS >= floor {
            rx -= bw + space::XS;
            self.hs_button(rx, by, Some(icons::REFRESH), "Run again", false, ProfHit::Rerun, mouse);
        }
        let bw = self.measure_hs_button(Some(icons::FLAME), "Heat map");
        if rx - bw - space::XS >= floor {
            rx -= bw + space::XS;
            self.hs_button(rx, by, Some(icons::FLAME), "Heat map", p.heat_on, ProfHit::ToggleHeat, mouse);
        }
        let funcs = p.mode() == HotMode::Functions;
        let (fw, lw) = (self.measure_hs_button(None, "Functions"), self.measure_hs_button(None, "Lines"));
        if rx - fw - lw - space::MD - space::XS >= floor {
            rx -= fw + space::MD;
            self.hs_button(rx, by, None, "Functions", funcs, ProfHit::Mode(HotMode::Functions), mouse);
            rx -= lw + space::XS;
            self.hs_button(rx, by, None, "Lines", !funcs, ProfHit::Mode(HotMode::Lines), mouse);
        }
        // Summary on the left, when there is room for some of it.
        let mut lx = x + space::LG;
        let limit = rx - space::LG;
        if limit - lx - 16.0 - space::SM < 48.0 {
            return self.draw_hot_spots_rows(x, y, w, h, v, mouse);
        }
        self.draw_icon(icons::FLAME, lx + 8.0, y + HEAD * 0.5, 16.0, heat_color(0.75));
        lx += 16.0 + space::SM;
        let mut chips: Vec<(String, [f32; 4])> = Vec::new();
        if !v.stale.is_empty() {
            let names: Vec<String> = v.stale.iter().map(|p| p.file_name().and_then(|n| n.to_str()).unwrap_or("").to_string()).collect();
            chips.push((format!("edited since this run: {}", names.join(", ")), th.warning));
        }
        if let Some((s, t)) = v.change.as_ref() {
            let c = match t {
                Trend::Faster => th.git_added,
                Trend::Slower => th.error,
                Trend::Same => th.fg_muted,
            };
            chips.push((format!("vs. previous run: {s}"), c));
        }
        let chips_w: f32 = chips.iter().map(|(s, _)| self.text.measure_width(s, font_size::SM, FontKind::Ui) + space::MD * 2.0 + space::SM).sum();
        let sum_avail = (limit - lx - chips_w).max((limit - lx).min(120.0));
        let summary = self.fit_ui(&v.summary, font_size::SM, sum_avail);
        self.text.draw_text_kind(&self.queue, &summary, lx, y + 9.0, font_size::SM, th.fg_text, FontKind::Ui);
        lx += self.text.measure_width(&summary, font_size::SM, FontKind::Ui) + space::MD;
        for (s, c) in chips {
            let avail = limit - lx - space::MD * 2.0;
            if avail < 60.0 {
                break;
            }
            let s = self.fit_ui(&s, font_size::SM, avail);
            let cw = (self.text.measure_width(&s, font_size::SM, FontKind::Ui) + space::MD * 2.0).round();
            self.quads.push_rrect_border(lx, by, cw, 20.0, quad::all(10.0), with_alpha(c, 0.12), with_alpha(c, 0.45), 1.0);
            self.text.draw_text_kind(&self.queue, &s, lx + space::MD, by + 3.0, font_size::SM, mix(c, th.fg_text, 0.3), FontKind::Ui);
            lx += cw + space::SM;
        }
        self.draw_hot_spots_rows(x, y, w, h, v, mouse);
    }

    /// Hot Spots below its header.
    fn draw_hot_spots_rows(&mut self, x: f32, y: f32, w: f32, h: f32, v: &HotSpotsView, mouse: Option<(f32, f32)>) {
        let th = self.theme;
        let p = v.p;
        // ---- Rows ----
        let body_y = y + HEAD + space::XS;
        let body_h = (h - HEAD - space::XS).max(0.0);
        let visible = (body_h / ROW).floor().max(1.0) as usize;
        let scroll = p.scroll.min(p.rows.len().saturating_sub(visible));
        let has_change = p.compare.is_some();
        // Columns.
        let bar_x = x + space::LG;
        let bar_w = 72.0;
        let time_r = bar_x + bar_w + space::MD + 58.0;
        let share_r = time_r + space::SM + 38.0;
        let change_x = share_r + space::LG;
        let change_w = if has_change { 200.0 } else { 0.0 };
        let label_x = change_x + change_w + if has_change { space::MD } else { 0.0 };
        let right = x + w - space::LG - 10.0;
        let cw = self.text.monospace_char_width(font_size::SM);
        let stale = &v.stale;
        let mut ry = body_y;
        for (i, r) in p.rows.iter().enumerate().skip(scroll) {
            if ry + ROW > body_y + body_h + 0.5 {
                break;
            }
            let hot = mouse.is_some_and(|(mx, my)| mx >= x && mx < x + w && my >= ry && my < ry + ROW);
            let clickable = r.path.is_some() || r.group.is_some();
            if p.selected == Some(i) {
                self.quads.push_rrect(x + space::XS, ry, w - space::MD - 8.0, ROW, quad::all(radius::SM), th.bg_selected);
            } else if hot && clickable {
                self.quads.push_rrect(x + space::XS, ry, w - space::MD - 8.0, ROW, quad::all(radius::SM), th.bg_hover);
            }
            let ty = ry + 4.0;
            match r.kind {
                RowKind::Section => {
                    self.quads.push_rect(x + space::LG, ry + 3.0, w - space::LG * 2.0 - 8.0, 1.0, th.border);
                    self.text.draw_text_kind(&self.queue, "LIBRARIES AND RUNTIME", bar_x, ty + 2.0, font_size::XS, th.fg_muted, FontKind::UiBold);
                    let lw = self.text.measure_width("LIBRARIES AND RUNTIME", font_size::XS, FontKind::UiBold);
                    let d = self.fit_ui(&format!("{} · {} — {}", r.time, r.share, r.detail), font_size::SM, (right - bar_x - lw - space::MD).max(40.0));
                    self.text.draw_text_kind(&self.queue, &d, bar_x + lw + space::MD, ty + 1.0, font_size::SM, th.fg_faint, FontKind::Ui);
                }
                RowKind::Note => {
                    self.draw_icon(icons::INFO, bar_x + 8.0, ry + ROW * 0.5, 16.0, th.fg_faint);
                    let t = self.fit_ui(&r.label, font_size::SM, (right - bar_x - 24.0).max(40.0));
                    self.text.draw_text_kind(&self.queue, &t, bar_x + 24.0, ty, font_size::SM, th.fg_faint, FontKind::Ui);
                }
                _ => {
                    let lib = matches!(r.kind, RowKind::Group { .. } | RowKind::LibFunc);
                    // Bar: track and fill in the row's heat.
                    self.quads.push_rrect(bar_x, ry + 8.0, bar_w, 6.0, quad::all(3.0), mix(th.bg_terminal, th.fg_text, 0.07));
                    let fw = (bar_w * r.frac.clamp(0.0, 1.0)).max(2.0).round();
                    let c = if lib { mix(heat_color(r.heat), th.fg_muted, 0.55) } else { heat_color(r.heat) };
                    self.quads.push_rrect(bar_x, ry + 8.0, fw, 6.0, quad::all(3.0), c);
                    let tw = self.text.measure_width(&r.time, font_size::SM, FontKind::UiMedium);
                    self.text.draw_text_kind(&self.queue, &r.time, time_r - tw, ty, font_size::SM, if lib { th.fg_muted } else { th.fg_text }, FontKind::UiMedium);
                    let sw = self.text.measure_width(&r.share, font_size::SM, FontKind::Ui);
                    self.text.draw_text_kind(&self.queue, &r.share, share_r - sw, ty, font_size::SM, th.fg_muted, FontKind::Ui);
                    if let Some((s, t)) = r.change.as_ref() {
                        let c = match t {
                            Trend::Faster => th.git_added,
                            Trend::Slower => if s == "new" { th.fg_faint } else { th.error },
                            Trend::Same => th.fg_faint,
                        };
                        let s = self.fit_ui(s, font_size::SM, change_w);
                        self.text.draw_text_kind(&self.queue, &s, change_x, ty, font_size::SM, c, FontKind::Ui);
                    }
                    // Location on the right.
                    let is_stale = r.path.as_ref().is_some_and(|p| stale.contains(p));
                    let loc = if is_stale { format!("{} · edited", r.loc) } else { r.loc.clone() };
                    let loc_w = self.text.measure_width(&loc, font_size::XS, FontKind::Ui).min((right - label_x) * 0.4);
                    let loc = self.fit_ui(&loc, font_size::XS, loc_w + 1.0);
                    self.text.draw_text_kind(&self.queue, &loc, right - loc_w, ty + 1.0, font_size::XS, if is_stale { th.warning } else { th.fg_faint }, FontKind::Ui);
                    // Label: the code of the line, or the function's name.
                    let mut lx = label_x;
                    let avail = right - loc_w - space::LG - lx;
                    match r.kind {
                        RowKind::Group { open } => {
                            self.draw_icon(if open { icons::CHEVRON_DOWN } else { icons::CHEVRON_RIGHT }, lx + 6.0, ry + ROW * 0.5, 12.0, th.fg_muted);
                            lx += 14.0;
                            self.draw_icon(icons::PACKAGE, lx + 8.0, ry + ROW * 0.5, 16.0, th.fg_muted);
                            lx += 16.0 + space::SM;
                            let t = self.fit_ui(&r.label, font_size::SM, (avail - 34.0).max(20.0));
                            self.text.draw_text_kind(&self.queue, &t, lx, ty, font_size::SM, th.fg_muted, FontKind::UiMedium);
                            lx += self.text.measure_width(&t, font_size::SM, FontKind::UiMedium) + space::MD;
                        }
                        RowKind::Line => {
                            let max_chars = ((avail * 0.75) / cw).floor().max(4.0) as usize;
                            let code: String = if r.label.chars().count() > max_chars { format!("{}…", r.label.chars().take(max_chars.saturating_sub(1)).collect::<String>()) } else { r.label.clone() };
                            self.text.draw_text(&self.queue, &code, lx, ty - 1.0, font_size::SM, th.fg_text);
                            lx += code.chars().count() as f32 * cw + space::MD;
                        }
                        RowKind::Func | RowKind::LibFunc => {
                            if r.kind == RowKind::LibFunc {
                                lx += 30.0;
                            }
                            self.draw_icon(icons::SYMBOL_FUNCTION, lx + 8.0, ry + ROW * 0.5, 16.0, if lib { th.fg_faint } else { th.accent });
                            lx += 16.0 + space::SM;
                            let t = self.fit_ui(&r.label, font_size::SM, (avail - 24.0).max(20.0));
                            self.text.draw_text_kind(&self.queue, &t, lx, ty, font_size::SM, if lib { th.fg_muted } else { th.fg_text }, FontKind::UiMedium);
                            lx += self.text.measure_width(&t, font_size::SM, FontKind::UiMedium) + space::MD;
                        }
                        _ => {}
                    }
                    let room = right - loc_w - space::LG - lx;
                    if !r.detail.is_empty() && room > 40.0 {
                        let d = self.fit_ui(&r.detail, font_size::SM, room);
                        self.text.draw_text_kind(&self.queue, &d, lx, ty, font_size::SM, th.fg_faint, FontKind::Ui);
                    }
                }
            }
            if clickable {
                self.push_zone(x, ry, w - 10.0, ROW, OverlayHit::Profile(ProfHit::Row(i as u16)));
            }
            ry += ROW;
        }
        // Scroll thumb when the list is longer than the panel.
        if p.rows.len() > visible {
            let track = body_h - space::XS * 2.0;
            let thumb = (track * visible as f32 / p.rows.len() as f32).max(18.0);
            let top = body_y + space::XS + (track - thumb) * scroll as f32 / (p.rows.len() - visible).max(1) as f32;
            self.quads.push_rrect(x + w - 8.0, top, 5.0, thumb, quad::all(2.5), th.scrollbar_thumb);
        }
    }

    fn measure_hs_button(&mut self, icon: Option<icons::Icon>, label: &str) -> f32 {
        let lw = if label.is_empty() { 0.0 } else { self.text.measure_width(label, font_size::SM, FontKind::Ui) };
        (space::SM + if icon.is_some() { 16.0 } else { 0.0 } + if icon.is_some() && lw > 0.0 { space::XS } else { 0.0 } + lw + space::SM).round()
    }

    /// No profile yet: what the feature does and how to start; a run in
    /// progress; why the last run gave nothing.
    fn draw_hot_spots_empty(&mut self, x: f32, y: f32, w: f32, v: &HotSpotsView, mouse: Option<(f32, f32)>) {
        let th = self.theme;
        let p = v.p;
        let lx = x + space::XL;
        let mut ty = y + space::LG;
        let (title, body): (String, String) = if let Some(run) = p.run.as_ref() {
            (format!("Profiling {}…", run.label), "The profile loads when the program ends. To stop it early, press Ctrl+C in its terminal: you still get the profile up to that point.".into())
        } else if p.loading {
            ("Reading the profile…".into(), String::new())
        } else if let (Some(label), Some(msg)) = (p.failed.as_ref(), p.message.as_ref()) {
            // The last run gave no profile: say why, offer it again.
            (format!("{label}: no profile"), msg.clone())
        } else {
            (
                "No profile yet".into(),
                "Run with Profiler runs the active file with a sampling profiler attached. When it ends, each line of your code is shaded by the time spent on it, hot lines get their time and share at the end, and the hottest lines and functions of the whole project are ranked here. Works with Python, Node.js (JavaScript, TypeScript) and Bun.".into(),
            )
        };
        self.draw_icon(icons::FLAME, lx + 8.0, ty + 9.0, 16.0, heat_color(0.75));
        self.text.draw_text_kind(&self.queue, &title, lx + 24.0, ty + 1.0, font_size::MD, th.fg_text, FontKind::UiMedium);
        ty += 26.0;
        let max_w = (w - space::XL * 2.0).min(760.0);
        for line in self.wrap_ui(&body, font_size::SM, max_w).into_iter().take(4) {
            self.text.draw_text_kind(&self.queue, &line, lx, ty, font_size::SM, th.fg_muted, FontKind::Ui);
            ty += 17.0;
        }
        if let Some(msg) = p.message.as_ref().filter(|_| p.run.is_none() && !p.loading && p.failed.is_none()) {
            ty += space::XS;
            for line in self.wrap_ui(msg, font_size::SM, max_w).into_iter().take(3) {
                self.text.draw_text_kind(&self.queue, &line, lx, ty, font_size::SM, th.warning, FontKind::Ui);
                ty += 17.0;
            }
        }
        if p.run.is_none() && !p.loading {
            ty += space::SM;
            let key = crate::commands::Command::RunWithProfiler.shortcut().map(|s| format!("  {s}")).unwrap_or_default();
            let again = p.failed.is_some();
            let label = if again { "Run again".to_string() } else { format!("Run active file with Profiler{key}") };
            let tw = self.text.measure_width(&label, font_size::SM, FontKind::UiMedium);
            let (bw, bh) = ((space::SM + 16.0 + space::XS + tw + space::MD).round(), 24.0);
            let hot = mouse.is_some_and(|(mx, my)| mx >= lx && mx < lx + bw && my >= ty && my < ty + bh);
            self.quads.push_shadow(lx, ty + 1.0, bw, bh, quad::all(radius::MD), 4.0, 0.0, th.shadow);
            self.raised(lx, ty, bw, bh, quad::all(radius::MD), if hot { th.bg_active } else { th.bg_hover });
            self.quads.push_rrect_border(lx, ty, bw, bh, quad::all(radius::MD), [0.0; 4], th.border, 1.0);
            self.draw_icon(if again { icons::REFRESH } else { icons::FLAME }, lx + space::SM + 8.0, ty + bh * 0.5, 16.0, heat_color(0.75));
            self.text.draw_text_kind(&self.queue, &label, lx + space::SM + 16.0 + space::XS, ty + 4.0, font_size::SM, th.fg_text, FontKind::UiMedium);
            self.push_zone(lx, ty, bw, bh, OverlayHit::Profile(if again { ProfHit::Rerun } else { ProfHit::RunProfiled }));
        }
    }
}
