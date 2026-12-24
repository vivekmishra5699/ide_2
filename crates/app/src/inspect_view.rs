//! Inspect to Source, drawn: the crosshair in the browser panel's toolbar,
//! the strip's Element tab (breadcrumb, source, styles) and the element
//! chips in the Claude prompt. (A child module of `renderer`.)

use super::*;
use crate::inspect::Hit;

/// Codicon `inspect`.
const INSPECT: icons::Icon = icons::Icon(icons::SEARCH.0, '\u{ebd1}');
/// Codicon `symbol-color` (styles).
const STYLES: icons::Icon = icons::Icon(icons::PAINTCAN.0, '\u{eb5c}');
/// Claude's colour, as on the chat panel's sparkle.
const CLAUDE_TINT: [f32; 4] = [0.85, 0.47, 0.34, 1.0];
/// Component names in the breadcrumb (React DevTools' violet).
const COMP_TINT: [f32; 4] = [0.77, 0.71, 0.99, 1.0];
/// Selectors, as DevTools colours them.
const SEL_TINT: [f32; 4] = [0.99, 0.83, 0.30, 1.0];

/// The pastel tints above are for dark themes; on a light one they are
/// darkened so they stay readable on the near-white strip.
fn on_theme(th: Theme, tint: [f32; 4]) -> [f32; 4] {
    if th.is_light { mix(tint, [0.0, 0.0, 0.0, 1.0], 0.45) } else { tint }
}

const ROW: f32 = 22.0;

