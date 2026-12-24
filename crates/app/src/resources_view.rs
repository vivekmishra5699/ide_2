//! Drawing for the Resource Meter (the RESOURCES tab of the bottom panel)
//! and its status bar chip. A child module of `renderer`.

use super::*;
use crate::icons::Seg;
use crate::resources::{fmt_cpu, fmt_idle, fmt_mem, Act, Kind, ResHit, ResourceMeter, RowRef, RowState, HISTORY};

/// Codicon `pulse` (a heartbeat line where the font is missing).
pub(super) const PULSE: icons::Icon = icons::Icon(&[Seg::Poly(&[(2.0, 12.0), (7.0, 12.0), (10.0, 5.0), (14.0, 19.0), (17.0, 12.0), (22.0, 12.0)])], '\u{eb31}');
/// Codicon `server-process`.
const PROCESS: icons::Icon = icons::Icon(icons::BOX.0, '\u{eba2}');
/// "Asleep": codicon `eye-closed` (a lid where the font is missing).
const ASLEEP: icons::Icon = icons::Icon(&[Seg::Arc { cx: 12.0, cy: 8.0, r: 9.0, rot: 0.0, half: 1.1 }], '\u{eae7}');

const HEADER_H: f32 = 62.0;
const COLS_H: f32 = 22.0;
const ROW_H: f32 = 26.0;
const FOOT_H: f32 = 20.0;
/// Sparkline bars: width and gap.
const BAR_W: f32 = 2.0;
const BAR_GAP: f32 = 1.0;

impl Renderer {
    /// The colour a kind of row wears in the share bar and on its icon: a
    /// categorical palette (distinct hues, GitHub's dark and light scales).
    fn res_color(&self, kind: Kind) -> [f32; 4] {
        let rgb = |hex: u32| [((hex >> 16) & 0xff) as f32 / 255.0, ((hex >> 8) & 0xff) as f32 / 255.0, (hex & 0xff) as f32 / 255.0, 1.0];
        let light = self.theme.is_light;
        let (dark_hex, light_hex) = match kind {
            Kind::Editor => (0x58a6ff, 0x0969da),
            Kind::Lsp => (0xa371f7, 0x8250df),
            Kind::Host | Kind::Extension | Kind::Runtime => (0xdb61a2, 0xbf3989),
            Kind::Terminal | Kind::Process => (0x3fb950, 0x1a7f37),
            Kind::Claude => (0xf0883e, 0xbc4c00),
            Kind::Web => (0x39c5cf, 0x1b7c83),
            Kind::Debug => (0xf85149, 0xcf222e),
            Kind::Other => (0x8b949e, 0x6e7781),
        };
        rgb(if light { light_hex } else { dark_hex })
    }

    fn res_icon(kind: Kind) -> icons::Icon {
        match kind {
            Kind::Editor => icons::FILE_CODE,
            Kind::Lsp => icons::BRACES,
            Kind::Host => icons::EXTENSIONS,
            Kind::Extension => icons::PACKAGE,
            Kind::Runtime => icons::GEAR,
            Kind::Terminal => icons::TERMINAL,
            Kind::Process | Kind::Other => PROCESS,
            Kind::Debug => icons::BUG,
            Kind::Claude => icons::SPARKLE,
            Kind::Web => icons::GLOBE,
        }
    }

