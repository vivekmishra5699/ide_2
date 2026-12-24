//! Drawing for the debugger's own UI (`debug_ui.rs`): the Run and Debug
//! side bar (start row, Variables, Watch, Call Stack, Breakpoints with the
//! exception filters), the floating toolbar over the editor while a
//! session exists, the gutter's breakpoint glyphs, the breakpoint editor
//! under its line and the value popup while hovering code. (A child
//! module of `renderer`.)

use super::*;
use crate::debug_ui::{BpGlyph, DbgHit, DebugUi, EditTarget, SEC_BPS, SEC_STACK, SEC_VARS, SEC_WATCH};

/// A codicon by name, else `fallback`.
fn codicon(name: &str, fallback: icons::Icon) -> icons::Icon {
    icons::codicon(name).map(|c| icons::Icon(&[], c)).unwrap_or(fallback)
}

const ROW: f32 = TREE_ROW_H;
const HEAD: f32 = 26.0;
/// Toolbar buttons, as on Claude's debugging bar.
const BTN_W: f32 = 28.0;
const BTN_H: f32 = 24.0;

impl Renderer {
    /// A breakpoint mark centred on (`cx`, `cy`).
    pub(super) fn draw_bp_glyph(&mut self, cx: f32, cy: f32, g: BpGlyph) {
        let th = self.theme;
        let (name, fb, color) = match g {
            BpGlyph::Plain => ("debug-breakpoint", icons::Icon(&[], '\0'), th.breakpoint),
            BpGlyph::Conditional => ("debug-breakpoint-conditional", icons::Icon(&[], '\0'), th.breakpoint),
            BpGlyph::Log => ("debug-breakpoint-log", icons::Icon(&[], '\0'), th.breakpoint),
            BpGlyph::Disabled => ("debug-breakpoint-disabled", icons::Icon(&[], '\0'), th.fg_faint),
            BpGlyph::Unverified => ("debug-breakpoint-unverified", icons::Icon(&[], '\0'), th.fg_muted),
        };
        let icon = codicon(name, fb);
        if icon.1 != '\0' {
            self.draw_icon(icon, cx, cy, 16.0, color);
            return;
        }
        // No icon font: shapes.
        match g {
            BpGlyph::Unverified => self.quads.push_rrect_border(cx - 5.0, cy - 5.0, 10.0, 10.0, quad::all(5.0), [0.0; 4], color, 1.5),
            BpGlyph::Log => self.quads.push_rrect(cx - 4.0, cy - 4.0, 8.0, 8.0, quad::all(1.0), color),
            _ => {
                self.quads.push_circle(cx, cy, 5.0, color);
                if g == BpGlyph::Conditional {
                    self.quads.push_rect(cx - 3.0, cy - 2.0, 6.0, 1.0, th.bg_editor);
                    self.quads.push_rect(cx - 3.0, cy + 1.0, 6.0, 1.0, th.bg_editor);
                }
            }
        }
    }

