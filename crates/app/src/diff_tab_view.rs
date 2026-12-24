//! Diff tabs, drawn (a child module of `renderer`): old on the left and new
//! on the right with filler rows where a side has nothing, or unified; word
//! ranges, syntax colours on both sides, soft wrap that keeps the sides
//! aligned, per-change buttons between the sides, file headers (sticky)
//! for views of many files, folds of unchanged lines, and a scrollbar with
//! the changes marked on it. The App hands a `diff_tab::Frame` over each
//! frame; what lands where goes back as `diff_tab::Hits` for clicks.

use super::*;
use crate::diff_git::Section;
use crate::diff_model::{Kind, NONE};
use crate::diff_tab::{DiffHit, FileOp, Frame, HitRow, Hits, HunkOp, Line, Mode, Pane, Staging};

/// Below this width a side-by-side diff shows unified.
pub const MIN_SPLIT_W: f32 = 900.0;
/// The column between the sides that holds a change's buttons.
const MID_W: f32 = 46.0;
const PAD: f32 = 8.0;

/// One side's text and colours for the rows on screen.
struct SideText<'a> {
    lines: &'a [String],
    marks: &'a std::collections::HashMap<u32, Vec<(u32, u32)>>,
    spans: Option<Arc<Vec<Vec<HlSpan>>>>,
}

impl Renderer {
    /// Whole-text syntax colours of one side of a diff, worked out once.
    fn diff_side_spans(&mut self, model: u64, file: u32, new_side: bool, lines: &[String], path: &Path) -> Option<Arc<Vec<Vec<HlSpan>>>> {
        if let Some(s) = self.diff_ui.spans.get(&(model, file, new_side)) {
            return Some(s.clone());
        }
        let lang = Lang::from_path(path)?;
        let bytes: usize = lines.iter().map(|l| l.len() + 1).sum();
        let spans = if bytes > 1 << 20 {
            Vec::new()
        } else {
            let src = lines.join("\n");
            self.diff_ui.hl.get_or_insert_with(SyntaxHighlighter::new).highlight_lines(lang, &src)
        };
        let a = Arc::new(spans);
        self.diff_ui.spans.insert((model, file, new_side), a.clone());
        Some(a)
    }

