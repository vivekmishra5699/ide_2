//! Redraw only the panes that changed. An editor pane without the keyboard
//! keeps what it queued last frame — shapes, glyphs, bitmaps, its click
//! zones, fold pills, inline problems, a hover tip — and when nothing it
//! draws from has changed (its "dirty key", `pane_key`) those are queued
//! again instead of drawing it. The focused pane is always drawn. A pane
//! whose drawing has more moving parts than the key covers (a diff, an
//! image, a web view, expanded changes, extension decorations, profiler
//! heat, line notes, a parse in flight) is drawn every frame, as before.
//!
//! `IDE2_NO_PANE_CACHE=1` turns it off (to tell a cache bug from a real
//! one); `IDE2_PANE_CACHE_VERIFY=1` draws every pane anyway and compares
//! what a kept drawing would have queued with it (a difference prints
//! `STATE panecache mismatch: …`); `dump` prints `STATE panecache: hits=…
//! misses=… kept=… off=… mismatches=…`.
//!
//! The key is a 64-bit hash of every input the pane's drawing reads, the
//! changeable ones only over the rows on screen: geometry, style, the
//! pointer, the document's version, selections, viewport and display rows,
//! highlighting state, problems / hints / breakpoints / git marks / run
//! marks on those rows, find matches there, the debugger's line… It is
//! taken again after drawing (drawing brings the highlighter up to date)
//! and kept with what was drawn.

use super::*;
use std::hash::{Hash, Hasher};

/// One pane's last drawing.
struct Entry {
    key: u64,
    /// Per render layer the pane used: its shapes and glyphs.
    layers: Vec<(Vec<quad::Instance>, Vec<crate::text::GlyphInstance>)>,
    images: crate::image::ImageSlice,
    zones: Vec<(f32, f32, f32, f32, OverlayHit)>,
    fold_pills: Vec<(f32, f32, f32, f32, u32, u32)>,
    lsp_inline: Vec<(u32, String)>,
    /// The hover tip the pane set (`None`: it set none).
    late_tip: Option<Option<(f32, f32, String)>>,
}

pub(super) struct PaneCache {
    on: bool,
    /// `IDE2_PANE_CACHE_VERIFY`: draw anyway, compare.
    verify: bool,
    mismatches: u64,
    /// By editor group.
    entries: Vec<Option<Entry>>,
    hits: u64,
    misses: u64,
    /// Bumped to drop every kept drawing (theme, settings).
    epoch: u64,
}

impl Default for PaneCache {
    fn default() -> Self {
        let set = |k: &str| std::env::var_os(k).is_some_and(|v| !v.is_empty() && v != "0");
        Self { on: !set("IDE2_NO_PANE_CACHE"), verify: set("IDE2_PANE_CACHE_VERIFY"), mismatches: 0, entries: Vec::new(), hits: 0, misses: 0, epoch: 0 }
    }
}

impl PaneCache {
    /// Forget every pane's drawing (the theme or a setting changed).
    pub(super) fn clear(&mut self) {
        self.entries.clear();
        self.epoch += 1;
    }
}

/// What a kept drawing and a fresh one of the same key disagree on.
fn differs(a: &Entry, b: &Entry) -> Option<String> {
    if a.layers.len() != b.layers.len() {
        return Some(format!("layers {} vs {}", a.layers.len(), b.layers.len()));
    }
    for (i, ((qa, ta), (qb, tb))) in a.layers.iter().zip(&b.layers).enumerate() {
        if bytemuck::cast_slice::<quad::Instance, u8>(qa) != bytemuck::cast_slice::<quad::Instance, u8>(qb) {
            return Some(format!("shapes of layer {i}: {} vs {}", qa.len(), qb.len()));
        }
        if bytemuck::cast_slice::<crate::text::GlyphInstance, u8>(ta) != bytemuck::cast_slice::<crate::text::GlyphInstance, u8>(tb) {
            return Some(format!("glyphs of layer {i}: {} vs {}", ta.len(), tb.len()));
        }
    }
    if !a.images.same_as(&b.images) {
        return Some("bitmaps".into());
    }
    if a.zones.len() != b.zones.len() || a.zones.iter().zip(&b.zones).any(|(x, y)| x.0.to_bits() != y.0.to_bits() || x.1.to_bits() != y.1.to_bits() || x.2.to_bits() != y.2.to_bits() || x.3.to_bits() != y.3.to_bits() || x.4 != y.4) {
        return Some("click zones".into());
    }
    if a.fold_pills != b.fold_pills || a.lsp_inline != b.lsp_inline || a.late_tip != b.late_tip {
        return Some("fold pills / inline problems / tip".into());
    }
    None
}

