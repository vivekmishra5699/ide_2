//! The code-action lightbulb in the focused pane's gutter (`lightbulb.rs`):
//! in the run marks' slot (`RUN_SLOT_X`), on the first row of the caret's
//! line, as Zed shares that slot between its run and code-action
//! indicators. A line with a run mark keeps the mark and gets no bulb (⌘.
//! and the hover's Fix button still reach the actions), so a click there
//! always does one thing. Yellow for a fix of a problem on the line,
//! dimmer for refactorings only; a click opens the code actions.

use super::*;

impl Renderer {
    /// `bulb`: `(line, fix)`; `marks`: the file's run marks when they show
    /// (`test_gutter` on); `rows`: (buffer line, row top, first row of its
    /// line) on screen.
    pub(super) fn draw_lightbulb(&mut self, bulb: Option<(u32, bool)>, marks: Option<&crate::test_ui::PaneView>, rows: &[(u32, f32, bool)], gutter_x: f32, mouse: Option<(f32, f32)>) {
        let Some((line, fix)) = bulb else { return };
        // The run mark keeps its slot.
        if marks.is_some_and(|v| v.marks.binary_search_by_key(&line, |m| m.line).is_ok()) {
            return;
        }
        let Some(&(_, y, _)) = rows.iter().find(|r| r.0 == line && r.2) else { return };
        let th = self.theme;
        let lh = line_height();
        let (x, w) = (gutter_x + RUN_SLOT_X, RUN_SLOT_W);
        let hot = mouse.is_some_and(|(mx, my)| mx >= x && mx < x + w && my >= y && my < y + lh);
        if hot {
            self.quads.push_rrect(x, y + 1.0, w, lh - 2.0, quad::all(radius::SM), th.bg_active);
            self.late_tip = Some((x + w + 4.0, y + lh, if fix { "**Quick fix** available — click or ⌘. for the code actions" } else { "**Code actions** — click or ⌘." }.to_string()));
        }
        let (name, color) = if fix {
            ("lightbulb-autofix", th.warning)
        } else {
            ("lightbulb", mix(th.warning, th.bg_gutter, 0.5))
        };
        let c = if hot { th.warning } else { color };
        // Drawn at 12 px, inside the slot (the icon font's 16 px design
        // size would reach the breakpoint column).
        match icons::codicon(name).or_else(|| icons::codicon("lightbulb")) {
            Some(ch) if cfg!(all(target_os = "macos", not(feature = "cosmic"))) => self.draw_glyph(FontKind::Icons, ch, x + w * 0.5, y + lh * 0.5, 12.0, c),
            _ => self.draw_icon(icons::INFO, x + w * 0.5, y + lh * 0.5, 12.0, c),
        }
        self.push_zone(x, y, w, lh, OverlayHit::Lightbulb(line));
    }
}