    /// Draw the diff tab `file` (index `file_idx`) in `group`. False when
    /// no frame was handed over for it (the old unified drawing runs).
    pub(super) fn draw_diff_tab(&mut self, file: &OpenFile, file_idx: usize, group: usize, focused: bool, cursor_visible: bool, mouse: Option<(f32, f32)>) -> bool {
        let id = file.editor.buffer.id.0;
        let Some(fr) = self.diff_ui.frame(id).cloned() else { return false };
        let th = self.theme;
        // This pane's text area (below its tabs and breadcrumbs).
        let pr = self.pane_rect(group);
        let (gx0, gx1) = (pr.0, pr.2);
        let (y0, y1) = (pr.1 + TAB_H + BREADCRUMB_H, pr.3);
        let lh = line_height();
        let char_w = self.text.monospace_char_width(self.font_size);
        let prev_tab = set_tab_cells(file.editor.tab_size());
        self.quads.push_rect(gx0, y0, gx1 - gx0, y1 - y0, th.bg_editor);
        self.diff_ui.bars.push((file_idx, group));
        // Colours made for models no longer shown go.
        let live: Vec<u64> = self.diff_ui.frames.iter().map(|f| f.model_id).collect();
        self.diff_ui.spans.retain(|k, _| live.contains(&k.0));
        let cx1 = gx1 - SCROLLBAR_W;
        // Laid out as the App laid the rows out (it learns `narrow` from
        // these hits for the next frame).
        let narrow = cx1 - gx0 < MIN_SPLIT_W;
        let split = fr.split;
        let mut hits = Hits { tab: id, area: (gx0, y0, cx1, y1), char_w, narrow, ..Default::default() };
        if fr.files.is_empty() || fr.lines.is_empty() {
            let msg = fr.loading.clone().unwrap_or_else(|| "No changes".into());
            let tw = self.text.measure_width(&msg, font_size::MD, FontKind::Ui);
            self.text.draw_text_kind(&self.queue, &msg, (gx0 + (cx1 - gx0 - tw) * 0.5).round(), (y0 + 60.0).round(), font_size::MD, th.fg_faint, FontKind::Ui);
            self.diff_ui.hits.retain(|h| h.tab != id);
            self.diff_ui.hits.push(hits);
            set_tab_cells(prev_tab);
            return true;
        }
        // Geometry: number gutters, the text columns, the middle strip.
        let max_lines = fr.files.iter().map(|f| f.model.old.len().max(f.model.new.len())).max().unwrap_or(1);
        let digits = max_lines.to_string().len().max(3) as f32;
        let num_w = (digits * char_w + 18.0).round();
        let buttons = fr.staging != Staging::None;
        let mid = if split { if buttons { MID_W } else { 9.0 } } else { 0.0 };
        let (left, right) = if split {
            let pane_w = ((cx1 - gx0 - mid) * 0.5).floor();
            let l = Pane { x0: gx0, x1: gx0 + pane_w, text_x: gx0 + num_w + PAD - fr.scroll_x };
            let rx0 = gx0 + pane_w + mid;
            (l, Pane { x0: rx0, x1: cx1, text_x: rx0 + num_w + PAD - fr.scroll_x })
        } else {
            (Pane::default(), Pane { x0: gx0, x1: cx1, text_x: gx0 + num_w * 2.0 + PAD - fr.scroll_x })
        };
        let gutter_w = if split { num_w } else { num_w * 2.0 };
        hits.left = left;
        hits.right = right;
        let wrap = file.editor.soft_wrap();
        let cols = |p: &Pane| (((p.x1 - p.x0 - gutter_w - PAD * 2.0) / char_w).floor().max(8.0)) as u32;
        let (lcols, rcols) = (cols(&left), cols(&right));
        let tab = file.editor.tab_size();
        let segs = |text: &str, width: u32| -> Vec<(u32, u32)> {
            if !wrap {
                return vec![(0, 0)];
            }
            let (b, ind) = ide_editor::wrap::wrap_points(text, width, tab);
            std::iter::once((0, 0)).chain(b.into_iter().map(|c| (c, ind))).collect()
        };

        // The display lines on screen (rows of different heights).
        let header_h = (lh + 10.0).round();
        let height_of = |l: &Line| match l {
            Line::Header { .. } => header_h,
            Line::Section { .. } => lh + 10.0,
            Line::Empty => lh * 2.0,
            _ => lh,
        };
        // Mid-glide (smooth scrolling) the top line is partly scrolled past.
        let off = fr.lines.get(fr.top).map(|l| (fr.sub.clamp(0.0, 1.0) * height_of(l)).round()).unwrap_or(0.0);
        let mut vis: Vec<usize> = Vec::new();
        {
            let mut y = y0 + 2.0 - off;
            let mut i = fr.top;
            while i < fr.lines.len() && y < y1 {
                vis.push(i);
                y += height_of(&fr.lines[i]);
                i += 1;
            }
        }
        hits.page = ((y1 - y0) / lh).floor().max(1.0) as usize;

        // The single file's right side is the tab's buffer: its colours come
        // from the editor's highlighter.
        let single = !fr.multi;
        if single {
            let news: Vec<u32> = vis.iter().filter_map(|&i| match fr.lines[i] {
                Line::Row { file: f, row } => fr.files.get(f as usize).and_then(|e| e.model.rows(split).get(row as usize)).map(|r| r.new),
                _ => None,
            }).filter(|&n| n != NONE).collect();
            if let (Some(a), Some(b)) = (news.iter().min(), news.iter().max()) {
                let need = *a as usize..*b as usize + 1;
                // (Each shown document has its own highlighter: any pane.)
                let _ = focused;
                self.ensure_highlight(file, need);
            }
        }
        let buf_spans = |this: &Self, line: u32| -> Vec<HlSpan> {
            this.hl_cache.as_ref().filter(|c| c.uri == file.uri).map(|c| c.line(line as usize).to_vec()).unwrap_or_default()
        };

        // How far the widest line on screen lets the text scroll sideways.
        let mut widest = 0usize;
        let buf = &file.editor.buffer;
        let sel = *buf.selections.primary();
        let (caret_line, caret_col) = buf.offset_to_line_col(sel.head);
        let (sel_a, sel_b) = (sel.start(), sel.end());
        let prev_clip = self.text.clip_x;
        let mut y = y0 + 2.0 - off;
        for &li in &vis {
            let line = fr.lines[li];
            let lh_line = height_of(&line);
            let selected = fr.cursor == Some(li);
            match line {
                Line::Section { staged, files } => {
                    let label = if staged { "STAGED CHANGES" } else { "CHANGES" };
                    self.section_label(gx0 + space::LG, y + 9.0, label);
                    let lw = self.text.measure_width(label, font_size::XS, FontKind::UiBold);
                    let n = files.to_string();
                    let nx = gx0 + space::LG + lw + space::SM;
                    let nw = self.text.measure_width(&n, font_size::XS, FontKind::Ui) + 10.0;
                    self.quads.push_rrect(nx, y + 7.0, nw, 15.0, quad::all(7.5), th.bg_hover);
                    self.text.draw_text_kind(&self.queue, &n, nx + 5.0, y + 8.0, font_size::XS, th.fg_muted, FontKind::Ui);
                    hits.rows.push(HitRow { y, h: lh_line, line: li, new_start: 0, new_indent: 0 });
                }
                Line::Header { file: fi } => {
                    self.draw_diff_header(&fr, fi, gx0, cx1, y, header_h, selected, mouse);
                    hits.rows.push(HitRow { y, h: lh_line, line: li, new_start: 0, new_indent: 0 });
                }
                Line::Fold { file: fi, from, to } => {
                    let band = mix(th.bg_editor, th.fg_text, 0.025);
                    self.quads.push_rect(gx0, y, cx1 - gx0, lh, band);
                    let hot = mouse.is_some_and(|(mx, my)| mx >= gx0 && mx < cx1 && my >= y && my < y + lh);
                    if hot || selected {
                        self.quads.push_rect(gx0, y, cx1 - gx0, lh, th.bg_hover);
                    }
                    self.draw_icon(icons::MORE_HORIZONTAL, gx0 + gutter_w * 0.5, y + lh * 0.5, 14.0, th.fg_faint);
                    let text = format!("{} unchanged line{}", to - from, if to - from == 1 { "" } else { "s" });
                    self.text.draw_text_kind(&self.queue, &text, gx0 + gutter_w + PAD, y + (lh - 14.0) * 0.5, font_size::SM, if hot { th.fg_muted } else { th.fg_faint }, FontKind::Ui);
                    self.push_zone(gx0, y, cx1 - gx0, lh, OverlayHit::DiffTab(DiffHit::Fold(fi, from)));
                    hits.rows.push(HitRow { y, h: lh, line: li, new_start: 0, new_indent: 0 });
                }
                Line::Note { file: fi } => {
                    let note = fr.files.get(fi as usize).and_then(|f| f.note.clone()).unwrap_or_else(|| "No text changes (mode or empty file)".into());
                    self.text.draw_text_kind(&self.queue, &note, gx0 + gutter_w + PAD, y + (lh - 14.0) * 0.5, font_size::SM, th.fg_faint, FontKind::Ui);
                    hits.rows.push(HitRow { y, h: lh, line: li, new_start: 0, new_indent: 0 });
                }
                Line::Empty => {
                    let msg = fr.loading.clone().unwrap_or_else(|| if fr.multi { "No changes".into() } else { "The two sides are the same".into() });
                    self.text.draw_text_kind(&self.queue, &msg, gx0 + gutter_w + PAD, y + lh * 0.5, font_size::MD, th.fg_faint, FontKind::Ui);
                }
                Line::Row { file: fi, row } => {
                    let Some(fe) = fr.files.get(fi as usize) else { continue };
                    let Some(&r) = fe.model.rows(split).get(row as usize) else { continue };
                    let old_text = if r.old != NONE { fe.model.old.get(r.old as usize).map(String::as_str).unwrap_or("") } else { "" };
                    let new_text = if r.new != NONE { fe.model.new.get(r.new as usize).map(String::as_str).unwrap_or("") } else { "" };
                    // Unified: one column, the old text for a removed row.
                    let (lsegs, rsegs) = if split {
                        (if r.old != NONE { segs(old_text, lcols) } else { vec![(0, 0)] }, if r.new != NONE { segs(new_text, rcols) } else { vec![(0, 0)] })
                    } else if r.new != NONE {
                        (vec![(0, 0)], segs(new_text, rcols))
                    } else {
                        (vec![(0, 0)], segs(old_text, rcols))
                    };
                    let n = lsegs.len().max(rsegs.len());
                    widest = widest.max(visual_col(old_text, usize::MAX)).max(visual_col(new_text, usize::MAX));
                    let old_spans_all = if r.old == NONE {
                        None
                    } else if let Some((o, _)) = fe.spans.as_ref() {
                        Some(o.clone())
                    } else {
                        self.diff_side_spans(fr.model_id, fi, false, &fe.model.old, &fe.path)
                    };
                    let old_side = SideText { lines: &fe.model.old, marks: &fe.model.marks_old, spans: old_spans_all };
                    let new_spans: Vec<HlSpan> = if r.new == NONE {
                        Vec::new()
                    } else if single {
                        buf_spans(self, r.new)
                    } else if let Some((_, n)) = fe.spans.as_ref() {
                        n.get(r.new as usize).cloned().unwrap_or_default()
                    } else {
                        self.diff_side_spans(fr.model_id, fi, true, &fe.model.new, &fe.path).and_then(|s| s.get(r.new as usize).cloned()).unwrap_or_default()
                    };
                    let old_spans: Vec<HlSpan> = old_side.spans.as_ref().and_then(|s| s.get(r.old as usize).cloned()).unwrap_or_default();
                    let new_marks = fe.model.marks_new.get(&r.new).cloned().unwrap_or_default();
                    let old_marks = old_side.marks.get(&r.old).cloned().unwrap_or_default();
                    let _ = old_side.lines;
                    for k in 0..n {
                        let ry = y + k as f32 * lh;
                        if ry >= y1 {
                            break;
                        }
                        if selected {
                            self.quads.push_rect(gx0, ry, cx1 - gx0, lh, th.line_highlight);
                            if k == 0 {
                                self.quads.push_rect(gx0, ry, 2.0, lh, th.accent);
                            }
                        }
                        let (ls, rs) = (lsegs.get(k).copied(), rsegs.get(k).copied());
                        let caret_row = single && r.new != NONE && r.new as usize == caret_line && rs.is_some_and(|s| {
                            let end = rsegs.get(k + 1).map(|n| n.0).unwrap_or(u32::MAX);
                            (caret_col as u32) >= s.0 && ((caret_col as u32) < end || k + 1 == rsegs.len())
                        });
                        if split {
                            // Old side.
                            match ls {
                                Some(s) if r.old != NONE => {
                                    let tint = match r.kind {
                                        Kind::Removed | Kind::Changed => Some(th.git_deleted),
                                        Kind::Moved => Some(th.info),
                                        _ => None,
                                    };
                                    let end = lsegs.get(k + 1).map(|n| n.0);
                                    self.diff_text_row(&left, num_w, ry, old_text, &old_spans, &old_marks, tint, (s.0, end, s.1), (k == 0).then_some(r.old + 1), false, char_w);
                                }
                                _ if r.old == NONE => self.diff_filler(left.x0, left.x1, ry, lh),
                                // Below a shorter wrapped line: its tint runs on.
                                _ => self.diff_tint_only(&left, num_w, ry, r.kind, false),
                            }
                            // New side.
                            match rs {
                                Some(s) if r.new != NONE => {
                                    if caret_row && sel.is_empty() && focused {
                                        self.quads.push_rect(right.x0, ry, right.x1 - right.x0, lh, th.line_highlight);
                                    }
                                    let tint = match r.kind {
                                        Kind::Added | Kind::Changed => Some(th.git_added),
                                        Kind::Moved => Some(th.info),
                                        _ => None,
                                    };
                                    let end = rsegs.get(k + 1).map(|n| n.0);
                                    self.diff_text_row(&right, num_w, ry, new_text, &new_spans, &new_marks, tint, (s.0, end, s.1), (k == 0).then_some(r.new + 1), single && r.new as usize == caret_line, char_w);
                                }
                                _ if r.new == NONE => self.diff_filler(right.x0, right.x1, ry, lh),
                                _ => self.diff_tint_only(&right, num_w, ry, r.kind, true),
                            }
                            // The middle strip, edged on both sides.
                            self.quads.push_rect(left.x1, ry, mid, lh, mix(th.bg_editor, th.fg_text, 0.02));
                            self.quads.push_rect(left.x1, ry, 1.0, lh, th.border);
                            self.quads.push_rect(right.x0 - 1.0, ry, 1.0, lh, th.border);
                        } else {
                            let (text, spans, marks, tint, no) = if r.new != NONE {
                                (new_text, &new_spans, &new_marks, match r.kind { Kind::Added => Some(th.git_added), Kind::Moved => Some(th.info), _ => None }, r.new + 1)
                            } else {
                                (old_text, &old_spans, &old_marks, Some(if r.kind == Kind::Moved { th.info } else { th.git_deleted }), r.old + 1)
                            };
                            if let Some(s) = rs {
                                if caret_row && sel.is_empty() && focused {
                                    self.quads.push_rect(right.x0, ry, right.x1 - right.x0, lh, th.line_highlight);
                                }
                                let end = rsegs.get(k + 1).map(|n| n.0);
                                let _ = no;
                                self.diff_text_row(&right, num_w * 2.0, ry, text, spans, marks, tint, (s.0, end, s.1), None, single && r.new as usize == caret_line && r.new != NONE, char_w);
                                if k == 0 {
                                    // Old and new numbers.
                                    let num = |this: &mut Self, n: u32, x1: f32, active: bool| {
                                        if n == NONE {
                                            return;
                                        }
                                        let t = (n + 1).to_string();
                                        let w = t.len() as f32 * char_w;
                                        this.text.clip_x = None;
                                        this.text.draw_text(&this.queue, &t, x1 - 10.0 - w, this.code_text_y(ry), this.font_size, if active { th.fg_gutter_active } else { th.fg_gutter });
                                    };
                                    num(self, r.old, gx0 + num_w, false);
                                    num(self, r.new, gx0 + num_w * 2.0, single && r.new as usize == caret_line);
                                }
                            }
                        }
                        // Selection and caret on the new side (one file).
                        if single && r.new != NONE {
                            if let Some(s) = rs {
                                let end = rsegs.get(k + 1).map(|n| n.0);
                                let pane = &right;
                                let x_of = |col: usize| -> f32 {
                                    let base = visual_col(new_text, s.0 as usize);
                                    pane.text_x + (s.1 as usize + visual_col(new_text, col)).saturating_sub(base) as f32 * char_w
                                };
                                let ls_off = buf.line_col_to_offset(r.new as usize, 0).unwrap_or(0);
                                let len = new_text.chars().count();
                                let (seg_a, seg_b) = (s.0 as usize, end.map(|e| e as usize).unwrap_or(len));
                                if sel_a != sel_b {
                                    let (a, b) = (sel_a.max(ls_off), sel_b.min(ls_off + len + 1));
                                    if a < b {
                                        let (ca, cb) = (a - ls_off, (b - ls_off).min(len));
                                        let (ca, cb2) = (ca.max(seg_a), cb.min(seg_b));
                                        if ca <= cb2 {
                                            let extra = if b > ls_off + len && end.is_none() { 6.0 } else { 0.0 };
                                            let (x0, x1) = (x_of(ca).max(pane.x0 + gutter_w), (x_of(cb2) + extra).min(pane.x1));
                                            if x1 > x0 {
                                                self.quads.push_rect(x0, ry, x1 - x0, lh, th.selection);
                                            }
                                        }
                                    }
                                }
                                if caret_row && focused {
                                    let cx = x_of(caret_col);
                                    if cx >= pane.x0 + gutter_w - 1.0 && cx <= pane.x1 {
                                        self.ime_editor_caret = Some((cx, ry, lh));
                                        if cursor_visible {
                                            self.quads.push_rect(cx, ry, CURSOR_W, lh, th.cursor);
                                        }
                                    }
                                }
                            }
                        }
                        hits.rows.push(HitRow { y: ry, h: lh, line: li, new_start: rs.map(|s| s.0).unwrap_or(0), new_indent: rs.map(|s| s.1).unwrap_or(0) });
                    }
                    // A moved block says where it went (or came from).
                    if r.change != NONE && r.kind == Kind::Moved {
                        let c = &fe.model.changes[r.change as usize];
                        let first = if split { c.split_row } else { c.unified_row };
                        if let (true, Some(other)) = (first == row, c.moved) {
                            let label = if r.old != NONE { format!("moved ↓ to line {}", other + 1) } else { format!("moved ↑ from line {}", other + 1) };
                            let pane = if split && r.old != NONE { &left } else { &right };
                            self.diff_ui.over.push(crate::diff_tab::Over::Moved(pane.x1, y, label));
                        }
                    }
                    // A change's buttons on its first row.
                    if buttons && r.change != NONE {
                        let c = &fe.model.changes[r.change as usize];
                        let first = if split { c.split_row } else { c.unified_row };
                        if first == row && c.moved.is_none() {
                            let ops: &[HunkOp] = match (fr.staging, fe.section) {
                                (Staging::WorkTree, _) | (Staging::Sections, Section::Unstaged) => &[HunkOp::Stage, HunkOp::Revert],
                                (Staging::Index, _) | (Staging::Sections, Section::Staged) => &[HunkOp::Unstage],
                                _ => &[],
                            };
                            if split {
                                self.diff_mid_buttons(left.x1, mid, y, lh, fi, r.change, ops, mouse);
                            } else if !ops.is_empty() {
                                self.diff_ui.over.push(crate::diff_tab::Over::Buttons(right.x1, y, fi, r.change, ops.to_vec()));
                            }
                        }
                    }
                    y += n as f32 * lh;
                    continue;
                }
            }
            y += lh_line;
        }
        self.text.clip_x = prev_clip;
        hits.max_x = if wrap { 0.0 } else { (widest as f32 * char_w + 3.0 * char_w - (right.x1 - right.x0 - gutter_w - PAD)).max(0.0) };
        // Below the last row: the strip between the sides runs on.
        if split && y < y1 {
            self.quads.push_rect(left.x1, y, mid, y1 - y, mix(th.bg_editor, th.fg_text, 0.02));
            self.quads.push_rect(left.x1, y, 1.0, y1 - y, th.border);
            self.quads.push_rect(right.x0 - 1.0, y, 1.0, y1 - y, th.border);
        }
        // Scrollbar, with the changes marked along it.
        let track = (cx1, y0, SCROLLBAR_W, y1 - y0);
        hits.track = track;
        let total = fr.lines.len().max(1) as f32;
        for &(at, kind) in fr.ticks.iter() {
            let ty = y0 + (at as f32 / total) * (y1 - y0);
            let c = match kind {
                0 => th.git_added,
                1 => th.git_deleted,
                3 => th.info,
                _ => th.git_modified,
            };
            self.quads.push_rect(cx1 + 3.0, ty, SCROLLBAR_W - 6.0, 2.0, with_alpha(c, 0.8));
        }
        let page = hits.page as f32;
        if total > page {
            let th_h = ((y1 - y0) * page / (total + page)).max(SCROLLBAR_MIN_THUMB);
            let ty = y0 + ((y1 - y0) - th_h) * (fr.top as f32 / (total - 1.0).max(1.0)).clamp(0.0, 1.0);
            let hot = mouse.is_some_and(|(mx, my)| mx >= cx1 && mx < gx1 && my >= y0 && my < y1);
            self.quads.push_rrect(cx1 + 3.0, ty, SCROLLBAR_W - 6.0, th_h, quad::all(3.0), if hot { th.scrollbar_thumb_hover } else { th.scrollbar_thumb });
        }
        self.push_zone(cx1, y0, SCROLLBAR_W, y1 - y0, OverlayHit::DiffTab(DiffHit::Track));
        self.diff_ui.hits.retain(|h| h.tab != id);
        self.diff_ui.hits.push(hits);
        set_tab_cells(prev_tab);
        true
    }