/// FxHash: fast and good enough for a change detector.
#[derive(Default)]
struct Fx(u64);

impl Hasher for Fx {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for c in bytes.chunks(8) {
            let mut b = [0u8; 8];
            b[..c.len()].copy_from_slice(c);
            self.write_u64(u64::from_le_bytes(b));
        }
    }
    fn write_u64(&mut self, v: u64) {
        self.0 = (self.0.rotate_left(5) ^ v).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
    }
    fn write_u32(&mut self, v: u32) {
        self.write_u64(v as u64);
    }
    fn write_usize(&mut self, v: usize) {
        self.write_u64(v as u64);
    }
    fn write_u8(&mut self, v: u8) {
        self.write_u64(v as u64);
    }
}

fn f(h: &mut Fx, v: f32) {
    h.write_u32(v.to_bits());
}

impl Renderer {
    /// Draw pane `g` (file `idx`), or queue its last drawing again when
    /// nothing it shows changed. The focused pane's `PaneOut`; `None` for
    /// the others.
    pub(super) fn draw_pane_cached(&mut self, a: &PaneArgs<'_>, idx: usize, g: usize, focused: bool) -> Option<PaneOut> {
        self.pane_cache.entries.truncate(self.group_count.max(1));
        if focused || !self.pane_cache.on {
            if let Some(e) = self.pane_cache.entries.get_mut(g) {
                *e = None;
            }
            return Some(self.draw_pane_body(a, idx, g, focused));
        }
        let key = self.pane_key(a, idx, g, true);
        let mut check: Option<Entry> = None;
        if let (Some(k), Some(Some(e))) = (key, self.pane_cache.entries.get(g)) {
            if e.key == k {
                let e = self.pane_cache.entries[g].take().expect("checked");
                self.pane_cache.hits += 1;
                if self.pane_cache.verify {
                    // Draw it anyway and compare (below).
                    check = Some(e);
                } else {
                    self.replay_pane(&e);
                    self.pane_cache.entries[g] = Some(e);
                    return None;
                }
            }
        }
        if check.is_none() {
            self.pane_cache.misses += 1;
        }
        if key.is_none() {
            if let Some(e) = self.pane_cache.entries.get_mut(g) {
                *e = None;
            }
            self.draw_pane_body(a, idx, g, focused);
            return None;
        }
        // Draw it and keep what it queued.
        let layer0 = self.quads.layer_count() - 1;
        let (q0, t0, i0) = (self.quads.len(), self.text.len(), self.image.mark());
        let (z0, p0, l0) = (self.overlay_zones.len(), self.fold_pills.len(), self.lsp_inline_len());
        let tip0 = self.late_tip.clone();
        let atlas0 = self.text.atlas_epoch();
        let layers_ok0 = self.text.layer_count() == self.quads.layer_count();
        self.draw_pane_body(a, idx, g, focused);
        let layer1 = self.quads.layer_count() - 1;
        let keepable = layers_ok0 && self.text.layer_count() == self.quads.layer_count() && self.text.atlas_epoch() == atlas0;
        let key = if keepable { self.pane_key(a, idx, g, false) } else { None };
        let Some(key) = key else {
            if let Some(e) = self.pane_cache.entries.get_mut(g) {
                *e = None;
            }
            return None;
        };
        let mut layers = Vec::with_capacity(layer1 - layer0 + 1);
        for l in layer0..=layer1 {
            let (qa, qb) = (self.quads.layer_start(l).max(q0), self.quads.layer_start(l + 1));
            let (ta, tb) = (self.text.layer_start(l).max(t0), self.text.layer_start(l + 1));
            layers.push((self.quads.copy_range(qa, qb), self.text.copy_range(ta, tb)));
        }
        let images = self.image.since(i0, layer0 as u32);
        let zones = self.overlay_zones[z0..].iter().map(|z| (z.x, z.y, z.w, z.h, z.hit)).collect();
        let fold_pills = self.fold_pills[p0..].to_vec();
        let lsp_inline = self.lsp_inline_since(l0);
        let late_tip = (self.late_tip != tip0).then(|| self.late_tip.clone());
        let e = Entry { key, layers, images, zones, fold_pills, lsp_inline, late_tip };
        if let Some(old) = check {
            if let Some(what) = differs(&old, &e) {
                self.pane_cache.mismatches += 1;
                eprintln!("STATE panecache mismatch: pane {g} file {} ({what})", a.files[idx].path.display());
            }
        }
        if self.pane_cache.entries.len() <= g {
            self.pane_cache.entries.resize_with(g + 1, || None);
        }
        self.pane_cache.entries[g] = Some(e);
        None
    }

