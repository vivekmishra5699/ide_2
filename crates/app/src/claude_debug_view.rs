//! "Claude is driving the debugger": a chip beside the debug state in the
//! status bar (with what Claude did last; a click opens Run and Debug), one
//! in the Run and Debug view's header, and a bar at the foot of that view
//! with the controls and "Take over". (A child module of `renderer`.)

use super::*;

/// Claude's colour, as on the chat panel's sparkle.
const CLAUDE_TINT: [f32; 4] = [0.85, 0.47, 0.34, 1.0];

/// Height the "Claude is debugging" bar takes at the foot of Run and Debug.
pub(super) const CLAUDE_BAR_H: f32 = 64.0;

impl Renderer {
    /// A raised, Claude-tinted chip: sparkle + `label`, `h` tall at
    /// (`x`, `y`). Returns its width.
    fn claude_chip(&mut self, x: f32, y: f32, h: f32, label: &str, text_y: f32) -> f32 {
        let th = self.theme;
        let tw = self.text.measure_width(label, font_size::SM, FontKind::Ui);
        let w = (space::SM + 16.0 + space::XS + tw + space::MD).round();
        let (x, y) = (x.round(), y.round());
        let a = if th.is_light { 0.14 } else { 0.20 };
        let fill = [CLAUDE_TINT[0], CLAUDE_TINT[1], CLAUDE_TINT[2], a];
        let edge = [CLAUDE_TINT[0], CLAUDE_TINT[1], CLAUDE_TINT[2], 0.55];
        self.quads.push_shadow(x, y + 1.0, w, h, quad::all(radius::SM), 3.0, 0.0, th.shadow);
        self.quads.push_rrect_border(x, y, w, h, quad::all(radius::SM), fill, edge, 1.0);
        // Lit top edge, shaded bottom: it stands off the bar.
        self.quads.push_rect(x + radius::SM, y + 1.0, w - radius::SM * 2.0, 1.0, th.highlight());
        self.quads.push_rect(x + radius::SM, y + h - 2.0, w - radius::SM * 2.0, 1.0, th.shade());
        self.draw_icon(icons::SPARKLE, x + space::SM + 8.0, y + h * 0.5, 16.0, CLAUDE_TINT);
        self.text.draw_text_kind(&self.queue, label, x + space::SM + 16.0 + space::XS, text_y, font_size::SM, th.fg_text, FontKind::Ui);
        w
    }

    /// The status-bar chip at `x` (left cluster); returns the x after it.
    /// A click opens Run and Debug, where the controls are.
    pub(super) fn draw_claude_debug_status(&mut self, x: f32, bar_y: f32, text_y: f32, note: &str, mouse: Option<(f32, f32)>) -> f32 {
        let label = self.fit_ui(&format!("Claude · {note}"), font_size::SM, 240.0);
        let (cy, ch) = (bar_y + 3.0, STATUS_BAR_H - 7.0);
        let w = self.claude_chip(x, cy, ch, &label, text_y);
        self.push_zone(x, cy, w, ch, OverlayHit::ClaudeDebug(0));
        if mouse.is_some_and(|(mx, my)| mx >= x && mx < x + w && my >= cy && my < cy + ch) {
            // The keys as bound now (a rebinding shows here too).
            let keys: Vec<String> = [(crate::commands::Command::DebugStart, "continue"), (crate::commands::Command::DebugStepOver, "step over"), (crate::commands::Command::DebugStop, "stop")]
                .iter()
                .filter_map(|&(c, what)| crate::keymap::shortcut(c).map(|k| format!("{k} {what}")))
                .chain(std::iter::once("■ in the chat stops Claude".to_string()))
                .collect();
            self.claude_debug_tip(x, bar_y, &format!("**Claude is driving the debugger** — click for Run and Debug.\n\n{}", keys.join(" · ")));
        }
        x + w
    }

    /// A tooltip above `(x, y)`, drawn at the end of the frame (over the
    /// editor and panels drawn after this).
    fn claude_debug_tip(&mut self, x: f32, y: f32, md: &str) {
        self.late_tip = Some((x, y, md.to_string()));
    }

