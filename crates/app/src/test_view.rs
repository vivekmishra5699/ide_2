//! Drawing for running tests (`test_ui.rs`): the run marks in the gutter's
//! run slot (play, running, passed, failed, skipped), coverage on the
//! profiler's strip at the gutter's edge with a faint wash behind
//! uncovered lines, the Test Explorer side bar and the status bar summary.
//! (A child module of `renderer`.)

use super::*;
use crate::test_ui::{ExRow, MarkState, PaneView, TestHit, Tests};

/// A codicon by name, else `fallback`.
fn codicon(name: &str, fallback: icons::Icon) -> icons::Icon {
    icons::codicon(name).map(|c| icons::Icon(&[], c)).unwrap_or(fallback)
}

fn with_alpha(mut c: [f32; 4], a: f32) -> [f32; 4] {
    c[3] = a;
    c
}

const ROW: f32 = TREE_ROW_H;
const FIELD_H: f32 = 26.0;
const BTN: f32 = 22.0;
/// The output panel under the tree (a selected test's failure).
const OUT_H: f32 = 150.0;

impl Renderer {
    /// The icon and colour a state shows with.
    pub(super) fn test_state_icon(&self, st: MarkState, kind: crate::runnables::RKind, hot: bool) -> (icons::Icon, [f32; 4]) {
        let th = self.theme;
        let green = th.git_added;
        match st {
            MarkState::Idle if kind == crate::runnables::RKind::Main => (codicon("play", icons::PLAY), if hot { green } else { with_alpha(th.fg_muted, 0.9) }),
            MarkState::Idle => (codicon("play", icons::PLAY), if hot { green } else { with_alpha(green, 0.62) }),
            MarkState::Running => (codicon("loading", icons::REFRESH), th.info),
            MarkState::Passed => (codicon("pass-filled", icons::CHECK_CIRCLE), green),
            MarkState::Failed => (codicon("error", icons::ERROR), th.error),
            MarkState::Skipped => (icons::MINUS, th.fg_faint),
        }
    }

    /// Run marks and coverage on a pane's rows on screen: `rows` is
    /// (buffer line, row top, first row of its line); `file` the pane's
    /// file index (click targets name it).
    pub(super) fn draw_test_gutter(&mut self, v: &PaneView, show_marks: bool, file: usize, rows: &[(u32, f32, bool)], gutter_x: f32, ed_right: f32, mouse: Option<(f32, f32)>) {
        let th = self.theme;
        let lh = line_height();
        // Coverage: the profiler's strip, green where run, red where not,
        // and a faint red wash behind lines never run.
        if !v.cov.is_empty() {
            for &(line, y, _) in rows {
                let Ok(i) = v.cov.binary_search_by_key(&line, |c| c.0) else { continue };
                let hits = v.cov[i].1;
                if hits > 0 {
                    self.quads.push_rect(gutter_x + 1.0, y, 3.0, lh, with_alpha(th.git_added, 0.75));
                } else {
                    self.quads.push_rect(gutter_x + 1.0, y, 3.0, lh, with_alpha(th.error, 0.85));
                    let a = if th.is_light { 0.07 } else { 0.075 };
                    self.quads.push_rect(gutter_x + self.gutter_w(), y, (ed_right - gutter_x - self.gutter_w()).max(0.0), lh, with_alpha(th.error, a));
                }
            }
        }
        if !show_marks || v.marks.is_empty() {
            return;
        }
        let sx = gutter_x + RUN_SLOT_X;
        for &(line, y, first) in rows {
            if !first {
                continue;
            }
            let Ok(i) = v.marks.binary_search_by_key(&line, |m| m.line) else { continue };
            let m = v.marks[i];
            let hot = mouse.is_some_and(|(mx, my)| mx >= sx && mx < sx + RUN_SLOT_W && my >= y && my < y + lh);
            if hot {
                self.quads.push_rrect(sx, y + 1.0, RUN_SLOT_W, lh - 2.0, quad::all(radius::SM), th.bg_active);
                let what = match (m.kind, m.state) {
                    (crate::runnables::RKind::Main, _) => "**Run** this program (⌘R) — right-click: Debug",
                    (crate::runnables::RKind::Suite, _) => "**Run** these tests — right-click: Debug, Run with Coverage",
                    (_, MarkState::Failed) => "**Failed** — click to run again; right-click: Debug, Run with Coverage",
                    (_, MarkState::Passed) => "**Passed** — click to run again; right-click: Debug, Run with Coverage",
                    _ => "**Run** this test — right-click: Debug, Run with Coverage",
                };
                self.late_tip = Some((sx + RUN_SLOT_W + 4.0, y + lh, what.to_string()));
            }
            let (icon, color) = self.test_state_icon(m.state, m.kind, hot);
            let size = if m.state == MarkState::Idle { 11.0 } else { 12.0 };
            self.draw_icon(icon, sx + RUN_SLOT_W * 0.5, y + lh * 0.5, size, color);
            self.push_zone(sx, y, RUN_SLOT_W, lh, OverlayHit::Tests(TestHit::Gutter(line, file as u32)));
        }
    }