    /// Queue a kept drawing again, layer by layer, where it would be drawn.
    fn replay_pane(&mut self, e: &Entry) {
        let layer0 = self.quads.layer_count() - 1;
        for (i, (q, t)) in e.layers.iter().enumerate() {
            if i > 0 {
                self.begin_layer();
            }
            self.quads.extend_from(q);
            self.text.extend_from(t);
        }
        self.image.replay(&e.images, layer0 as u32);
        for &(x, y, w, h, hit) in &e.zones {
            self.push_zone(x, y, w, h, hit);
        }
        self.fold_pills.extend_from_slice(&e.fold_pills);
        self.lsp_inline_extend(&e.lsp_inline);
        if let Some(t) = &e.late_tip {
            self.late_tip = t.clone();
        }
    }

    /// The dirty key of pane `g` showing `files[idx]` (not focused), or
    /// `None` when it must be drawn anyway. `poll`: take up a background
    /// parse that landed first (not after drawing: what was drawn must
    /// match the key kept with it).
    fn pane_key(&mut self, a: &PaneArgs<'_>, idx: usize, g: usize, poll: bool) -> Option<u64> {
        let file = a.files.get(idx)?;
        let ed = &file.editor;
        let buf = &ed.buffer;
        // Panes with more moving parts than the key covers.
        if !file.is_doc() || !file.inline_blocks.is_empty() || !file.ext_decos.is_empty() {
            return None;
        }
        if self.diff_ui.frame(buf.id.0).is_some() || !self.diff_ui.bars.is_empty() || !self.diff_ui.over.is_empty() {
            return None;
        }
        if a.extras.heat.is_some_and(|hv| hv.path == file.path) || !a.extras.line_notes.notes_for(&file.path).is_empty() {
            return None;
        }
        let mut h = Fx::default();
        // ---- Highlighting: the document's highlighter and its spans ----
        let need = self.pane_hl_need(file, a.right_open);
        let hl = self.pane_highlight_state(file, poll, &need)?;
        hl.hash(&mut h);
        // ---- Geometry and style ----
        let r = self.pane_rect(g);
        for v in [r.0, r.1, r.2, r.3, self.lw(), self.lh(), self.scale, self.font_size, line_height(), file.scroll.draw_sub_px()] {
            f(&mut h, v);
        }
        (self.pane_cache.epoch, self.text.atlas_epoch(), self.minimap_enabled, self.inlay_hints, a.right_open, self.zen_numbers(), ed.tab_size()).hash(&mut h);
        // The pointer (hover effects), wherever it is.
        a.mouse.map(|(x, y)| (x.to_bits(), y.to_bits())).hash(&mut h);
        a.tree.root.hash(&mut h);
        // ---- The document and the view of it ----
        (buf.id.0, buf.version(), buf.line_count(), &file.path, &file.uri).hash(&mut h);
        for s in buf.selections.all() {
            (s.anchor, s.head).hash(&mut h);
        }
        let vp = &ed.viewport;
        (vp.top_line, vp.top_seg, vp.top_seg_line, vp.left_column, vp.width_cols, vp.height_rows, ed.wrap_width()).hash(&mut h);
        if ed.soft_wrap() {
            (ed.total_rows(), ed.top_row()).hash(&mut h);
        }
        ed.folds.ranges().hash(&mut h);
        ed.folds.syntax_ranges(buf.version()).hash(&mut h);
        let drows = ed.display_rows((vp.height_rows + 2) as usize);
        for d in drows.iter().take((vp.height_rows + 2) as usize) {
            (d.line, d.seg, d.start, d.end, d.last, d.indent).hash(&mut h);
        }
        let (lo, hi) = (drows.first().map_or(0, |d| d.line), drows.last().map_or(0, |d| d.line));
        // ---- What is drawn on those rows ----
        // Problems touching them (underlines, gutter dots, inline text,
        // faded / struck-through code).
        for d in file.diagnostics.iter().filter(|d| d.start_line <= hi && d.end_line >= lo.min(vp.top_line)) {
            (d.start_line, d.start_col, d.end_line, d.end_col, d.severity, d.unnecessary, d.server, &d.message).hash(&mut h);
            d.raw.get("tags").map(|t| t.to_string()).hash(&mut h);
        }
        a.extras.lsp_ui.inline.hash(&mut h);
        let first = file.inlays.partition_point(|x| x.line < lo);
        for x in file.inlays[first..].iter().take_while(|x| x.line <= hi) {
            (x.line, x.col, &x.text, x.color).hash(&mut h);
        }
        for c in &file.conflicts {
            (c.start, c.base, c.mid, c.end).hash(&mut h);
        }
        for &b in file.breakpoints.range(lo..=hi) {
            b.hash(&mut h);
            a.extras.dbg.map(|d| d.glyph(&file.path, b) as u8).hash(&mut h);
        }
        let gd = &file.git_diff;
        for v in [&gd.added, &gd.modified, &gd.deleted] {
            let i = v.partition_point(|&l| l < lo);
            v[i..].iter().take_while(|&&l| l <= hi + 1).for_each(|l| l.hash(&mut h));
            0xffu8.hash(&mut h);
        }
        for gh in &gd.hunks {
            (gh.hunk.old_start, gh.hunk.old_lines, gh.hunk.new_start, gh.hunk.new_lines, gh.staged).hash(&mut h);
        }
        if let Some((uri, line)) = a.debug.and_then(|d| d.stopped_at.as_ref()) {
            if *uri == file.uri {
                line.hash(&mut h);
            }
        }
        let x = a.extras;
        (x.relative_numbers, x.selection_highlight, x.sticky_scroll, x.inline_blame, std::mem::discriminant(&x.cursor_shape)).hash(&mut h);
        if x.inline_blame {
            if let Some(bl) = file.blame.as_ref().and_then(|b| b.get(buf.offset_to_line_col(buf.selections.primary().head).0)) {
                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
                bl.label(now).hash(&mut h);
            }
        }
        if let Some(t) = x.tests {
            t.view.show_marks.hash(&mut h);
            if let Some(v) = t.view.for_path(&file.path) {
                for m in &v.marks {
                    (m.line, std::mem::discriminant(&m.kind), std::mem::discriminant(&m.state)).hash(&mut h);
                }
                let i = v.cov.partition_point(|c| c.0 < lo);
                v.cov[i..].iter().take_while(|c| c.0 <= hi).for_each(|c| c.hash(&mut h));
            }
        }
        // Find matches, drawn in every pane showing the file searched.
        if let Some(fb) = a.find.filter(|_| a.files.get(a.active_idx).is_some_and(|af| af.path == file.path)) {
            (fb.in_selection, fb.scope, fb.current, fb.matches.len()).hash(&mut h);
            let rope = buf.rope();
            let lo_c = rope.line_to_char((vp.top_line as usize).min(rope.len_lines()));
            let end = vp.top_line as usize + vp.height_rows as usize + 1;
            let hi_c = if end < rope.len_lines() { rope.line_to_char(end) } else { usize::MAX };
            let i = fb.matches.partition_point(|m| m.1 < lo_c);
            fb.matches[i..].iter().take_while(|m| m.0 < hi_c).for_each(|m| m.hash(&mut h));
        }
        Some(h.finish())
    }