    /// The status bar chip: a pulse and the total (`612 MB`). Laid out from
    /// `right` leftwards; returns its left edge.
    pub(super) fn draw_resource_chip(&mut self, chip: &str, right: f32, sb_y: f32, text_y: f32, cy: f32, mouse: Option<(f32, f32)>) -> f32 {
        let th = self.theme;
        let tw = self.text.measure_width(chip, font_size::SM, FontKind::Ui);
        let w = space::SM + 16.0 + space::XS + tw + space::SM;
        let x = (right - w).round();
        let hot = mouse.is_some_and(|(mx, my)| my >= sb_y && mx >= x && mx < x + w);
        if hot {
            self.quads.push_rect(x, sb_y + 1.0, w, STATUS_BAR_H - 1.0, th.bg_hover);
        }
        self.draw_icon(PULSE, x + space::SM + 8.0, cy, 16.0, if hot { th.fg_text } else { th.fg_status_text });
        self.text.draw_text_kind(&self.queue, chip, x + space::SM + 16.0 + space::XS, text_y, font_size::SM, th.fg_status_text, FontKind::Ui);
        self.push_zone(x, sb_y, w, STATUS_BAR_H, OverlayHit::StatusResources);
        x
    }

    /// The meter, in the bottom panel's body.
    pub(super) fn draw_resources(&mut self, x: f32, y: f32, w: f32, h: f32, m: &ResourceMeter, mouse: Option<(f32, f32)>) {
        let th = self.theme;
        let hot_at = |bx: f32, by: f32, bw: f32, bh: f32| mouse.is_some_and(|(mx, my)| mx >= bx && mx < bx + bw && my >= by && my < by + bh);
        let s = &m.summary;
        let pad = space::LG;
        if !s.measured {
            self.res_empty_state(x, y, w, s.auto.as_str());
            return;
        }

        // ---- header: the total on a raised card, the share bar, sleep.
        let hy = y + space::MD;
        let card_note = "the editor and everything it started";
        // A narrow panel (the browser and Claude open beside it) keeps the
        // card, the memory column and one button per row; the rest goes.
        let card_w = (self.text.measure_width(card_note, font_size::XS, FontKind::Ui) + space::LG * 2.0).max(190.0).min(w - pad * 2.0).round();
        let card_end = x + pad + card_w + space::MD;
        let card_h = HEADER_H - space::MD - space::XS;
        let cx = x + pad;
        self.quads.push_shadow(cx, hy, card_w, card_h, quad::all(radius::MD), elevation::LOW.0, elevation::LOW.1, th.shadow);
        self.raised(cx, hy, card_w, card_h, quad::all(radius::MD), th.bg_overlay);
        self.quads.push_rrect_border(cx, hy, card_w, card_h, quad::all(radius::MD), [0.0; 4], th.border, 1.0);
        let total = fmt_mem(s.total);
        self.text.draw_text_kind(&self.queue, &total, cx + space::LG, hy + 5.0, 22.0, th.fg_text, FontKind::UiBold);
        let tw = self.text.measure_width(&total, 22.0, FontKind::UiBold);
        let procs = format!("{} process{}", s.processes, if s.processes == 1 { "" } else { "es" });
        if cx + space::LG + tw + space::MD + self.text.measure_width(&procs, font_size::XS, FontKind::Ui) <= cx + card_w - space::SM {
            self.text.draw_text_kind(&self.queue, &procs, cx + space::LG + tw + space::MD, hy + 13.0, font_size::XS, th.fg_faint, FontKind::Ui);
        }
        let note = self.fit_ui(card_note, font_size::XS, card_w - space::LG * 2.0);
        self.text.draw_text_kind(&self.queue, &note, cx + space::LG, hy + card_h - 18.0, font_size::XS, th.fg_muted, FontKind::Ui);

        // Right: what sleeps, the auto-sleep setting, "Sleep idle servers".
        let btn_h = 22.0;
        let idle_label = "Sleep idle servers";
        let idle_w = self.text.measure_width(idle_label, font_size::SM, FontKind::UiMedium) + space::LG * 2.0 + 16.0 + space::XS;
        let auto_label = format!("Auto-sleep {}", s.auto);
        let auto_w = self.text.measure_width(&auto_label, font_size::SM, FontKind::Ui) + space::LG * 2.0;
        let right = x + w - pad;
        let ix = right - idle_w;
        let by = hy + card_h - btn_h;
        let ax = ix - space::SM - auto_w;
        if ix >= card_end {
            self.res_button(ix, by, idle_w, btn_h, idle_label, Some(ASLEEP), true, hot_at(ix, by, idle_w, btn_h));
            self.push_zone(ix, by, idle_w, btn_h, OverlayHit::Resource(ResHit::SleepIdle));
        }
        if ax >= card_end {
            self.res_button(ax, by, auto_w, btn_h, &auto_label, None, false, hot_at(ax, by, auto_w, btn_h));
            self.push_zone(ax, by, auto_w, btn_h, OverlayHit::Resource(ResHit::AutoSleep));
        }
        let mut asleep = if s.asleep == 0 {
            "Nothing asleep".to_string()
        } else {
            format!("{} asleep · {} freed", s.asleep, fmt_mem(s.saved))
        };
        // Held back by the start policy; the machine short of memory.
        if s.held > 0 {
            asleep.push_str(&format!(" · {} not started", s.held));
        }
        if s.pressure {
            asleep.push_str(" · memory short: idle servers sleep after 1 min");
        }
        let aw = self.text.measure_width(&asleep, font_size::SM, FontKind::UiMedium);
        let tint = if s.asleep > 0 { th.info } else { th.fg_faint };
        if right - aw - space::XS - 16.0 >= card_end {
            self.text.draw_text_kind(&self.queue, &asleep, right - aw, hy + 4.0, font_size::SM, tint, FontKind::UiMedium);
            self.draw_icon(ASLEEP, right - aw - space::XS - 8.0, hy + 4.0 + 8.0, 16.0, tint);
        }

        // Middle: the biggest consumer and every group's share.
        let bx = cx + card_w + space::XL;
        let bw = (ax - space::XL - bx).max(0.0);
        if bw > 120.0 {
            if let Some((name, mem)) = &s.biggest {
                let pct = if s.total > 0 { *mem as f64 * 100.0 / s.total as f64 } else { 0.0 };
                let line = format!("Biggest: {name} · {} ({pct:.0}%)", fmt_mem(*mem));
                let line = self.fit_ui(&line, font_size::SM, bw);
                self.text.draw_text_kind(&self.queue, &line, bx, hy + 4.0, font_size::SM, th.fg_muted, FontKind::Ui);
            }
            // The share bar: a sunken track, one segment per group.
            let bar_y = hy + 26.0;
            let bar_h = 8.0;
            self.quads.push_rrect(bx, bar_y, bw, bar_h, quad::all(4.0), th.bg_input);
            self.quads.push_rect(bx + 4.0, bar_y, bw - 8.0, 1.0, th.shade());
            let mut sx = bx;
            for (i, (kind, mem, _)) in s.shares.iter().enumerate() {
                if s.total == 0 {
                    break;
                }
                let seg = (bw * *mem as f32 / s.total as f32).floor();
                if seg < 1.0 {
                    continue;
                }
                let first = i == 0;
                let last = sx + seg >= bx + bw - 1.0;
                let radii = [if first { 4.0 } else { 0.0 }, if last { 4.0 } else { 0.0 }, if last { 4.0 } else { 0.0 }, if first { 4.0 } else { 0.0 }];
                let mut c = self.res_color(*kind);
                c[3] *= if i % 2 == 0 { 0.95 } else { 0.7 };
                self.quads.push_rrect(sx, bar_y, seg - if last { 0.0 } else { 1.0 }, bar_h, radii, c);
                sx += seg;
            }
            // Legend: the three largest.
            let mut lx = bx;
            for (kind, mem, title) in s.shares.iter().take(3) {
                let label = format!("{} {}", short_title(title), fmt_mem(*mem));
                let lw = self.text.measure_width(&label, font_size::XS, FontKind::Ui) + 12.0;
                if lx + lw > bx + bw {
                    break;
                }
                self.quads.push_circle(lx + 3.0, bar_y + bar_h + 11.0, 3.0, self.res_color(*kind));
                self.text.draw_text_kind(&self.queue, &label, lx + 10.0, bar_y + bar_h + 4.0, font_size::XS, th.fg_faint, FontKind::Ui);
                lx += lw + space::LG;
            }
        }

        // ---- columns
        let narrow = w < 760.0;
        let tiny = w < 520.0;
        let act_w = if tiny { 64.0 } else if narrow { 128.0 } else { 150.0 };
        let idle_w = if tiny { 0.0 } else if narrow { 52.0 } else { 64.0 };
        let hist_w = if narrow { 0.0 } else { (HISTORY as f32) * (BAR_W + BAR_GAP) + space::MD };
        let cpu_w = if tiny { 0.0 } else if narrow { 50.0 } else { 58.0 };
        let mem_w = if tiny { 76.0 } else if narrow { 96.0 } else { 118.0 };
        let act_x = x + w - pad - act_w;
        let idle_x = act_x - idle_w;
        let hist_x = idle_x - hist_w;
        let cpu_x = hist_x - cpu_w;
        let mem_x = cpu_x - mem_w;
        let name_x = x + pad;
        let cols_y = y + HEADER_H + space::XS;
        self.quads.push_rect(x, cols_y - 1.0, w, 1.0, th.border);
        let label = |r: &mut Renderer, text: &str, rx: f32, right_align: bool| {
            let c = r.theme.fg_faint;
            let tw = r.text.measure_width(text, font_size::XS, FontKind::UiMedium);
            let tx = if right_align { rx - tw } else { rx };
            r.text.draw_text_kind(&r.queue, text, tx, cols_y + 4.0, font_size::XS, c, FontKind::UiMedium);
        };
        label(self, "PROCESS", name_x + 20.0, false);
        label(self, "MEMORY", cpu_x - space::MD, true);
        if cpu_w > 0.0 {
            label(self, "CPU", hist_x - space::MD, true);
        }
        if hist_w > 0.0 {
            label(self, "RECENT CPU", hist_x + space::MD, false);
        }
        if idle_w > 0.0 {
            label(self, "IDLE", act_x - space::MD, true);
        }

        // ---- rows (below the first-run explanation, until it is read)
        let mut list_y = cols_y + COLS_H;
        if m.show_intro() {
            list_y = self.res_intro(x + pad, list_y + space::XS, w - pad * 2.0, mouse) + space::SM;
        }
        let estimates = m.rows.iter().any(|r| r.estimate);
        let foot = if estimates || m.rows.len() <= 1 { FOOT_H } else { 0.0 };
        let list_h = (y + h - list_y - foot).max(0.0);
        let visible = (list_h / ROW_H).floor().max(1.0) as usize;
        let scroll = m.scroll.min(m.rows.len().saturating_sub(visible));
        let top_total = m.summary.total.max(1);
        let mut ry = list_y;
        for (i, r) in m.rows.iter().enumerate().skip(scroll) {
            if ry + ROW_H > list_y + list_h + 0.5 {
                break;
            }
            let hot = hot_at(x, ry, w, ROW_H);
            if hot {
                self.quads.push_rrect(x + space::XS, ry + 1.0, w - space::MD, ROW_H - 2.0, quad::all(radius::SM), th.bg_hover);
            } else if r.depth == 0 && i > 0 {
                self.quads.push_rect(x + pad, ry, w - pad * 2.0, 1.0, mix(th.border, th.bg_terminal, 0.5));
            }
            let rref = RowRef::new(i, &r.key);
            let cy = ry + ROW_H * 0.5;
            let text_y = ry + 6.0;
            let asleep = matches!(r.state, RowState::Asleep { .. });
            let inactive = matches!(r.state, RowState::Inactive(_));
            // Name column: disclosure, icon, title, detail.
            let indent = name_x + r.depth as f32 * 20.0;
            if r.expandable {
                self.draw_icon(if r.expanded { icons::CHEVRON_DOWN } else { icons::CHEVRON_RIGHT }, indent + 6.0, cy, 16.0, th.fg_faint);
            }
            let icon_x = indent + 20.0;
            let tint = if asleep || inactive { th.fg_faint } else if r.depth == 0 { self.res_color(r.kind) } else { th.fg_muted };
            self.draw_icon(Self::res_icon(r.kind), icon_x + 8.0, cy, 16.0, tint);
            let title_x = icon_x + 16.0 + space::SM;
            let name_room = (mem_x - space::LG - title_x).max(40.0);
            let title_font = if r.depth == 0 { FontKind::UiMedium } else { FontKind::Ui };
            // Short name ("TypeScript") where the full one doesn't fit.
            let full_w = self.text.measure_width(&r.title, font_size::MD, title_font);
            let shown = if full_w > name_room && r.depth == 0 { short_title(&r.title) } else { r.title.clone() };
            let title = self.fit_ui(&shown, font_size::MD, name_room);
            let title_c = if asleep || inactive { th.fg_muted } else { th.fg_text };
            self.text.draw_text_kind(&self.queue, &title, title_x, text_y - 1.0, font_size::MD, title_c, title_font);
            let used = self.text.measure_width(&title, font_size::MD, title_font);
            let detail_room = name_room - used - space::MD;
            let detail = match &r.state {
                RowState::Busy(_) => r.detail.clone(),
                RowState::Inactive(t) if r.kind == Kind::Extension => t.clone(),
                _ => r.detail.clone(),
            };
            if detail_room > 40.0 && !detail.is_empty() {
                let d = self.fit_ui(&detail, font_size::SM, detail_room);
                self.text.draw_text_kind(&self.queue, &d, title_x + used + space::MD, text_y, font_size::SM, th.fg_faint, FontKind::Ui);
            }
            if r.expandable {
                self.push_zone(x, ry, mem_x - x, ROW_H, OverlayHit::Resource(ResHit::Toggle(rref)));
            }

            // Memory: the number, and a share bar under it for groups.
            match &r.state {
                RowState::Asleep { freed, .. } => {
                    let t = if *freed > 0 { format!("freed {}", fmt_mem(*freed)) } else { "asleep".into() };
                    let tw = self.text.measure_width(&t, font_size::SM, FontKind::UiMedium);
                    self.text.draw_text_kind(&self.queue, &t, cpu_x - space::MD - tw, text_y, font_size::SM, th.info, FontKind::UiMedium);
                }
                _ => {
                    if let Some(mem) = r.mem {
                        let (t, kind, c) = if r.estimate { (format!("≈ {}", fmt_mem(mem)), FontKind::UiItalic, th.fg_muted) } else { (fmt_mem(mem), FontKind::Ui, th.fg_text) };
                        let tw = self.text.measure_width(&t, font_size::SM, kind);
                        self.text.draw_text_kind(&self.queue, &t, cpu_x - space::MD - tw, text_y, font_size::SM, c, kind);
                        if r.depth == 0 && !r.estimate && !narrow {
                            let track = 44.0;
                            let bx = mem_x + space::SM;
                            let fill = (track * mem as f32 / top_total as f32).clamp(1.0, track).round();
                            self.quads.push_rrect(bx, cy - 2.0, track, 4.0, quad::all(2.0), th.bg_input);
                            self.quads.push_rrect(bx, cy - 2.0, fill, 4.0, quad::all(2.0), self.res_color(r.kind));
                        }
                    } else {
                        let tw = self.text.measure_width("—", font_size::SM, FontKind::Ui);
                        self.text.draw_text_kind(&self.queue, "—", cpu_x - space::MD - tw, text_y, font_size::SM, th.fg_faint, FontKind::Ui);
                    }
                }
            }
            // CPU now.
            let cpu = if asleep || inactive { "—".to_string() } else { fmt_cpu(r.cpu) };
            let busy = r.cpu.unwrap_or(0.0);
            let cpu_c = if busy >= 50.0 { th.warning } else if busy >= 1.0 { th.fg_text } else { th.fg_faint };
            let cw = self.text.measure_width(&cpu, font_size::SM, FontKind::Ui);
            if cpu_w > 0.0 {
                self.text.draw_text_kind(&self.queue, &cpu, hist_x - space::MD - cw, text_y, font_size::SM, cpu_c, FontKind::Ui);
            }
            // Recent CPU: one bar per sample, scaled to the busiest moment
            // (at least 5 %, so idle noise stays flat).
            if hist_w > 0.0 {
                let sx = hist_x + space::MD;
                let spark_w = HISTORY as f32 * (BAR_W + BAR_GAP);
                let base_y = cy + 6.0;
                self.quads.push_rect(sx, base_y, spark_w - BAR_GAP, 1.0, mix(th.border, th.bg_terminal, 0.3));
                if !asleep && !inactive {
                    let peak = r.history.iter().copied().fold(5.0f32, f32::max);
                    let n = r.history.len().min(HISTORY);
                    let start = sx + (HISTORY - n) as f32 * (BAR_W + BAR_GAP);
                    let color = self.res_color(if r.depth == 0 { r.kind } else { Kind::Process });
                    for (j, v) in r.history.iter().skip(r.history.len() - n).enumerate() {
                        let bh = (12.0 * v / peak).round();
                        if bh < 1.0 {
                            continue;
                        }
                        let mut c = color;
                        c[3] *= if j + 1 == n { 1.0 } else { 0.65 };
                        self.quads.push_rect(start + j as f32 * (BAR_W + BAR_GAP), base_y - bh, BAR_W, bh, c);
                    }
                }
            }
            // Idle for.
            let idle = match (&r.state, r.idle) {
                (RowState::Asleep { since, .. }, _) => fmt_idle(since.elapsed()).replace("active", "<1m"),
                (RowState::Busy(t), _) => if t.starts_with("starting") { "starting".to_string() } else { "busy".to_string() },
                (RowState::Inactive(_), _) => String::new(),
                (_, Some(d)) => fmt_idle(d),
                (_, None) => "—".to_string(),
            };
            let idle_c = if idle == "active" || idle == "busy" || idle == "starting" { th.git_added } else if asleep { th.info } else { th.fg_faint };
            let iw = self.text.measure_width(&idle, font_size::SM, FontKind::Ui);
            if idle_w > 0.0 {
                self.text.draw_text_kind(&self.queue, &idle, act_x - space::MD - iw, text_y, font_size::SM, idle_c, FontKind::Ui);
            }
            if asleep && idle_w > 0.0 {
                // Asleep, not broken: a closed eye beside how long.
                self.draw_icon(ASLEEP, act_x - space::MD - iw - space::XS - 8.0, cy, 16.0, th.info);
            }
            // Actions, right-aligned.
            let mut bx = x + w - pad;
            // Room for one: the first (Sleep / Wake / Stop) rather than the last.
            let shown_acts = if tiny { r.actions.len().min(1) } else { r.actions.len() };
            for act in r.actions[..shown_acts].iter().rev() {
                let label = act.label();
                let bw = self.text.measure_width(label, font_size::XS, FontKind::UiMedium) + space::LG * 2.0;
                bx -= bw;
                if bx < act_x {
                    break;
                }
                let bh = 20.0;
                let byy = (cy - bh * 0.5).round();
                let primary = matches!(act, Act::Wake | Act::Enable);
                self.res_small_button(bx, byy, bw, bh, label, primary, hot_at(bx, byy, bw, bh), hot);
                self.push_zone(bx, byy, bw, bh, OverlayHit::Resource(ResHit::Act(rref, *act)));
                bx -= space::XS;
            }
            ry += ROW_H;
        }
        // Scroll thumb.
        if m.rows.len() > visible {
            let track = list_h - space::XS * 2.0;
            let thumb = (track * visible as f32 / m.rows.len() as f32).max(18.0);
            let top = list_y + space::XS + (track - thumb) * scroll as f32 / (m.rows.len() - visible).max(1) as f32;
            self.quads.push_rrect(x + w - 7.0, top, 4.0, thumb, quad::all(2.0), th.scrollbar_thumb);
        }
        // Footnote: what "≈" means, or what will show up here.
        if foot > 0.0 {
            let fy = y + h - FOOT_H + 2.0;
            let note = if m.rows.len() <= 1 {
                "Nothing else runs yet: language servers start when you open a file; terminals, debuggers, the browser panel and Claude appear here when you use them.".to_string()
            } else {
                format!(
                    "≈ estimate. Extensions share one JavaScript runtime: CPU is measured per extension, memory is what the host grew by while each loaded. Sampling cost {} µs.",
                    s.sample_us
                )
            };
            let note = self.fit_ui(&note, font_size::XS, w - pad * 2.0);
            self.text.draw_text_kind(&self.queue, &note, x + pad, fy, font_size::XS, th.fg_faint, FontKind::UiItalic);
        }
    }

