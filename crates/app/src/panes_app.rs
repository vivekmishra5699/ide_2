//! Editor panes on the `App` side: groups as leaves of `panes::Node`,
//! splitting in four directions, closing (the sibling takes the room),
//! focus and moves by direction, maximise, even sizes, divider drags,
//! dragging tabs and files onto panes, and the `dump` lines.
//!
//! A group's id is `OpenFile.group`; ids stay dense (`0..group_count`), and
//! `group_active[g]` is the buffer id group `g` shows.

use std::path::PathBuf;

use crate::panes::{self, Dir, DropZone, Node, Rect};
use crate::{App, ToastKind};

/// More panes than this would leave no room for text.
pub const MAX_PANES: usize = 16;

/// Where a dragged tab or file would land.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PaneDrop {
    /// Group `g`'s tab strip, before tab slot `slot` (file index) or at the
    /// end.
    Strip(usize, Option<usize>),
    /// Group `g`'s body: its middle or an edge.
    Body(usize, DropZone),
}

impl App {
    /// The group with the keyboard: the active file's.
    pub(crate) fn focused_group(&self) -> usize {
        self.files.get(self.active_idx).map(|f| f.group).unwrap_or(0).min(self.group_count.max(1) - 1)
    }

    /// File index shown in group `g`.
    pub(crate) fn group_active_idx(&self, g: usize) -> Option<usize> {
        let id = *self.group_active.get(g)?;
        self.files.iter().position(|f| f.group == g && f.editor.buffer.id.0 == id)
    }

    /// Each group's tabs, in order (for the renderer).
    pub(crate) fn group_tabs(&self) -> Vec<Vec<usize>> {
        (0..self.group_count).map(|g| (0..self.files.len()).filter(|&i| self.files[i].group == g).collect()).collect()
    }

    /// Give focus to group `g` (its active tab becomes the active file).
    pub(crate) fn focus_group(&mut self, g: usize) {
        if g >= self.group_count || g == self.focused_group() {
            return;
        }
        // Focus leaving a maximised pane shows the others again.
        if self.pane_zoom.is_some_and(|z| z != g) {
            self.pane_zoom = None;
        }
        self.pane_prev_focus = Some(self.focused_group());
        if let Some(i) = self.group_active_idx(g) {
            self.switch_tab(i);
        }
        self.sync_pane_renderer();
        self.request_redraw();
    }

    /// The active tab of group `g` closed (it was at `idx`): the tab now at
    /// `idx` in that group, else the one before it there, takes over, so
    /// the focus stays in the pane while it has tabs.
    pub(crate) fn panes_pick_after_close(&mut self, g: usize, idx: usize) {
        if self.group_count < 2 {
            return;
        }
        let same = |i: usize| self.files.get(i).is_some_and(|f| f.group == g);
        let pick = if same(idx) { Some(idx) } else { (0..idx.min(self.files.len())).rev().find(|&i| same(i)).or_else(|| (idx..self.files.len()).find(|&i| same(i))) };
        if let Some(i) = pick {
            self.active_idx = i;
        }
    }

    /// The tree and the focused group, as the renderer lays them out.
    pub(crate) fn sync_pane_renderer(&mut self) {
        let focused = self.focused_group();
        let (tree, zoom) = (&self.pane_tree, self.pane_zoom);
        if let Some(r) = self.renderer.as_mut() {
            r.set_pane_tree(tree, zoom);
            r.set_focused_group(focused);
        }
    }