    /// The Run and Debug view below its title, down to `bottom`.
    pub(super) fn draw_run_debug(&mut self, debug: Option<&DebugSession>, ui: Option<&DebugUi>, bottom: f32, mouse: Option<(f32, f32)>) {
        let th = self.theme;
        let sx = ACTIVITY_W;
        let w = self.sidebar_w - sx;
        let hot = |x: f32, y: f32, w: f32, h: f32| mouse.is_some_and(|(mx, my)| mx >= x && mx < x + w && my >= y && my < y + h);
        let mut y = SIDEBAR_TOP + TREE_HEADER_H;
        // ---- Fixed top: the session's state, or how to start one.
        match debug {
            Some(d) => {
                let (label, color) = match d.state {
                    DebugState::Launching => ("Starting…".to_string(), th.fg_muted),
                    DebugState::Running => ("Running".to_string(), th.info),
                    DebugState::Stopped => {
                        let at = d.stopped_at.as_ref().map(|(u, l)| format!(" · {}:{l}", u.rsplit('/').next().unwrap_or(""))).unwrap_or_default();
                        (format!("Paused{at}"), th.debug_stopped)
                    }
                    DebugState::Terminated => ("Ended".to_string(), th.fg_faint),
                };
                self.quads.push_circle(sx + space::LG + 3.0, y + 11.0, 3.5, color);
                let lw = w - space::LG * 2.0 - 14.0 - 70.0;
                let label = self.fit_ui(&label, font_size::SM, lw.max(40.0));
                self.text.draw_text_kind(&self.queue, &label, sx + space::LG + 12.0, y + 4.0, font_size::SM, th.fg_text, FontKind::UiMedium);
                // Which thread (click: switch).
                if let Some(t) = d.thread_id {
                    let tl = format!("thread {t}");
                    let tw = self.text.measure_width(&tl, font_size::XS, FontKind::Ui) + space::MD * 2.0;
                    let tx = (self.sidebar_w - space::MD - tw).round();
                    let over = hot(tx, y + 2.0, tw, 18.0);
                    self.raised(tx, y + 2.0, tw, 18.0, quad::all(radius::SM), if over { th.bg_active } else { th.bg_hover });
                    self.text.draw_text_kind(&self.queue, &tl, tx + space::MD, y + 5.0, font_size::XS, th.fg_muted, FontKind::Ui);
                    self.push_zone(tx, y + 2.0, tw, 18.0, OverlayHit::Dbg(DbgHit::Thread));
                }
                y += 26.0;
            }
            None => {
                // [▶ Start Debugging ▾]  [launch.json]
                let last = ui.and_then(|u| u.last_config.as_deref()).filter(|n| !n.is_empty());
                let label = match last {
                    Some(n) => format!("Run {n}"),
                    None => "Start Debugging".to_string(),
                };
                let bx = (sx + space::LG).round();
                let by = (y + space::XS).round();
                let bh = 26.0;
                let avail = w - space::LG * 2.0 - 30.0 - space::XS;
                let label = self.fit_ui(&label, font_size::SM, (avail - 40.0).max(40.0));
                let lw = self.text.measure_width(&label, font_size::SM, FontKind::UiMedium);
                let bw = (space::SM + 16.0 + space::XS + lw + space::MD).round().min(avail);
                let over = hot(bx, by, bw, bh);
                self.quads.push_shadow(bx, by + 1.0, bw, bh, quad::all(radius::MD), 4.0, 0.0, th.shadow);
                self.raised(bx, by, bw, bh, quad::all(radius::MD), if over { th.bg_active } else { th.bg_hover });
                self.quads.push_rrect_border(bx, by, bw, bh, quad::all(radius::MD), [0.0; 4], th.border, 1.0);
                self.draw_icon(codicon("debug-start", icons::PLAY), bx + space::SM + 8.0, by + bh * 0.5, 16.0, th.git_added);
                self.text.draw_text_kind(&self.queue, &label, bx + space::SM + 16.0 + space::XS, by + 5.0, font_size::SM, th.fg_text, FontKind::UiMedium);
                self.push_zone(bx, by, bw, bh, OverlayHit::Dbg(DbgHit::Start));
                // The picker of configurations and targets.
                let px = bx + bw + space::XS;
                let over = hot(px, by, 26.0, bh);
                self.raised(px, by, 26.0, bh, quad::all(radius::MD), if over { th.bg_active } else { th.bg_hover });
                self.draw_icon(icons::CHEVRON_DOWN, px + 13.0, by + bh * 0.5, 16.0, th.fg_muted);
                self.push_zone(px, by, 26.0, bh, OverlayHit::Dbg(DbgHit::PickConfig));
                if over {
                    self.late_tip = Some((px, by, "**Select and Start Debugging…** — `launch.json` configurations first, then what the IDE detected".into()));
                }
                // launch.json: create / open.
                let gx = px + 26.0 + space::XS;
                if gx + 26.0 <= self.sidebar_w - space::SM {
                    let over = hot(gx, by, 26.0, bh);
                    self.raised(gx, by, 26.0, bh, quad::all(radius::MD), if over { th.bg_active } else { th.bg_hover });
                    self.draw_icon(icons::GEAR, gx + 13.0, by + bh * 0.5, 16.0, th.fg_muted);
                    self.push_zone(gx, by, 26.0, bh, OverlayHit::Dbg(DbgHit::AddConfig));
                    if over {
                        self.late_tip = Some((gx, by, "**Add Configuration…** — open `.vscode/launch.json` (a starter one is written for this project if there is none)".into()));
                    }
                }
                y = by + bh + space::MD;
                y = self.draw_claude_debug_hint(sx + space::LG, y, mouse) + space::MD;
            }
        }
        let Some(ui) = ui else { return };
        // ---- Sections, scrolled.
        let top = y;
        let view_h = (bottom - STATUS_BAR_H - top).max(0.0);
        ui.view_h.set(view_h);
        let scroll = ui.scroll.min((ui.content_h.get() - view_h).max(0.0));
        let mut cy = top - scroll;
        let visible = |yy: f32, hh: f32| yy >= top - 0.5 && yy + hh <= top + view_h + 0.5;
        // Rows are hit-tested only where they show.
        self.push_zone(sx, top, w, view_h, OverlayHit::Consume);
        let stopped = debug.filter(|d| d.state == DebugState::Stopped);
        let edit = ui.edit.as_ref();

        // Variables.
        if let Some(d) = debug {
            let flat = crate::dap::flatten_var_tree(&d.variables);
            cy = self.dbg_section(SEC_VARS, "VARIABLES", None, ui, cy, top, view_h, mouse);
            if !ui.collapsed[SEC_VARS as usize] {
                if stopped.is_none() {
                    if visible(cy, ROW) {
                        self.text.draw_text_kind(&self.queue, "Not paused", sx + space::XL, cy + 4.0, font_size::SM, th.fg_faint, FontKind::Ui);
                    }
                    cy += ROW;
                }
                for (i, (_p, depth, n)) in flat.iter().enumerate() {
                    if visible(cy, ROW) {
                        let editing = matches!(edit.map(|e| &e.target), Some(EditTarget::SetVar(k)) if *k == i as u32);
                        if editing {
                            // The name, then the field in place of the value.
                            let tx = sx + space::MD + *depth as f32 * 12.0 + 18.0;
                            let label = format!("{}:", n.name);
                            let label = self.fit_mono(&label, font_size::SM, (w * 0.4).max(30.0));
                            self.text.draw_text_kind(&self.queue, &label, tx, cy + 4.0, font_size::SM, mix(th.accent, th.fg_text, 0.35), FontKind::Mono);
                            let fx = tx + self.text.measure_width(&label, font_size::SM, FontKind::Mono) + space::XS;
                            self.dbg_inline_field(fx, cy + 1.0, self.sidebar_w - space::SM, ui);
                        } else {
                            self.dbg_value_row(sx, cy, w, *depth, &n.name, &n.value, n.variables_reference > 0, n.expanded, false, DbgHit::Var(i as u32), None, mouse);
                        }
                    }
                    cy += ROW;
                }
            }
        }
        // Watch.
        let rows = ui.watch_rows();
        cy = self.dbg_section(SEC_WATCH, "WATCH", Some((DbgHit::WatchAdd, codicon("add", icons::PLUS), "Add Expression")), ui, cy, top, view_h, mouse);
        if !ui.collapsed[SEC_WATCH as usize] {
            for (i, (wi, depth, _p, name, value, kids, open)) in rows.iter().enumerate() {
                if visible(cy, ROW) {
                    let editing = matches!(edit.map(|e| &e.target), Some(EditTarget::Watch(Some(k))) if *k == *wi) && *depth == 0;
                    if editing {
                        self.dbg_inline_field(sx + space::XL + 14.0, cy + 1.0, self.sidebar_w - space::SM, ui);
                    } else {
                        let err = *depth == 0 && ui.watches.get(*wi).is_some_and(|w| w.error.is_some());
                        let val = if debug.is_none() && *depth == 0 { "not available".to_string() } else if value.is_empty() && !err && *depth == 0 { "…".to_string() } else { value.clone() };
                        self.dbg_value_row(sx, cy, w, *depth, name, &val, *kids, *open, err, DbgHit::Watch(i as u32), (*depth == 0).then_some(DbgHit::WatchRemove(i as u32)), mouse);
                    }
                }
                cy += ROW;
            }
            if matches!(edit.map(|e| &e.target), Some(EditTarget::Watch(None))) {
                if visible(cy, ROW) {
                    self.dbg_inline_field(sx + space::XL + 14.0, cy + 1.0, self.sidebar_w - space::SM, ui);
                }
                cy += ROW;
            } else if rows.is_empty() {
                if visible(cy, ROW) {
                    self.text.draw_text_kind(&self.queue, "No expressions — + adds one", sx + space::XL, cy + 4.0, font_size::SM, th.fg_faint, FontKind::Ui);
                }
                cy += ROW;
            }
        }
        // Call stack, whole.
        if let Some(d) = debug {
            cy = self.dbg_section(SEC_STACK, "CALL STACK", None, ui, cy, top, view_h, mouse);
            if !ui.collapsed[SEC_STACK as usize] {
                for (i, f) in d.stack_frames.iter().enumerate() {
                    if visible(cy, ROW) {
                        let current = d.frame_id == Some(f.id) || (d.frame_id.is_none() && i == 0);
                        let over = hot(sx, cy, w, ROW);
                        if current {
                            self.quads.push_rrect(sx + space::XS, cy, w - space::SM, ROW, quad::all(radius::SM), th.bg_selected);
                        } else if over {
                            self.quads.push_rrect(sx + space::XS, cy, w - space::SM, ROW, quad::all(radius::SM), th.bg_hover);
                        }
                        if i == 0 {
                            self.quads.push_circle(sx + space::LG, cy + ROW * 0.5, 3.0, th.debug_stopped);
                        }
                        // `file:line`, the file's name only, at most ~40 % of the row.
                        let loc = f
                            .source
                            .as_ref()
                            .and_then(|s| s.path.clone().or_else(|| s.name.clone()))
                            .map(|n| format!("{}:{}", n.rsplit('/').next().unwrap_or(&n), f.line))
                            .unwrap_or_default();
                        let nx = sx + space::XL + space::XS;
                        let loc = self.fit_ui(&loc, font_size::XS, ((self.sidebar_w - nx) * 0.4).max(30.0));
                        let lw = self.text.measure_width(&loc, font_size::XS, FontKind::Ui);
                        let lx = self.sidebar_w - space::MD - lw;
                        let name = self.fit_ui(&f.name, font_size::SM, (lx - nx - space::SM).max(30.0));
                        self.text.draw_text_kind(&self.queue, &name, nx, cy + 4.0, font_size::SM, if current { th.fg_text } else { th.fg_muted }, FontKind::Ui);
                        self.text.draw_text_kind(&self.queue, &loc, lx, cy + 5.0, font_size::XS, th.fg_faint, FontKind::Ui);
                        self.push_zone(sx, cy, w, ROW, OverlayHit::Dbg(DbgHit::Frame(i as u32)));
                    }
                    cy += ROW;
                }
            }
        }
        // Breakpoints, with the exception filters first.
        let bps = ui.bp_rows();
        let exc = ui.exc_rows();
        cy = self.dbg_section(SEC_BPS, "BREAKPOINTS", None, ui, cy, top, view_h, mouse);
        if !ui.collapsed[SEC_BPS as usize] {
            for (i, (f, on)) in exc.iter().enumerate() {
                if visible(cy, ROW) {
                    let over = hot(sx, cy, w, ROW);
                    if over {
                        self.quads.push_rrect(sx + space::XS, cy, w - space::SM, ROW, quad::all(radius::SM), th.bg_hover);
                    }
                    self.dbg_checkbox(sx + space::XL, cy + ROW * 0.5, *on);
                    let label = self.fit_ui(&f.label, font_size::SM, w - space::XL * 2.0 - 20.0);
                    self.text.draw_text_kind(&self.queue, &label, sx + space::XL + 20.0, cy + 4.0, font_size::SM, th.fg_text, FontKind::Ui);
                    self.push_zone(sx, cy, w, ROW, OverlayHit::Dbg(DbgHit::Exc(i as u8)));
                    if over {
                        if let Some(dsc) = f.description.as_deref().filter(|d| !d.is_empty()) {
                            self.late_tip = Some((sx + space::XL, cy, dsc.to_string()));
                        }
                    }
                }
                cy += ROW;
            }
            for (i, (path, line, b)) in bps.iter().enumerate() {
                if visible(cy, ROW) {
                    let over = hot(sx, cy, w, ROW);
                    if over {
                        self.quads.push_rrect(sx + space::XS, cy, w - space::SM, ROW, quad::all(radius::SM), th.bg_hover);
                    }
                    self.push_zone(sx, cy, w, ROW, OverlayHit::Dbg(DbgHit::Bp(i as u32)));
                    let cbx = sx + space::XL;
                    self.dbg_checkbox(cbx, cy + ROW * 0.5, b.enabled && !ui.all_disabled);
                    self.push_zone(cbx - 8.0, cy, 18.0, ROW, OverlayHit::Dbg(DbgHit::BpCheck(i as u32)));
                    self.draw_bp_glyph(cbx + 20.0, cy + ROW * 0.5, ui.glyph(path, *line));
                    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("?");
                    let nx = cbx + 32.0;
                    let right = self.sidebar_w - space::MD - if over { 20.0 } else { 0.0 };
                    let ln = format!("{}", line + 1);
                    let lnw = self.text.measure_width(&ln, font_size::XS, FontKind::Ui);
                    let name_fit = self.fit_ui(name, font_size::SM, (right - nx - lnw - space::SM).max(20.0));
                    let fg = if b.enabled && !ui.all_disabled { th.fg_text } else { th.fg_faint };
                    self.text.draw_text_kind(&self.queue, &name_fit, nx, cy + 4.0, font_size::SM, fg, FontKind::Ui);
                    let after = nx + self.text.measure_width(&name_fit, font_size::SM, FontKind::Ui) + space::SM;
                    // What makes it special, between the name and the line number.
                    let extra = match (&b.opts.condition, &b.opts.hit, &b.opts.log) {
                        (_, _, Some(m)) => format!("log: {m}"),
                        (Some(c), Some(h), None) => format!("{c} · hit {h}"),
                        (Some(c), None, None) => c.clone(),
                        (None, Some(h), None) => format!("hit {h}"),
                        _ => String::new(),
                    };
                    let room = right - lnw - space::SM - after;
                    if !extra.is_empty() && room > 30.0 {
                        let e = self.fit_mono(&extra, font_size::XS, room);
                        self.text.draw_text_kind(&self.queue, &e, after, cy + 5.0, font_size::XS, th.fg_faint, FontKind::Mono);
                    }
                    self.text.draw_text_kind(&self.queue, &ln, right - lnw, cy + 5.0, font_size::XS, th.fg_muted, FontKind::Ui);
                    if over {
                        let xx = self.sidebar_w - space::MD - 8.0;
                        self.draw_icon(codicon("close", icons::X), xx, cy + ROW * 0.5, 16.0, th.fg_muted);
                        self.push_zone(xx - 9.0, cy, 18.0, ROW, OverlayHit::Dbg(DbgHit::BpRemove(i as u32)));
                        if let Some(Some(why)) = ui.verified.get(&(path.to_path_buf(), *line)) {
                            self.late_tip = Some((nx, cy, format!("**Not placed:** {why}")));
                        }
                    }
                }
                cy += ROW;
            }
            if bps.is_empty() && exc.is_empty() {
                if visible(cy, ROW) {
                    self.text.draw_text_kind(&self.queue, "None — F9 or click the gutter", sx + space::XL, cy + 4.0, font_size::SM, th.fg_faint, FontKind::Ui);
                }
                cy += ROW;
            }
        }
        ui.content_h.set(cy + scroll - top + space::MD);
        // The breakpoint-list header buttons go over the Consume zone.
        let _ = SEC_BPS;
    }