    /// The first-run explanation: what the numbers are and what Sleep does.
    /// Returns the y below it.
    fn res_intro(&mut self, x: f32, y: f32, w: f32, mouse: Option<(f32, f32)>) -> f32 {
        let th = self.theme;
        let text = "Everything the editor started, largest first: memory is what Activity Monitor counts (physical footprint), CPU is now, the bars are the last minute or so. Sleep stops a language server and frees its memory; it wakes by itself, with your open files, when one of its files is opened, edited or hovered. Idle servers fall asleep on their own (Settings: Sleep idle language servers).";
        let btn = "Got it";
        let bw = self.text.measure_width(btn, font_size::SM, FontKind::UiMedium) + space::LG * 2.0;
        let lines = self.wrap_ui(text, font_size::SM, (w - space::LG * 3.0 - 16.0 - bw).max(160.0));
        let h = lines.len() as f32 * 17.0 + space::MD * 2.0;
        self.quads.push_shadow(x, y, w, h, quad::all(radius::MD), elevation::LOW.0, elevation::LOW.1, th.shadow);
        self.raised(x, y, w, h, quad::all(radius::MD), mix(th.bg_overlay, th.accent, 0.06));
        self.quads.push_rrect_border(x, y, w, h, quad::all(radius::MD), [0.0; 4], mix(th.border, th.accent, 0.35), 1.0);
        self.draw_icon(icons::INFO, x + space::LG + 8.0, y + space::MD + 9.0, 16.0, th.accent);
        for (i, l) in lines.iter().enumerate() {
            self.text.draw_text_kind(&self.queue, l, x + space::LG + 16.0 + space::SM, y + space::MD + i as f32 * 17.0, font_size::SM, th.fg_muted, FontKind::Ui);
        }
        let bx = x + w - space::LG - bw;
        let by = y + (h - 22.0) * 0.5;
        let hot = mouse.is_some_and(|(mx, my)| mx >= bx && mx < bx + bw && my >= by && my < by + 22.0);
        self.res_button(bx, by, bw, 22.0, btn, None, true, hot);
        self.push_zone(bx, by, bw, 22.0, OverlayHit::Resource(ResHit::DismissIntro));
        y + h
    }

