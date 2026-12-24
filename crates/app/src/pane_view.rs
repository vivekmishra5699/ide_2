//! Drawing the editor panes (`panes.rs` lays them out): every pane's tab
//! strip, then every pane's editor in full through `draw_pane_body` (the
//! focused one last), each in its own render layers scissored to its rect
//! so nothing spills into a neighbour, then the dividers, the editor well's
//! shadows and a drop indicator over them. One syntax highlighter per
//! document shown, so no pane re-parses because another is drawn.

use super::*;

/// What `draw_pane_body` reads from `render`'s arguments.
#[derive(Clone, Copy)]
pub(super) struct PaneArgs<'a> {
    pub files: &'a [OpenFile],
    /// The focused pane's file.
    pub active_idx: usize,
    pub tree: &'a WorkspaceTree,
    pub cursor_visible: bool,
    pub debug: Option<&'a DebugSession>,
    pub find: Option<&'a FindBar>,
    pub popups: &'a EditorPopups<'a>,
    pub extras: &'a ViewExtras<'a>,
    pub groups: &'a EditorGroups<'a>,
    pub mouse: Option<(f32, f32)>,
    pub right_open: bool,
}

/// What the status bar and the popups need from the focused pane.
pub(super) struct PaneOut {
    pub err_count: u32,
    pub warn_count: u32,
    pub cursor_line: u32,
    pub cursor_col: usize,
    pub sel: ide_buffer::selection::Selection,
    pub all_sels: Vec<ide_buffer::selection::Selection>,
    pub total_lines: u32,
    pub note_popup: Option<(f32, f32, String)>,
    pub note_floats: Vec<line_notes_view::PlacedNote>,
    pub run_tip: Option<(f32, f32, String)>,
    pub disp: Vec<u32>,
    pub first_line_y: f32,
    pub inline: hunk_view::InlineLayout,
    pub drows: Vec<ide_editor::wrap::DisplayRow>,
    pub content_x: f32,
    pub ed_right: f32,
}

/// `render`'s arguments, for `render_tail`.
pub(super) struct RenderTail<'a> {
    pub files: &'a [OpenFile],
    pub active_idx: usize,
    pub workspace_files: &'a [std::path::PathBuf],
    pub tree: &'a WorkspaceTree,
    pub hover: Option<&'a HoverPopup>,
    pub completion: Option<&'a CompletionPopup>,
    pub palette: Option<&'a CommandPalette>,
    pub symbols: Option<&'a SymbolPanel>,
    pub bottom: Option<BottomArgs<'a>>,
    pub debug: Option<&'a DebugSession>,
    pub chat: Option<&'a ChatPanel>,
    pub browser: Option<&'a BrowserPanel>,
    pub settings: Option<(&'a Settings, &'a crate::settings::SettingsPanel)>,
    pub find: Option<&'a FindBar>,
    pub menu_bar: &'a MenuBar,
    pub mouse: Option<(f32, f32)>,
    pub git: &'a RepoStatus,
    pub popups: EditorPopups<'a>,
    pub sidebar: SidebarArgs<'a>,
    pub toasts: &'a [Toast],
    pub extras: &'a ViewExtras<'a>,
    pub tree_error: Option<(f32, f32, String)>,
}

/// Spare highlighters kept for documents shown in panes (and recently
/// shown): beyond this the least recently used one goes.
const POOL_MAX: usize = 16;

impl Renderer {
    /// Run `f` with pane `g`'s editor geometry (`ed()`, `ed_top()`,
    /// `pixel_to_buffer_pos`) instead of the focused pane's: the pointer
    /// over another pane's text (a hover there needs no focus). `sub_px`
    /// is that pane's own sub-pixel scroll; its expanded hunks are not
    /// known outside drawing (none assumed).
    pub fn with_pane<R>(&mut self, g: usize, sub_px: f32, f: impl FnOnce(&mut Self) -> R) -> R {
        if g == self.focused_group {
            return f(self);
        }
        let (focused, sub, rows) = (self.focused_group, self.scroll_sub_px, std::mem::take(&mut self.inline_rows));
        self.focused_group = g;
        self.scroll_sub_px = sub_px;
        let out = f(self);
        self.focused_group = focused;
        self.scroll_sub_px = sub;
        self.inline_rows = rows;
        out
    }