    /// Keep the pane bookkeeping consistent with `files` and `active_idx`
    /// (which every other part of the app moves freely): the active file's
    /// group is the focused one; each group shows one of its own tabs; a
    /// group left without tabs closes and its neighbour takes the room.
    pub(crate) fn normalize_groups(&mut self) {
        self.group_count = self.group_count.max(1);
        if !self.pane_tree.is_valid(self.group_count) {
            // Lost track (should not happen): a row of the groups there are.
            let mut t = Node::Leaf(0);
            for g in 1..self.group_count {
                t.split(g - 1, g, Dir::Right);
            }
            t.equalize();
            self.pane_tree = t;
        }
        self.group_active.resize(self.group_count, 0);
        for f in &mut self.files {
            if f.group >= self.group_count {
                f.group = self.group_count - 1;
            }
        }
        // Empty groups close, the highest first (ids above shift down).
        while self.group_count > 1 {
            let Some(g) = (0..self.group_count).rev().find(|&g| !self.files.iter().any(|f| f.group == g)) else { break };
            self.remove_group(g);
        }
        if self.group_count < 2 {
            for f in &mut self.files {
                f.group = 0;
            }
            self.group_count = 1;
            self.pane_tree = Node::Leaf(0);
            self.pane_zoom = None;
            self.group_active.truncate(1);
            if let Some(f) = self.files.get(self.active_idx) {
                self.group_active[0] = f.editor.buffer.id.0;
            }
            return;
        }
        let Some(active) = self.files.get(self.active_idx) else { return };
        let focused = active.group;
        self.group_active[focused] = active.editor.buffer.id.0;
        for g in 0..self.group_count {
            if g == focused {
                continue;
            }
            let id = self.group_active[g];
            if !self.files.iter().any(|f| f.group == g && f.editor.buffer.id.0 == id) {
                if let Some(f) = self.files.iter().rev().find(|f| f.group == g) {
                    self.group_active[g] = f.editor.buffer.id.0;
                }
            }
        }
        if self.pane_zoom.is_some_and(|z| z >= self.group_count || z != focused) {
            self.pane_zoom = None;
        }
    }

    /// Take group `g` out of the tree (its tabs must have gone); the ids
    /// above it shift down one.
    fn remove_group(&mut self, g: usize) {
        if self.group_count < 2 || g >= self.group_count {
            return;
        }
        self.pane_tree.remove(g);
        self.pane_tree.renumber_after(g);
        for f in &mut self.files {
            if f.group > g {
                f.group -= 1;
            }
        }
        if g < self.group_active.len() {
            self.group_active.remove(g);
        }
        self.pane_zoom = match self.pane_zoom {
            Some(z) if z == g => None,
            Some(z) if z > g => Some(z - 1),
            z => z,
        };
        self.group_count -= 1;
    }

    /// A new, empty group beside group `beside` on side `dir`; the caller
    /// puts a tab in it before the next `normalize_groups`.
    fn new_group(&mut self, beside: usize, dir: Dir) -> Option<usize> {
        if self.group_count >= MAX_PANES {
            self.toast(ToastKind::Info, format!("At most {MAX_PANES} editor panes"));
            return None;
        }
        let id = self.group_count;
        if !self.pane_tree.split(beside, id, dir) {
            return None;
        }
        self.group_count += 1;
        self.group_active.resize(self.group_count, 0);
        self.pane_zoom = None;
        Some(id)
    }

    /// Back to one group. Duplicate views of a file are closed (their
    /// buffers hold the same text).
    pub(crate) fn merge_groups(&mut self) {
        let mut seen = std::collections::HashSet::new();
        let active_id = self.active_file().editor.buffer.id.0;
        let active_path = self.active_file().path.clone();
        let mut drop: Vec<bool> = vec![false; self.files.len()];
        for (i, f) in self.files.iter().enumerate() {
            if f.is_view() || f.untitled {
                continue;
            }
            let is_active_view = f.editor.buffer.id.0 == active_id;
            if f.path == active_path && !is_active_view {
                drop[i] = true;
                continue;
            }
            if !seen.insert(f.path.clone()) {
                drop[i] = true;
            }
        }
        let mut keep = Vec::with_capacity(self.files.len());
        for (i, f) in std::mem::take(&mut self.files).into_iter().enumerate() {
            if !drop[i] {
                keep.push(f);
            }
        }
        self.files = keep;
        for f in &mut self.files {
            f.group = 0;
        }
        self.active_idx = self.files.iter().position(|f| f.editor.buffer.id.0 == active_id).unwrap_or(0);
        self.group_count = 1;
        self.pane_tree = Node::Leaf(0);
        self.pane_zoom = None;
        self.group_active = vec![active_id];
        self.sync_viewport();
        self.request_redraw();
    }

