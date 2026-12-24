//! Drawing for text search in the Search sidebar: the query field with its
//! Aa / ab / .* toggles, replace, include / exclude, the Replace All
//! confirmation, and the results list — drawn virtualised (only the rows
//! on screen are laid out), grouped by file with a fold chevron and a match
//! count. (A child module of `renderer`, like `ssr_view.rs`.)

use super::*;
use crate::search_ui::{Focus, QuickFinder, QuickZone, Row, SearchPanel, SearchZone, QUICK_ROWS, ROW};

const FIELD_H: f32 = 26.0;
const TOGGLE_W: f32 = 22.0;
const BTN_W: f32 = 78.0;
const HEAD_BTN: f32 = 22.0;
/// Codicons: collapse-all, expand-all, filter, filter-filled, clear-all.
const ICON_COLLAPSE: icons::Icon = icons::COLLAPSE_ALL;
const ICON_EXPAND: icons::Icon = icons::Icon(icons::CHEVRON_DOWN.0, '\u{eb95}');
const ICON_FILTER: icons::Icon = icons::FILTER;
const ICON_FILTER_ON: icons::Icon = icons::Icon(icons::SEARCH.0, '\u{ebce}');
const ICON_CLEAR: icons::Icon = icons::CLEAR_ALL;

fn inside(mouse: Option<(f32, f32)>, x: f32, y: f32, w: f32, h: f32) -> bool {
    mouse.is_some_and(|(mx, my)| mx >= x && mx < x + w && my >= y && my < y + h)
}

fn alpha(mut c: [f32; 4], a: f32) -> [f32; 4] {
    c[3] = a;
    c
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{} {}", group_digits(n), if n == 1 { one } else { many })
}