    /// The status bar summary: `✓ 12  ✗ 1`, or a run going.
    pub(super) fn draw_tests_chip(&mut self, t: Option<&Tests>, lx: f32, sb_y: f32, text_y: f32, cy: f32, mouse: Option<(f32, f32)>) -> f32 {
        let Some(c) = t.and_then(|t| t.chip.as_ref()) else { return lx };
        let th = self.theme;
        let mut parts: Vec<(icons::Icon, String, [f32; 4])> = Vec::new();
        if c.running {
            parts.push((codicon("loading", icons::REFRESH), "Running tests".into(), th.info));
        } else {
            parts.push((codicon("pass-filled", icons::CHECK_CIRCLE), c.passed.to_string(), th.git_added));
            parts.push((codicon("error", icons::ERROR), c.failed.to_string(), if c.failed > 0 { th.error } else { th.fg_faint }));
            if c.skipped > 0 {
                parts.push((icons::MINUS, c.skipped.to_string(), th.fg_faint));
            }
        }
        let mut w = space::SM;
        for (_, s, _) in &parts {
            w += 14.0 + space::XS + self.text.measure_width(s, font_size::SM, FontKind::Ui) + space::SM;
        }
        let x = lx.round();
        let hot = mouse.is_some_and(|(mx, my)| my >= sb_y && mx >= x && mx < x + w);
        if hot {
            self.quads.push_rect(x, sb_y + 1.0, w, STATUS_BAR_H - 1.0, th.bg_hover);
            self.late_tip = Some((x, sb_y - 4.0, "**Tests** — the last run; click for the Test Explorer".into()));
        }
        let mut px = x + space::SM;
        for (icon, s, color) in parts {
            self.draw_icon(icon, px + 7.0, cy, 14.0, color);
            px += 14.0 + space::XS;
            self.text.draw_text_kind(&self.queue, &s, px, text_y, font_size::SM, th.fg_status_text, FontKind::Ui);
            px += self.text.measure_width(&s, font_size::SM, FontKind::Ui) + space::SM;
        }
        self.push_zone(x, sb_y, w, STATUS_BAR_H, OverlayHit::Tests(TestHit::Chip));
        x + w + space::SM
    }

    fn test_head_btn(&mut self, x: f32, y: f32, icon: icons::Icon, color: [f32; 4], tip: &str, hit: TestHit, on: bool, mouse: Option<(f32, f32)>) {
        let th = self.theme;
        let hot = mouse.is_some_and(|(mx, my)| mx >= x && mx < x + BTN && my >= y && my < y + BTN);
        if on {
            self.quads.push_rrect_border(x, y, BTN, BTN, quad::all(radius::SM), th.accent_soft, with_alpha(th.accent, 0.6), 1.0);
        } else if hot {
            self.quads.push_rrect(x, y, BTN, BTN, quad::all(radius::SM), th.bg_active);
        }
        self.draw_icon(icon, x + BTN * 0.5, y + BTN * 0.5, 16.0, if hot || on { th.fg_text } else { color });
        if hot {
            self.late_tip = Some((x, y + BTN + 2.0, tip.to_string()));
        }
        self.push_zone(x, y, BTN, BTN, OverlayHit::Tests(hit));
    }