    /// ⌘\: show the active file in a new pane to the right, and focus it.
    pub(crate) fn split_editor(&mut self) {
        self.split_dir(Dir::Right);
    }

    /// A new pane on side `dir` of the focused one with a second view of
    /// the active file, focused (VS Code's Split Editor Right / Down…).
    pub(crate) fn split_dir(&mut self, dir: Dir) {
        let src = self.active_idx;
        let g = self.focused_group();
        let Some(new) = self.new_group(g, dir) else { return };
        let view = self.make_view_of(src, new);
        self.files.push(view);
        self.active_idx = self.files.len() - 1;
        self.on_active_file_changed();
        self.panes_changed();
    }

    /// After a change to the panes: consistent, sized, saved, drawn.
    fn panes_changed(&mut self) {
        self.normalize_groups();
        self.sync_pane_renderer();
        self.sync_viewport();
        self.save_session();
        self.request_redraw();
    }

    /// Each visible pane's rect (from the renderer's last layout; a plain
    /// grid without a window, for unit tests).
    pub(crate) fn pane_rects(&self) -> Vec<(usize, Rect)> {
        let mut out = Vec::new();
        let area = self.renderer.as_ref().map(|r| r.editor_area()).unwrap_or((0.0, 0.0, 1600.0, 1000.0));
        self.pane_tree.layout(area, &mut out);
        out
    }

    /// ⌃⌘→ / ⌃⌘←: the active tab into the next / previous group (in
    /// reading order), opening a pane to the right when there is one group.
    pub(crate) fn move_editor_step(&mut self, step: isize) {
        if self.group_count < 2 {
            self.move_editor_dir(if step < 0 { Dir::Left } else { Dir::Right });
            return;
        }
        let order = self.pane_tree.leaves();
        let g = self.focused_group();
        let pos = order.iter().position(|&x| x == g).unwrap_or(0) as isize;
        let n = order.len() as isize;
        let target = order[((pos + step).rem_euclid(n)) as usize];
        let idx = self.active_idx;
        self.move_tab_to_group(idx, target, false, None);
    }

    /// The active tab into the group on side `dir`, or into a new pane
    /// there when there is none (unless it is its group's only tab).
    pub(crate) fn move_editor_dir(&mut self, dir: Dir) {
        let g = self.focused_group();
        let target = match panes::neighbor(&self.pane_rects(), g, dir) {
            Some(t) => t,
            None => {
                if self.files.iter().filter(|f| f.group == g).count() < 2 {
                    return;
                }
                let Some(t) = self.new_group(g, dir) else { return };
                t
            }
        };
        let idx = self.active_idx;
        self.move_tab_to_group(idx, target, false, None);
    }