    /// A section header; returns the y below it. `action`: a button at its right.
    #[allow(clippy::too_many_arguments)]
    fn dbg_section(&mut self, sec: u8, title: &str, action: Option<(DbgHit, icons::Icon, &str)>, ui: &DebugUi, y: f32, top: f32, view_h: f32, mouse: Option<(f32, f32)>) -> f32 {
        let th = self.theme;
        let sx = ACTIVITY_W;
        let w = self.sidebar_w - sx;
        if y >= top - 0.5 && y + HEAD <= top + view_h + 0.5 {
            // A hairline above each section but the first.
            if y > top + 1.0 {
                self.quads.push_rect(sx, y, w, 1.0, th.border);
            }
            let open = !ui.collapsed[sec as usize];
            self.draw_icon(if open { icons::CHEVRON_DOWN } else { icons::CHEVRON_RIGHT }, sx + space::MD + 6.0, y + HEAD * 0.5, 16.0, th.fg_muted);
            self.section_label(sx + space::MD + 16.0, y + 8.0, title);
            self.push_zone(sx, y, w, HEAD, OverlayHit::Dbg(DbgHit::Section(sec)));
            let hot = |x: f32, yy: f32, ww: f32, hh: f32| mouse.is_some_and(|(mx, my)| mx >= x && mx < x + ww && my >= yy && my < yy + hh);
            let mut bx = self.sidebar_w - space::MD - 20.0;
            let mut buttons: Vec<(DbgHit, icons::Icon, String)> = Vec::new();
            if let Some((h, i, t)) = action {
                buttons.push((h, i, t.to_string()));
            }
            if sec == SEC_BPS && !ui.bps.is_empty() {
                buttons.push((DbgHit::BpsRemoveAll, codicon("close-all", icons::X), "Remove All Breakpoints".into()));
                let tip = if ui.all_disabled { "Enable All Breakpoints" } else { "Disable All Breakpoints" };
                buttons.push((DbgHit::BpsToggleAll, codicon("activate-breakpoints", icons::CHECK), tip.into()));
            }
            for (h, icon, tip) in buttons {
                let over = hot(bx, y + 3.0, 20.0, 20.0);
                if over {
                    self.quads.push_rrect(bx, y + 3.0, 20.0, 20.0, quad::all(radius::SM), th.bg_hover);
                    self.late_tip = Some((bx, y, tip));
                }
                let on = h == DbgHit::BpsToggleAll && ui.all_disabled;
                self.draw_icon(icon, bx + 10.0, y + HEAD * 0.5, 16.0, if on { th.accent } else if over { th.fg_text } else { th.fg_muted });
                self.push_zone(bx, y + 3.0, 20.0, 20.0, OverlayHit::Dbg(h));
                bx -= 22.0;
            }
        }
        y + HEAD
    }