impl Renderer {
    /// `text` cut to `max_w` with an ellipsis, in font `kind`.
    fn fit_kind(&mut self, text: &str, size: f32, kind: FontKind, max_w: f32) -> String {
        if self.text.measure_width(text, size, kind) <= max_w {
            return text.to_string();
        }
        let chars: Vec<char> = text.chars().collect();
        let (mut lo, mut hi) = (0usize, chars.len());
        while lo < hi {
            let mid = (lo + hi).div_ceil(2);
            let cand: String = chars[..mid].iter().collect::<String>() + "…";
            if self.text.measure_width(&cand, size, kind) <= max_w {
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        chars[..lo].iter().collect::<String>() + "…"
    }

    /// The toolbar's crosshair after back / forward / reload; returns the x
    /// after it. Lit while inspect mode is on.
    pub(super) fn draw_inspect_button(&mut self, bx: f32, by: f32, b_size: f32, b: &BrowserPanel, mouse: Option<(f32, f32)>) -> f32 {
        let th = self.theme;
        let on = b.inspect.on;
        let hot = mouse.is_some_and(|(mx, my)| mx >= bx && mx < bx + b_size && my >= by && my < by + b_size);
        if on {
            self.raised(bx, by, b_size, b_size, quad::all(radius::SM), mix(th.bg_title, th.accent, if hot { 0.45 } else { 0.32 }));
        } else if hot && b.connected {
            self.quads.push_rrect(bx, by, b_size, b_size, quad::all(radius::SM), th.bg_active);
        }
        let tint = if on { [1.0, 1.0, 1.0, 1.0] } else if !b.connected { th.fg_faint } else if hot { th.fg_text } else { th.fg_muted };
        self.draw_icon(INSPECT, bx + b_size * 0.5, by + b_size * 0.5, 16.0, tint);
        if b.connected {
            self.push_zone(bx, by, b_size, b_size, OverlayHit::Inspect(Hit::Toggle));
        }
        bx + b_size + space::XXS
    }

    /// The Element tab of the browser strip: what was picked, where it is
    /// written, its ancestors and its styles.
    pub(super) fn draw_inspect_tab(&mut self, x: f32, top: f32, w: f32, h: f32, b: &BrowserPanel, mouse: Option<(f32, f32)>) {
        let th = self.theme;
        let hot = |bx: f32, by: f32, bw: f32, bh: f32| mouse.is_some_and(|(mx, my)| mx >= bx && mx < bx + bw && my >= by && my < by + bh);
        let ins = &b.inspect;
        let text_y = |row_y: f32, row_h: f32| (row_y + (row_h - 14.0) * 0.5).round();
        let Some(p) = ins.pick.as_ref() else {
            // Empty state: what the tab does and how to start.
            let cy = (top + h * 0.5 - 26.0).round();
            let cx = x + w * 0.5;
            self.draw_icon(INSPECT, cx, cy - 6.0, 24.0, if ins.on { th.accent } else { th.fg_faint });
            let (l1, l2) = if !b.connected {
                ("Open a page to inspect it".to_string(), "Live Preview, a dev server, or any URL — then pick an element".to_string())
            } else if ins.on {
                ("Inspecting — click an element of the page".to_string(), "It opens the code that made it · ⌥ click attaches it to Claude · Esc stops".to_string())
            } else {
                ("Click an element of the page to open the code that made it".to_string(), "The JSX of a React dev build, or the tag of an HTML page, with its styles".to_string())
            };
            let l1 = self.fit_ui(&l1, font_size::SM, w - space::XL * 2.0);
            let tw = self.text.measure_width(&l1, font_size::SM, FontKind::UiMedium);
            self.text.draw_text_kind(&self.queue, &l1, (cx - tw * 0.5).round(), cy + 12.0, font_size::SM, th.fg_text, FontKind::UiMedium);
            let l2 = self.fit_ui(&l2, font_size::XS, w - space::XL * 2.0);
            let tw = self.text.measure_width(&l2, font_size::XS, FontKind::Ui);
            self.text.draw_text_kind(&self.queue, &l2, (cx - tw * 0.5).round(), cy + 31.0, font_size::XS, th.fg_muted, FontKind::Ui);
            if b.connected && !ins.on {
                // The key as bound now (follows a rebinding).
                let label = match crate::keymap::shortcut(crate::commands::Command::InspectElement) {
                    Some(k) => format!("Start inspecting   {k}"),
                    None => "Start inspecting".to_string(),
                };
                let label = label.as_str();
                let bw = (self.text.measure_width(label, font_size::SM, FontKind::UiMedium) + 16.0 + space::XS + space::LG * 2.0).round();
                let (bx, by, bh) = ((cx - bw * 0.5).round(), cy + 52.0, 26.0);
                let on = hot(bx, by, bw, bh);
                self.quads.push_shadow(bx, by + 2.0, bw, bh, quad::all(radius::MD), 8.0, -2.0, th.shadow);
                self.raised(bx, by, bw, bh, quad::all(radius::MD), if on { th.border_focus } else { th.accent });
                self.draw_icon(INSPECT, bx + space::LG + 8.0, by + bh * 0.5, 16.0, [1.0, 1.0, 1.0, 1.0]);
                self.text.draw_text_kind(&self.queue, label, bx + space::LG + 16.0 + space::XS, text_y(by, bh) - 1.0, font_size::SM, [1.0, 1.0, 1.0, 1.0], FontKind::UiMedium);
                self.push_zone(bx, by, bw, bh, OverlayHit::Inspect(Hit::Toggle));
            }
            return;
        };

        // ---- Row 1: breadcrumb, and Ask Claude at the right ----
        let row1 = top;
        const R1: f32 = 30.0;
        self.quads.push_rect(x, row1, w, R1, mix(th.bg_terminal, th.bg_title, 0.5));
        self.quads.push_rect(x, row1 + R1 - 1.0, w, 1.0, th.border);
        let ask_label = "Ask Claude";
        let ask_w = (self.text.measure_width(ask_label, font_size::XS, FontKind::UiMedium) + 16.0 + space::XS + space::MD * 2.0).round();
        let (ax, ay, ah) = ((x + w - space::SM - ask_w).round(), row1 + 4.0, R1 - 8.0);
        {
            let on = hot(ax, ay, ask_w, ah);
            let a = if on { 0.34 } else { 0.22 };
            self.quads.push_shadow(ax, ay + 1.0, ask_w, ah, quad::all(radius::SM), 4.0, 0.0, th.shadow);
            self.raised(ax, ay, ask_w, ah, quad::all(radius::SM), mix(th.bg_terminal, CLAUDE_TINT, a));
            self.draw_icon(icons::SPARKLE, ax + space::MD + 8.0, ay + ah * 0.5, 16.0, CLAUDE_TINT);
            self.text.draw_text_kind(&self.queue, ask_label, ax + space::MD + 16.0 + space::XS, text_y(ay, ah), font_size::XS, th.fg_text, FontKind::UiMedium);
            self.push_zone(ax, ay, ask_w, ah, OverlayHit::Inspect(Hit::Ask));
        }
        // Crumbs, right-aligned into the space left: the leaf always shows.
        let avail = ax - space::SM - (x + space::SM);
        let sep = " › ";
        let sep_w = self.text.measure_width(sep, font_size::XS, FontKind::Ui);
        let widths: Vec<f32> = p.crumbs.iter().map(|c| (self.text.measure_width(&c.label, font_size::XS, if c.comp { FontKind::UiMedium } else { FontKind::Mono }) + space::SM * 2.0).ceil()).collect();
        let mut first = 0;
        let ell_w = self.text.measure_width("…", font_size::XS, FontKind::Ui) + sep_w;
        while first + 1 < p.crumbs.len() {
            let total: f32 = widths[first..].iter().sum::<f32>() + sep_w * (p.crumbs.len() - first - 1) as f32 + if first > 0 { ell_w } else { 0.0 };
            if total <= avail {
                break;
            }
            first += 1;
        }
        let mut cx = x + space::SM;
        if first > 0 {
            self.text.draw_text_kind(&self.queue, "…", cx, text_y(row1, R1), font_size::XS, th.fg_faint, FontKind::Ui);
            cx += ell_w - sep_w;
            self.text.draw_text_kind(&self.queue, sep, cx, text_y(row1, R1), font_size::XS, th.fg_faint, FontKind::Ui);
            cx += sep_w;
        }
        let n = p.crumbs.len();
        for i in first..n {
            let c = &p.crumbs[i];
            let leaf = i + 1 == n;
            let cw = widths[i].min((ax - space::SM - cx).max(24.0));
            let (cy, ch) = (row1 + 5.0, R1 - 10.0);
            let on = c.loc.is_some() && hot(cx, cy, cw, ch);
            if leaf {
                self.quads.push_rrect(cx, cy, cw, ch, quad::all(radius::SM), if on { mix(th.accent_soft, th.accent, 0.25) } else { th.accent_soft });
            } else if on {
                self.quads.push_rrect(cx, cy, cw, ch, quad::all(radius::SM), th.bg_hover);
            }
            let kind = if c.comp { FontKind::UiMedium } else { FontKind::Mono };
            let fg = if c.loc.is_none() { th.fg_faint } else if leaf { th.fg_text } else if c.comp { on_theme(th, COMP_TINT) } else { th.fg_muted };
            let label = self.fit_kind(&c.label, font_size::XS, kind, cw - space::SM * 2.0 + 1.0);
            self.text.draw_text_kind(&self.queue, &label, cx + space::SM, text_y(row1, R1), font_size::XS, fg, kind);
            if c.loc.is_some() {
                self.push_zone(cx, cy, cw, ch, OverlayHit::Inspect(Hit::Crumb(i as u16)));
            }
            cx += cw;
            if !leaf {
                self.text.draw_text_kind(&self.queue, sep, cx, text_y(row1, R1), font_size::XS, th.fg_faint, FontKind::Ui);
                cx += sep_w;
            }
        }

        // ---- Row 2: where it is written ----
        let row2 = row1 + R1;
        const R2: f32 = 26.0;
        self.quads.push_rect(x, row2 + R2 - 1.0, w, 1.0, th.border);
        let size = {
            let r = &p.info["rect"];
            format!("{} × {}", r[2].as_i64().unwrap_or(0), r[3].as_i64().unwrap_or(0))
        };
        let size_w = self.text.measure_width(&size, font_size::XS, FontKind::Ui);
        self.text.draw_text_kind(&self.queue, &size, (x + w - space::MD - size_w).round(), text_y(row2, R2), font_size::XS, th.fg_faint, FontKind::Ui);
        let right = x + w - space::MD - size_w - space::LG;
        let mut sx = x + space::MD;
        if p.resolving {
            self.text.draw_text_kind(&self.queue, "Finding where it is written…", sx, text_y(row2, R2), font_size::XS, th.fg_muted, FontKind::Ui);
        } else if let Some(src) = &p.source {
            let loc = src.short(&ins.root);
            let lw = self.text.measure_width(&loc, font_size::XS, FontKind::UiMedium);
            let zone_w = (16.0 + space::XS + lw + space::SM).min(right - sx);
            let on = hot(sx - 2.0, row2 + 3.0, zone_w + 4.0, R2 - 6.0);
            if on {
                self.quads.push_rrect(sx - 4.0, row2 + 3.0, zone_w + 8.0, R2 - 6.0, quad::all(radius::SM), th.bg_hover);
            }
            self.draw_icon(icons::FILE_CODE, sx + 8.0, row2 + R2 * 0.5, 16.0, th.accent);
            sx += 16.0 + space::XS;
            let loc = self.fit_kind(&loc, font_size::XS, FontKind::UiMedium, right - sx);
            self.text.draw_text_kind(&self.queue, &loc, sx, text_y(row2, R2), font_size::XS, if on { th.fg_text } else { mix(th.accent, th.fg_text, 0.35) }, FontKind::UiMedium);
            if on {
                self.quads.push_rect(sx, text_y(row2, R2) + 14.0, lw.min(right - sx), 1.0, th.accent);
            }
            self.push_zone(x + space::MD - 4.0, row2 + 3.0, zone_w + 8.0, R2 - 6.0, OverlayHit::Inspect(Hit::Source));
            sx += lw + space::MD;
            let how = if p.note.is_empty() { p.how.clone() } else { format!("{} — {}", p.how, p.note) };
            if sx < right - 20.0 {
                let how = self.fit_ui(&how, font_size::XS, right - sx);
                self.text.draw_text_kind(&self.queue, &how, sx, text_y(row2, R2), font_size::XS, if p.note.is_empty() { th.fg_muted } else { th.warning }, FontKind::Ui);
            }
        } else {
            self.draw_icon(icons::ALERT_TRIANGLE, sx + 8.0, row2 + R2 * 0.5, 16.0, th.warning);
            sx += 16.0 + space::XS;
            let msg = format!("Not found in the workspace — {}", if p.note.is_empty() { "no source for it" } else { &p.note });
            let msg = self.fit_ui(&msg, font_size::XS, right - sx);
            self.text.draw_text_kind(&self.queue, &msg, sx, text_y(row2, R2), font_size::XS, th.warning, FontKind::Ui);
        }

        // ---- Styles ----
        let list_top = row2 + R2;
        let list_h = (top + h - list_top).max(0.0);
        // Rows: the heading, the utilities, the author rules, the base rules.
        enum RowK<'a> {
            Head,
            Utils,
            Rule(usize, &'a crate::inspect::Rule),
            Base(usize),
            Empty,
        }
        let mut rows: Vec<RowK> = vec![RowK::Head];
        if !p.utilities.is_empty() {
            rows.push(RowK::Utils);
        }
        for (i, r) in p.rules.iter().enumerate() {
            if !r.util && !r.base {
                rows.push(RowK::Rule(i, r));
            }
        }
        let base = p.rules.iter().filter(|r| r.base).count();
        if base > 0 {
            rows.push(RowK::Base(base));
        }
        if rows.len() == 1 {
            rows.push(RowK::Empty);
        }
        let visible = ((list_h - space::XS) / ROW).floor().max(0.0) as usize;
        let total = rows.len();
        let scroll = ins.scroll.min(total.saturating_sub(visible));
        self.browser_rows_rect = Some((x, list_top, w, list_h));
        self.browser_rows = (visible, total);
        let mut ry = list_top + space::XS;
        let root = ins.root.clone();
        for row in rows.iter().skip(scroll).take(visible) {
            let ty = text_y(ry, ROW);
            match row {
                RowK::Head => {
                    self.draw_icon(STYLES, x + space::MD + 8.0, ry + ROW * 0.5, 16.0, th.fg_muted);
                    let n = p.rules.iter().filter(|r| !r.util && !r.base).count();
                    let u = p.utilities.len();
                    let head = format!(
                        "STYLES  {n} rule{}{}{}",
                        if n == 1 { "" } else { "s" },
                        if u > 0 { format!(" · {u} utility class{}", if u == 1 { "" } else { "es" }) } else { String::new() },
                        if p.styles_pending { " · finding files…" } else { "" }
                    );
                    self.text.draw_text_kind(&self.queue, &head, x + space::MD + 16.0 + space::XS, ty, font_size::XS, th.fg_muted, FontKind::UiBold);
                }
                RowK::Utils => {
                    let on = hot(x, ry, w, ROW);
                    if on {
                        self.quads.push_rect(x, ry, w, ROW, th.bg_hover);
                    }
                    let badge = "Tailwind";
                    let bw = (self.text.measure_width(badge, font_size::XS, FontKind::UiMedium) + space::MD).round();
                    let bx0 = x + space::MD;
                    self.quads.push_rrect(bx0, ry + 3.0, bw, ROW - 6.0, quad::all(radius::SM), mix(th.bg_terminal, [0.22, 0.74, 0.97, 1.0], 0.22));
                    self.text.draw_text_kind(&self.queue, badge, bx0 + space::MD * 0.5, ty, font_size::XS, on_theme(th, [0.49, 0.83, 0.99, 1.0]), FontKind::UiMedium);
                    let target = p.class_attr.as_ref().or(p.source.as_ref()).map(|l| format!("className  {}", l.short(&root).rsplit('/').next().unwrap_or("").to_string()));
                    let tw = target.as_ref().map(|t| self.text.measure_width(t, font_size::XS, FontKind::Ui)).unwrap_or(0.0);
                    if let Some(t) = &target {
                        self.text.draw_text_kind(&self.queue, t, (x + w - space::MD - tw).round(), ty, font_size::XS, if on { th.fg_text } else { mix(th.accent, th.fg_text, 0.35) }, FontKind::Ui);
                    }
                    let cls_x = bx0 + bw + space::SM;
                    let cls = self.fit_kind(&p.utilities.join(" "), font_size::XS, FontKind::Mono, (x + w - space::MD - tw - space::LG - cls_x).max(20.0));
                    self.text.draw_text_kind(&self.queue, &cls, cls_x, ty, font_size::XS, th.fg_text, FontKind::Mono);
                    self.push_zone(x, ry, w, ROW, OverlayHit::Inspect(Hit::ClassName));
                }
                RowK::Rule(i, r) => {
                    let on = hot(x, ry, w, ROW);
                    if on {
                        self.quads.push_rect(x, ry, w, ROW, th.bg_hover);
                    }
                    let where_ = match &r.loc {
                        Some(l) => l.short(&root).rsplit('/').next().unwrap_or("").to_string(),
                        None if p.styles_pending => "…".to_string(),
                        None => if r.sheet.is_empty() { "—".to_string() } else { r.sheet.rsplit('/').next().unwrap_or("").to_string() },
                    };
                    let ww = self.text.measure_width(&where_, font_size::XS, FontKind::Ui);
                    let link = r.loc.is_some();
                    self.text.draw_text_kind(&self.queue, &where_, (x + w - space::MD - ww).round(), ty, font_size::XS, if !link { th.fg_faint } else if on { th.fg_text } else { mix(th.accent, th.fg_text, 0.35) }, FontKind::Ui);
                    let max = (x + w - space::MD - ww - space::LG) - (x + space::MD);
                    let sel = self.fit_kind(&r.selector, font_size::XS, FontKind::Mono, (max * 0.6).max(40.0));
                    let sw = self.text.measure_width(&sel, font_size::XS, FontKind::Mono);
                    self.text.draw_text_kind(&self.queue, &sel, x + space::MD, ty, font_size::XS, on_theme(th, SEL_TINT), FontKind::Mono);
                    let mut dx = x + space::MD + sw + space::SM;
                    if !r.media.is_empty() {
                        let m = format!("@{}", r.media.trim_start_matches(':'));
                        let m = self.fit_ui(&m, font_size::XS, 120.0);
                        let mw = self.text.measure_width(&m, font_size::XS, FontKind::Ui);
                        if dx + mw < x + space::MD + max {
                            self.text.draw_text_kind(&self.queue, &m, dx, ty, font_size::XS, th.fg_muted, FontKind::Ui);
                            dx += mw + space::SM;
                        }
                    }
                    let decl_w = x + space::MD + max - dx;
                    if decl_w > 30.0 {
                        let decl = self.fit_kind(&format!("{{ {} }}", r.decl.trim()), font_size::XS, FontKind::Mono, decl_w);
                        self.text.draw_text_kind(&self.queue, &decl, dx, ty, font_size::XS, th.fg_faint, FontKind::Mono);
                    }
                    self.push_zone(x, ry, w, ROW, OverlayHit::Inspect(Hit::Rule(*i as u16)));
                }
                RowK::Base(n) => {
                    let t = format!("+ {n} base rule{} for every element (*, :root, resets)", if *n == 1 { "" } else { "s" });
                    let t = self.fit_ui(&t, font_size::XS, w - space::MD * 2.0);
                    self.text.draw_text_kind(&self.queue, &t, x + space::MD, ty, font_size::XS, th.fg_faint, FontKind::Ui);
                }
                RowK::Empty => {
                    let t = if p.styles_pending { "Reading the page's stylesheets…" } else { "No stylesheet rule matches it — only inherited styles and the browser's defaults" };
                    let t = self.fit_ui(t, font_size::XS, w - space::MD * 2.0);
                    self.text.draw_text_kind(&self.queue, &t, x + space::MD, ty, font_size::XS, th.fg_faint, FontKind::Ui);
                }
            }
            ry += ROW;
        }
        self.strip_scrollbar(x + w - 6.0, list_top + space::XS, list_h - space::XS * 2.0, total, visible, scroll);
    }

    /// Element chips in the Claude prompt, from `x`; returns the x after them.
    pub(super) fn draw_element_chips(&mut self, chips: &[crate::inspect::ElementChip], x: f32, y: f32, limit: f32, mouse: Option<(f32, f32)>) -> f32 {
        let th = self.theme;
        let over = |bx: f32, by: f32, bw: f32, bh: f32| mouse.is_some_and(|(mx, my)| mx >= bx && mx < bx + bw && my >= by && my < by + bh);
        let mut cx = x;
        for (i, c) in chips.iter().enumerate() {
            let label = self.fit_kind(&c.label, font_size::XS, FontKind::Ui, 220.0);
            let lw = self.text.measure_width(&label, font_size::XS, FontKind::Ui);
            let shot_w = if c.png.is_some() { 16.0 + space::XXS } else { 0.0 };
            let chip_w = (space::XS + 16.0 + space::XS + lw + space::XS + shot_w + 18.0).round();
            if cx + chip_w > limit {
                let more = format!("+{}", chips.len() - i);
                self.text.draw_text_kind(&self.queue, &more, cx + 2.0, y + 4.0, font_size::XS, th.fg_muted, FontKind::Ui);
                return cx + 24.0;
            }
            let body_hot = over(cx, y, chip_w - 18.0, 22.0);
            self.quads.push_rrect_border(cx, y, chip_w, 22.0, quad::all(radius::SM), if body_hot { th.bg_active } else { mix(th.bg_hover, th.accent, 0.12) }, mix(th.border, th.accent, 0.45), 1.0);
            self.quads.push_rect(cx + radius::SM, y + 1.0, chip_w - radius::SM * 2.0, 1.0, th.highlight());
            self.draw_icon(INSPECT, cx + space::XS + 8.0, y + 11.0, 16.0, th.accent);
            let tx = cx + space::XS + 16.0 + space::XS;
            self.text.draw_text_kind(&self.queue, &label, tx, y + 4.0, font_size::XS, th.fg_text, FontKind::Ui);
            if c.png.is_some() {
                self.draw_icon(icons::IMAGE, tx + lw + space::XS + 8.0, y + 11.0, 16.0, th.fg_muted);
            }
            self.push_zone(cx, y, chip_w - 18.0, 22.0, OverlayHit::Inspect(Hit::ChipOpen(i as u16)));
            let xx = cx + chip_w - 18.0;
            let x_hot = over(xx, y, 18.0, 22.0);
            self.draw_icon(icons::X, xx + 8.0, y + 11.0, 9.0, if x_hot { th.fg_text } else { th.fg_faint });
            self.push_zone(xx, y, 18.0, 22.0, OverlayHit::Inspect(Hit::ChipRemove(i as u16)));
            cx += chip_w + space::XS;
        }
        cx
    }
}