    /// Tab `idx` into group `target` (before tab `before` there, else at
    /// the end); `copy` leaves it where it is and opens a second view.
    /// A view of the same file already there takes the focus instead.
    pub(crate) fn move_tab_to_group(&mut self, idx: usize, target: usize, copy: bool, before: Option<usize>) {
        if idx >= self.files.len() || target >= self.group_count {
            return;
        }
        let from = self.files[idx].group;
        let path = self.files[idx].path.clone();
        let doc = self.files[idx].is_doc() && !self.files[idx].untitled;
        let there = self.files.iter().position(|f| f.group == target && doc && f.path == path && f.is_doc() && !f.untitled);
        if from == target && !copy {
            // Within its own strip: a reorder.
            if let Some(b) = before.filter(|&b| b != idx && b < self.files.len()) {
                let f = self.files.remove(idx);
                let b = if b > idx { b - 1 } else { b };
                self.files.insert(b, f);
                self.active_idx = b;
                self.on_active_file_changed();
            }
            self.panes_changed();
            return;
        }
        if let Some(i) = there {
            let id = self.files[i].editor.buffer.id.0;
            if !copy {
                // Its text lives on in the view over there.
                self.files[idx].editor.buffer.mark_saved();
                self.close_tab(idx);
            }
            if let Some(j) = self.files.iter().position(|f| f.editor.buffer.id.0 == id) {
                self.switch_tab(j);
            }
            self.panes_changed();
            return;
        }
        let mut f = if copy { self.make_view_of(idx, target) } else { self.files.remove(idx) };
        f.group = target;
        let at = match before.filter(|&b| b <= self.files.len()) {
            Some(b) if !copy && b > idx => b - 1,
            Some(b) => b,
            None => self.files.len(),
        };
        self.files.insert(at.min(self.files.len()), f);
        self.active_idx = at.min(self.files.len() - 1);
        self.dismiss_overlays();
        self.on_active_file_changed();
        self.panes_changed();
    }

    /// The old "Move Editor into Other Group" (⌃⌘→): the next group.
    pub(crate) fn move_editor_to_other_group(&mut self) {
        self.move_editor_step(1);
    }

    /// Close the focused group: its tabs close (asking once about unsaved
    /// work, as Close All does) and the neighbour takes the room.
    pub(crate) fn close_group(&mut self) {
        if self.group_count < 2 {
            self.run_command(crate::commands::Command::CloseAllTabs);
            return;
        }
        let g = self.focused_group();
        // The pane that takes the room gets the focus.
        let heir = self.pane_tree.heir(g).and_then(|h| self.group_active_idx(h)).map(|i| self.files[i].editor.buffer.id.0);
        let ids: Vec<u64> = self.files.iter().filter(|f| f.group == g).map(|f| f.editor.buffer.id.0).collect();
        if self.close_tabs(ids) {
            if let Some(i) = heir.and_then(|id| self.files.iter().position(|f| f.editor.buffer.id.0 == id)) {
                self.switch_tab(i);
            }
            self.panes_changed();
        }
    }

    /// vim `:close`: the focused pane goes; its tabs join a neighbour (a
    /// view of a file already open there is dropped).
    pub(crate) fn close_group_keep_tabs(&mut self) {
        if self.group_count < 2 {
            return;
        }
        let g = self.focused_group();
        let rects = self.pane_rects();
        let to = [Dir::Right, Dir::Left, Dir::Down, Dir::Up].into_iter().find_map(|d| panes::neighbor(&rects, g, d));
        let Some(to) = to.or_else(|| (0..self.group_count).find(|&x| x != g)) else { return };
        let active = self.active_file().editor.buffer.id.0;
        let mut drop = Vec::new();
        for i in 0..self.files.len() {
            if self.files[i].group != g {
                continue;
            }
            let f = &self.files[i];
            let dup = f.is_doc() && !f.untitled && self.files.iter().any(|o| o.group == to && o.is_doc() && o.path == f.path);
            if dup {
                drop.push(f.editor.buffer.id.0);
            } else {
                self.files[i].group = to;
            }
        }
        self.close_tabs(drop);
        if let Some(i) = self.files.iter().position(|f| f.editor.buffer.id.0 == active).or_else(|| self.group_active_idx(to)) {
            self.active_idx = i;
            self.on_active_file_changed();
        }
        self.panes_changed();
    }

    /// Open Definition to the Side (⌘⌥-click): the jump the definition
    /// request makes happens in the pane to the right (made if missing).
    pub(crate) fn open_definition_to_side(&mut self) {
        self.pane_def_side = Some(std::time::Instant::now());
        self.request_definition();
    }