    /// Every visible pane's tab strip (each pane's strip at its own top).
    pub(super) fn draw_pane_tab_strips(&mut self, files: &[OpenFile], active_idx: usize, groups: &EditorGroups<'_>, mouse: Option<(f32, f32)>) {
        for (gi, tabs) in groups.tabs.iter().enumerate() {
            if !self.pane_visible(gi) {
                continue;
            }
            let focused = gi == groups.focused;
            let act = if focused { active_idx } else { groups.active.get(gi).copied().unwrap_or(active_idx) };
            self.ed_override = Some(self.pane_rect(gi));
            self.draw_group_tabs(files, tabs, act, gi, focused, mouse);
        }
        self.ed_override = None;
    }

    /// Every pane in full, the focused one last; returns the focused one's
    /// `PaneOut`.
    pub(super) fn draw_panes(&mut self, a: &PaneArgs<'_>) -> PaneOut {
        let focused = a.groups.focused.min(self.group_count.max(1) - 1);
        let order: Vec<usize> = (0..self.group_count).filter(|&g| g != focused && self.pane_visible(g)).chain(std::iter::once(focused)).collect();
        let sub = self.scroll_sub_px;
        self.pane_clips.clear();
        self.dbg_hover_anchor = None;
        let mut out = None;
        for g in order {
            let mine = g == focused;
            let idx = if mine { a.active_idx } else { a.groups.active.get(g).copied().unwrap_or(a.active_idx) };
            if idx >= a.files.len() {
                continue;
            }
            let rect = self.pane_rect(g);
            if rect.2 - rect.0 < 1.0 || rect.3 - rect.1 < 1.0 {
                continue;
            }
            self.begin_layer();
            let first = self.quads.layer_count() - 1;
            self.ed_override = Some(rect);
            // Only the focused editor scrolls by pixels; hit-testing reads
            // the focused pane's expanded hunks and caret.
            // (mid-glide, an unfocused pane has its own: `smooth_scroll.rs`)
            self.scroll_sub_px = if mine { sub } else { a.files[idx].scroll.draw_sub_px() };
            self.inline_rows.clear();
            if mine {
                self.ime_editor_caret = None;
            }
            // (an unfocused pane that has not changed: its last drawing
            // again, `pane_cache.rs`)
            let dbg_hover_here = !mine && a.extras.dbg.and_then(|u| u.hover.as_ref()).is_some_and(|h| h.group == g);
            let o = if dbg_hover_here {
                // The debugger's value popup is anchored at a word in this
                // pane: that needs the pane's layout, so it is drawn, not
                // replayed.
                let o = self.draw_pane_body(a, idx, g, mine);
                self.dbg_hover_anchor_for(a, idx, g, &o);
                None
            } else {
                self.draw_pane_cached(a, idx, g, mine)
            };
            let last = self.quads.layer_count() - 1;
            self.pane_clips.push((first, last, (rect.0, rect.1 + TAB_H, rect.2, rect.3)));
            if mine {
                out = o;
            }
        }
        self.scroll_sub_px = sub;
        self.ed_override = None;
        self.trim_syntax_pool(a);
        self.begin_layer();
        self.draw_pane_chrome(a);
        out.unwrap_or_else(|| {
            // No pane could be drawn (a window too small): an empty result.
            PaneOut {
                err_count: 0,
                warn_count: 0,
                cursor_line: 0,
                cursor_col: 0,
                sel: *a.files[a.active_idx].editor.buffer.selections.primary(),
                all_sels: Vec::new(),
                total_lines: 1,
                note_popup: None,
                note_floats: Vec::new(),
                run_tip: None,
                disp: Vec::new(),
                first_line_y: self.ed_top() + 4.0,
                inline: hunk_view::inline_layout(&[], &[], 1, 0),
                drows: Vec::new(),
                content_x: self.ed().0 + self.gutter_w() + CONTENT_LEFT_PAD,
                ed_right: self.ed().1,
            }
        })
    }