/// 10000 → "10,000".
fn group_digits(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

impl Renderer {
    /// A one-line input; `inset` px at its right are left for buttons.
    #[allow(clippy::too_many_arguments)]
    fn search_input(&mut self, x: f32, y: f32, w: f32, inset: f32, text: &str, field: FieldState, placeholder: &str, focused: bool, error: bool) {
        let th = self.theme;
        let border = if error { th.error } else if focused { th.border_focus } else { th.border };
        self.quads.push_rrect_border(x, y, w, FIELD_H, quad::all(radius::SM), th.bg_input, border, 1.0);
        let ty = y + (FIELD_H - 14.0) * 0.5;
        let tw = w - space::SM * 2.0 - inset;
        if text.is_empty() {
            let shown = self.fit_ui(placeholder, font_size::SM, tw);
            self.text.draw_text_kind(&self.queue, &shown, x + space::SM, ty, font_size::SM, th.fg_faint, FontKind::Ui);
        }
        if !text.is_empty() || focused {
            self.draw_field_line(x + space::SM, ty, tw, 16.0, text, field, 12.0, FontKind::Mono, th.fg_text, focused);
        }
    }

    /// An option toggle inside a field (`Aa`, `ab`, `.*`), like the find
    /// bar's.
    fn search_toggle_btn(&mut self, x: f32, y: f32, label: &str, on: bool, mouse: Option<(f32, f32)>, zone: SearchZone) {
        let th = self.theme;
        let (w, h) = (TOGGLE_W - 2.0, FIELD_H - 6.0);
        let hot = inside(mouse, x, y, w, h);
        if on {
            self.quads.push_rrect_border(x, y, w, h, quad::all(radius::SM), th.accent_soft, alpha(th.accent, 0.7), 1.0);
        } else if hot {
            self.quads.push_rrect(x, y, w, h, quad::all(radius::SM), th.bg_hover);
        }
        let color = if on || hot { th.fg_text } else { th.fg_muted };
        let lw = self.text.measure_width(label, font_size::SM, FontKind::Ui);
        self.text.draw_text_kind(&self.queue, label, (x + (w - lw) * 0.5).round(), y + 3.0, font_size::SM, color, FontKind::Ui);
        self.push_zone(x, y, w, h, OverlayHit::Search(zone));
    }

    /// A square icon button in the view's header row.
    fn search_head_btn(&mut self, x: f32, y: f32, icon: icons::Icon, on: bool, mouse: Option<(f32, f32)>, zone: SearchZone) {
        let th = self.theme;
        let hot = inside(mouse, x, y, HEAD_BTN, HEAD_BTN);
        if hot {
            self.quads.push_rrect(x, y, HEAD_BTN, HEAD_BTN, quad::all(radius::SM), th.bg_active);
        }
        self.draw_icon(icon, x + HEAD_BTN * 0.5, y + HEAD_BTN * 0.5, 16.0, if on { th.accent } else if hot { th.fg_text } else { th.fg_muted });
        self.push_zone(x, y, HEAD_BTN, HEAD_BTN, OverlayHit::Search(zone));
    }

    /// A text button; `primary` fills it with the accent.
    #[allow(clippy::too_many_arguments)]
    fn search_button(&mut self, x: f32, y: f32, w: f32, h: f32, label: &str, primary: bool, enabled: bool, mouse: Option<(f32, f32)>, zone: SearchZone) {
        let th = self.theme;
        let hot = enabled && inside(mouse, x, y, w, h);
        if !enabled {
            self.quads.push_rrect_border(x, y, w, h, quad::all(radius::SM), th.bg_hover, th.border, 1.0);
        } else if primary {
            self.raised(x, y, w, h, quad::all(radius::SM), if hot { mix(th.accent, th.fg_text, 0.14) } else { th.accent });
        } else {
            self.raised(x, y, w, h, quad::all(radius::SM), if hot { th.bg_active } else { th.bg_hover });
        }
        let fg = if !enabled {
            th.fg_faint
        } else if primary {
            if crate::ext::vstheme::contrast(th.accent, [1.0, 1.0, 1.0, 1.0]) >= 2.6 { [1.0, 1.0, 1.0, 1.0] } else { [0.05, 0.05, 0.07, 1.0] }
        } else {
            th.fg_text
        };
        let tw = self.text.measure_width(label, font_size::SM, FontKind::UiMedium);
        self.text.draw_text_kind(&self.queue, label, (x + (w - tw) * 0.5).round(), (y + (h - 15.0) * 0.5).round(), font_size::SM, fg, FontKind::UiMedium);
        if enabled {
            self.push_zone(x, y, w, h, OverlayHit::Search(zone));
        }
    }

    /// Wrapped lines in `color`; returns the height used.
    fn search_lines(&mut self, x: f32, y: f32, w: f32, text: &str, color: [f32; 4], icon: Option<icons::Icon>) -> f32 {
        let indent = if icon.is_some() { 20.0 } else { 0.0 };
        let lines = self.wrap_ui(text, font_size::XS, w - indent);
        if let Some(i) = icon {
            self.draw_icon(i, x + 7.0, y + 7.0, 16.0, color);
        }
        for (k, l) in lines.iter().enumerate() {
            self.text.draw_text_kind(&self.queue, l, x + indent, y + k as f32 * 16.0, font_size::XS, color, FontKind::Ui);
        }
        lines.len().max(1) as f32 * 16.0
    }

    /// The Search view (text mode; structural mode is `ssr_view.rs`).
    pub(super) fn draw_search_view(&mut self, sx: f32, screen_h: f32, s: &SearchPanel, focused: bool, mouse: Option<(f32, f32)>) {
        if s.ssr.active {
            self.draw_ssr_view(sx, screen_h, &s.ssr, focused, mouse);
            return;
        }
        let th = self.theme;
        let right = self.sidebar_w - 1.0;
        let pw = right - sx;
        self.section_label(sx + space::LG, SIDEBAR_TOP + 9.0, if s.references.is_some() { "REFERENCES" } else { "SEARCH" });

        // ---- Header buttons (right-aligned): clear, filters, fold all ----
        {
            let by = SIDEBAR_TOP + (TREE_HEADER_H - HEAD_BTN) * 0.5;
            let mut bx = right - space::MD - HEAD_BTN;
            if !s.query.is_empty() || !s.files.is_empty() {
                self.search_head_btn(bx, by, ICON_CLEAR, false, mouse, SearchZone::Clear);
                bx -= HEAD_BTN + 2.0;
            }
            let filtered = !s.include.trim().is_empty() || !s.exclude.trim().is_empty() || s.include_ignored;
            self.search_head_btn(bx, by, if filtered { ICON_FILTER_ON } else { ICON_FILTER }, s.show_filters || filtered, mouse, SearchZone::ToggleFilters);
            bx -= HEAD_BTN + 2.0;
            if !s.files.is_empty() {
                let all_folded = s.collapsed.len() >= s.files.len();
                if all_folded {
                    self.search_head_btn(bx, by, ICON_EXPAND, false, mouse, SearchZone::ExpandAll);
                } else {
                    self.search_head_btn(bx, by, ICON_COLLAPSE, false, mouse, SearchZone::CollapseAll);
                }
            }
        }

        let fx = sx + space::MD;
        let fw = pw - space::XL;
        let mut y = SIDEBAR_TOP + TREE_HEADER_H + space::XS;

        // ---- Query, with the option toggles inside, and the `{}` button ----
        let qfw = fw - ssr_view::MODE_BTN_W - space::XS;
        let toggles_w = TOGGLE_W * 3.0 + 2.0;
        let qfocus = focused && s.focus == Focus::Query;
        self.search_input(fx, y, qfw, toggles_w, &s.query, s.query_field, "Search", qfocus, s.error.is_some() && s.error.as_deref().is_some_and(|e| e.starts_with("Invalid regular")));
        self.push_zone(fx, y, qfw - toggles_w, FIELD_H, OverlayHit::Search(SearchZone::Focus(Focus::Query)));
        let tx = fx + qfw - toggles_w;
        self.search_toggle_btn(tx, y + 3.0, "Aa", s.case_sensitive, mouse, SearchZone::ToggleCase);
        self.search_toggle_btn(tx + TOGGLE_W, y + 3.0, "ab", s.whole_word, mouse, SearchZone::ToggleWord);
        self.search_toggle_btn(tx + TOGGLE_W * 2.0, y + 3.0, ".*", s.regex, mouse, SearchZone::ToggleRegex);
        self.draw_ssr_mode_button(fx + qfw + space::XS, y, FIELD_H, false, mouse);
        y += FIELD_H + space::SM;

        // ---- Replace + Replace All ----
        let rfw = (fw - BTN_W - space::SM).max(60.0);
        let rph = if s.regex { "Replace ($1, \\n)" } else { "Replace" };
        self.search_input(fx, y, rfw, 0.0, &s.replace, s.replace_field, rph, focused && s.focus == Focus::Replace, false);
        self.push_zone(fx, y, rfw, FIELD_H, OverlayHit::Search(SearchZone::Focus(Focus::Replace)));
        let can_replace = !s.files.is_empty() && !s.searching && !s.superseded && s.references.is_none() && !s.query.is_empty();
        self.search_button(fx + rfw + space::SM, y, BTN_W, FIELD_H, "Replace All", false, can_replace, mouse, SearchZone::ReplaceAll);
        y += FIELD_H + space::SM;

        // ---- Include / exclude, search ignored files ----
        if s.show_filters {
            for (label, text, field, ph, f) in [
                ("files to include", &s.include, s.include_field, "e.g. src, *.ts, ./docs", Focus::Include),
                ("files to exclude", &s.exclude, s.exclude_field, "e.g. *.min.js, tests", Focus::Exclude),
            ] {
                self.text.draw_text_kind(&self.queue, label, fx + 2.0, y, font_size::XS, th.fg_muted, FontKind::Ui);
                y += 15.0;
                let bad = s.error.as_deref().is_some_and(|e| e.contains(if f == Focus::Include { "include" } else { "exclude" }));
                self.search_input(fx, y, fw, 0.0, text, field, ph, focused && s.focus == f, bad);
                self.push_zone(fx, y, fw, FIELD_H, OverlayHit::Search(SearchZone::Focus(f)));
                y += FIELD_H + space::XS;
            }
            // A check box: search what .gitignore leaves out too.
            let label = "Search ignored files too";
            let lw = self.text.measure_width(label, font_size::XS, FontKind::Ui);
            let (cx, cy, bw) = (fx + 2.0, y + 2.0, 14.0);
            let hot = inside(mouse, cx, cy - 2.0, bw + space::SM + lw, 18.0);
            if s.include_ignored {
                self.quads.push_rrect(cx, cy, bw, bw, quad::all(3.0), th.accent);
                self.draw_icon(icons::CHECK, cx + bw * 0.5, cy + bw * 0.5, 12.0, [1.0, 1.0, 1.0, 1.0]);
            } else {
                self.quads.push_rrect_border(cx, cy, bw, bw, quad::all(3.0), th.bg_input, if hot { th.border_focus } else { th.border_strong }, 1.0);
            }
            self.text.draw_text_kind(&self.queue, label, cx + bw + space::SM, cy, font_size::XS, if hot || s.include_ignored { th.fg_text } else { th.fg_muted }, FontKind::Ui);
            self.push_zone(cx, cy - 2.0, bw + space::SM + lw, 18.0, OverlayHit::Search(SearchZone::ToggleIgnored));
            y += 22.0;
        }

        // ---- Error ----
        if let Some(e) = &s.error {
            y += self.search_lines(fx, y, fw, e, th.error, Some(icons::ERROR)) + space::XS;
        }

        // ---- Replace All confirmation ----
        if s.confirm {
            let n = s.total();
            let files = s.files.len();
            let closed = s.files.iter().filter(|f| f.version.is_none()).count();
            let with = if s.replace.is_empty() { "nothing (delete them)".to_string() } else { format!("“{}”", s.replace) };
            let mut msg = format!("Replace {} in {} with {with}?", plural(n, "match", "matches"), plural(files, "file", "files"));
            let mut detail = String::new();
            if closed > 0 {
                detail = format!("{} not open: written on disk (the Timeline keeps the old text).", if closed == 1 { "1 file is".to_string() } else { format!("{} files are", group_digits(closed)) });
            }
            if s.stats.as_ref().is_some_and(|t| t.truncated) {
                msg = format!("Replace in the {} listed? The search stopped at its limit: files not listed are left alone.", plural(files, "file", "files"));
            }
            let inner = fw - space::LG * 2.0;
            let lines = self.wrap_ui(&msg, font_size::SM, inner);
            let dlines = if detail.is_empty() { Vec::new() } else { self.wrap_ui(&detail, font_size::XS, inner) };
            let bh = lines.len() as f32 * 17.0 + dlines.len() as f32 * 15.0 + space::MD * 2.0 + 24.0 + space::SM + if dlines.is_empty() { 0.0 } else { space::XS };
            self.surface(fx, y, fw, bh, radius::MD, elevation::LOW);
            let mut ty = y + space::MD;
            for l in &lines {
                self.text.draw_text_kind(&self.queue, l, fx + space::LG, ty, font_size::SM, th.fg_text, FontKind::UiMedium);
                ty += 17.0;
            }
            if !dlines.is_empty() {
                ty += space::XS;
                for l in &dlines {
                    self.text.draw_text_kind(&self.queue, l, fx + space::LG, ty, font_size::XS, th.fg_muted, FontKind::Ui);
                    ty += 15.0;
                }
            }
            let by = ty + space::SM;
            let cancel_w = self.text.measure_width("Cancel", font_size::SM, FontKind::UiMedium).ceil() + space::LG * 2.0;
            let ok_w = self.text.measure_width("Replace", font_size::SM, FontKind::UiMedium).ceil() + space::LG * 2.0;
            let cxb = fx + fw - space::MD - cancel_w;
            self.search_button(cxb, by, cancel_w, 24.0, "Cancel", false, true, mouse, SearchZone::CancelReplace);
            self.search_button(cxb - space::SM - ok_w, by, ok_w, 24.0, "Replace", true, true, mouse, SearchZone::ConfirmReplace);
            y += bh + space::SM;
        }

        // ---- Summary, the limit, what Replace did ----
        let total = s.total();
        let truncated = s.stats.as_ref().is_some_and(|t| t.truncated);
        let summary = if let Some(n) = s.references {
            format!("{} in {}", plural(n, "reference", "references"), plural(s.files.len(), "file", "files"))
        } else if s.query.is_empty() {
            String::new()
        } else if s.error.is_some() {
            "Not searched: fix the pattern above".to_string()
        } else if (s.searching || s.superseded) && s.files.is_empty() {
            "Searching…".to_string()
        } else if s.files.is_empty() {
            "No results".to_string()
        } else {
            let mut t = format!("{}{} in {}", group_digits(total), if truncated { "+ results" } else if total == 1 { " result" } else { " results" }, plural(s.files.len(), "file", "files"));
            if s.searching {
                t.push_str(" · searching…");
            } else if let Some(st) = &s.stats {
                t.push_str(&format!(" · {} ms", st.ms));
            }
            t
        };
        if !summary.is_empty() {
            let shown = self.fit_ui(&summary, font_size::XS, fw);
            self.text.draw_text_kind(&self.queue, &shown, fx + 2.0, y, font_size::XS, th.fg_faint, FontKind::Ui);
            y += 16.0;
        }
        if truncated && !s.searching {
            let what = if s.stats.as_ref().is_some_and(|t| t.files_limit) {
                format!("matches in {} files", group_digits(crate::search::MAX_FILES))
            } else {
                format!("{} matches", group_digits(crate::search::MAX_MATCHES))
            };
            let msg = format!("The search stopped at {what}, its limit; there are more. Narrow it with a longer query or files to include.");
            y += self.search_lines(fx + 2.0, y, fw - 2.0, &msg, th.warning, None) + space::XS;
        }
        if let Some(t) = s.stats.as_ref().filter(|t| t.too_large > 0 && !s.searching) {
            let msg = format!("{} over 2 MB not searched", plural(t.too_large, "file", "files"));
            y += self.search_lines(fx + 2.0, y, fw - 2.0, &msg, th.fg_faint, None);
        }
        if let Some(n) = &s.notice {
            let shown = self.fit_ui(n, font_size::XS, fw);
            self.text.draw_text_kind(&self.queue, &shown, fx + 2.0, y, font_size::XS, th.git_added, FontKind::Ui);
            y += 16.0;
        }
        y += space::XS;

        let bottom = screen_h - STATUS_BAR_H;
        if s.files.is_empty() {
            s.list_area.set((y, bottom));
            if s.query.is_empty() && s.references.is_none() {
                self.draw_search_hints(fx + 2.0, y + space::SM, fw);
            }
            return;
        }
        self.quads.push_rect(sx, y - 1.0, pw, 1.0, th.border);
        let top = y;
        s.list_area.set((top, bottom));
        self.draw_search_rows(s, sx, pw, top, bottom, focused, mouse);
    }

    /// The empty view: what the keys do.
    fn draw_search_hints(&mut self, x: f32, mut y: f32, w: f32) {
        let th = self.theme;
        let hints = [
            ("Aa  ab  .*", "match case · whole word · regular expression (⌥⌘C ⌥⌘W ⌥⌘R)"),
            ("↑ ↓", "earlier searches"),
            ("⌘↓", "into the results; ⌫ takes one out"),
            ("F4", "next result (⇧F4 previous)"),
            ("{}", "structural search: find code by its shape"),
        ];
        for (k, what) in hints {
            let kw = self.text.measure_width(k, font_size::XS, FontKind::UiMedium);
            self.text.draw_text_kind(&self.queue, k, x, y, font_size::XS, th.fg_muted, FontKind::UiMedium);
            let lines = self.wrap_ui(what, font_size::XS, w - 64.0);
            for (i, l) in lines.iter().enumerate() {
                self.text.draw_text_kind(&self.queue, l, x + 64.0_f32.max(kw + space::SM), y + i as f32 * 15.0, font_size::XS, th.fg_faint, FontKind::Ui);
            }
            y += lines.len().max(1) as f32 * 15.0 + space::XS;
        }
    }

    /// The visible rows of the results list, from `s.scroll`.
    #[allow(clippy::too_many_arguments)]
    fn draw_search_rows(&mut self, s: &SearchPanel, sx: f32, pw: f32, top: f32, bottom: f32, focused: bool, mouse: Option<(f32, f32)>) {
        let th = self.theme;
        let right = sx + pw;
        let total_rows = s.row_count();
        let max_scroll = s.max_scroll();
        let scroll = s.scroll.clamp(0.0, max_scroll);
        // Whole rows from the list's top (quads cannot be clipped to it).
        let first = (scroll / ROW).round() as usize;
        let mut y = top;
        let prev_clip = self.text.clip_x;
        let keyboard = focused && s.focus == Focus::Results;
        // A replacement preview, when a replacement is typed.
        let preview_re = (!s.replace.is_empty() && s.regex && s.references.is_none())
            .then(|| s.searched.as_ref().and_then(|(q, o)| crate::search::compile_str(q, o).ok()))
            .flatten();
        let names: Vec<Option<&str>> = preview_re.as_ref().map(|r| r.capture_names().collect()).unwrap_or_default();
        let tpl = crate::search::unescape(&s.replace);
        let mut row = first;
        while y < bottom {
            let Some(item) = s.row_at(row) else { break };
            row += 1;
            let ry = y;
            y += ROW;
            if ry + ROW > bottom + 0.5 {
                break;
            }
            match item {
                Row::File(fi) => {
                    let f = &s.files[fi];
                    let hot = inside(mouse, sx, ry, pw, ROW);
                    if hot {
                        self.quads.push_rrect(sx + space::XS, ry, pw - space::MD, ROW, quad::all(radius::SM), th.bg_hover);
                    }
                    let folded = s.collapsed.contains(&f.path);
                    self.draw_icon(if folded { icons::CHEVRON_RIGHT } else { icons::CHEVRON_DOWN }, sx + space::MD + 4.0, ry + ROW * 0.5, 16.0, th.fg_muted);
                    let name = f.path.file_name().and_then(|n| n.to_str()).unwrap_or("?");
                    self.draw_file_icon(name, sx + space::MD + 22.0, ry + ROW * 0.5, None);
                    let tx = sx + space::MD + 32.0;
                    self.push_zone(sx, ry, pw, ROW, OverlayHit::Search(SearchZone::File(fi as u32)));
                    // Count badge at the right; on hover a dismiss button
                    // after it.
                    let mut rx = right - space::MD;
                    if hot {
                        rx -= 20.0;
                        self.search_row_btn(rx, ry + 2.0, mouse, SearchZone::DismissFile(fi as u32));
                        rx -= space::XS;
                    }
                    let count = group_digits(f.matches.len());
                    let bw = self.text.measure_width(&count, font_size::XS, FontKind::UiMedium).ceil() + space::MD * 2.0;
                    rx -= bw;
                    self.quads.push_rrect(rx, ry + 3.0, bw, 16.0, quad::all(radius::FULL), th.bg_active);
                    self.text.draw_text_kind(&self.queue, &count, rx + space::MD, ry + 4.0, font_size::XS, th.fg_muted, FontKind::UiMedium);
                    let avail = (rx - space::SM - tx).max(10.0);
                    let shown = self.fit_ui(name, font_size::MD, avail);
                    let nw = self.text.measure_width(&shown, font_size::MD, FontKind::Ui);
                    self.text.draw_text_kind(&self.queue, &shown, tx, ry + 3.0, font_size::MD, th.fg_text, FontKind::Ui);
                    let dir = f.rel.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
                    if !dir.is_empty() && nw + space::SM + 20.0 < avail {
                        let d = self.fit_ui(dir, font_size::XS, avail - nw - space::SM);
                        self.text.draw_text_kind(&self.queue, &d, tx + nw + space::SM, ry + 5.0, font_size::XS, th.fg_faint, FontKind::Ui);
                    }
                }
                Row::Match(fi, mi) => {
                    let f = &s.files[fi];
                    let m = &f.matches[mi];
                    let selected = s.selected == Some((fi, mi));
                    let hot = inside(mouse, sx, ry, pw, ROW);
                    if selected || hot {
                        let bg = if selected && keyboard { th.bg_selected } else if selected { th.bg_active } else { th.bg_hover };
                        self.quads.push_rrect(sx + space::XS, ry, pw - space::MD, ROW, quad::all(radius::SM), bg);
                    }
                    self.push_zone(sx, ry, pw, ROW, OverlayHit::Search(SearchZone::Open(fi as u32, mi as u32)));
                    // Line number in a gutter under the file's icon.
                    let ln = (m.line + 1).to_string();
                    let lw = self.text.measure_width(&ln, font_size::XS, FontKind::Ui);
                    let gutter = sx + space::MD + 42.0;
                    self.text.draw_text_kind(&self.queue, &ln, gutter - lw, ry + 5.0, font_size::XS, th.fg_faint, FontKind::Ui);
                    let text_x = gutter + space::SM;
                    let text_r = if hot { right - space::MD - 24.0 } else { right - space::MD };
                    if hot {
                        self.search_row_btn(right - space::MD - 20.0, ry + 2.0, mouse, SearchZone::Dismiss(fi as u32, mi as u32));
                    } else {
                        // Not drawn, but a click needs the pointer here,
                        // which draws it: keep the zone in step.
                        self.push_zone(right - space::MD - 20.0, ry + 2.0, 20.0, 18.0, OverlayHit::Search(SearchZone::Dismiss(fi as u32, mi as u32)));
                    }
                    self.text.clip_x = Some((text_x, text_r));
                    let replacement = if s.replace.is_empty() || s.references.is_some() {
                        None
                    } else if let Some(re) = &preview_re {
                        let matched: String = m.text.chars().skip(m.hl.0 as usize).take((m.hl.1 - m.hl.0) as usize).collect();
                        re.captures(&matched).map(|c| crate::search::expand(&tpl, &c, &names)).or(Some(tpl.clone()))
                    } else if s.regex {
                        Some(tpl.clone())
                    } else {
                        Some(s.replace.clone())
                    };
                    // Laid out for the whole row (the × on hover only covers
                    // its end, nothing moves).
                    self.draw_match_text(text_x, ry, right - space::MD - text_x, &m.text, m.hl, replacement.as_deref(), selected || hot);
                    self.text.clip_x = prev_clip;
                }
            }
        }
        self.text.clip_x = prev_clip;
        // Where the list is, when it does not fit.
        if max_scroll > 0.0 {
            let track = bottom - top;
            let content = total_rows as f32 * ROW;
            let th_h = (track * track / content).max(24.0);
            let ty = top + (track - th_h) * (scroll / max_scroll);
            self.quads.push_rrect(right - 5.0, ty, 3.0, th_h, quad::all(1.5), th.scrollbar_thumb);
        }
    }

    /// A small × button at a row's right end.
    fn search_row_btn(&mut self, x: f32, y: f32, mouse: Option<(f32, f32)>, zone: SearchZone) {
        let th = self.theme;
        let (w, h) = (20.0, 18.0);
        let hot = inside(mouse, x, y, w, h);
        if hot {
            self.raised(x, y, w, h, quad::all(radius::SM), th.bg_active);
        }
        self.draw_icon(icons::X, x + w * 0.5, y + h * 0.5, 12.0, if hot { th.fg_text } else { th.fg_muted });
        self.push_zone(x, y, w, h, OverlayHit::Search(zone));
    }

    /// One match's line: the match marked, or with a replacement typed, the
    /// match struck out and what replaces it after it.
    #[allow(clippy::too_many_arguments)]
    fn draw_match_text(&mut self, x: f32, ry: f32, w: f32, text: &str, hl: (u32, u32), replacement: Option<&str>, strong: bool) {
        let th = self.theme;
        let size = font_size::SM;
        let ty = ry + 4.0;
        let chars: Vec<(usize, char)> = text.char_indices().collect();
        let at = |c: u32| chars.get(c as usize).map(|(b, _)| *b).unwrap_or(text.len());
        let (a, b) = (at(hl.0), at(hl.1));
        let (pre, mat, post) = (&text[..a], &text[a..b], &text[b..]);
        // A match that would end past the row: the line slides left (an
        // ellipsis where it was cut) until the match sits at three
        // quarters of the width.
        let pre_w = self.text.measure_width(pre, size, FontKind::Ui);
        let mat_w = self.text.measure_width(mat, size, FontKind::Ui);
        let fg = if strong { th.fg_text } else { th.fg_muted };
        let rep_w = replacement.map(|r| self.text.measure_width(r, size, FontKind::Ui)).unwrap_or(0.0);
        let shift = if replacement.is_some() && pre_w + mat_w + rep_w > w - 4.0 {
            // A preview: the change itself matters, little before it.
            (pre_w - 28.0).clamp(0.0, pre_w)
        } else if pre_w + mat_w > w - 4.0 {
            (pre_w + mat_w - w * 0.75).clamp(0.0, pre_w)
        } else {
            0.0
        };
        let mut cx = x - shift;
        if shift > 0.0 {
            let ell_w = self.text.measure_width("…", size, FontKind::Ui);
            self.text.draw_text_kind(&self.queue, "…", x, ty, size, th.fg_faint, FontKind::Ui);
            let clip = self.text.clip_x;
            self.text.clip_x = Some((x + ell_w + 1.0, clip.map(|c| c.1).unwrap_or(x + w)));
            self.text.draw_text_kind(&self.queue, pre, cx, ty, size, fg, FontKind::Ui);
            self.text.clip_x = clip;
        } else {
            self.text.draw_text_kind(&self.queue, pre, cx, ty, size, fg, FontKind::Ui);
        }
        cx += pre_w;
        let band = |me: &mut Self, x0: f32, ww: f32, color: [f32; 4]| {
            let (l, r) = (x0.max(x), (x0 + ww).min(x + w));
            if r > l {
                me.quads.push_rrect(l, ry + 3.0, r - l, ROW - 6.0, quad::all(2.0), color);
            }
        };
        match replacement {
            None => {
                band(self, cx - 1.0, mat_w + 2.0, th.match_bg);
                self.text.draw_text_kind(&self.queue, mat, cx, ty, size, th.fg_text, FontKind::Ui);
                cx += mat_w;
            }
            Some(rep) => {
                band(self, cx, mat_w, alpha(th.git_deleted, 0.28));
                self.text.draw_text_kind(&self.queue, mat, cx, ty, size, th.fg_muted, FontKind::Ui);
                let (l, r) = (cx.max(x), (cx + mat_w).min(x + w));
                if r > l {
                    self.quads.push_rect(l, ry + (ROW * 0.5).round(), r - l, 1.0, th.git_deleted);
                }
                cx += mat_w;
                let shown = rep.replace('\n', "↵").replace('\t', "→");
                let rw = self.text.measure_width(&shown, size, FontKind::Ui);
                band(self, cx, rw, alpha(th.git_added, 0.28));
                self.text.draw_text_kind(&self.queue, &shown, cx, ty, size, th.fg_text, FontKind::Ui);
                cx += rw;
            }
        }
        if cx < x + w {
            // Cut at the row's end with an ellipsis, not mid-letter.
            let clip = self.text.clip_x;
            let right = clip.map(|c| c.1).unwrap_or(x + w).min(x + w);
            let post_w = self.text.measure_width(post, size, FontKind::Ui);
            if cx + post_w > right + 0.5 {
                let ell_w = self.text.measure_width("…", size, FontKind::Ui);
                let cut = right - ell_w - 1.0;
                if cx < cut {
                    self.text.clip_x = Some((clip.map(|c| c.0).unwrap_or(x), cut));
                    self.text.draw_text_kind(&self.queue, post, cx, ty, size, fg, FontKind::Ui);
                    self.text.clip_x = clip;
                }
                self.text.draw_text_kind(&self.queue, "…", cut.max(cx) + 1.0, ty, size, th.fg_faint, FontKind::Ui);
            } else {
                self.text.draw_text_kind(&self.queue, post, cx, ty, size, fg, FontKind::Ui);
            }
        }
    }

    /// The quick text finder: a picker over the editor, results grouped by
    /// file as they stream in.
    pub(super) fn draw_quick_finder(&mut self, screen_w: f32, screen_h: f32, q: &QuickFinder, mouse: Option<(f32, f32)>) {
        const INPUT_H: f32 = 44.0;
        const QROW: f32 = 24.0;
        const FOOT_H: f32 = 26.0;
        let th = self.theme;
        let scrim = if th.is_light { srgb(0x1b, 0x1f, 0x26, 0x3d) } else { srgb(0x00, 0x00, 0x00, 0x80) };
        let w = 680.0_f32.min(screen_w - 40.0);
        let rows = q.row_count();
        let shown = rows.saturating_sub(q.scroll).min(QUICK_ROWS);
        let body = if q.query.is_empty() || rows == 0 { 1 } else { shown };
        let h = INPUT_H + body as f32 * QROW + space::MD + FOOT_H;
        let px = ((screen_w - w) / 2.0).max(0.0);
        let py = (screen_h * 0.1).clamp(20.0, 80.0);
        self.quads.push_rect(0.0, 0.0, screen_w, screen_h, scrim);
        self.push_zone(0.0, 0.0, screen_w, screen_h, OverlayHit::Quick(QuickZone::Close));
        self.surface(px, py, w, h, radius::LG, elevation::HIGH);
        self.push_zone(px, py, w, h, OverlayHit::Quick(QuickZone::Body));
        self.quads.push_rect(px + 1.0, py + INPUT_H, w - 2.0, 1.0, th.border);
        // The query.
        self.draw_icon(icons::SEARCH, px + space::XL + 7.0, py + INPUT_H * 0.5, 15.0, th.fg_faint);
        let qx = px + 44.0;
        let count = if q.query.is_empty() {
            String::new()
        } else if q.searching && q.files.is_empty() {
            "Searching…".to_string()
        } else {
            format!("{}{} in {}", group_digits(q.total()), if q.truncated { "+" } else { "" }, plural(q.files.len(), "file", "files"))
        };
        let cw = self.text.measure_width(&count, font_size::SM, FontKind::Ui);
        self.text.draw_text_kind(&self.queue, &count, px + w - space::XL - cw, py + 15.0, font_size::SM, th.fg_faint, FontKind::Ui);
        if q.query.is_empty() {
            self.text.draw_text_kind(&self.queue, "Search text in the project", qx, py + 14.0, font_size::LG, th.fg_faint, FontKind::Ui);
        }
        self.draw_field_line(qx, py + 13.0, (w - 44.0 - cw - space::XL * 2.0).max(40.0), 20.0, &q.query, q.field, 14.0, FontKind::Mono, th.fg_text, true);

        // Rows: file headers and matches.
        let mut y = py + INPUT_H + space::XS;
        let right = px + w - space::MD;
        if q.query.is_empty() {
            self.text.draw_text_kind(&self.queue, "Type to search every file; ↵ opens the match, ⌘↵ shows it all in the Search view", px + space::XL, y + 4.0, font_size::SM, th.fg_faint, FontKind::Ui);
        } else if rows == 0 && !q.searching {
            self.text.draw_text_kind(&self.queue, "No results", px + space::XL, y + 4.0, font_size::SM, th.fg_muted, FontKind::Ui);
        }
        let prev_clip = self.text.clip_x;
        for row in q.scroll..q.scroll + shown {
            let Some(item) = q.row_at(row) else { break };
            match item {
                Row::File(fi) => {
                    let f = &q.files[fi];
                    let name = f.path.file_name().and_then(|n| n.to_str()).unwrap_or("?");
                    self.draw_file_icon(name, px + space::XL + 6.0, y + QROW * 0.5, None);
                    let tx = px + space::XL + 20.0;
                    let nw = self.text.measure_width(name, font_size::MD, FontKind::UiMedium);
                    self.text.draw_text_kind(&self.queue, name, tx, y + 4.0, font_size::MD, th.fg_text, FontKind::UiMedium);
                    let dir = f.rel.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
                    let count = group_digits(f.matches.len());
                    let bw = self.text.measure_width(&count, font_size::XS, FontKind::UiMedium).ceil() + space::MD * 2.0;
                    let bx = right - space::SM - bw;
                    self.quads.push_rrect(bx, y + 4.0, bw, 16.0, quad::all(radius::FULL), th.bg_active);
                    self.text.draw_text_kind(&self.queue, &count, bx + space::MD, y + 5.0, font_size::XS, th.fg_muted, FontKind::UiMedium);
                    if !dir.is_empty() {
                        let d = self.fit_ui(dir, font_size::XS, (bx - tx - nw - space::LG).max(10.0));
                        self.text.draw_text_kind(&self.queue, &d, tx + nw + space::SM, y + 6.0, font_size::XS, th.fg_faint, FontKind::Ui);
                    }
                }
                Row::Match(fi, mi) => {
                    let m = &q.files[fi].matches[mi];
                    let selected = q.selected == Some((fi, mi));
                    let hot = inside(mouse, px, y, w, QROW);
                    if selected || hot {
                        self.quads.push_rrect(px + space::SM, y, w - space::SM * 2.0, QROW, quad::all(radius::SM), if selected { th.bg_selected } else { th.bg_hover });
                    }
                    self.push_zone(px, y, w, QROW, OverlayHit::Quick(QuickZone::Open(fi as u32, mi as u32)));
                    let ln = (m.line + 1).to_string();
                    let lw = self.text.measure_width(&ln, font_size::XS, FontKind::Ui);
                    let gutter = px + space::XL + 44.0;
                    self.text.draw_text_kind(&self.queue, &ln, gutter - lw, y + 6.0, font_size::XS, th.fg_faint, FontKind::Ui);
                    let tx = gutter + space::MD;
                    self.text.clip_x = Some((tx, right));
                    self.draw_match_text(tx, y + 1.0, right - tx, &m.text, m.hl, None, true);
                    self.text.clip_x = prev_clip;
                }
            }
            y += QROW;
        }
        // Footer: what the keys do, and "open in the Search view".
        let fy = py + h - FOOT_H;
        self.quads.push_rect(px + 1.0, fy, w - 2.0, 1.0, th.border);
        self.text.draw_text_kind(&self.queue, "↑↓ move · ↵ open · esc close", px + space::XL, fy + 6.0, font_size::XS, th.fg_faint, FontKind::Ui);
        let label = "Open in Search view  ⌘↵";
        let lw = self.text.measure_width(label, font_size::XS, FontKind::Ui);
        let lx = px + w - space::XL - lw;
        let hot = !q.query.is_empty() && inside(mouse, lx - space::SM, fy + 2.0, lw + space::MD, FOOT_H - 4.0);
        if hot {
            self.quads.push_rrect(lx - space::SM, fy + 3.0, lw + space::MD * 2.0, FOOT_H - 6.0, quad::all(radius::SM), th.bg_hover);
        }
        self.text.draw_text_kind(&self.queue, label, lx, fy + 6.0, font_size::XS, if hot { th.fg_text } else { th.fg_muted }, FontKind::Ui);
        if !q.query.is_empty() {
            self.push_zone(lx - space::SM, fy + 2.0, lw + space::MD * 2.0, FOOT_H - 4.0, OverlayHit::Quick(QuickZone::ToSearchView));
        }
    }
}