    /// What the highlighting of `file` stands at: its highlighter's tree
    /// generation and its spans' version, window and freshness. `None`
    /// while it is still settling (a parse running, spans kept stale).
    /// The document lines drawing pane `file` colours (what it asks
    /// `ensure_highlight` for: the rows on screen and the minimap's).
    fn pane_hl_need(&self, file: &OpenFile, right_open: bool) -> std::ops::Range<usize> {
        let ed = &file.editor;
        let total = ed.buffer.line_count() as u32;
        let v = ed.viewport.visible_line_range(total);
        let vis = v.start..(v.end + 2).min(total);
        let last = ed.display_rows((ed.viewport.height_rows + 2) as usize).last().map_or(vis.start, |d| d.line);
        let mut need = vis.start as usize..(last as usize + 1).max(vis.end as usize);
        if let Some(l) = self.minimap_layout(right_open) {
            let (a, b) = Self::minimap_line_range(&l, file, total);
            need = need.start.min(a as usize)..need.end.max(b as usize);
        }
        need
    }

    fn pane_highlight_state(&mut self, file: &OpenFile, poll: bool, need: &std::ops::Range<usize>) -> Option<(u64, u64, u64, usize, usize, usize)> {
        if Lang::from_path(&file.path).is_none() {
            // An extension grammar, tokenized a slice at a time.
            if self.grammar_pending {
                return None;
            }
            let c = self.hl_cache.as_ref().filter(|c| c.uri == file.uri).or_else(|| self.syntax_pool.iter().find_map(|(_, c)| c.as_ref().filter(|c| c.uri == file.uri)));
            return Some(c.map_or((u64::MAX, self.grammar_generation, 0, 0, 0, 0), |c| (c.version, c.generation ^ self.grammar_generation, c.stale as u64, c.start, c.lines.len(), c.total)));
        }
        let uri = file.uri.as_str();
        let owns = |s: &SyntaxHighlighter, c: &Option<HighlightCache>| s.owner_key().or(c.as_ref().map(|c| c.uri.as_str())) == Some(uri);
        let (syn, cache) = if owns(&self.syntax, &self.hl_cache) {
            (&mut self.syntax, &self.hl_cache)
        } else {
            let (s, c) = self.syntax_pool.iter_mut().find(|(s, c)| owns(s, c))?;
            (s, &*c)
        };
        if poll {
            syn.poll_background();
        }
        if syn.parsing_in_background() || syn.tree_unreliable() {
            return None;
        }
        // The window this pane is drawn from (`hl_pick_window`): another
        // view of the file elsewhere keeps its own.
        let c = cache.as_ref().filter(|c| c.uri == uri && c.covers(need)).or_else(|| self.hl_alt.iter().find(|c| c.uri == uri && c.covers(need)))?;
        if c.stale {
            return None;
        }
        // (The text the colours were made for, not the buffer version of
        // whichever view used them last: two views of one file share a
        // window and each stamps its own version on it.)
        Some((c.text_gen, c.generation, syn.generation(), c.start, c.lines.len(), c.total))
    }

    /// For `dump`.
    pub fn pane_cache_state(&self) -> String {
        let kept = self.pane_cache.entries.iter().flatten().count();
        let c = &self.pane_cache;
        format!("STATE panecache: hits={} misses={} kept={kept} off={} verify={} mismatches={}", c.hits, c.misses, !c.on, c.verify, c.mismatches)
    }
}