    /// Over all panes: the editor well's shadows, the dividers, and where
    /// a dragged tab or file would land.
    fn draw_pane_chrome(&mut self, a: &PaneArgs<'_>) {
        let th = self.theme;
        let area = self.editor_area();
        let crumbs_y = area.1 + TAB_H;
        // The editor sits below the chrome around it: the sidebar and the
        // right-hand panels each cast a shadow in.
        let well_h = area.3 - crumbs_y;
        self.edge_shadow(area.0, crumbs_y, well_h, 0, 9.0);
        if a.right_open {
            self.edge_shadow(area.2, crumbs_y, well_h, 1, 9.0);
        }
        for d in self.pane_dividers() {
            match d.axis {
                crate::panes::Axis::Row => self.quads.push_rect(d.pos - 1.0, d.span.0, 1.0, d.span.1 - d.span.0, th.border_strong),
                crate::panes::Axis::Col => self.quads.push_rect(d.span.0, d.pos - 1.0, d.span.1 - d.span.0, 1.0, th.border_strong),
            }
        }
        // Where a dragged tab or file would land: the zone tinted, ringed.
        if let Some(r) = a.groups.drop {
            let (x, y, w, h) = (r.0 + 3.0, r.1 + 3.0, (r.2 - r.0 - 6.0).max(0.0), (r.3 - r.1 - 6.0).max(0.0));
            let fill = [th.accent[0], th.accent[1], th.accent[2], 0.16];
            self.quads.push_rrect_border(x, y, w, h, quad::all(radius::MD), fill, mix(th.accent, th.bg_editor, 0.25), 2.0);
        }
    }