    /// Called first by `nav_jump`: when a jump to the side is pending, make
    /// it in the pane to the right. Returns whether it did.
    pub(crate) fn nav_jump_side(&mut self, loc: &crate::lsp::Location) -> bool {
        let Some(t) = self.pane_def_side.take() else { return false };
        if t.elapsed() > std::time::Duration::from_secs(60) {
            return false;
        }
        let g = self.focused_group();
        let target = match panes::neighbor(&self.pane_rects(), g, Dir::Right) {
            Some(t) => t,
            None => match self.new_group(g, Dir::Right) {
                Some(t) => t,
                None => return false,
            },
        };
        // A view of this file over there, so the jump lands in that pane;
        // it goes again if the jump opened another file.
        let src = self.active_idx;
        let view = self.make_view_of(src, target);
        let id = view.editor.buffer.id.0;
        self.files.push(view);
        self.active_idx = self.files.len() - 1;
        self.on_active_file_changed();
        self.normalize_groups();
        self.nav_jump(loc);
        if self.active_file().editor.buffer.id.0 != id && self.files.iter().any(|f| f.editor.buffer.id.0 == id) {
            self.close_tabs(vec![id]);
        }
        self.panes_changed();
        true
    }

    /// Focus the pane on side `dir` of the focused one.
    pub(crate) fn focus_group_dir(&mut self, dir: Dir) -> bool {
        let g = self.focused_group();
        match panes::neighbor(&self.pane_rects(), g, dir) {
            Some(t) => {
                self.focus_group(t);
                true
            }
            None => false,
        }
    }

    /// Focus the next / previous pane in reading order (wrapping).
    pub(crate) fn focus_group_step(&mut self, step: isize) {
        if self.group_count < 2 {
            return;
        }
        let order = self.pane_tree.leaves();
        let g = self.focused_group();
        let pos = order.iter().position(|&x| x == g).unwrap_or(0) as isize;
        let n = order.len() as isize;
        self.focus_group(order[((pos + step).rem_euclid(n)) as usize]);
    }

    /// The n-th pane in reading order (1-based).
    pub(crate) fn focus_group_nth(&mut self, n: usize) {
        if let Some(&g) = self.pane_tree.leaves().get(n.saturating_sub(1)) {
            self.focus_group(g);
        }
    }

    /// The focused pane fills the editor area, or shows the others again.
    pub(crate) fn toggle_maximize_group(&mut self) {
        if self.group_count < 2 {
            self.pane_zoom = None;
            return;
        }
        let g = self.focused_group();
        self.pane_zoom = if self.pane_zoom == Some(g) { None } else { Some(g) };
        self.panes_changed();
    }

    /// Every pane in a row (or column) gets the same room.
    pub(crate) fn even_group_sizes(&mut self) {
        self.pane_zoom = None;
        self.pane_tree.equalize();
        self.panes_changed();
    }

    /// vim `ctrl-w H J K L`: the focused pane to the far edge, spanning it.
    pub(crate) fn move_group_to_edge(&mut self, dir: Dir) {
        let g = self.focused_group();
        if self.pane_tree.move_to_edge(g, dir) {
            self.panes_changed();
        }
    }

    /// A divider was dragged to `(x, y)`.
    pub(crate) fn drag_pane_divider(&mut self, x: f32, y: f32) {
        let Some(d) = self.pane_divider_drag.clone() else { return };
        let pos = if d.axis == panes::Axis::Row { x } else { y };
        if self.pane_tree.drag_divider(&d, pos).is_some() {
            self.sync_pane_renderer();
            self.sync_viewport();
            self.request_redraw();
        }
    }

    /// The divider drag ended: remember the sizes.
    pub(crate) fn end_pane_divider_drag(&mut self) {
        if self.pane_divider_drag.take().is_some() {
            self.save_session();
        }
    }

    // ------------------------------------------------------------ drops