    /// One screen row of one side: tint, changed words, number, text.
    /// `seg`: first column, the next row's first column (None: the line's
    /// last row), continuation indent.
    #[allow(clippy::too_many_arguments)]
    fn diff_text_row(&mut self, pane: &Pane, gutter_w: f32, y: f32, text: &str, spans: &[HlSpan], marks: &[(u32, u32)], tint: Option<[f32; 4]>, seg: (u32, Option<u32>, u32), number: Option<u32>, active: bool, char_w: f32) {
        let th = self.theme;
        let lh = line_height();
        // A little room between the numbers and text scrolled under them.
        let clip = (pane.x0 + gutter_w + 4.0, pane.x1);
        if let Some(c) = tint {
            self.quads.push_rect(pane.x0, y, pane.x1 - pane.x0, lh, with_alpha(c, 0.15));
            self.quads.push_rect(pane.x0 + gutter_w - 3.0, y, 3.0, lh, with_alpha(c, 0.85));
        }
        let (s, e, indent) = seg;
        let len = text.chars().count() as u32;
        let e = e.unwrap_or(len);
        let base = visual_col(text, s as usize);
        let x_of = |col: u32| pane.text_x + (indent as usize + visual_col(text, col as usize)).saturating_sub(base) as f32 * char_w;
        if let Some(c) = tint {
            for &(a, b) in marks {
                let (a, b) = (a.max(s), b.min(e));
                if a >= b {
                    continue;
                }
                let (x0, x1) = (x_of(a).max(clip.0), x_of(b).min(clip.1));
                if x1 > x0 {
                    self.quads.push_rrect(x0, y + 1.0, x1 - x0, lh - 2.0, quad::all(2.0), with_alpha(c, 0.40));
                }
            }
        }
        if let Some(n) = number {
            let t = n.to_string();
            let w = t.len() as f32 * char_w;
            self.text.clip_x = None;
            self.text.draw_text(&self.queue, &t, pane.x0 + gutter_w - 10.0 - w, self.code_text_y(y), self.font_size, if active { th.fg_gutter_active } else { th.fg_gutter });
        }
        if !text.is_empty() && s < len.max(1) {
            self.text.clip_x = Some(clip);
            self.draw_code_line_range(text, pane.text_x, y, char_w, spans, &[], (s, e, e >= len), indent);
            self.text.clip_x = None;
        }
    }