    /// `name = value` with a disclosure chevron, indented by `depth`.
    #[allow(clippy::too_many_arguments)]
    fn dbg_value_row(&mut self, sx: f32, y: f32, w: f32, depth: usize, name: &str, value: &str, kids: bool, open: bool, err: bool, hit: DbgHit, remove: Option<DbgHit>, mouse: Option<(f32, f32)>) {
        let th = self.theme;
        let over = mouse.is_some_and(|(mx, my)| mx >= sx && mx < sx + w && my >= y && my < y + ROW);
        if over {
            self.quads.push_rrect(sx + space::XS, y, w - space::SM, ROW, quad::all(radius::SM), th.bg_hover);
        }
        self.push_zone(sx, y, w, ROW, OverlayHit::Dbg(hit));
        let x = sx + space::MD + depth as f32 * 12.0;
        if kids {
            self.draw_icon(if open { icons::CHEVRON_DOWN } else { icons::CHEVRON_RIGHT }, x + 8.0, y + ROW * 0.5, 16.0, th.fg_faint);
        }
        let tx = x + 18.0;
        let right = self.sidebar_w - space::MD - if over && remove.is_some() { 20.0 } else { 0.0 };
        let name_w = self.text.measure_width(name, font_size::SM, FontKind::Mono).min((right - tx) * 0.55);
        let name_fit = self.fit_mono(name, font_size::SM, name_w + 1.0);
        self.text.draw_text_kind(&self.queue, &name_fit, tx, y + 4.0, font_size::SM, mix(th.accent, th.fg_text, 0.35), FontKind::Mono);
        let vx = tx + self.text.measure_width(&name_fit, font_size::SM, FontKind::Mono);
        // A scope group ("Globals") or a value-less node: just the name.
        if value.is_empty() {
            return self.dbg_row_remove(over, remove, y);
        }
        let sep = ": ";
        self.text.draw_text_kind(&self.queue, sep, vx, y + 4.0, font_size::SM, th.fg_faint, FontKind::Mono);
        let vx = vx + self.text.measure_width(sep, font_size::SM, FontKind::Mono);
        if right > vx + 8.0 {
            let v = self.fit_mono(&value.replace('\n', " "), font_size::SM, right - vx);
            self.text.draw_text_kind(&self.queue, &v, vx, y + 4.0, font_size::SM, if err { th.error } else { th.fg_muted }, FontKind::Mono);
        }
        self.dbg_row_remove(over, remove, y);
    }

