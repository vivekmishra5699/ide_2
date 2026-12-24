//! Drawing for line notes (`line_notes.rs`): pills after the end of a line,
//! the hover popup, and the Live Values chip in the browser panel's strip.

use super::*;
use crate::line_notes::{LineNotes, NoteKind};

/// A note laid out for drawing.
pub(super) struct PlacedNote {
    x: f32,
    y: f32,
    w: f32,
    text: String,
    badge: String,
    kind: NoteKind,
    detail: String,
    line: u32,
    idx: u16,
    /// Over the end of a line that runs past the editor's edge: drawn in
    /// a later layer, above the code.
    floating: bool,
    /// No room for the pill anywhere off the code: a small dot just right
    /// of the text area (over the minimap / scrollbar edge, never on code)
    /// whose popup shows the notes.
    marker: bool,
}

const PAD: f32 = 6.0;

impl Renderer {
    /// Draw `path`'s notes after the end of their lines. `eol(line)` is the
    /// `(y, x)` just past the line's last character when it is on screen.
    /// `taken` holds, per line, the first x free of other after-line text
    /// (extension decorations); notes start there and move it on, so
    /// whatever is drawn later (inline blame) follows them.
    ///
    /// A line whose end is past the editor's right edge (a narrow editor
    /// beside the browser panel) gets its first note floating at that edge,
    /// over the code; those are returned, to be drawn above the text with
    /// `draw_floating_notes`. Also returns the popup for the note under the
    /// pointer: `(x, y, markdown)`.
    pub(super) fn draw_line_notes(
        &mut self,
        notes: &LineNotes,
        path: &Path,
        eol: &dyn Fn(u32) -> Option<(f32, f32)>,
        taken: &mut Vec<(u32, f32)>,
        clip: (f32, f32),
        char_w: f32,
        cursor_line: u32,
        mouse: Option<(f32, f32)>,
    ) -> (Option<(f32, f32, String)>, Vec<PlacedNote>) {
        let list = notes.notes_for(path);
        if list.is_empty() {
            return (None, Vec::new());
        }
        let (clip_x0, clip_x1) = clip;
        let bottom = self.editor_bottom(self.lh());
        let mut popup = None;
        let mut floats = Vec::new();
        let mut i = 0;
        while i < list.len() {
            let line = list[i].1.line;
            let mut j = i;
            while j < list.len() && list[j].1.line == line {
                j += 1;
            }
            let group = &list[i..j];
            i = j;
            let Some((y, x_end)) = eol(line) else { continue };
            if y + line_height() > bottom + 1.0 {
                continue;
            }
            let slot = taken.iter().position(|(l, _)| *l == line);
            let mut x = match slot {
                Some(k) => taken[k].1,
                None => x_end + char_w * 2.0,
            }
            .round();
            for (k, (_, n)) in group.iter().enumerate() {
                let badge_w = self.badge_w(&n.badge);
                let avail = clip_x1 - x - 8.0;
                let full_w = self.text.measure_width(&n.text, font_size::SM, FontKind::Ui) + badge_w + PAD * 2.0;
                // Inline when it fits, or most of it does; a line's first
                // note floats rather than shrink to a stub.
                let min_w = PAD * 2.0 + badge_w + 48.0;
                // On the caret's line nothing floats (it would cover the code
                // being edited): a shortened note, without its badge if need be.
                let squeeze = line == cursor_line && avail >= PAD * 2.0 + 40.0;
                let inline = x >= clip_x0 && (avail >= full_w || squeeze || (avail >= min_w && (avail >= full_w * 0.55 || avail >= 160.0 || k > 0)));
                if inline {
                    // Notes after this one that won't fit either: keep room
                    // for the "+N" that stands for them.
                    let rest = group.len() - k - 1;
                    let reserve = if rest > 0 { (self.text.measure_width(&format!("+{rest}"), font_size::SM, FontKind::Ui) + PAD * 2.0).ceil() + char_w } else { 0.0 };
                    let avail = if rest == 0 || avail >= full_w + reserve { avail } else { (avail - reserve).max(PAD * 2.0 + 24.0) };
                    // Short of room, the value matters more than its count:
                    // the badge goes before the text is cut to a stub.
                    let text_w = full_w - badge_w;
                    let keep_badge = avail >= full_w || (avail >= min_w && avail - badge_w - PAD * 2.0 >= (text_w - PAD * 2.0).min(90.0));
                    let (badge, badge_w) = if keep_badge { (n.badge.clone(), badge_w) } else { (String::new(), 0.0) };
                    let shown = self.fit_ui(&n.text, font_size::SM, avail - PAD * 2.0 - badge_w);
                    let w = (self.text.measure_width(&shown, font_size::SM, FontKind::Ui) + badge_w + PAD * 2.0).ceil();
                    let p = PlacedNote { x, y, w, text: shown, badge, kind: n.kind, detail: n.detail.clone(), line, idx: k as u16, floating: false, marker: false };
                    if let Some(pp) = self.paint_note(&p, mouse) {
                        popup = Some(pp);
                    }
                    x += w + char_w;
                    continue;
                }
                // No room after the text. Nothing drawn on this line yet:
                // float the note at the right edge (saying how many more
                // there are) where that leaves the code clear; else a dot
                // at the edge stands for the notes (a pill never covers
                // code, nor floats on the caret's line).
                if k == 0 && slot.is_none() {
                    let more = group.len() - 1;
                    let badge = match (n.badge.is_empty(), more) {
                        (true, 0) => String::new(),
                        (true, m) => format!("+{m}"),
                        (false, 0) => n.badge.clone(),
                        (false, m) => format!("{} +{m}", n.badge),
                    };
                    let badge_w = self.badge_w(&badge);
                    let max_w = ((clip_x1 - clip_x0) * 0.45).clamp(110.0, 380.0);
                    let shown = self.fit_ui(&n.text, font_size::SM, max_w - PAD * 2.0 - badge_w);
                    let w = (self.text.measure_width(&shown, font_size::SM, FontKind::Ui) + badge_w + PAD * 2.0).ceil();
                    let fx = (clip_x1 - 10.0 - w).round();
                    // Its popup tells about every note it stands for.
                    let detail = group.iter().map(|(_, g)| g.detail.as_str()).filter(|d| !d.is_empty()).collect::<Vec<_>>().join("\n\n---\n\n");
                    if fx > clip_x0 + 40.0 && fx >= x_end + char_w && line != cursor_line {
                        floats.push(PlacedNote { x: fx, y, w, text: shown, badge, kind: n.kind, detail, line, idx: 0, floating: true, marker: false });
                    } else {
                        // The dot's popup carries the notes themselves too.
                        let all = group
                            .iter()
                            .map(|(_, g)| {
                                let head = if g.badge.is_empty() { format!("**{}**", g.text) } else { format!("**{}**  {}", g.text, g.badge) };
                                if g.detail.is_empty() { head } else { format!("{head}\n\n{}", g.detail) }
                            })
                            .collect::<Vec<_>>()
                            .join("\n\n---\n\n");
                        floats.push(PlacedNote { x: clip_x1, y, w: 0.0, text: String::new(), badge: String::new(), kind: n.kind, detail: all, line, idx: 0, floating: true, marker: true });
                    }
                } else {
                    // The rest don't fit after the ones shown: say how many,
                    // and what they are on hover (a click opens the first).
                    let more = format!("+{}", group.len() - k);
                    let w = (self.text.measure_width(&more, font_size::SM, FontKind::Ui) + PAD * 2.0).ceil();
                    if x >= clip_x0 && avail >= w {
                        let detail = group[k..].iter().map(|(_, g)| g.detail.as_str()).filter(|d| !d.is_empty()).collect::<Vec<_>>().join("\n\n---\n\n");
                        let p = PlacedNote { x, y, w, text: more, badge: String::new(), kind: NoteKind::Muted, detail, line, idx: k as u16, floating: false, marker: false };
                        if let Some(pp) = self.paint_note(&p, mouse) {
                            popup = Some(pp);
                        }
                        x += w + char_w;
                    }
                }
                break;
            }
            let next = x;
            match slot {
                Some(k) => taken[k].1 = next,
                None => taken.push((line, next)),
            }
        }
        (popup, floats)
    }