    /// Scissor for render layer `layer`: a pane's layers keep to its rect,
    /// the Code Canvas's to the canvas; the rest draws anywhere.
    pub(super) fn layer_scissor<'a>(&self, pass: &mut wgpu::RenderPass<'a>, layer: usize) {
        if let Some(&(_, _, r)) = self.pane_clips.iter().find(|&&(a, b, _)| layer >= a && layer <= b) {
            let (w, h) = (self.config.width.max(1), self.config.height.max(1));
            let s = self.scale;
            let x0 = ((r.0 * s).floor().max(0.0) as u32).min(w - 1);
            let y0 = ((r.1 * s).floor().max(0.0) as u32).min(h - 1);
            let x1 = ((r.2 * s).ceil().max(0.0) as u32).clamp(x0 + 1, w);
            let y1 = ((r.3 * s).ceil().max(0.0) as u32).clamp(y0 + 1, h);
            pass.set_scissor_rect(x0, y0, x1 - x0, y1 - y0);
            return;
        }
        self.canvas_scissor(pass, layer);
    }

    /// Make `syntax` / `hl_cache` the pair holding document `uri` (taken
    /// from the pool, or a fresh one; the current pair goes to the pool).
    pub(super) fn focus_highlighter(&mut self, uri: &str) {
        fn key<'a>(s: &'a SyntaxHighlighter, c: &'a Option<HighlightCache>) -> Option<&'a str> {
            s.owner_key().or(c.as_ref().map(|c| c.uri.as_str()))
        }
        let cur = key(&self.syntax, &self.hl_cache);
        if cur == Some(uri) {
            return;
        }
        let (mut syn, mut cache) = match self.syntax_pool.iter().position(|(s, c)| key(s, c) == Some(uri)) {
            Some(i) => self.syntax_pool.remove(i),
            // The current pair holds nothing: it takes this document (and
            // keeps the language configs it has built).
            None if cur.is_none() => return,
            None => {
                // An unused spare, else a new one.
                match self.syntax_pool.iter().position(|(s, c)| key(s, c).is_none()) {
                    Some(i) => self.syntax_pool.remove(i),
                    None => {
                        let mut s = SyntaxHighlighter::new();
                        if let Some(w) = self.grammar_waker.clone() {
                            s.set_waker(w);
                        }
                        (s, None)
                    }
                }
            }
        };
        std::mem::swap(&mut self.syntax, &mut syn);
        std::mem::swap(&mut self.hl_cache, &mut cache);
        if key(&syn, &cache).is_some() {
            self.syntax_pool.push((syn, cache));
            if self.syntax_pool.len() > POOL_MAX {
                self.syntax_pool.remove(0);
            }
        }
    }

    /// Spare highlighters hold whole parse trees (~50 bytes per source
    /// byte): keep the ones of documents on screen in some pane and the
    /// most recently shown other one (switching back to the previous tab
    /// needs no parse); the others drop their document, and spares beyond
    /// `SPARES` go (a spare keeps its compiled grammars for the next
    /// document).
    fn trim_syntax_pool(&mut self, a: &PaneArgs<'_>) {
        const KEEP_HIDDEN: usize = 1;
        const SPARES: usize = 2;
        let focused = a.groups.focused.min(self.group_count.max(1) - 1);
        let shown: Vec<&str> = (0..self.group_count)
            .filter(|&g| self.pane_visible(g))
            .filter_map(|g| {
                let idx = if g == focused { a.active_idx } else { a.groups.active.get(g).copied().unwrap_or(a.active_idx) };
                a.files.get(idx).map(|f| f.uri.as_str())
            })
            .collect();
        let mut hidden = 0;
        let mut spares = 0;
        // Newest last: walk from the newest.
        for i in (0..self.syntax_pool.len()).rev() {
            let (s, c) = &mut self.syntax_pool[i];
            if s.parsing_in_background() {
                continue;
            }
            match s.owner_key().or(c.as_ref().map(|c| c.uri.as_str())) {
                Some(k) if shown.contains(&k) => {}
                Some(_) if hidden < KEEP_HIDDEN => hidden += 1,
                Some(_) => {
                    s.clear();
                    *c = None;
                    spares += 1;
                }
                None => spares += 1,
            }
            if spares > SPARES && s.owner_key().is_none() && c.is_none() {
                self.syntax_pool.remove(i);
                spares -= 1;
            }
        }
    }

    /// Document `uri`'s syntax tree at `version`, from whichever highlighter
    /// holds it (a clone sharing its nodes), for the outline worker.
    pub fn syntax_tree_of(&self, uri: &str, version: u64) -> Option<tree_sitter::Tree> {
        std::iter::once(&self.syntax).chain(self.syntax_pool.iter().map(|(s, _)| s)).find_map(|s| s.tree_of(uri, version))
    }

    /// A highlighter is parsing document `uri` for the first time (its
    /// tree lands in a moment: the outline waits for it).
    pub fn syntax_first_parse_pending(&self, uri: &str) -> bool {
        std::iter::once(&self.syntax).chain(self.syntax_pool.iter().map(|(s, _)| s)).any(|s| s.first_parse_pending(uri))
    }

    /// Top of the tab strip that file `i`'s tab was drawn in this frame.
    pub fn tab_strip_y(&self, i: usize) -> f32 {
        self.tab_ys.iter().find(|&&(f, _)| f == i).map(|&(_, y)| y).unwrap_or(TAB_TOP_Y)
    }

    /// The tab under `(x, y)`, and whether on its close button.
    pub(super) fn tab_hit(&self, x: f32, y: f32) -> Option<(usize, bool)> {
        self.tab_layout.iter().find(|&&(i, x0, x1)| {
            let ty = self.tab_strip_y(i);
            x >= x0 && x < x1 && y >= ty && y < ty + TAB_H
        }).map(|&(i, _, x1)| (i, x >= x1 - TAB_X_BTN_W - 4.0))
    }

    /// Whether `(x, y)` is on some pane's tab strip.
    pub fn in_any_tab_strip(&self, x: f32, y: f32) -> bool {
        (0..self.group_count).filter(|&g| self.pane_visible(g)).any(|g| {
            let r = self.pane_rect(g);
            x >= r.0 && x < r.2 && y >= r.1 && y < r.1 + TAB_H
        })
    }
}