    /// Before the first sample: what the meter is.
    fn res_empty_state(&mut self, x: f32, y: f32, w: f32, auto: &str) {
        let th = self.theme;
        let left = x + space::XL;
        let mut ty = y + space::LG;
        self.draw_icon(PULSE, left + 12.0, ty + 12.0, 24.0, th.accent);
        self.text.draw_text_kind(&self.queue, "Measuring what everything costs…", left + 32.0, ty + 3.0, font_size::LG, th.fg_text, FontKind::UiBold);
        ty += 34.0;
        let paras = [
            "The Resource Meter lists the editor and everything it starts — language servers, the extension host and each extension in it, terminals and what runs in them, debuggers, the browser panel, Claude — with the memory each uses (as Activity Monitor counts it), its CPU now and how long it has been idle.".to_string(),
            format!("Idle language servers fall asleep {auto} and wake by themselves when a file needs them. Sleep, Restart or Stop anything from its row; the total stays in the status bar."),
        ];
        for p in paras {
            for line in self.wrap_ui(&p, font_size::SM, (w - space::XL * 2.0 - 32.0).max(200.0)) {
                self.text.draw_text_kind(&self.queue, &line, left + 32.0, ty, font_size::SM, th.fg_muted, FontKind::Ui);
                ty += 18.0;
            }
            ty += space::SM;
        }
    }