    /// The notes `draw_line_notes` floated over long lines; call in a layer
    /// above the editor text. Returns the popup for the one under the pointer.
    pub(super) fn draw_floating_notes(&mut self, floats: &[PlacedNote], mouse: Option<(f32, f32)>) -> Option<(f32, f32, String)> {
        let mut popup = None;
        for p in floats {
            if p.marker {
                if let Some(pp) = self.paint_marker(p, mouse) {
                    popup = Some(pp);
                }
                continue;
            }
            // The code it covers fades into it from the left.
            let th = self.theme;
            for k in 0..12 {
                let a = (k as f32 + 1.0) / 13.0;
                self.quads.push_rect(p.x - 12.0 + k as f32, p.y, 1.0, line_height(), with_alpha(th.bg_editor, a * a));
            }
            // …and none of it shows in the margin to its right.
            self.quads.push_rect(p.x + p.w, p.y, 10.0, line_height(), th.bg_editor);
            if let Some(pp) = self.paint_note(p, mouse) {
                popup = Some(pp);
            }
        }
        popup
    }

    /// A line's notes as a dot right of the text area (`p.x` is its edge).
    fn paint_marker(&mut self, p: &PlacedNote, mouse: Option<(f32, f32)>) -> Option<(f32, f32, String)> {
        let th = self.theme;
        let lh = line_height();
        let tint = match p.kind {
            NoteKind::Info | NoteKind::Muted => th.fg_muted,
            NoteKind::Warn => th.warning,
            NoteKind::Error => th.error,
            NoteKind::Accent => th.accent,
        };
        let (zx, zw) = (p.x - 2.0, 10.0);
        let hot = mouse.is_some_and(|(mx, my)| mx >= zx && mx < zx + zw && my >= p.y && my < p.y + lh);
        let d = if hot { 7.0 } else { 6.0 };
        let (cx, cy) = (p.x + 4.0, p.y + lh * 0.5);
        self.quads.push_rrect(cx - d * 0.5, cy - d * 0.5, d, d, quad::all(d * 0.5), if hot { tint } else { mix(th.bg_editor, tint, 0.8) });
        self.push_zone(zx, p.y, zw, lh, OverlayHit::LineNote(p.line, p.idx));
        (hot && !p.detail.is_empty()).then(|| ((p.x - 300.0).max(0.0), p.y + lh + 2.0, p.detail.clone()))
    }