    /// The tint of a changed line on a row it doesn't reach (the other
    /// side wrapped onto more rows).
    fn diff_tint_only(&mut self, pane: &Pane, gutter_w: f32, y: f32, kind: Kind, new_side: bool) {
        let th = self.theme;
        let c = match (kind, new_side) {
            (Kind::Changed | Kind::Removed, false) => th.git_deleted,
            (Kind::Changed | Kind::Added, true) => th.git_added,
            (Kind::Moved, _) => th.info,
            _ => return,
        };
        self.quads.push_rect(pane.x0, y, pane.x1 - pane.x0, line_height(), with_alpha(c, 0.15));
        self.quads.push_rect(pane.x0 + gutter_w - 3.0, y, 3.0, line_height(), with_alpha(c, 0.85));
    }

    /// Where a side has no line: a hatched band, so the rows stay aligned
    /// and the gap reads as "nothing here".
    fn diff_filler(&mut self, x0: f32, x1: f32, y: f32, h: f32) {
        let th = self.theme;
        self.quads.push_rect(x0, y, x1 - x0, h, mix(th.bg_editor, [0.0, 0.0, 0.0, 1.0], if th.is_light { 0.04 } else { 0.28 }));
        let c = with_alpha(th.fg_text, if th.is_light { 0.06 } else { 0.05 });
        // 45° strokes, continuous from row to row (anchored to the page).
        let step = 9.0;
        let mut x = ((x0 - h - y) / step).floor() * step + y;
        while x < x1 {
            let (mut ax, mut ay, mut bx, mut by) = (x, y + h, x + h, y);
            if ax < x0 {
                ay -= x0 - ax;
                ax = x0;
            }
            if bx > x1 {
                by += bx - x1;
                bx = x1;
            }
            if bx > ax {
                self.quads.push_line(ax, ay, bx, by, 1.0, c);
            }
            x += step;
        }
    }