    /// The Test Explorer side bar.
    pub(super) fn draw_test_explorer(&mut self, sx: f32, screen_h: f32, t: Option<&Tests>, mouse: Option<(f32, f32)>) {
        let th = self.theme;
        let right = self.sidebar_w - 1.0;
        let pw = right - sx;
        let bottom = screen_h - STATUS_BAR_H;
        self.section_label(sx + space::LG, SIDEBAR_TOP + 9.0, "TESTING");
        let Some(t) = t else { return };
        let running = t.run.is_some();
        // ---- Header buttons, right-aligned.
        let by = SIDEBAR_TOP + (TREE_HEADER_H - BTN) * 0.5;
        let mut bx = right - space::SM - BTN;
        self.test_head_btn(bx, by, codicon("collapse-all", icons::COLLAPSE_ALL), th.fg_muted, "**Collapse All**", TestHit::CollapseAll, false, mouse);
        bx -= BTN + 2.0;
        if t.coverage.is_some() {
            self.test_head_btn(bx, by, codicon("coverage", icons::CHECK_CIRCLE), th.fg_muted, "**Show Coverage** — tint covered / uncovered lines", TestHit::ToggleCoverage, t.coverage_on, mouse);
            bx -= BTN + 2.0;
        }
        if running {
            self.test_head_btn(bx, by, codicon("debug-stop", icons::STOP), th.error, "**Stop** the run", TestHit::Stop, false, mouse);
        } else {
            self.test_head_btn(bx, by, codicon("debug-rerun", icons::REFRESH), th.fg_muted, "**Run Failed Tests**", TestHit::RunFailed, false, mouse);
        }
        bx -= BTN + 2.0;
        self.test_head_btn(bx, by, codicon("run-all", icons::PLAY), th.git_added, "**Run All Tests**", TestHit::RunAll, false, mouse);
        // ---- Filter box and "failed only".
        let fy = SIDEBAR_TOP + TREE_HEADER_H + space::XS;
        let fx = sx + space::MD;
        let fw = pw - space::MD * 2.0 - BTN - space::XS;
        let ex = &t.ex;
        let border = if ex.focused { th.border_focus } else { th.border };
        self.quads.push_rrect_border(fx, fy, fw, FIELD_H, quad::all(radius::SM), th.bg_input, border, 1.0);
        self.draw_icon(icons::FILTER, fx + 12.0, fy + FIELD_H * 0.5, 13.0, th.fg_faint);
        let tx = fx + 24.0;
        let ty = fy + (FIELD_H - 14.0) * 0.5;
        if ex.filter.is_empty() && !ex.focused {
            self.text.draw_text_kind(&self.queue, "Filter (e.g. adds, math.test)", tx, ty, font_size::SM, th.fg_faint, FontKind::Ui);
        } else {
            self.draw_field_line(tx, ty, fw - 30.0, 16.0, &ex.filter, ex.field, 12.0, FontKind::Ui, th.fg_text, ex.focused);
        }
        self.push_zone(fx, fy, fw, FIELD_H, OverlayHit::Tests(TestHit::Filter));
        let ox = fx + fw + space::XS;
        self.test_head_btn(ox, fy + 2.0, codicon("error", icons::ERROR), th.fg_muted, "**Show only failed tests**", TestHit::FailedOnly, ex.failed_only, mouse);
        // ---- Summary line.
        let sy = fy + FIELD_H + space::SM;
        let summary = match (&t.run, &t.chip) {
            (Some(r), _) => format!("Running {}…", r.label),
            (None, Some(c)) => {
                let mut s = format!("{} passed · {} failed", c.passed, c.failed);
                if c.skipped > 0 {
                    s.push_str(&format!(" · {} skipped", c.skipped));
                }
                s
            }
            (None, None) if !t.scanned => "Looking for tests…".to_string(),
            (None, None) => {
                let n = ex.rows.first().map(|r| r.detail.clone()).unwrap_or_default();
                format!("{n} found · not run yet")
            }
        };
        let scol = match (&t.run, &t.chip) {
            (Some(_), _) => th.info,
            (None, Some(c)) if c.failed > 0 => th.error,
            (None, Some(_)) => th.git_added,
            _ => th.fg_muted,
        };
        self.quads.push_circle(sx + space::LG + 3.0, sy + 8.0, 3.5, scol);
        let summary = self.fit_ui(&summary, font_size::SM, pw - space::LG * 2.0 - 12.0);
        self.text.draw_text_kind(&self.queue, &summary, sx + space::LG + 12.0, sy + 1.0, font_size::SM, th.fg_muted, FontKind::Ui);
        // ---- Output of the selected test, and coverage, at the foot.
        let sel_row: Option<&ExRow> = ex.selected.and_then(|i| ex.rows.get(i)).filter(|r| r.id.is_some());
        let sel_res = sel_row.and_then(|r| t.results.get(&r.path).and_then(|m| m.get(r.id.as_deref().unwrap_or(""))));
        let cov_h = if ex.cov_rows.is_empty() { 0.0 } else { (28.0 + ROW * ex.cov_rows.len().min(6) as f32).min(28.0 + ROW * 6.0) };
        let out_h = if sel_res.is_some() { OUT_H } else { 0.0 };
        let top = sy + 22.0;
        let list_bottom = (bottom - cov_h - out_h).max(top + ROW);
        let view_rows = ((list_bottom - top) / ROW).floor().max(1.0) as usize;
        ex.view_rows.set(view_rows);
        self.push_zone(sx, top, pw, list_bottom - top, OverlayHit::Consume);
        if ex.rows.len() <= 1 && t.scanned && ex.rows.first().is_none_or(|r| r.detail.starts_with("0 ")) {
            let msg = if ex.filter.is_empty() && !ex.failed_only { "No tests found. Test files are found by name (*.test.js, test_*.py, *_test.go, …) and Rust files with #[test]." } else { "No test matches the filter." };
            let lines = self.wrap_ui(msg, font_size::SM, pw - space::LG * 2.0);
            for (k, l) in lines.iter().enumerate() {
                self.text.draw_text_kind(&self.queue, l, sx + space::LG, top + ROW + k as f32 * 18.0, font_size::SM, th.fg_faint, FontKind::Ui);
            }
        }
        let start = ex.scroll.min(ex.rows.len().saturating_sub(1));
        for (k, r) in ex.rows.iter().enumerate().skip(start).take(view_rows) {
            let y = top + (k - start) as f32 * ROW;
            let hot = mouse.is_some_and(|(mx, my)| mx >= sx && mx < right && my >= y && my < y + ROW);
            let selected = ex.selected == Some(k);
            if selected {
                self.quads.push_rrect(sx + space::XS, y, pw - space::SM, ROW, quad::all(radius::SM), th.bg_selected);
            } else if hot {
                self.quads.push_rrect(sx + space::XS, y, pw - space::SM, ROW, quad::all(radius::SM), th.bg_hover);
            }
            let indent = sx + space::SM + r.depth as f32 * 12.0;
            // Fold chevron for the project, files and suites.
            if r.has_kids {
                self.draw_icon(if r.open { icons::CHEVRON_DOWN } else { icons::CHEVRON_RIGHT }, indent + 6.0, y + ROW * 0.5, 12.0, th.fg_faint);
            }
            let ix = indent + 14.0;
            let (icon, color) = match (r.level, r.state) {
                (1, MarkState::Idle) => (icons::FILE_CODE, th.fg_muted),
                (0, MarkState::Idle) => (codicon("beaker", icons::FLAME), th.fg_muted),
                (_, MarkState::Idle) => (codicon("circle-large-outline", icons::DOT), th.fg_faint),
                (_, st) => self.test_state_icon(st, r.kind, false),
            };
            self.draw_icon(icon, ix + 7.0, y + ROW * 0.5, 14.0, color);
            // Inline run / debug buttons on hover (not on the project row's debug).
            let btns = if hot { if r.level == 0 { 1 } else { 2 } } else { 0 };
            let detail_w = if r.detail.is_empty() || hot { 0.0 } else { self.text.measure_width(&r.detail, font_size::XS, FontKind::Ui) + space::MD };
            let label_x = ix + 20.0;
            let label_w = (right - space::MD - label_x - detail_w - btns as f32 * (BTN + 2.0)).max(20.0);
            let label = self.fit_ui(&r.label, font_size::SM, label_w);
            let lcol = if r.level <= 1 { th.fg_text } else if r.state == MarkState::Failed { th.fg_text } else { mix(th.fg_text, th.fg_muted, 0.25) };
            let kind = if r.level <= 1 { FontKind::UiMedium } else { FontKind::Ui };
            self.text.draw_text_kind(&self.queue, &label, label_x, y + 3.0, font_size::SM, lcol, kind);
            if detail_w > 0.0 {
                self.text.draw_text_kind(&self.queue, &r.detail, right - space::MD - detail_w + space::SM, y + 4.0, font_size::XS, th.fg_faint, FontKind::Ui);
            }
            self.push_zone(sx, y, pw, ROW, OverlayHit::Tests(TestHit::Row(k as u32)));
            if r.has_kids && r.level > 0 {
                self.push_zone(indent - 2.0, y, 16.0, ROW, OverlayHit::Tests(TestHit::Fold(k as u32)));
            }
            if btns > 0 {
                let mut bx = right - space::SM - BTN;
                if btns == 2 {
                    self.test_row_btn(bx, y, codicon("debug-alt", icons::BUG), "**Debug**", TestHit::RowDebug(k as u32), mouse);
                    bx -= BTN + 2.0;
                }
                self.test_row_btn(bx, y, codicon("play", icons::PLAY), "**Run**", TestHit::RowRun(k as u32), mouse);
            }
        }
        // Scroll position, when the list is longer than the view.
        if ex.rows.len() > view_rows {
            let track = list_bottom - top;
            let h = (track * view_rows as f32 / ex.rows.len() as f32).max(18.0);
            let y = top + (track - h) * start as f32 / (ex.rows.len() - view_rows).max(1) as f32;
            self.quads.push_rrect(right - 5.0, y, 3.0, h, quad::all(1.5), th.scrollbar_thumb);
        }
        let mut y = list_bottom;
        // ---- The selected test's output.
        if let (Some(r), Some(res)) = (sel_row, sel_res) {
            self.quads.push_rect(sx, y, pw, 1.0, th.border);
            self.quads.push_shadow(sx, y, pw, 6.0, quad::all(0.0), 6.0, 0.0, th.shadow);
            let (icon, color) = self.test_state_icon(crate::test_ui::MarkState::from(res.state), r.kind, false);
            self.draw_icon(icon, sx + space::LG + 6.0, y + 14.0, 14.0, color);
            let mut title = r.label.clone();
            if let Some(ms) = res.ms {
                title.push_str(&format!("  ·  {:.0} ms", ms));
            }
            let title = self.fit_ui(&title, font_size::SM, pw - space::LG * 2.0 - 40.0);
            self.text.draw_text_kind(&self.queue, &title, sx + space::LG + 18.0, y + 6.0, font_size::SM, th.fg_text, FontKind::UiMedium);
            let cx = right - space::SM - BTN;
            self.test_row_btn(cx, y + 3.0, icons::X, "Close", TestHit::CloseOutput, mouse);
            let body = match (&res.message, res.detail.is_empty()) {
                (Some(m), true) => m.clone(),
                (Some(m), false) => format!("{m}\n\n{}", res.detail.trim()),
                (None, false) => res.detail.trim().to_string(),
                (None, true) => match res.state {
                    crate::test_report::TState::Passed => "Passed.".into(),
                    crate::test_report::TState::Skipped => "Skipped.".into(),
                    crate::test_report::TState::Failed => "Failed (no message).".into(),
                },
            };
            let mut ly = y + 28.0;
            let max_y = y + OUT_H - 6.0;
            'outer: for para in body.lines() {
                for l in self.wrap_ui(para, font_size::XS, pw - space::LG * 2.0) {
                    if ly + 15.0 > max_y {
                        break 'outer;
                    }
                    let col = if res.state == crate::test_report::TState::Failed && ly < y + 45.0 { th.error } else { th.fg_muted };
                    self.text.draw_text_kind(&self.queue, &l, sx + space::LG, ly, font_size::XS, col, FontKind::Ui);
                    ly += 15.0;
                }
            }
            self.push_zone(sx, y, pw, OUT_H, OverlayHit::Consume);
            y += OUT_H;
        }
        // ---- Coverage per file.
        if !ex.cov_rows.is_empty() {
            self.quads.push_rect(sx, y, pw, 1.0, th.border);
            let c = t.coverage.as_ref();
            let (cv, total) = c.map(|c| c.totals()).unwrap_or((0, 0));
            let pct = if total == 0 { 0.0 } else { cv as f64 * 100.0 / total as f64 };
            self.section_label(sx + space::LG, y + 8.0, &format!("COVERAGE  {pct:.1}%  ·  {cv}/{total} LINES"));
            let mut ry = y + 28.0;
            for (i, (rel, p, c, n, _)) in ex.cov_rows.iter().enumerate().take(6) {
                let hot = mouse.is_some_and(|(mx, my)| mx >= sx && mx < right && my >= ry && my < ry + ROW);
                if hot {
                    self.quads.push_rrect(sx + space::XS, ry, pw - space::SM, ROW, quad::all(radius::SM), th.bg_hover);
                }
                // A bar of the share covered.
                let bw = 46.0;
                let bx = right - space::MD - bw;
                self.quads.push_rrect(bx, ry + 8.0, bw, 6.0, quad::all(3.0), th.bg_active);
                let col = if *p >= 80.0 { th.git_added } else if *p >= 50.0 { th.warning } else { th.error };
                self.quads.push_rrect(bx, ry + 8.0, (bw * (*p as f32) / 100.0).max(2.0), 6.0, quad::all(3.0), col);
                let pct = format!("{p:.0}%");
                let pwid = self.text.measure_width(&pct, font_size::XS, FontKind::Ui);
                self.text.draw_text_kind(&self.queue, &pct, bx - space::SM - pwid, ry + 4.0, font_size::XS, th.fg_muted, FontKind::Ui);
                let lw = (bx - space::SM - pwid - space::SM - (sx + space::LG)).max(20.0);
                let label = self.fit_ui(rel, font_size::SM, lw);
                self.text.draw_text_kind(&self.queue, &label, sx + space::LG, ry + 3.0, font_size::SM, th.fg_text, FontKind::Ui);
                if hot {
                    self.late_tip = Some((sx + space::LG, ry + ROW, format!("**{rel}** — {c} of {n} lines run")));
                }
                self.push_zone(sx, ry, pw, ROW, OverlayHit::Tests(TestHit::CovRow(i as u32)));
                ry += ROW;
            }
        }
    }

    fn test_row_btn(&mut self, x: f32, y: f32, icon: icons::Icon, tip: &str, hit: TestHit, mouse: Option<(f32, f32)>) {
        let th = self.theme;
        let hot = mouse.is_some_and(|(mx, my)| mx >= x && mx < x + BTN && my >= y && my < y + BTN);
        if hot {
            self.quads.push_rrect(x, y, BTN, BTN, quad::all(radius::SM), th.bg_active);
            self.late_tip = Some((x, y + BTN + 2.0, tip.to_string()));
        }
        self.draw_icon(icon, x + BTN * 0.5, y + BTN * 0.5, 14.0, if hot { th.fg_text } else { th.fg_muted });
        self.push_zone(x, y, BTN, BTN, OverlayHit::Tests(hit));
    }
}
