//! Drawing aids for text in the editor: whitespace marks (setting
//! `render_whitespace`: a dot per space, an arrow per tab — everywhere, only
//! trailing, or only inside selections) and wrap guides (setting `rulers`:
//! thin vertical lines at the given columns). A child module of `renderer`.

use std::sync::Mutex;

use super::*;

/// Which whitespace gets a mark.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WsMode {
    None,
    Selection,
    Trailing,
    All,
}

struct TextViewPrefs {
    whitespace: WsMode,
    rulers: Vec<u32>,
}

static PREFS: Mutex<TextViewPrefs> = Mutex::new(TextViewPrefs { whitespace: WsMode::Selection, rulers: Vec::new() });

/// Take the two settings (called from `Renderer::apply_settings`).
pub(super) fn apply(s: &Settings) {
    let whitespace = match s.render_whitespace.as_str() {
        "none" => WsMode::None,
        "trailing" => WsMode::Trailing,
        "all" => WsMode::All,
        _ => WsMode::Selection,
    };
    let mut rulers: Vec<u32> = s.rulers.iter().copied().filter(|&c| c > 0 && c < 1000).collect();
    rulers.sort_unstable();
    rulers.dedup();
    if let Ok(mut p) = PREFS.lock() {
        p.whitespace = whitespace;
        p.rulers = rulers;
    }
}

fn whitespace_mode() -> WsMode {
    PREFS.lock().map(|p| p.whitespace).unwrap_or(WsMode::None)
}

/// The non-empty selections on `line` (its text without the break) as
/// `(start, end)` columns (only looked up when whitespace shows in
/// selections). Called for every row of every frame: with no selection —
/// nearly always — it costs no rope lookup (that lookup was 7 % of a
/// scrolling frame).
pub(super) fn line_selections(buf: &ide_buffer::Buffer, line: usize, text: &str) -> Vec<(usize, usize)> {
    if whitespace_mode() != WsMode::Selection || buf.selections.all().iter().all(|s| s.is_empty()) {
        return Vec::new();
    }
    let Some(ls) = buf.line_col_to_offset(line, 0) else { return Vec::new() };
    let le = ls + text.chars().count();
    buf.selections
        .all()
        .iter()
        .filter(|s| !s.is_empty() && s.start() <= le && s.end() > ls)
        .map(|s| (s.start().max(ls) - ls, s.end().min(le + 1) - ls))
        .collect()
}

impl Renderer {
    /// Wrap guides for the editor area: one hairline per ruler column,
    /// from the top of the text to the bottom (under the text).
    pub(super) fn draw_rulers(&mut self, content_x: f32, char_w: f32, clip: (f32, f32), top: f32, bottom: f32) {
        let cols = PREFS.lock().map(|p| p.rulers.clone()).unwrap_or_default();
        let c = mix(self.theme.indent_guide, self.theme.fg_faint, 0.25);
        for col in cols {
            let x = (content_x + col as f32 * char_w).round();
            if x >= clip.0 && x < clip.1 {
                self.quads.push_rect(x, top, 1.0, bottom - top, c);
            }
        }
    }

    /// Whitespace marks for row `dr` of `line` (its text without the line
    /// break), placed as `draw_code_line_range` places the text; `sels` are
    /// the selections as `(start, end)` columns on this line.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_whitespace_marks(&mut self, line: &str, dr: &ide_editor::wrap::DisplayRow, hints: &[InlayHint], content_x: f32, y: f32, char_w: f32, clip: (f32, f32), sels: &[(usize, usize)]) {
        let mode = whitespace_mode();
        if mode == WsMode::None || (mode == WsMode::Selection && sels.is_empty()) {
            return;
        }
        // A minified bundle's one huge line gets none (it would cost a walk
        // of the whole line every frame).
        if line.len() > 20_000 || !line.contains([' ', '\t']) {
            return;
        }
        let mut lay = Vec::new();
        ide_editor::cells::layout(line, tab_cells(), &mut lay);
        // Where the character at `col` is drawn: its cell, pushed right by
        // the hints anchored at or before it; a wrapped row starts at its
        // indent.
        let at = |col: usize| -> f32 {
            let h: usize = hints.iter().filter(|h| (h.col as usize) <= col).map(|h| h.text.chars().count()).sum();
            (lay[col.min(lay.len() - 1)] as usize + h) as f32
        };
        let base = if dr.start == 0 { 0.0 } else { at(dr.start as usize) };
        let x_of = |col: usize| content_x + (dr.indent as f32 + at(col) - base) * char_w;
        let trail_from = line.trim_end_matches([' ', '\t']).chars().count();
        let c = mix(self.theme.fg_faint, self.theme.bg_editor, 0.35);
        let mid = (y + line_height() * 0.5).round();
        let (r0, r1) = (dr.start as usize, if dr.last { usize::MAX } else { dr.end as usize });
        for (i, ch) in line.chars().enumerate() {
            if i < r0 || i >= r1 || (ch != ' ' && ch != '\t') {
                continue;
            }
            let shown = match mode {
                WsMode::All => true,
                WsMode::Trailing => i >= trail_from,
                WsMode::Selection => sels.iter().any(|&(a, b)| i >= a && i < b),
                WsMode::None => false,
            };
            if !shown {
                continue;
            }
            let x = x_of(i);
            if x > clip.1 {
                break;
            }
            if ch == ' ' {
                // A centred dot.
                let dx = (x + char_w * 0.5 - 1.0).round();
                if dx >= clip.0 && dx + 2.0 <= clip.1 {
                    self.quads.push_rect(dx, mid - 1.0, 2.0, 2.0, c);
                }
            } else {
                // A tab: a hairline across its cells ending in a small bar (⇥).
                let end = content_x + (dr.indent as f32 + lay[i + 1] as f32 + (at(i) - lay[i] as f32) - base) * char_w;
                let x0 = (x + 3.0).max(clip.0);
                let x1 = (end - 3.0).min(clip.1);
                if x1 > x0 + 2.0 {
                    self.quads.push_rect(x0, mid, x1 - x0, 1.0, c);
                    self.quads.push_rect(x1 - 1.0, mid - 3.0, 1.0, 7.0, c);
                }
            }
        }
    }
}