    /// While Claude drives the session: a raised bar at the foot of the Run
    /// and Debug view saying so, with the controls (Continue, Step, Stop) and
    /// "Take over" (Claude's debugger calls are refused from then on, until
    /// the user asks it again). Drawn after the view's lists, which end
    /// `CLAUDE_BAR_H` higher.
    pub(super) fn draw_claude_debug_bar(&mut self, d: &DebugSession, screen_h: f32, mouse: Option<(f32, f32)>) {
        let th = self.theme;
        let x = ACTIVITY_W + space::SM;
        let w = (self.sidebar_w - x - space::SM).round();
        let y = (screen_h - STATUS_BAR_H - CLAUDE_BAR_H + space::XS).round();
        let h = CLAUDE_BAR_H - space::SM;
        if w < 120.0 {
            return;
        }
        let hot = |bx: f32, by: f32, bw: f32, bh: f32| mouse.is_some_and(|(mx, my)| mx >= bx && mx < bx + bw && my >= by && my < by + bh);
        self.push_zone(x, y, w, h, OverlayHit::Consume);
        self.quads.push_shadow(x, y + 2.0, w, h, quad::all(radius::MD), 8.0, 0.0, th.shadow);
        let fill = mix(th.bg_sidebar, CLAUDE_TINT, if th.is_light { 0.06 } else { 0.09 });
        self.raised(x, y, w, h, quad::all(radius::MD), fill);
        self.quads.push_rrect_border(x, y, w, h, quad::all(radius::MD), [0.0; 4], [CLAUDE_TINT[0], CLAUDE_TINT[1], CLAUDE_TINT[2], 0.45], 1.0);
        // Who and what.
        self.draw_icon(icons::SPARKLE, x + space::SM + 8.0, y + 14.0, 16.0, CLAUDE_TINT);
        let program = d.program.file_name().and_then(|n| n.to_str()).unwrap_or("the program");
        let title = self.fit_ui(&format!("Claude is debugging · {program}"), font_size::SM, w - space::SM * 2.0 - 20.0);
        self.text.draw_text_kind(&self.queue, &title, x + space::SM + 20.0, y + 6.0, font_size::SM, th.fg_text, FontKind::UiMedium);
        // The controls.
        let by = y + 28.0;
        let bh = 24.0;
        let paused = d.state == DebugState::Stopped;
        let mut bx = x + space::SM;
        let mut tip: Option<(f32, String)> = None;
        let with_key = |label: &str, c: crate::commands::Command| match crate::keymap::shortcut(c) {
            Some(k) => format!("{label} ({k})"),
            None => label.to_string(),
        };
        for (icon, k, on, label) in [
            (icons::PLAY, 1u8, paused, with_key("Continue", crate::commands::Command::DebugStart)),
            (icons::STEP_OVER, 2u8, paused, with_key("Step over", crate::commands::Command::DebugStepOver)),
            (icons::STOP, 3u8, true, with_key("Stop the program", crate::commands::Command::DebugStop)),
        ] {
            let bw = 28.0;
            let over = on && hot(bx, by, bw, bh);
            self.raised(bx, by, bw, bh, quad::all(radius::SM), if over { th.bg_active } else { th.bg_hover });
            let tint = if !on { th.fg_faint } else if k == 3 { th.error } else if over { th.fg_text } else { th.fg_muted };
            self.draw_icon(icon, bx + bw * 0.5, by + bh * 0.5, 16.0, tint);
            if on {
                self.push_zone(bx, by, bw, bh, OverlayHit::ClaudeDebug(k));
            }
            if hot(bx, by, bw, bh) {
                tip = Some((bx, label));
            }
            bx += bw + space::XS;
        }
        // "Take over", at the right.
        let label = "Take over";
        let lw = self.text.measure_width(label, font_size::SM, FontKind::UiMedium);
        let tw = (lw + space::LG * 2.0).round();
        let tx = (x + w - space::SM - tw).round();
        if tx > bx + space::XS {
            let over = hot(tx, by, tw, bh);
            self.raised(tx, by, tw, bh, quad::all(radius::SM), if over { mix(th.bg_hover, CLAUDE_TINT, 0.30) } else { mix(th.bg_hover, CLAUDE_TINT, 0.16) });
            self.text.draw_text_kind(&self.queue, label, tx + space::LG, by + 4.0, font_size::SM, th.fg_text, FontKind::UiMedium);
            self.push_zone(tx, by, tw, bh, OverlayHit::ClaudeDebug(4));
            if over {
                tip = Some((tx, "Take over: Claude stops using the debugger until you ask it again; the program stays as it is".to_string()));
            }
        }
        if let Some((tx, text)) = tip {
            self.claude_debug_tip(tx, y, &text);
        }
    }