    /// A header button: raised, with an optional icon.
    #[allow(clippy::too_many_arguments)]
    fn res_button(&mut self, x: f32, y: f32, w: f32, h: f32, label: &str, icon: Option<icons::Icon>, primary: bool, hot: bool) {
        let th = self.theme;
        let fill = if primary { mix(th.accent_soft, th.bg_overlay, if hot { 0.0 } else { 0.25 }) } else if hot { th.bg_hover } else { th.bg_overlay };
        self.raised(x, y, w, h, quad::all(radius::SM), fill);
        self.quads.push_rrect_border(x, y, w, h, quad::all(radius::SM), [0.0; 4], if primary { mix(th.accent, th.border, 0.5) } else { th.border }, 1.0);
        let font = if primary { FontKind::UiMedium } else { FontKind::Ui };
        let tw = self.text.measure_width(label, font_size::SM, font);
        let iw = if icon.is_some() { 16.0 + space::XS } else { 0.0 };
        let tx = (x + (w - tw - iw) * 0.5).round();
        if let Some(i) = icon {
            self.draw_icon(i, tx + 8.0, y + h * 0.5, 16.0, if primary { th.fg_text } else { th.fg_muted });
        }
        self.text.draw_text_kind(&self.queue, label, tx + iw, y + (h - 16.0) * 0.5, font_size::SM, if hot || primary { th.fg_text } else { th.fg_muted }, font);
    }