    fn badge_w(&mut self, badge: &str) -> f32 {
        if badge.is_empty() { 0.0 } else { self.text.measure_width(badge, font_size::XS, FontKind::UiMedium) + 6.0 }
    }

    /// One pill: a raised chip a few shades above the canvas, tinted by its
    /// kind, so it reads as an overlay rather than code.
    fn paint_note(&mut self, p: &PlacedNote, mouse: Option<(f32, f32)>) -> Option<(f32, f32, String)> {
        let th = self.theme;
        let lh = line_height();
        let (x, y, pw) = (p.x, p.y, p.w);
        let (py, ph) = (y + 2.0, lh - 4.0);
        let hot = mouse.is_some_and(|(mx, my)| mx >= x && mx < x + pw && my >= py && my < py + ph);
        let (fg, tint) = match p.kind {
            NoteKind::Info => (th.fg_muted, th.fg_text),
            NoteKind::Muted => (th.fg_faint, th.fg_text),
            NoteKind::Warn => (th.warning, th.warning),
            NoteKind::Error => (mix(th.error, th.fg_text, 0.25), th.error),
            NoteKind::Accent => (mix(th.accent, th.fg_text, 0.15), th.accent),
        };
        let neutral = matches!(p.kind, NoteKind::Info | NoteKind::Muted);
        let amount = match (neutral, hot) {
            (true, false) => 0.07,
            (true, true) => 0.12,
            (false, false) => 0.13,
            (false, true) => 0.22,
        } + if p.floating { 0.03 } else { 0.0 };
        let bg = mix(th.bg_editor, tint, amount);
        let edge = mix(th.bg_editor, tint, amount + if neutral { 0.07 } else { 0.16 });
        let r = quad::all(radius::SM);
        let shadow = [0.0, 0.0, 0.0, if th.is_light { 0.10 } else { 0.45 }];
        if p.floating {
            self.quads.push_shadow(x, py + 2.0, pw, ph, r, 6.0, 0.0, shadow);
        } else {
            self.quads.push_shadow(x, py + 1.0, pw, ph, r, 3.0, 0.0, shadow);
        }
        self.quads.push_rrect_border(x, py, pw, ph, r, bg, edge, 1.0);
        self.quads.push_rect(x + 3.0, py + 1.0, pw - 6.0, 1.0, th.highlight());
        let tw = self.text.measure_width(&p.text, font_size::SM, FontKind::Ui);
        self.text.draw_text_kind(&self.queue, &p.text, x + PAD, y + 3.0, font_size::SM, if hot { mix(fg, th.fg_text, 0.35) } else { fg }, FontKind::Ui);
        if !p.badge.is_empty() {
            self.text.draw_text_kind(&self.queue, &p.badge, x + PAD + tw + 6.0, y + 4.0, font_size::XS, if neutral { th.fg_faint } else { mix(fg, th.bg_editor, 0.25) }, FontKind::UiMedium);
        }
        self.push_zone(x, py, pw, ph, OverlayHit::LineNote(p.line, p.idx));
        (hot && !p.detail.is_empty()).then(|| (x, y + lh + 2.0, p.detail.clone()))
    }