    /// What a tab or file dragged to `(x, y)` would land on.
    pub(crate) fn pane_drop_at(&self, x: f32, y: f32) -> Option<PaneDrop> {
        let r = self.renderer.as_ref()?;
        let g = r.pane_at(x, y)?;
        let rect = r.pane_rect(g);
        let strip_bottom = rect.1 + crate::renderer::TAB_H;
        if y < strip_bottom {
            // Before the tab under the pointer when on its left half, else
            // before the next one there (none: at the end).
            let in_g = |i: usize| self.files.get(i).is_some_and(|f| f.group == g);
            let before = r.tab_ranges().iter().find(|&&(i, a, b)| in_g(i) && x >= a && x < b && (r.tab_strip_y(i) - rect.1).abs() < 0.5).and_then(|&(i, a, b)| {
                if x < (a + b) * 0.5 {
                    Some(i)
                } else {
                    (i + 1..self.files.len()).find(|&k| in_g(k))
                }
            });
            return Some(PaneDrop::Strip(g, before));
        }
        let body = (rect.0, strip_bottom, rect.2, rect.3);
        Some(PaneDrop::Body(g, panes::drop_zone(body, x, y)))
    }

    /// The rect a drop indicator covers, for the renderer.
    pub(crate) fn pane_drop_rect(&self) -> Option<Rect> {
        let d = self.pane_drop?;
        let r = self.renderer.as_ref()?;
        match d {
            PaneDrop::Body(g, z) => {
                let rect = r.pane_rect(g);
                let body = (rect.0, rect.1 + crate::renderer::TAB_H, rect.2, rect.3);
                Some(panes::zone_rect(body, z))
            }
            PaneDrop::Strip(g, _) => {
                let rect = r.pane_rect(g);
                Some((rect.0, rect.1, rect.2, rect.1 + crate::renderer::TAB_H))
            }
        }
    }

    /// A tab drag moved to `(x, y)`. Over its own strip the existing
    /// live reorder handles it (returns false); anywhere else in the editor
    /// the drop target is remembered and drawn.
    pub(crate) fn panes_tab_drag_move(&mut self, idx: usize, x: f32, y: f32) -> bool {
        let Some(f) = self.files.get(idx) else { return false };
        let own = f.group;
        let drop = self.pane_drop_at(x, y);
        let handled = match drop {
            Some(PaneDrop::Strip(g, _)) if g == own => false,
            None => false,
            _ => true,
        };
        let next = if handled { drop } else { None };
        if next != self.pane_drop {
            self.pane_drop = next;
            self.request_redraw();
        }
        handled
    }

    /// A tab drag ended: carry out the drop (⌥ copies). Returns whether
    /// a drop happened.
    pub(crate) fn panes_tab_drop(&mut self, idx: usize) -> bool {
        let Some(drop) = self.pane_drop.take() else { return false };
        let copy = self.modifiers.alt_key();
        match drop {
            PaneDrop::Strip(g, before) => self.move_tab_to_group(idx, g, copy, before),
            PaneDrop::Body(g, DropZone::Center) => {
                if self.files.get(idx).is_some_and(|f| f.group != g) || copy {
                    self.move_tab_to_group(idx, g, copy, None);
                }
            }
            PaneDrop::Body(g, DropZone::Edge(dir)) => {
                let from = self.files.get(idx).map(|f| f.group);
                // Its group's only tab dropped on its own edge: nothing to
                // split off.
                if from == Some(g) && !copy && self.files.iter().filter(|f| f.group == g).count() < 2 {
                    self.request_redraw();
                    return true;
                }
                if let Some(t) = self.new_group(g, dir) {
                    self.move_tab_to_group(idx, t, copy, None);
                }
            }
        }
        self.request_redraw();
        true
    }