    /// A change's buttons in the strip between the sides.
    #[allow(clippy::too_many_arguments)]
    fn diff_mid_buttons(&mut self, x: f32, w: f32, y: f32, lh: f32, file: u32, change: u32, ops: &[HunkOp], mouse: Option<(f32, f32)>) {
        let th = self.theme;
        let bw = 20.0;
        let total = ops.len() as f32 * bw + (ops.len().saturating_sub(1)) as f32 * 2.0;
        let mut bx = (x + (w - total) * 0.5).round();
        for &op in ops {
            let (icon, tint) = match op {
                HunkOp::Stage => (icons::PLUS, th.git_added),
                HunkOp::Unstage => (icons::MINUS, th.git_modified),
                HunkOp::Revert => (icons::DISCARD, th.git_deleted),
            };
            let by = y + 1.0;
            let bh = lh - 2.0;
            let hot = mouse.is_some_and(|(mx, my)| mx >= bx && mx < bx + bw && my >= by && my < by + bh);
            self.raised(bx, by, bw, bh, quad::all(radius::SM), if hot { th.bg_active } else { th.bg_hover });
            self.draw_icon(icon, bx + bw * 0.5, by + bh * 0.5, 13.0, if hot { tint } else { mix(th.fg_muted, tint, 0.5) });
            self.push_zone(bx, by, bw, bh, OverlayHit::DiffTab(DiffHit::Hunk(file, change, op)));
            bx += bw + 2.0;
        }
    }

    /// Unified layout: a change's buttons at the right end of its first row.
    #[allow(clippy::too_many_arguments)]
    fn diff_row_buttons(&mut self, right: f32, y: f32, lh: f32, file: u32, change: u32, ops: &[HunkOp], mouse: Option<(f32, f32)>) {
        let th = self.theme;
        let mut x = right - space::MD;
        for &op in ops.iter().rev() {
            let label = match op {
                HunkOp::Stage => "Stage",
                HunkOp::Unstage => "Unstage",
                HunkOp::Revert => "Revert",
            };
            let tw = self.text.measure_width(label, font_size::XS, FontKind::UiMedium);
            let bw = tw + space::MD * 2.0;
            x -= bw;
            let (by, bh) = (y + 2.0, lh - 4.0);
            let hot = mouse.is_some_and(|(mx, my)| mx >= x && mx < x + bw && my >= by && my < by + bh);
            let primary = op != HunkOp::Revert;
            let (fill, fg) = if primary {
                (if hot { th.accent } else { th.accent_soft }, if hot { hunk_view::on_accent(th.accent, th.bg_editor) } else { th.accent })
            } else {
                (if hot { th.bg_active } else { th.bg_hover }, if hot { th.fg_text } else { th.fg_muted })
            };
            // Opaque behind the pill: the row's text may run under it.
            self.quads.push_rrect(x - 2.0, by - 1.0, bw + 4.0, bh + 2.0, quad::all(radius::SM), th.bg_editor);
            self.raised(x, by, bw, bh, quad::all(radius::SM), fill);
            self.text.draw_text_kind(&self.queue, label, x + space::MD, by + (bh - 13.0) * 0.5, font_size::XS, fg, FontKind::UiMedium);
            self.push_zone(x, by, bw, bh, OverlayHit::DiffTab(DiffHit::Hunk(file, change, op)));
            x -= space::XS;
        }
    }

    /// A file's header in a view of many files.
    #[allow(clippy::too_many_arguments)]
    fn draw_diff_header(&mut self, fr: &Frame, fi: u32, x0: f32, x1: f32, y: f32, h: f32, selected: bool, mouse: Option<(f32, f32)>) {
        let th = self.theme;
        let Some(f) = fr.files.get(fi as usize) else { return };
        let band = mix(th.bg_editor, th.fg_text, if th.is_light { 0.05 } else { 0.055 });
        self.quads.push_rect(x0, y, x1 - x0, h, band);
        self.quads.push_rect(x0, y, x1 - x0, 1.0, th.border);
        self.quads.push_rect(x0, y + h - 1.0, x1 - x0, 1.0, th.shade());
        if selected {
            self.quads.push_rect(x0, y, 2.0, h, th.accent);
        }
        let cy = y + h * 0.5;
        let collapsed = fr.collapsed.contains(&(f.section, f.rel.clone()));
        let chev_hot = mouse.is_some_and(|(mx, my)| mx >= x0 + 2.0 && mx < x0 + 26.0 && my >= y + 4.0 && my < y + h - 4.0);
        if chev_hot {
            self.quads.push_rrect(x0 + 3.0, y + 4.0, 22.0, h - 8.0, quad::all(radius::SM), th.bg_active);
        }
        self.draw_icon(if collapsed { icons::CHEVRON_RIGHT } else { icons::CHEVRON_DOWN }, x0 + 14.0, cy, 11.0, if chev_hot { th.fg_text } else { th.fg_muted });
        self.push_zone(x0 + 3.0, y + 4.0, 22.0, h - 8.0, OverlayHit::DiffTab(DiffHit::File(fi, FileOp::Collapse)));
        let name = f.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        self.draw_file_icon(&name, x0 + 34.0, cy, None);
        let mut x = x0 + 48.0;
        // `dir/` faint, then the name.
        let (dir, base) = match f.rel.rfind('/') {
            Some(k) if !f.rel.contains(" → ") && !f.rel.contains(" ↔ ") => (&f.rel[..=k], &f.rel[k + 1..]),
            _ => ("", f.rel.as_str()),
        };
        let ty = cy - 8.0;
        let bw = self.text.measure_width(base, font_size::MD, FontKind::UiMedium);
        self.text.draw_text_kind(&self.queue, base, x, ty, font_size::MD, th.fg_text, FontKind::UiMedium);
        x += bw + space::SM;
        if !dir.is_empty() {
            let shown = self.fit_ui(dir.trim_end_matches('/'), font_size::SM, (x1 - x - 360.0).max(40.0));
            self.text.draw_text_kind(&self.queue, &shown, x, ty + 1.0, font_size::SM, th.fg_faint, FontKind::Ui);
            x += self.text.measure_width(&shown, font_size::SM, FontKind::Ui) + space::MD;
        }
        let (sc, sl) = match f.status {
            'A' | 'U' => (th.git_added, if f.status == 'U' { "U" } else { "A" }),
            'D' => (th.git_deleted, "D"),
            'R' => (th.info, "R"),
            _ => (th.git_modified, "M"),
        };
        self.text.draw_text_kind(&self.queue, sl, x, ty + 1.0, font_size::SM, sc, FontKind::UiBold);
        x += 16.0;
        if f.note.is_none() {
            let add = format!("+{}", f.model.added);
            let rem = format!("−{}", f.model.removed);
            self.text.draw_text_kind(&self.queue, &add, x, ty + 1.0, font_size::SM, th.git_added, FontKind::Ui);
            x += self.text.measure_width(&add, font_size::SM, FontKind::Ui) + 6.0;
            self.text.draw_text_kind(&self.queue, &rem, x, ty + 1.0, font_size::SM, th.git_deleted, FontKind::Ui);
        }
        // Buttons at the right.
        let mut ops: Vec<(FileOp, &str, Option<icons::Icon>)> = Vec::new();
        if fr.staging == Staging::Sections {
            match f.section {
                Section::Unstaged => {
                    ops.push((FileOp::Stage, "Stage", None));
                    ops.push((FileOp::Revert, "", Some(icons::DISCARD)));
                }
                Section::Staged => ops.push((FileOp::Unstage, "Unstage", None)),
                Section::Plain => {}
            }
        }
        ops.push((FileOp::Open, "", Some(icons::GO_TO_FILE)));
        let mut bx = x1 - space::MD;
        let bh = h - 10.0;
        let by = y + 5.0;
        for (op, label, icon) in ops.into_iter().rev() {
            let bw = if icon.is_some() { 24.0 } else { self.text.measure_width(label, font_size::SM, FontKind::UiMedium) + space::MD * 2.0 };
            bx -= bw;
            let hot = mouse.is_some_and(|(mx, my)| mx >= bx && mx < bx + bw && my >= by && my < by + bh);
            if let Some(ic) = icon {
                if hot {
                    self.quads.push_rrect(bx, by, bw, bh, quad::all(radius::SM), th.bg_active);
                }
                self.draw_icon(ic, bx + bw * 0.5, by + bh * 0.5, 15.0, if hot { th.fg_text } else { th.fg_muted });
            } else {
                let primary = op == FileOp::Stage;
                let (fill, fg) = if primary {
                    (if hot { th.accent } else { th.accent_soft }, if hot { hunk_view::on_accent(th.accent, th.bg_editor) } else { th.accent })
                } else {
                    (if hot { th.bg_active } else { th.bg_hover }, if hot { th.fg_text } else { th.fg_muted })
                };
                self.raised(bx, by, bw, bh, quad::all(radius::SM), fill);
                self.text.draw_text_kind(&self.queue, label, bx + space::MD, by + (bh - 14.0) * 0.5, font_size::SM, fg, FontKind::UiMedium);
            }
            self.push_zone(bx, by, bw, bh, OverlayHit::DiffTab(DiffHit::File(fi, op)));
            bx -= space::XS;
        }
    }