    /// The Live Values chip at the right of the browser strip's tab row:
    /// how many values are shown in the code; click toggles the feature.
    /// Returns its explanation popup while the pointer is on it.
    pub(super) fn draw_live_values_chip(&mut self, (on, count): (bool, usize), mouse: Option<(f32, f32)>) -> Option<(f32, f32, String)> {
        let (x, strip_y, w, _) = self.browser_strip?;
        let th = self.theme;
        let label = if !on {
            "Live values off".to_string()
        } else if count == 0 {
            "Live values".to_string()
        } else {
            format!("{count} live value{}", if count == 1 { "" } else { "s" })
        };
        let lw = self.text.measure_width(&label, font_size::XS, FontKind::UiMedium);
        let (cw, ch) = ((16.0 + 4.0 + lw + 16.0).round(), 20.0);
        // Left of the clear / fold buttons (2 × 24 px from the right edge).
        let cx = (x + w - space::SM - 22.0 - 24.0 - space::SM - cw).round();
        let cy = strip_y + 4.0;
        if cx < x + 230.0 || cx < self.browser_tabs_end + space::SM {
            return None;
        }
        let hot = mouse.is_some_and(|(mx, my)| mx >= cx && mx < cx + cw && my >= cy && my < cy + ch);
        let fill = if on && count > 0 { mix(th.bg_terminal, th.accent, if hot { 0.24 } else { 0.15 }) } else if hot { th.bg_active } else { th.bg_hover };
        self.raised(cx, cy, cw, ch, quad::all(ch * 0.5), fill);
        let fg = if !on { th.fg_faint } else if count > 0 { mix(th.accent, th.fg_text, 0.35) } else { th.fg_muted };
        self.draw_icon(icons::SYMBOL_VARIABLE, cx + 8.0 + 8.0, cy + ch * 0.5, 16.0, fg);
        self.text.draw_text_kind(&self.queue, &label, cx + 8.0 + 16.0 + 4.0, cy + 3.0, font_size::XS, fg, FontKind::UiMedium);
        self.push_zone(cx, cy, cw, ch, OverlayHit::LiveValuesChip);
        hot.then(|| {
            let md = if on {
                "**Live Values**\n\nWhat this page does, shown in your code: console output and uncaught errors at the end of the line that made them, requests at the line that sent them, React render counts at each component.\n\nHover a value for its details and history; click it to find it here. Click this chip to turn Live Values off."
            } else {
                "**Live Values are off**\n\nClick to show this page's console output, errors, requests and React renders in your code, next to the lines responsible."
            };
            (cx, cy + ch + 4.0, md.to_string())
        })
    }
}