    /// Files dropped from the explorer onto the editor at `(x, y)`: into
    /// the pane under the pointer, or a new one on the edge it is near.
    /// Returns false when the point is not on a pane.
    pub(crate) fn panes_drop_files(&mut self, files: Vec<PathBuf>, x: f32, y: f32) -> bool {
        let drop = self.pane_drop_at(x, y);
        self.pane_drop = None;
        let Some(drop) = drop else { return false };
        let g = match drop {
            PaneDrop::Strip(g, _) | PaneDrop::Body(g, _) => g,
        };
        let edge = match drop {
            PaneDrop::Body(_, DropZone::Edge(d)) => Some(d),
            _ => None,
        };
        self.focus_group(g);
        let target = match edge {
            Some(dir) => match self.new_group(g, dir) {
                Some(t) => t,
                None => g,
            },
            None => g,
        };
        for p in files {
            // Open (or find) it in group `g`, then carry it over.
            let before = self.files.iter().position(|f| f.group == g && f.path == p && f.is_doc());
            self.open_file(p.clone());
            let Some(i) = self.files.iter().position(|f| f.path == p && f.group == g && (f.is_doc() || f.image.is_some())) else { continue };
            if self.files[i].preview.is_some() {
                self.files[i].preview = None;
            }
            if target != g {
                self.move_tab_to_group(i, target, before.is_some(), None);
            } else {
                self.switch_tab(i);
            }
        }
        self.panes_changed();
        true
    }

    // ------------------------------------------------------------ dump

    /// `STATE panes:` lines: the tree, each pane's rect and tabs, focus,
    /// zoom.
    pub(crate) fn panes_state_lines(&self) -> Vec<String> {
        let mut out = Vec::new();
        out.push(format!(
            "STATE panes: n={} focused={} zoom={} tree={}",
            self.group_count,
            self.focused_group(),
            self.pane_zoom.map(|z| z.to_string()).unwrap_or_else(|| "-".into()),
            self.pane_tree.describe()
        ));
        let rects = self.pane_rects();
        for (g, r) in rects {
            // As drawn (a maximised pane fills the area, the others none).
            let r = self.renderer.as_ref().map(|rd| rd.pane_rect(g)).unwrap_or(r);
            let shows = self.group_active_idx(g).and_then(|i| self.files.get(i)).map(|f| f.path.file_name().unwrap_or_default().to_string_lossy().to_string()).unwrap_or_default();
            let n = self.files.iter().filter(|f| f.group == g).count();
            let (top, rows, cols, left) = self.group_active_idx(g).and_then(|i| self.files.get(i)).map(|f| (f.editor.viewport.top_line, f.editor.viewport.height_rows, f.editor.viewport.width_cols, f.editor.viewport.left_column)).unwrap_or((0, 0, 0, 0));
            out.push(format!(
                "STATE pane {g}: rect={:.0},{:.0},{:.0},{:.0} tabs={n} shows={shows} top={top} rows={rows} cols={cols} left={left}",
                r.0, r.1, r.2, r.3
            ));
        }
        if let Some(r) = self.renderer.as_ref() {
            let divs: Vec<String> = r.pane_dividers().iter().map(|d| format!("{}@{:.0}", if d.axis == panes::Axis::Row { "v" } else { "h" }, d.pos)).collect();
            out.push(format!("STATE panedividers: {}", divs.join(" ")));
            out.push(r.pane_cache_state());
        }
        out
    }