    /// In the overlay layer (over the text): each drawn diff tab's toolbar
    /// in the breadcrumb strip, and the sticky header of the file at the
    /// top of a view of many files.
    pub(super) fn draw_diff_bars(&mut self, files: &[OpenFile], mouse: Option<(f32, f32)>) {
        if self.diff_ui.bars.is_empty() {
            return;
        }
        // Over the breadcrumbs' text (text draws above the shapes of its
        // own layer).
        self.begin_layer();
        let th = self.theme;
        let lh = line_height();
        for o in std::mem::take(&mut self.diff_ui.over) {
            match o {
                crate::diff_tab::Over::Buttons(right, y, file, change, ops) => self.diff_row_buttons(right, y, lh, file, change, &ops, mouse),
                crate::diff_tab::Over::Moved(right, y, label) => {
                    let tw = self.text.measure_width(&label, font_size::XS, FontKind::Ui);
                    let w = tw + space::MD * 2.0;
                    let lx = right - w - space::SM;
                    self.quads.push_rrect(lx - 2.0, y + 1.0, w + 4.0, lh - 2.0, quad::all(radius::SM), th.bg_editor);
                    self.quads.push_rrect(lx, y + 2.0, w, lh - 4.0, quad::all(radius::SM), mix(th.bg_editor, th.info, 0.22));
                    self.text.draw_text_kind(&self.queue, &label, lx + space::MD, y + (lh - 13.0) * 0.5, font_size::XS, th.info, FontKind::Ui);
                }
            }
        }
        for (fi, g) in std::mem::take(&mut self.diff_ui.bars) {
            let Some(file) = files.get(fi) else { continue };
            let Some(fr) = self.diff_ui.frame(file.editor.buffer.id.0).cloned() else { continue };
            self.draw_diff_toolbar(&fr, g, mouse);
            if fr.multi {
                self.draw_diff_sticky(&fr, g, mouse);
            }
        }
    }

    fn draw_diff_sticky(&mut self, fr: &Frame, group: usize, mouse: Option<(f32, f32)>) {
        let Some(first) = fr.lines.get(fr.top) else { return };
        if matches!(first, Line::Header { .. } | Line::Section { .. } | Line::Empty) {
            return;
        }
        let file = fr.lines[..=fr.top].iter().rev().find_map(|l| match *l {
            Line::Header { file } => Some(file),
            _ => None,
        });
        let Some(fi) = file else { return };
        let pr = self.pane_rect(group);
        let (gx0, gx1, top) = (pr.0, pr.2, pr.1 + TAB_H + BREADCRUMB_H);
        let h = (line_height() + 10.0).round();
        let x1 = gx1 - SCROLLBAR_W;
        let selected = false;
        self.quads.push_rect(gx0, top, x1 - gx0, h, self.theme.bg_editor);
        // The pinned header takes clicks meant for what is under it: its
        // body folds the file, its buttons (pushed after) win.
        self.push_zone(gx0, top, x1 - gx0, h, OverlayHit::DiffTab(DiffHit::File(fi, FileOp::Collapse)));
        self.draw_diff_header(fr, fi, gx0, x1, top, h, selected, mouse);
        self.edge_shadow(gx0, top + h, x1 - gx0, 2, 6.0);
    }

