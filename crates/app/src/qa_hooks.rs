//! Test hooks of the whole-app QA (`qa/keymap/truth_table.py`,
//! `qa/app/…`): `cmd qa:reset` puts the window back to a known state
//! between two cells of a table, so that one app run can try many keys in
//! one focus state.

use winit::event::{ElementState, MouseButton};

use crate::{App, BottomTab, CtxAction, SidebarView};

impl App {
    /// `cmd qa:…` (scripted tests only).
    pub(crate) fn qa_test_hook(&mut self, rest: &str) {
        match rest.split_once(':').unwrap_or((rest, "")) {
            ("reset", _) => self.qa_reset(),
            // Idempotent set-ups for sweeps (`qa/app/sweep.py`): zen mode on,
            // the Claude panel shown.
            ("zen", "on") => {
                if !self.zen_on() {
                    self.toggle_zen_mode();
                }
            }
            ("chat", "on") => {
                if !self.chat.visible {
                    self.run_command(crate::commands::Command::ToggleChat);
                }
            }
            // A marker in the log between two cells of a table.
            ("mark", text) => eprintln!("QAMARK {text}"),
            // Every open buffer: whether it is dirty and its text (escaped).
            ("files", _) => {
                for (i, f) in self.files.iter().enumerate() {
                    let text = f.editor.buffer.text();
                    let name = f.path.strip_prefix(&self.workspace_root).unwrap_or(&f.path).display().to_string();
                    eprintln!(
                        "STATE qa-file: {i}{} {name} group={} dirty={} text={:?}",
                        if i == self.active_idx { "*" } else { "" },
                        f.group,
                        f.editor.buffer.is_modified(),
                        text.chars().take(400).collect::<String>()
                    );
                }
            }
            // Click the open context menu's item by its label (`qa:ctx:Rename…`),
            // not by a position that moves whenever an item is added.
            ("ctx", label) => {
                let idx = self.ctx_menu.as_ref().and_then(|m| m.items.iter().position(|a| *a != CtxAction::Separator && a.label() == label));
                if !idx.is_some_and(|i| self.qa_click_zone(&format!("CtxItem({i})"))) {
                    eprintln!("SCRIPT ! no context-menu item {label:?}");
                }
            }
            // A setting's control on the settings page by its id
            // (`qa:setting:minimap`), not by its index in `SCHEMA`, which
            // moves whenever a setting is added.
            ("setting", id) => {
                let idx = crate::settings::SCHEMA.iter().position(|d| d.id == id);
                if !idx.is_some_and(|i| self.qa_click_zone(&format!("SettingAct({i}, 0)"))) {
                    eprintln!("SCRIPT ! no setting control {id:?} on the page");
                }
            }
            // What the menus show for each item's keys (after a rebinding):
            // the in-window menu bar and the open right-click menu.
            ("menus", _) => {
                for m in crate::menu::MENUS {
                    let items: Vec<String> = m.items.iter().filter_map(|c| c.shortcut().map(|k| format!("{}={k}", c.label()))).collect();
                    eprintln!("STATE qa-menu {}: {}", m.label, items.join(" | "));
                }
                if let Some(m) = self.ctx_menu.as_ref() {
                    let items: Vec<String> = m.items.iter().filter(|a| **a != CtxAction::Separator).map(|a| format!("{}={}", a.label(), a.shortcut().unwrap_or("-"))).collect();
                    eprintln!("STATE qa-ctx-menu: {}", items.join(" | "));
                }
            }
            _ => eprintln!("SCRIPT ! unknown qa hook {rest:?}"),
        }
    }

    /// Click the middle of the zone with exactly this name.
    fn qa_click_zone(&mut self, name: &str) -> bool {
        let Some((x, y, w, h, z)) = self.renderer.as_ref().and_then(|r| r.debug_zones().into_iter().rev().find(|z| z.4 == name)) else { return false };
        eprintln!("SCRIPT   -> {z} at {:.0},{:.0}", x + w * 0.5, y + h * 0.5);
        self.on_cursor_moved(x + w * 0.5, y + h * 0.5);
        self.on_mouse_input(ElementState::Pressed, MouseButton::Left);
        self.on_mouse_input(ElementState::Released, MouseButton::Left);
        true
    }

    /// Nothing modal, no panel but the explorer, one group, no tabs (their
    /// edits dropped without saving), the keyboard in the editor. Vim mode
    /// and the terminal sessions are left as they are.
    fn qa_reset(&mut self) {
        self.menu_bar.close();
        self.palette = None;
        self.tabs.popup = None;
        self.keymap.editor = None;
        self.keymap.pending = None;
        self.jump = None;
        self.search.quick = None;
        self.dbg.edit = None;
        self.tests.ex.focused = false;
        if self.assist.editor.is_some() {
            self.assist_reject();
        }
        self.assist.editor = None;
        self.assist.term = None;
        self.ext.detail = None;
        self.symbols = None;
        self.outline.crumbs = None;
        self.outline.panel.focused = false;
        self.rename_box = None;
        self.code_actions = None;
        if self.term_ui.find.visible {
            self.term_find_close();
        }
        if self.find.visible {
            self.close_find();
        }
        self.tree_edit = None;
        self.chat.threads_ui.history = None;
        self.chat.threads_ui.rename = None;
        self.chat.threads_ui.find = None;
        self.chat.visible = false;
        self.settings_panel.visible = false;
        self.settings_panel.query.clear();
        self.canvas.visible = false;
        self.onb.welcome = false;
        self.onb.sheet = None;
        if self.zen_on() {
            self.leave_zen();
        }
        self.terminal_visible = false;
        self.bottom_tab = BottomTab::Terminal;
        self.completion = None;
        self.hover = None;
        if self.group_count > 1 {
            self.merge_groups();
        }
        for i in (0..self.files.len()).rev() {
            self.files[i].pinned = false;
            self.close_tab(i);
        }
        if self.debug.is_some() {
            self.run_command(crate::commands::Command::DebugStop);
        }
        // Through the toggle: the renderer keeps its own copy of the flag.
        if !self.sidebar_visible {
            self.toggle_sidebar();
        }
        self.sidebar_view = SidebarView::Explorer;
        self.focus_editor();
        self.request_redraw();
        eprintln!("STATE qa-reset: files={} groups={} focus={}", self.files.len(), self.group_count, self.key_focus().name());
    }
}