    /// A row's remove button, shown while the pointer is on the row.
    fn dbg_row_remove(&mut self, over: bool, remove: Option<DbgHit>, y: f32) {
        if let (true, Some(r)) = (over, remove) {
            let xx = self.sidebar_w - space::MD - 8.0;
            self.draw_icon(codicon("close", icons::X), xx, y + ROW * 0.5, 16.0, self.theme.fg_muted);
            self.push_zone(xx - 9.0, y, 18.0, ROW, OverlayHit::Dbg(r));
        }
    }

    /// `text` cut to `max_w` in the code font, with an ellipsis.
    fn fit_mono(&mut self, text: &str, size: f32, max_w: f32) -> String {
        let cw = self.text.monospace_char_width(size).max(1.0);
        let n = (max_w / cw).floor().max(1.0) as usize;
        if text.chars().count() <= n {
            text.to_string()
        } else {
            let mut s: String = text.chars().take(n.saturating_sub(1)).collect();
            s.push('…');
            s
        }
    }

    fn dbg_checkbox(&mut self, cx: f32, cy: f32, on: bool) {
        let th = self.theme;
        let (x, y) = ((cx - 7.0).round(), (cy - 7.0).round());
        if on {
            self.quads.push_rrect(x, y, 14.0, 14.0, quad::all(3.0), th.accent);
            self.draw_icon(icons::CHECK, x + 7.0, y + 7.0, 16.0, th.bg_editor);
        } else {
            self.quads.push_rrect_border(x, y, 14.0, 14.0, quad::all(3.0), th.bg_input, th.border_strong, 1.0);
        }
    }