    /// Mode switch, whitespace toggle and change navigation, right-aligned
    /// in the breadcrumb strip of the tab's group.
    fn draw_diff_toolbar(&mut self, fr: &Frame, group: usize, mouse: Option<(f32, f32)>) {
        let th = self.theme;
        let pr = self.pane_rect(group);
        let (gx0, gx1) = (pr.0, pr.2);
        let strip_y = pr.1 + TAB_H;
        let by = strip_y + 2.0;
        let bh = BREADCRUMB_H - 5.0;
        let narrow = (gx1 - SCROLLBAR_W - gx0) < MIN_SPLIT_W;
        let modes: [(Mode, &str); 3] = [(Mode::Split, "Side by side"), (Mode::Unified, "Unified"), (Mode::Structural, "Structural")];
        let seg_w: Vec<f32> = modes.iter().map(|(_, l)| self.text.measure_width(l, font_size::SM, FontKind::Ui) + space::MD * 2.0).collect();
        let nav = if fr.change_pos.0 == 0 { "No changes".to_string() } else if fr.change_pos.1 == 0 { format!("{} changes", fr.change_pos.0) } else { format!("{} of {}", fr.change_pos.1, fr.change_pos.0) };
        let nav_w = self.text.measure_width(&nav, font_size::SM, FontKind::Ui);
        let ws_label = "Ignore whitespace";
        let ws_w = self.text.measure_width(ws_label, font_size::SM, FontKind::Ui) + 26.0;
        let note = fr.files.first().filter(|_| fr.mode == Mode::Structural || fr.ignore_ws).map(|f| f.model.mode.clone()).filter(|m| !m.is_empty());
        let note = match (note, narrow && fr.mode.split()) {
            (Some(n), true) => Some(format!("{n} · unified (narrow)")),
            (None, true) => Some("Unified (window too narrow for side by side)".to_string()),
            (n, false) => n,
        };
        let note_w = note.as_ref().map(|n| self.text.measure_width(n, font_size::SM, FontKind::Ui) + space::LG).unwrap_or(0.0);
        let seg_total: f32 = seg_w.iter().sum::<f32>() + 2.0;
        let nav_total = 22.0 * 2.0 + nav_w + space::SM * 2.0;
        let full = space::MD + note_w + nav_total + space::LG + seg_total + space::LG + ws_w + space::MD;
        let avail = gx1 - gx0;
        let show_note = full + 260.0 <= avail;
        let show_ws = full - note_w + 200.0 <= avail;
        let total = full - if show_note { 0.0 } else { note_w } - if show_ws { 0.0 } else { ws_w + space::LG };
        if total + 80.0 > avail {
            return;
        }
        let x_start = gx1 - total;
        self.quads.push_rect(x_start, strip_y, total - 1.0, BREADCRUMB_H - 1.0, th.bg_editor);
        let mut x = x_start + space::MD;
        let ty = strip_y + 5.0;
        if show_note {
            if let Some(n) = note.as_ref() {
                self.text.draw_text_kind(&self.queue, n, x, ty, font_size::SM, th.fg_faint, FontKind::Ui);
                x += note_w;
            }
        }
        // ‹ n of m ›
        for (i, (icon, hit)) in [(icons::CHEVRON_UP, DiffHit::Prev), (icons::CHEVRON_DOWN, DiffHit::Next)].into_iter().enumerate() {
            let hot = mouse.is_some_and(|(mx, my)| mx >= x && mx < x + 22.0 && my >= by && my < by + bh);
            if hot {
                self.quads.push_rrect(x, by, 22.0, bh, quad::all(radius::SM), th.bg_active);
            }
            self.draw_icon(icon, x + 11.0, by + bh * 0.5, 13.0, if hot { th.fg_text } else { th.fg_muted });
            self.push_zone(x, by, 22.0, bh, OverlayHit::DiffTab(hit));
            x += 22.0;
            if i == 0 {
                x += space::SM;
                self.text.draw_text_kind(&self.queue, &nav, x, ty, font_size::SM, th.fg_muted, FontKind::Ui);
                x += nav_w + space::SM;
            }
        }
        x += space::LG;
        // The mode switch: one rounded track, the active segment raised.
        self.quads.push_rrect_border(x, by, seg_total, bh, quad::all(radius::MD), mix(th.bg_editor, [0.0, 0.0, 0.0, 1.0], 0.25), th.border, 1.0);
        let mut sx = x + 1.0;
        for (k, (m, label)) in modes.iter().enumerate() {
            let w = seg_w[k];
            let on = fr.mode == *m;
            let hot = mouse.is_some_and(|(mx, my)| mx >= sx && mx < sx + w && my >= by && my < by + bh);
            if on {
                self.raised(sx + 1.0, by + 2.0, w - 2.0, bh - 4.0, quad::all(radius::SM), th.bg_active);
            } else if hot {
                self.quads.push_rrect(sx + 1.0, by + 2.0, w - 2.0, bh - 4.0, quad::all(radius::SM), th.bg_hover);
            }
            self.text.draw_text_kind(&self.queue, label, sx + space::MD, ty, font_size::SM, if on { th.fg_text } else if hot { th.fg_muted } else { th.fg_faint }, FontKind::Ui);
            self.push_zone(sx, by, w, bh, OverlayHit::DiffTab(DiffHit::Mode(*m)));
            sx += w;
        }
        x += seg_total + space::LG;
        if show_ws {
            let hot = mouse.is_some_and(|(mx, my)| mx >= x && mx < x + ws_w && my >= by && my < by + bh);
            if hot {
                self.quads.push_rrect(x - 4.0, by, ws_w + 4.0, bh, quad::all(radius::SM), th.bg_hover);
            }
            let (bx, bs) = (x + 2.0, 12.0);
            let bcy = by + (bh - bs) * 0.5;
            if fr.ignore_ws {
                self.quads.push_rrect(bx, bcy, bs, bs, quad::all(3.0), th.accent);
                self.draw_icon(icons::CHECK, bx + bs * 0.5, bcy + bs * 0.5, 10.0, hunk_view::on_accent(th.accent, th.bg_editor));
            } else {
                self.quads.push_rrect_border(bx, bcy, bs, bs, quad::all(3.0), [0.0; 4], th.fg_faint, 1.0);
            }
            self.text.draw_text_kind(&self.queue, ws_label, x + 20.0, ty, font_size::SM, if fr.ignore_ws { th.fg_text } else { th.fg_muted }, FontKind::Ui);
            self.push_zone(x - 4.0, by, ws_w + 4.0, bh, OverlayHit::DiffTab(DiffHit::IgnoreWs));
        }
    }
}

/// The diff's own counts for the breadcrumb label: `(added, removed)`.
pub(super) fn frame_counts(fr: &Frame) -> (usize, usize) {
    fr.files.iter().fold((0, 0), |(a, r), f| (a + f.model.added, r + f.model.removed))
}

// ------------------------------------------------------------ blame

impl Renderer {
    /// The blame column takes the left of the focused group: the editor
    /// (gutter and text) moves right by its width. Kept after the frame so
    /// clicks map to the same places.
    pub(super) fn blame_column_override(&mut self, active: &OpenFile) {
        if !self.diff_ui.blame_col || !active.is_doc() || active.blame.is_none() {
            return;
        }
        let Some(r) = self.ed_override else { return };
        if r.2 - r.0 > crate::blame_ui::COLUMN_W + 320.0 {
            self.ed_override = Some((r.0 + crate::blame_ui::COLUMN_W, r.1, r.2, r.3));
            self.diff_ui.blame_shift = crate::blame_ui::COLUMN_W;
        }
    }