    /// Script hooks: `panes:dragdiv:K:POS` (divider K, by `dump` order, to
    /// window x / y = POS, with real mouse events), `panes:dragtab:NAME:X:Y`
    /// (press on tab NAME, move to (X, Y), let go; `alt` held when the
    /// name ends in `+alt`), `panes:dropfile:REL:X:Y` (an explorer drag of
    /// REL onto (X, Y)), `panes:focus:N`, `panes:click:G` (a click in pane
    /// G's text).
    pub(crate) fn panes_test_hook(&mut self, rest: &str) {
        use winit::event::{ElementState, MouseButton};
        let parts: Vec<&str> = rest.split(':').collect();
        match parts.as_slice() {
            ["dragdiv", k, pos] => {
                let (Ok(k), Ok(pos)) = (k.parse::<usize>(), pos.parse::<f32>()) else { return };
                let Some(d) = self.renderer.as_ref().and_then(|r| r.pane_dividers().get(k).cloned()) else {
                    eprintln!("SCRIPT ! no divider {k}");
                    return;
                };
                let mid = (d.span.0 + d.span.1) * 0.5;
                let (x0, y0) = if d.axis == panes::Axis::Row { (d.pos, mid) } else { (mid, d.pos) };
                self.on_cursor_moved(x0, y0);
                self.on_mouse_input(ElementState::Pressed, MouseButton::Left);
                for s in 1..=6 {
                    let t = s as f32 / 6.0;
                    let p = d.pos + (pos - d.pos) * t;
                    if d.axis == panes::Axis::Row {
                        self.on_cursor_moved(p, y0);
                    } else {
                        self.on_cursor_moved(x0, p);
                    }
                }
                self.on_mouse_input(ElementState::Released, MouseButton::Left);
            }
            ["dragtab", name, x, y] => {
                let (Ok(x), Ok(y)) = (x.parse::<f32>(), y.parse::<f32>()) else { return };
                let (name, alt) = match name.strip_suffix("+alt") {
                    Some(n) => (n, true),
                    None => (*name, false),
                };
                let at = self.renderer.as_ref().and_then(|r| {
                    r.tab_ranges().iter().find(|&&(i, _, _)| self.files.get(i).is_some_and(|f| f.path.file_name().is_some_and(|n| n.to_string_lossy() == name))).map(|&(i, a, b)| (a + (b - a) * 0.35, r.tab_strip_y(i)))
                });
                let Some((tx, ty)) = at else {
                    eprintln!("SCRIPT ! no tab named {name:?}");
                    return;
                };
                let ty = ty + crate::renderer::TAB_H * 0.5;
                self.on_cursor_moved(tx, ty);
                self.on_mouse_input(ElementState::Pressed, MouseButton::Left);
                if alt {
                    self.modifiers |= winit::keyboard::ModifiersState::ALT;
                }
                for s in 1..=8 {
                    let t = s as f32 / 8.0;
                    self.on_cursor_moved(tx + (x - tx) * t, ty + (y - ty) * t);
                }
                if let Some(r) = self.pane_drop_rect() {
                    eprintln!("SCRIPT drop zone {:.0},{:.0},{:.0},{:.0}", r.0, r.1, r.2, r.3);
                }
                self.on_mouse_input(ElementState::Released, MouseButton::Left);
                if alt {
                    self.modifiers.remove(winit::keyboard::ModifiersState::ALT);
                }
            }
            ["dropfile", rel, x, y] => {
                let (Ok(x), Ok(y)) = (x.parse::<f32>(), y.parse::<f32>()) else { return };
                let p = self.workspace_root.join(rel);
                self.mouse_pos = Some((x, y));
                if !self.panes_drop_files(vec![p], x, y) {
                    eprintln!("SCRIPT ! no pane at {x},{y}");
                }
            }
            ["focus", n] => {
                if let Ok(n) = n.parse::<usize>() {
                    self.focus_group(n);
                }
            }
            ["click", g] => {
                let Ok(g) = g.parse::<usize>() else { return };
                let Some(rect) = self.renderer.as_ref().filter(|_| g < self.group_count).map(|r| r.pane_rect(g)) else { return };
                // Column 0 of the second line on screen.
                let (x, y) = (rect.0 + self.renderer.as_ref().map_or(crate::renderer::GUTTER_W_PUB, |r| r.gutter_of(g)) + 10.0, rect.1 + crate::renderer::TAB_H + crate::renderer::BREADCRUMB_H + 4.0 + crate::renderer::line_height() * 1.5);
                self.on_cursor_moved(x, y);
                self.on_mouse_input(ElementState::Pressed, MouseButton::Left);
                self.on_mouse_input(ElementState::Released, MouseButton::Left);
            }
            _ => eprintln!("SCRIPT ! unknown panes hook {rest:?}"),
        }
        self.request_redraw();
    }
}