    /// The inline field (watch, value) in a side-bar row from `x` to `right`.
    fn dbg_inline_field(&mut self, x: f32, y: f32, right: f32, ui: &DebugUi) {
        let th = self.theme;
        let Some(e) = ui.edit.as_ref() else { return };
        let w = (right - x).max(40.0);
        let h = ROW - 2.0;
        self.quads.push_rrect_border(x, y, w, h, quad::all(radius::SM), th.bg_input, th.border_focus, 1.0);
        self.push_zone(x, y, w, h, OverlayHit::Dbg(DbgHit::EditBody));
        if e.text.is_empty() {
            let hint = match e.target {
                EditTarget::Watch(_) => "Expression to watch",
                _ => "New value",
            };
            self.text.draw_text_kind(&self.queue, hint, x + 6.0, y + 3.0, font_size::SM, th.fg_faint, FontKind::Mono);
        }
        self.draw_field_line(x + 6.0, y + 3.0, w - 12.0, 15.0, &e.text, e.field, font_size::SM, FontKind::Mono, th.fg_text, true);
    }

    /// Over the editor: the toolbar while a session exists, the breakpoint
    /// editor under its line, and the value under the pointer.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_debug_overlays(&mut self, debug: Option<&DebugSession>, ui: Option<&DebugUi>, active: &OpenFile, xy: &dyn Fn(u32, u32, &str) -> (f32, f32), right: f32, h: f32, mouse: Option<(f32, f32)>) {
        if let Some(ui) = ui {
            if let Some(e) = ui.edit.as_ref() {
                if let EditTarget::Bp { path, line } = &e.target {
                    if *path == active.path {
                        self.dbg_bp_editor(ui, active, *line, xy, mouse);
                    }
                }
            }
            if let (Some(hv), true) = (ui.hover.as_ref(), debug.is_some_and(|d| d.state == DebugState::Stopped)) {
                if hv.group == self.focused_group {
                    let text = active.editor.buffer.line(hv.line as usize).unwrap_or_default();
                    let (ax, ay) = xy(hv.line, hv.col, &text);
                    if ay >= self.ed_top() && ay < self.editor_bottom(h) {
                        self.dbg_hover_popup(ui, ax, ay + line_height() + 2.0, right, h, mouse);
                    }
                } else if let Some((ax, ay)) = self.dbg_hover_anchor {
                    // Over another pane's text (`dbg_hover_anchor_for`),
                    // kept inside that pane.
                    let prev = self.ed_override.replace(self.pane_rect(hv.group));
                    self.dbg_hover_popup(ui, ax, ay + line_height() + 2.0, right, h, mouse);
                    self.ed_override = prev;
                }
            }
        }
        if let Some(d) = debug {
            self.dbg_toolbar(d, mouse);
        }
    }

    /// The breakpoint editor: a band under `line` with the kind chips
    /// (Expression / Hit Count / Log Message) and the field.
    fn dbg_bp_editor(&mut self, ui: &DebugUi, active: &OpenFile, line: u32, xy: &dyn Fn(u32, u32, &str) -> (f32, f32), mouse: Option<(f32, f32)>) {
        let th = self.theme;
        let Some(e) = ui.edit.as_ref() else { return };
        let text = active.editor.buffer.line(line as usize).unwrap_or_default();
        let (_, ly) = xy(line, 0, &text);
        let y = ly + line_height();
        let (ex0, ex1) = self.ed();
        let x = ex0 + self.gutter_w() - 8.0;
        // Within the pane (a narrow one too), at most 720 px.
        let w = (ex1 - SCROLLBAR_W - x - space::LG).clamp(120.0, 720.0);
        let labels = ["Expression", "Hit Count", "Log Message"];
        let chips_w: f32 = labels.iter().map(|l| self.text.measure_width(l, font_size::XS, FontKind::UiMedium) + space::MD * 2.0 + space::XS).sum();
        // No room for the field beside the chips: it goes under them.
        let two_rows = w - chips_w - space::SM * 3.0 < 160.0;
        let bh = if two_rows { 62.0 } else { 34.0 };
        // Chips with less padding when even alone they do not fit.
        let pad = if chips_w + space::SM * 2.0 > w { space::SM } else { space::MD };
        if y < self.ed_top() || y > self.editor_bottom(self.lh()) - bh {
            return;
        }
        self.quads.push_shadow(x, y + 2.0, w, bh, quad::all(radius::MD), 10.0, 0.0, th.shadow);
        self.raised(x, y, w, bh, quad::all(radius::MD), th.bg_overlay);
        self.quads.push_rrect_border(x, y, w, bh, quad::all(radius::MD), [0.0; 4], th.border_focus, 1.0);
        self.push_zone(x, y, w, bh, OverlayHit::Dbg(DbgHit::EditBody));
        // Kind chips.
        let mut cx = x + space::SM;
        for (k, label) in labels.iter().enumerate() {
            let lw = self.text.measure_width(label, font_size::XS, FontKind::UiMedium) + pad * 2.0;
            let on = e.kind as usize == k;
            let over = mouse.is_some_and(|(mx, my)| mx >= cx && mx < cx + lw && my >= y + 7.0 && my < y + 27.0);
            let fill = if on { mix(th.bg_overlay, th.accent, 0.30) } else if over { th.bg_hover } else { [0.0; 4] };
            self.quads.push_rrect(cx, y + 7.0, lw, 20.0, quad::all(radius::SM), fill);
            self.text.draw_text_kind(&self.queue, label, cx + pad, y + 10.0, font_size::XS, if on { th.fg_text } else { th.fg_muted }, FontKind::UiMedium);
            self.push_zone(cx, y + 7.0, lw, 20.0, OverlayHit::Dbg(DbgHit::EditKind(k as u8)));
            cx += lw + space::XS;
        }
        let (fx, fy) = if two_rows { (x + space::SM, y + 33.0) } else { (cx + space::SM, y + 5.0) };
        let fw = x + w - space::SM - fx;
        if fw < 40.0 {
            return;
        }
        let y = fy - 5.0;
        self.quads.push_rrect_border(fx, y + 5.0, fw, 24.0, quad::all(radius::SM), th.bg_input, th.border, 1.0);
        if e.text.is_empty() {
            let hint = match e.kind {
                0 => "Break when this is true (Enter to save, Esc to cancel)",
                1 => "Break when the hit count is met, e.g. 3 or >= 5",
                _ => "Message to log; {expression} is replaced by its value",
            };
            let hint = self.fit_ui(hint, font_size::SM, fw - 12.0);
            self.text.draw_text_kind(&self.queue, &hint, fx + 6.0, y + 9.0, font_size::SM, th.fg_faint, FontKind::Ui);
        }
        self.draw_field_line(fx + 6.0, y + 9.0, fw - 12.0, 16.0, &e.text, e.field, font_size::SM, FontKind::Mono, th.fg_text, true);
    }

    /// Pane `g` (not the focused one, showing `files[idx]`) was just drawn
    /// with layout `o`: when the debugger's value popup is for it, where
    /// its word is (the popup is drawn with the other overlays).
    pub(super) fn dbg_hover_anchor_for(&mut self, a: &super::pane_view::PaneArgs<'_>, idx: usize, g: usize, o: &super::pane_view::PaneOut) {
        let Some(hv) = a.extras.dbg.and_then(|u| u.hover.as_ref()).filter(|h| h.group == g) else { return };
        let (Some(&first), Some(&last)) = (o.disp.first(), o.disp.last()) else { return };
        if hv.line < first || hv.line > last {
            return;
        }
        let f = &a.files[idx];
        let text = f.editor.buffer.line(hv.line as usize).unwrap_or_default();
        let row = o.disp.partition_point(|&l| l <= hv.line).saturating_sub(1);
        let y = o.first_line_y + (row as u32 + o.inline.gap_at(o.drows.iter().position(|r| r.line >= hv.line).unwrap_or(o.drows.len()))) as f32 * line_height();
        let char_w = self.text.monospace_char_width(self.font_size);
        let x = o.content_x + (visual_col(&text, hv.col as usize) + inlay_cells(line_inlays(&f.inlays, hv.line), hv.col as usize, false)) as f32 * char_w;
        self.dbg_hover_anchor = Some((x, y));
    }

    /// The value popup while hovering code: the value, expandable.
    fn dbg_hover_popup(&mut self, ui: &DebugUi, x: f32, y: f32, right: f32, h: f32, mouse: Option<(f32, f32)>) {
        let th = self.theme;
        let rows = ui.hover_rows();
        if rows.is_empty() {
            return;
        }
        let shown = rows.len().min(14);
        let cw = self.text.monospace_char_width(font_size::SM);
        let longest = rows.iter().take(shown).map(|(d, _, n)| d * 2 + n.name.chars().count() + 2 + n.value.chars().count().min(70)).max().unwrap_or(10);
        let w = ((longest as f32 + 4.0) * cw + 28.0).clamp(160.0, 560.0);
        let ph = shown as f32 * ROW + space::SM;
        let x = x.min(right - w - space::SM).max(self.ed().0);
        let y = if y + ph > self.editor_bottom(h) { (y - ph - line_height() - 4.0).max(self.ed_top()) } else { y };
        self.surface(x, y, w, ph, radius::MD, elevation::MED);
        self.push_zone(x, y, w, ph, OverlayHit::Dbg(DbgHit::Hover(u32::MAX)));
        let mut ry = y + space::XS;
        for (i, (depth, _p, n)) in rows.iter().take(shown).enumerate() {
            let over = mouse.is_some_and(|(mx, my)| mx >= x && mx < x + w && my >= ry && my < ry + ROW);
            if over && n.variables_reference > 0 {
                self.quads.push_rrect(x + space::XS, ry, w - space::SM, ROW, quad::all(radius::SM), th.bg_hover);
            }
            let ix = x + space::SM + *depth as f32 * 12.0;
            if n.variables_reference > 0 {
                self.draw_icon(if n.expanded { icons::CHEVRON_DOWN } else { icons::CHEVRON_RIGHT }, ix + 7.0, ry + ROW * 0.5, 16.0, th.fg_faint);
            }
            let tx = ix + 16.0;
            let name_fit = self.fit_mono(&n.name, font_size::SM, (w * 0.5).max(40.0));
            self.text.draw_text_kind(&self.queue, &name_fit, tx, ry + 4.0, font_size::SM, mix(th.accent, th.fg_text, 0.35), FontKind::Mono);
            let vx = tx + self.text.measure_width(&name_fit, font_size::SM, FontKind::Mono) + cw;
            let v = format!(": {}", n.value.replace('\n', " "));
            let v = self.fit_mono(&v, font_size::SM, (x + w - space::SM - vx + cw).max(20.0));
            self.text.draw_text_kind(&self.queue, &v, vx - cw, ry + 4.0, font_size::SM, th.fg_text, FontKind::Mono);
            self.push_zone(x, ry, w, ROW, OverlayHit::Dbg(DbgHit::Hover(i as u32)));
            ry += ROW;
        }
    }

    /// The floating toolbar: continue / pause, step over / into / out,
    /// restart, stop — at the top of the editor while a session exists.
    fn dbg_toolbar(&mut self, d: &DebugSession, mouse: Option<(f32, f32)>) {
        let th = self.theme;
        let paused = d.state == DebugState::Stopped;
        // Tooltips carry the keys the keymap binds now.
        use crate::commands::Command as C;
        let tip = |label: &str, c: C| match c.shortcut() {
            Some(k) => format!("{label} ({k})"),
            None => label.to_string(),
        };
        let (t0, t1, t2, t3, t4, t5) = (
            if paused { tip("Continue", C::DebugStart) } else { tip("Pause", C::DebugPause) },
            tip("Step Over", C::DebugStepOver),
            tip("Step Into", C::DebugStepInto),
            tip("Step Out", C::DebugStepOut),
            tip("Restart", C::DebugRestart),
            tip("Stop", C::DebugStop),
        );
        let buttons: [(icons::Icon, u8, bool, &str); 6] = [
            if paused { (codicon("debug-continue", icons::PLAY), 0, true, t0.as_str()) } else { (codicon("debug-pause", icons::PAUSE), 0, d.state != DebugState::Terminated, t0.as_str()) },
            (codicon("debug-step-over", icons::STEP_OVER), 1, paused, t1.as_str()),
            (codicon("debug-step-into", icons::STEP_INTO), 2, paused, t2.as_str()),
            (codicon("debug-step-out", icons::STEP_OUT), 3, paused, t3.as_str()),
            (codicon("debug-restart", icons::REFRESH), 4, true, t4.as_str()),
            (codicon("debug-stop", icons::STOP), 5, true, t5.as_str()),
        ];
        let pad = space::XS;
        let tw = buttons.len() as f32 * (BTN_W + space::XS) - space::XS + pad * 2.0;
        let th_h = BTN_H + pad * 2.0;
        let (ex0, ex1) = self.ed();
        let x = ((ex0 + ex1) * 0.5 - tw * 0.5).round().max(ex0 + space::SM);
        // Over the focused pane's breadcrumbs (in a pane tree, not over
        // the top pane's when a lower one has the focus).
        let y = (self.ed_tab_y() + TAB_H + 1.0).round();
        let hot = |bx: f32, by: f32, bw: f32, bh: f32| mouse.is_some_and(|(mx, my)| mx >= bx && mx < bx + bw && my >= by && my < by + bh);
        self.quads.push_shadow(x, y + 2.0, tw, th_h, quad::all(radius::MD), 10.0, 0.0, th.shadow);
        self.raised(x, y, tw, th_h, quad::all(radius::MD), th.bg_overlay);
        self.quads.push_rrect_border(x, y, tw, th_h, quad::all(radius::MD), [0.0; 4], th.border, 1.0);
        self.push_zone(x, y, tw, th_h, OverlayHit::Consume);
        let mut bx = x + pad;
        let by = y + pad;
        let mut tip: Option<(f32, &str)> = None;
        for (icon, k, on, label) in buttons {
            let over = on && hot(bx, by, BTN_W, BTN_H);
            self.raised(bx, by, BTN_W, BTN_H, quad::all(radius::SM), if over { th.bg_active } else { th.bg_hover });
            let tint = if !on {
                th.fg_faint
            } else if k == 5 {
                th.error
            } else if k == 0 && paused {
                th.git_added
            } else if k == 4 {
                th.git_added
            } else if over {
                th.fg_text
            } else {
                th.info
            };
            self.draw_icon(icon, bx + BTN_W * 0.5, by + BTN_H * 0.5, 16.0, tint);
            if on {
                self.push_zone(bx, by, BTN_W, BTN_H, OverlayHit::Dbg(DbgHit::Tool(k)));
            }
            if hot(bx, by, BTN_W, BTN_H) {
                tip = Some((bx, label));
            }
            bx += BTN_W + space::XS;
        }
        if let Some((tx, t)) = tip {
            self.late_tip = Some((tx, y + 4.0, t.to_string()));
        }
    }
}