    /// Every screen row's blame, left of the line numbers: who and when on
    /// the first line of each run of lines from one commit, a bar coloured
    /// by age down the run.
    pub(super) fn draw_blame_column(&mut self, active: &OpenFile, drows: &[ide_editor::wrap::DisplayRow], row_top: &dyn Fn(usize) -> f32, mouse: Option<(f32, f32)>) {
        let Some(blame) = active.blame.as_ref() else { return };
        let ex0 = self.ed().0;
        let x0 = ex0 - crate::blame_ui::COLUMN_W;
        let th = self.theme;
        let lh = line_height();
        let (top, bottom) = (self.ed_top(), self.editor_bottom(self.lh()));
        self.quads.push_rect(x0, top, crate::blame_ui::COLUMN_W, bottom - top, mix(th.bg_gutter, [0.0, 0.0, 0.0, 1.0], if th.is_light { 0.03 } else { 0.18 }));
        self.quads.push_rect(ex0 - 1.0, top, 1.0, bottom - top, th.border);
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
        // The oldest and newest commit on screen set the bar's scale.
        let times: Vec<i64> = drows.iter().filter_map(|r| blame.get(r.line as usize)).filter(|b| !b.commit.is_empty()).map(|b| b.time).collect();
        let (t0, t1) = (times.iter().min().copied().unwrap_or(0), times.iter().max().copied().unwrap_or(1));
        let mut prev: Option<&str> = None;
        for (k, r) in drows.iter().enumerate() {
            let y = row_top(k);
            if y >= bottom {
                break;
            }
            let Some(bl) = blame.get(r.line as usize) else { continue };
            let hot = mouse.is_some_and(|(mx, my)| mx >= x0 && mx < ex0 && my >= y && my < y + lh);
            let card_line = self.diff_ui.blame_card.as_ref().is_some_and(|c| c.line == r.line);
            if hot || card_line {
                self.quads.push_rect(x0, y, crate::blame_ui::COLUMN_W - 1.0, lh, th.bg_hover);
            }
            let age = if bl.commit.is_empty() { 1.0 } else if t1 > t0 { (bl.time - t0) as f32 / (t1 - t0) as f32 } else { 1.0 };
            let bar = if bl.commit.is_empty() { th.git_modified } else { mix(mix(th.bg_gutter, th.accent, 0.25), th.accent, age) };
            self.quads.push_rect(x0 + 3.0, y, 3.0, lh, bar);
            let first = r.seg == 0 && (k == 0 || prev != Some(bl.commit.as_str()));
            prev = Some(bl.commit.as_str());
            if first {
                let who = if bl.commit.is_empty() { "You".to_string() } else { bl.author.clone() };
                let when = if bl.commit.is_empty() { "now".to_string() } else { ago(now - bl.time) };
                let ww = self.text.measure_width(&when, font_size::SM, FontKind::Ui);
                let tx = x0 + 12.0;
                let who = self.fit_ui(&who, font_size::SM, crate::blame_ui::COLUMN_W - ww - 34.0);
                let ty = y + (lh - 15.0) * 0.5;
                self.text.draw_text_kind(&self.queue, &who, tx, ty, font_size::SM, if hot { th.fg_text } else { th.fg_muted }, FontKind::Ui);
                self.text.draw_text_kind(&self.queue, &when, ex0 - 10.0 - ww, ty, font_size::SM, th.fg_faint, FontKind::Ui);
            }
            self.diff_ui.blame_hot.push((x0, y, crate::blame_ui::COLUMN_W, lh, r.line));
        }
    }

    /// The commit card over blame text (in the overlay layer).
    pub(super) fn draw_blame_card(&mut self, mouse: Option<(f32, f32)>) {
        self.diff_ui.blame_card_rect = None;
        let Some(c) = self.diff_ui.blame_card.clone() else { return };
        let th = self.theme;
        let (sw, sh) = (self.lw(), self.lh());
        let w = 420.0f32.min(sw - 40.0);
        let inner = w - space::LG * 2.0;
        let body: Vec<String> = if c.body.is_empty() { Vec::new() } else { self.wrap_ui(&c.body, font_size::SM, inner).into_iter().take(6).collect() };
        let summary = self.wrap_ui(&c.summary, font_size::MD, inner).into_iter().take(3).collect::<Vec<_>>();
        let h = space::LG * 2.0 + summary.len() as f32 * 19.0 + if body.is_empty() { 0.0 } else { body.len() as f32 * 17.0 + space::SM } + space::MD + 17.0 + space::MD + 26.0;
        // Inside the focused pane (its layers are clipped to it).
        let pr = self.pane_rect(self.focused_group);
        let x = c.x.min(pr.2 - w - 8.0).min(sw - w - 12.0).max(pr.0 + 4.0);
        let _ = sh;
        let (top, bottom) = (self.ed_top(), self.editor_bottom(self.lh()));
        let y = if c.y + 6.0 + h > bottom { (c.y - line_height() - 6.0 - h).max(top) } else { c.y + 6.0 };
        self.begin_layer();
        self.surface(x, y, w, h, radius::LG, elevation::MED);
        let mut ty = y + space::LG;
        for l in &summary {
            self.text.draw_text_kind(&self.queue, l, x + space::LG, ty, font_size::MD, th.fg_text, FontKind::UiMedium);
            ty += 19.0;
        }
        if !body.is_empty() {
            ty += space::SM;
            for l in &body {
                self.text.draw_text_kind(&self.queue, l, x + space::LG, ty, font_size::SM, th.fg_muted, FontKind::Ui);
                ty += 17.0;
            }
        }
        ty += space::MD;
        self.draw_icon(icons::PERSON, x + space::LG + 7.0, ty + 8.0, 13.0, th.fg_faint);
        let who = if c.email.is_empty() { c.author.clone() } else { format!("{} <{}>", c.author, c.email) };
        let meta = if c.when.is_empty() { who } else { format!("{who} · {}", c.when) };
        let meta = self.fit_ui(&meta, font_size::SM, inner - 20.0);
        self.text.draw_text_kind(&self.queue, &meta, x + space::LG + 20.0, ty, font_size::SM, th.fg_muted, FontKind::Ui);
        ty += 17.0 + space::MD;
        // SHA and the buttons.
        if !c.sha.is_empty() {
            self.draw_icon(icons::GIT_COMMIT, x + space::LG + 7.0, ty + 11.0, 13.0, th.fg_faint);
            let short = &c.sha[..c.sha.len().min(10)];
            self.text.draw_text(&self.queue, short, x + space::LG + 20.0, ty + 3.0, font_size::SM, th.fg_faint);
            let mut bx = x + w - space::LG;
            for (label, hit, primary) in [("Open Commit", DiffHit::BlameOpen, true), ("Copy SHA", DiffHit::BlameCopy, false)] {
                let bw = self.text.measure_width(label, font_size::SM, FontKind::UiMedium) + space::MD * 2.0;
                bx -= bw;
                let hot = mouse.is_some_and(|(mx, my)| mx >= bx && mx < bx + bw && my >= ty && my < ty + 22.0);
                let (fill, fg) = if primary {
                    (if hot { th.accent } else { th.accent_soft }, if hot { hunk_view::on_accent(th.accent, th.bg_editor) } else { th.accent })
                } else {
                    (if hot { th.bg_active } else { th.bg_hover }, if hot { th.fg_text } else { th.fg_muted })
                };
                self.raised(bx, ty, bw, 22.0, quad::all(radius::SM), fill);
                self.text.draw_text_kind(&self.queue, label, bx + space::MD, ty + 4.0, font_size::SM, fg, FontKind::UiMedium);
                self.push_zone(bx, ty, bw, 22.0, OverlayHit::DiffTab(hit));
                bx -= space::SM;
            }
        } else {
            self.text.draw_text_kind(&self.queue, "Not committed yet", x + space::LG, ty + 3.0, font_size::SM, th.fg_faint, FontKind::Ui);
        }
        // The card takes clicks that miss its buttons.
        self.diff_ui.blame_card_rect = Some((x, y, w, h));
    }
}

/// `3 days ago`.
fn ago(s: i64) -> String {
    let (n, unit) = if s < 3600 {
        ((s / 60).max(1), "min")
    } else if s < 86_400 {
        (s / 3600, "hour")
    } else if s < 86_400 * 30 {
        (s / 86_400, "day")
    } else if s < 86_400 * 365 {
        (s / (86_400 * 30), "month")
    } else {
        (s / (86_400 * 365), "year")
    };
    if unit == "min" {
        format!("{n} min ago")
    } else {
        format!("{n} {unit}{} ago", if n == 1 { "" } else { "s" })
    }
}