    /// A row's button: quiet until its row is hovered.
    #[allow(clippy::too_many_arguments)]
    fn res_small_button(&mut self, x: f32, y: f32, w: f32, h: f32, label: &str, primary: bool, hot: bool, row_hot: bool) {
        let th = self.theme;
        let fill = if hot {
            th.bg_active
        } else if primary {
            th.accent_soft
        } else if row_hot {
            th.bg_overlay
        } else {
            mix(th.bg_overlay, th.bg_terminal, 0.5)
        };
        self.raised(x, y, w, h, quad::all(radius::SM), fill);
        self.quads.push_rrect_border(x, y, w, h, quad::all(radius::SM), [0.0; 4], if hot { th.border_strong } else { th.border }, 1.0);
        let tw = self.text.measure_width(label, font_size::XS, FontKind::UiMedium);
        let c = if hot || primary || row_hot { th.fg_text } else { th.fg_muted };
        self.text.draw_text_kind(&self.queue, label, (x + (w - tw) * 0.5).round(), y + (h - 15.0) * 0.5, font_size::XS, c, FontKind::UiMedium);
    }
}

/// `TypeScript language server` → `TypeScript` for the legend.
fn short_title(t: &str) -> String {
    let t = t.strip_suffix(" language server").unwrap_or(t);
    let t = t.strip_prefix("Terminal · ").unwrap_or(t);
    if t.chars().count() > 22 {
        t.chars().take(21).collect::<String>() + "…"
    } else {
        t.to_string()
    }
}