    /// Run and Debug with nothing running: a button that hands the bug to
    /// Claude, and a line saying what that does. Returns the y below it.
    pub(super) fn draw_claude_debug_hint(&mut self, x: f32, y: f32, mouse: Option<(f32, f32)>) -> f32 {
        let th = self.theme;
        let label = "Ask Claude to debug it";
        let tw = self.text.measure_width(label, font_size::SM, FontKind::UiMedium);
        let (w, h) = ((space::SM + 16.0 + space::XS + tw + space::MD).round(), 24.0);
        let (x, y) = (x.round(), y.round());
        let hot = mouse.is_some_and(|(mx, my)| mx >= x && mx < x + w && my >= y && my < y + h);
        let fill = if hot { th.bg_active } else { th.bg_hover };
        self.quads.push_shadow(x, y + 1.0, w, h, quad::all(radius::MD), 4.0, 0.0, th.shadow);
        self.raised(x, y, w, h, quad::all(radius::MD), fill);
        self.quads.push_rrect_border(x, y, w, h, quad::all(radius::MD), [0.0; 4], th.border, 1.0);
        self.draw_icon(icons::SPARKLE, x + space::SM + 8.0, y + h * 0.5, 16.0, CLAUDE_TINT);
        self.text.draw_text_kind(&self.queue, label, x + space::SM + 16.0 + space::XS, y + 4.0, font_size::SM, th.fg_text, FontKind::UiMedium);
        self.push_zone(x, y, w, h, OverlayHit::AskClaudeToDebug);
        // What it does, wrapped to the sidebar.
        let max_w = (self.sidebar_w - x - space::MD).max(60.0);
        let text = "Claude runs the program, sets breakpoints, steps and reads the variables to find the cause. You watch it here.";
        let mut lines: Vec<String> = vec![String::new()];
        for word in text.split(' ') {
            let cur = lines.last_mut().unwrap();
            let next = if cur.is_empty() { word.to_string() } else { format!("{cur} {word}") };
            if !cur.is_empty() && self.text.measure_width(&next, font_size::SM, FontKind::Ui) > max_w {
                lines.push(word.to_string());
            } else {
                *lines.last_mut().unwrap() = next;
            }
        }
        for (i, line) in lines.iter().take(5).enumerate() {
            self.text.draw_text_kind(&self.queue, line, x, y + h + space::SM + i as f32 * 17.0, font_size::SM, th.fg_faint, FontKind::Ui);
        }
        y + h + space::SM + lines.len().min(5) as f32 * 17.0
    }

    /// The Run and Debug view's header chip, right-aligned in its title row.
    pub(super) fn draw_claude_debug_header(&mut self) {
        let h = 20.0;
        let y = SIDEBAR_TOP + ((TREE_HEADER_H - h) * 0.5).round();
        // After the view's title; a narrow sidebar gets the short label.
        let title_end = ACTIVITY_W + space::LG + self.text.measure_width("RUN AND DEBUG", font_size::XS, FontKind::UiBold) + space::MD;
        for label in ["Claude is driving", "Claude"] {
            let tw = self.text.measure_width(label, font_size::SM, FontKind::Ui);
            let w = (space::SM + 16.0 + space::XS + tw + space::MD).round();
            let x = self.sidebar_w - space::MD - w;
            if x >= title_end {
                self.claude_chip(x, y, h, label, y + 3.0);
                return;
            }
        }
    }
}
