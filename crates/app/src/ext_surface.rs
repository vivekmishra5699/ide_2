//! What extensions add to the window itself: activity-bar containers with
//! their side-bar views (trees and webviews), webview panels as editor
//! tabs, buttons in the title bar, and keyboard shortcuts.
//!
//! The extension host decides what exists (it evaluates the manifests'
//! `when` clauses and owns each tree's expansion state) and sends complete
//! snapshots; this module keeps the latest snapshot, draws from it (see
//! `renderer/ext_surface_view.rs`) and reports clicks and visibility back.

use std::collections::HashMap;
use std::path::PathBuf;

use serde_json::{json, Value};
use winit::keyboard::{Key, NamedKey};

use crate::commands::KeyInput;
use crate::ext_ui::{ICON_CELL, ICON_GRID, SURFACE_SLOTS};
use crate::ext_webview::{self, ExtWebviews};
use crate::exthost::KEY;
use crate::{App, OpenFile, SidebarView, ToastKind};

/// An activity-bar entry of an extension.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Container {
    pub id: String,
    pub title: String,
    /// Absolute path of a picture, `$(codicon)`, or empty.
    pub icon: String,
    pub extension: String,
    /// Icon atlas cell of `icon` when it is a picture that could be read.
    pub slot: Option<u16>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ViewInfo {
    pub id: String,
    pub name: String,
    pub container: String,
    pub webview: bool,
    pub extension: String,
    pub visible: bool,
    /// The extension has registered something to show in it.
    pub ready: bool,
}

/// A button of an extension: in the title bar (`editor/title`) or in a
/// view's header (`view/title`, `view` set).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Button {
    pub command: String,
    pub title: String,
    pub icon: String,
    pub slot: Option<u16>,
    pub view: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Keybinding {
    pub key: String,
    pub command: String,
    pub args: Value,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct TreeRow {
    pub handle: u64,
    pub depth: u32,
    pub label: String,
    pub description: String,
    pub tooltip: String,
    pub icon: String,
    pub slot: Option<u16>,
    pub expandable: bool,
    pub expanded: bool,
    pub has_command: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Tree {
    pub title: String,
    pub description: String,
    pub message: String,
    pub rows: Vec<TreeRow>,
    /// First row shown.
    pub scroll: usize,
    pub selected: Option<u64>,
}

/// One `vscode.Webview` of the host.
#[derive(Debug, Clone, Default)]
pub struct WebMeta {
    pub panel: bool,
    /// The view it fills (`panel == false`).
    pub view: String,
    pub view_type: String,
    pub title: String,
    pub extension: String,
    pub html_len: usize,
    pub visible: bool,
    pub active: bool,
}

#[derive(Default)]
pub struct Surface {
    pub containers: Vec<Container>,
    pub views: Vec<ViewInfo>,
    pub title_buttons: Vec<Button>,
    pub view_buttons: Vec<Button>,
    pub keybindings: Vec<Keybinding>,
    pub trees: HashMap<String, Tree>,
    pub web: HashMap<u32, WebMeta>,
    pub webviews: ExtWebviews,
    /// The container the side bar shows while `SidebarView::Extension`.
    pub active_container: Option<String>,
    /// The view chosen in each container (the first visible one otherwise).
    chosen_view: HashMap<String, String>,
    /// The view the host was last told is on screen.
    told_visible: Option<String>,
    /// The webview panel the host was last told is the active tab.
    told_active_panel: Option<u32>,
    /// Pictures already in the icon atlas, by path.
    icon_slots: HashMap<String, Option<u16>>,
    next_slot: u16,
    /// The context keys last sent (`ide2/uiContext`).
    ui_context: Option<Value>,
    /// The webview that has the keyboard.
    pub focused_web: Option<u32>,
    /// First stroke of a two-stroke shortcut, waiting for the second.
    chord: Option<String>,
    /// What the theme was when the webviews last got their variables.
    themed: Option<String>,
}

impl Surface {
    /// The views of `container` that are to be shown, in manifest order.
    pub fn views_of(&self, container: &str) -> Vec<&ViewInfo> {
        self.views.iter().filter(|v| v.container == container && v.visible).collect()
    }

    /// The view `container` is showing.
    pub fn current_view(&self, container: &str) -> Option<&ViewInfo> {
        let views = self.views_of(container);
        let chosen = self.chosen_view.get(container);
        views.iter().find(|v| Some(&v.id) == chosen).or(views.first()).copied()
    }

    /// The container on screen (when the side bar shows an extension's).
    pub fn active(&self) -> Option<&Container> {
        let id = self.active_container.as_ref()?;
        self.containers.iter().find(|c| &c.id == id)
    }

    /// The webview filling view `view`, once the extension has made it.
    pub fn web_of_view(&self, view: &str) -> Option<u32> {
        self.web.iter().find(|(_, m)| !m.panel && m.view == view).map(|(id, _)| *id)
    }

    /// The buttons in the header of `view`.
    pub fn buttons_of(&self, view: &str) -> Vec<(usize, &Button)> {
        self.view_buttons.iter().enumerate().filter(|(_, b)| b.view == view).collect()
    }

    fn take_slot(&mut self) -> u16 {
        let first = (ICON_GRID * ICON_GRID - SURFACE_SLOTS) as u16;
        if self.next_slot < first || self.next_slot as u32 >= ICON_GRID * ICON_GRID {
            self.next_slot = first;
            self.icon_slots.clear();
        }
        let s = self.next_slot;
        self.next_slot += 1;
        s
    }
}

/// `cmd+shift+escape` for a key press, in the order the host normalises
/// shortcuts to (`ctrl+shift+alt+cmd+key`). `None` for a bare modifier.
pub fn stroke(ev: &KeyInput, ctrl: bool, shift: bool, alt: bool, cmd: bool) -> Option<String> {
    let key = match &ev.base {
        Key::Character(s) => {
            let s = s.to_lowercase();
            match s.as_str() {
                " " => "space".to_string(),
                _ => s,
            }
        }
        Key::Named(n) => match n {
            NamedKey::Escape => "escape".into(),
            NamedKey::Enter => "enter".into(),
            NamedKey::Tab => "tab".into(),
            NamedKey::Space => "space".into(),
            NamedKey::Backspace => "backspace".into(),
            NamedKey::Delete => "delete".into(),
            NamedKey::ArrowUp => "up".into(),
            NamedKey::ArrowDown => "down".into(),
            NamedKey::ArrowLeft => "left".into(),
            NamedKey::ArrowRight => "right".into(),
            NamedKey::Home => "home".into(),
            NamedKey::End => "end".into(),
            NamedKey::PageUp => "pageup".into(),
            NamedKey::PageDown => "pagedown".into(),
            NamedKey::F1 => "f1".into(),
            NamedKey::F2 => "f2".into(),
            NamedKey::F3 => "f3".into(),
            NamedKey::F4 => "f4".into(),
            NamedKey::F5 => "f5".into(),
            NamedKey::F6 => "f6".into(),
            NamedKey::F7 => "f7".into(),
            NamedKey::F8 => "f8".into(),
            NamedKey::F9 => "f9".into(),
            NamedKey::F10 => "f10".into(),
            NamedKey::F11 => "f11".into(),
            NamedKey::F12 => "f12".into(),
            _ => return None,
        },
        _ => return None,
    };
    let mut out = String::new();
    for (on, name) in [(ctrl, "ctrl+"), (shift, "shift+"), (alt, "alt+"), (cmd, "cmd+")] {
        if on {
            out.push_str(name);
        }
    }
    out.push_str(&key);
    Some(out)
}

fn text(v: &Value, k: &str) -> String {
    v.get(k).and_then(Value::as_str).unwrap_or("").to_string()
}

impl App {
    fn surface_notify_host(&self, method: &str, params: Value) {
        if let Some(b) = self.lsps.get(KEY) {
            b.notify(method, params);
        }
    }

    /// A picture file as a cell of the icon atlas (rasterized once). SVGs
    /// are drawn as VS Code draws them in the activity bar and in title
    /// bars: as a shape in the text colour, whatever colours the file has.
    fn surface_icon(&mut self, icon: &str) -> Option<u16> {
        if icon.is_empty() || icon.starts_with("$(") {
            return None;
        }
        if let Some(s) = self.host.surface.icon_slots.get(icon) {
            return *s;
        }
        let fg = self.renderer.as_ref().map(|r| r.theme.fg_text).unwrap_or([1.0, 1.0, 1.0, 1.0]);
        let decoded = std::fs::read(icon).ok().and_then(|b| crate::imgdecode::decode_icon(&b, ICON_CELL.min(48)));
        let slot = match decoded {
            Some((w, h, mut rgba)) => {
                if icon.to_ascii_lowercase().ends_with(".svg") {
                    for px in rgba.chunks_exact_mut(4) {
                        let a = px[3] as f32 / 255.0;
                        px[0] = (fg[0] * a * 255.0).round() as u8;
                        px[1] = (fg[1] * a * 255.0).round() as u8;
                        px[2] = (fg[2] * a * 255.0).round() as u8;
                    }
                }
                let slot = self.host.surface.take_slot();
                match self.renderer.as_mut() {
                    Some(r) => {
                        r.ext_icon_upload(slot, w, h, &rgba);
                        Some(slot)
                    }
                    None => None,
                }
            }
            None => None,
        };
        self.host.surface.icon_slots.insert(icon.to_string(), slot);
        slot
    }

    /// A message of the host about the window's extension parts. Returns
    /// false when `method` is not one of them.
    pub(crate) fn surface_notify(&mut self, method: &str, p: &Value) -> bool {
        match method {
            "ide2/contributions" => self.surface_contributions(p),
            "ide2/tree" => {
                let view = text(p, "view");
                let mut rows: Vec<TreeRow> = p["rows"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|r| TreeRow {
                        handle: r["handle"].as_u64().unwrap_or(0),
                        depth: r["depth"].as_u64().unwrap_or(0) as u32,
                        label: text(r, "label"),
                        description: text(r, "description"),
                        tooltip: text(r, "tooltip"),
                        icon: text(r, "icon"),
                        slot: None,
                        expandable: r["expandable"].as_bool().unwrap_or(false),
                        expanded: r["expanded"].as_bool().unwrap_or(false),
                        has_command: r["hasCommand"].as_bool().unwrap_or(false),
                    })
                    .collect();
                for r in rows.iter_mut() {
                    r.slot = self.surface_icon(&r.icon.clone());
                }
                let t = self.host.surface.trees.entry(view).or_default();
                t.title = text(p, "title");
                t.description = text(p, "description");
                t.message = text(p, "message");
                t.scroll = t.scroll.min(rows.len().saturating_sub(1));
                t.rows = rows;
            }
            "ide2/webview/open" => self.surface_webview_open(p),
            "ide2/webview/html" => {
                let id = p["id"].as_u64().unwrap_or(0) as u32;
                let html = p["html"].as_str().unwrap_or("");
                self.host.surface.webviews.set_html(id, html);
                if let Some(m) = self.host.surface.web.get_mut(&id) {
                    m.html_len = html.len();
                }
            }
            "ide2/webview/post" => {
                let id = p["id"].as_u64().unwrap_or(0) as u32;
                self.host.surface.webviews.post(id, &p["message"]);
            }
            "ide2/webview/title" => {
                let id = p["id"].as_u64().unwrap_or(0) as u32;
                let title = text(p, "title");
                if let Some(m) = self.host.surface.web.get_mut(&id) {
                    m.title = title.clone();
                }
                for f in self.files.iter_mut() {
                    if let Some((wid, t)) = f.webview.as_mut() {
                        if *wid == id {
                            *t = title.clone();
                            if !title.trim().is_empty() {
                                f.path = PathBuf::from(format!("/.ide2-webview/{id}/{}", title.replace('/', " ")));
                            }
                        }
                    }
                }
            }
            "ide2/webview/reveal" => {
                let id = p["id"].as_u64().unwrap_or(0) as u32;
                self.surface_reveal(id, !p["preserveFocus"].as_bool().unwrap_or(false));
            }
            "ide2/webview/close" => {
                let id = p["id"].as_u64().unwrap_or(0) as u32;
                // The extension closed it: nothing to report back.
                self.host.surface.web.remove(&id);
                self.host.surface.webviews.close(id);
                if let Some(idx) = self.files.iter().position(|f| f.webview.as_ref().is_some_and(|(w, _)| *w == id)) {
                    self.close_tab(idx);
                }
            }
            "ide2/showView" => {
                let (container, view, action) = (text(p, "container"), text(p, "view"), text(p, "action"));
                if !view.is_empty() {
                    self.surface_show_view(&view);
                } else if !container.is_empty() {
                    if let Some(i) = self.host.surface.containers.iter().position(|c| c.id == container) {
                        self.surface_show_container(i, false);
                    }
                } else {
                    match action.as_str() {
                        "focusSideBar" => {
                            if !self.sidebar_visible {
                                self.toggle_sidebar();
                            }
                        }
                        "focusEditor" => {
                            self.host.surface.webviews.focus_editor();
                            self.host.surface.focused_web = None;
                            self.focus_editor();
                        }
                        "closeSideBar" => {
                            if self.sidebar_visible {
                                self.toggle_sidebar();
                            }
                        }
                        "toggleSideBar" => self.toggle_sidebar(),
                        _ => {}
                    }
                }
            }
            _ => return false,
        }
        true
    }

    fn surface_contributions(&mut self, p: &Value) {
        let list = |k: &str| p[k].as_array().cloned().unwrap_or_default();
        let mut containers: Vec<Container> = list("containers").iter().map(|c| Container { id: text(c, "id"), title: text(c, "title"), icon: text(c, "icon"), extension: text(c, "extension"), slot: None }).collect();
        for c in containers.iter_mut() {
            c.slot = self.surface_icon(&c.icon.clone());
        }
        let views: Vec<ViewInfo> = list("views")
            .iter()
            .map(|v| ViewInfo {
                id: text(v, "id"),
                name: text(v, "name"),
                container: text(v, "container"),
                webview: v["type"].as_str() == Some("webview"),
                extension: text(v, "extension"),
                visible: v["visible"].as_bool().unwrap_or(true),
                ready: v["ready"].as_bool().unwrap_or(false),
            })
            .collect();
        let buttons = |k: &str, this: &mut Self| -> Vec<Button> {
            let mut out: Vec<Button> = list(k).iter().map(|b| Button { command: text(b, "command"), title: text(b, "title"), icon: text(b, "icon"), slot: None, view: text(b, "view") }).collect();
            for b in out.iter_mut() {
                b.slot = this.surface_icon(&b.icon.clone());
            }
            out
        };
        let title_buttons = buttons("titleButtons", self);
        let view_buttons = buttons("viewTitleButtons", self);
        let keybindings: Vec<Keybinding> = list("keybindings").iter().map(|k| Keybinding { key: text(k, "key"), command: text(k, "command"), args: k.get("args").cloned().unwrap_or(Value::Null) }).collect();
        let s = &mut self.host.surface;
        s.containers = containers;
        s.views = views;
        s.title_buttons = title_buttons;
        s.view_buttons = view_buttons;
        s.keybindings = keybindings;
        // The container on screen may be gone (its extension was disabled,
        // or its `when` turned false).
        if self.sidebar_view == SidebarView::Extension && self.host.surface.active().is_none() {
            self.host.surface.active_container = None;
            self.set_sidebar_view(SidebarView::Explorer);
        }
    }

    /// Click on an extension's activity-bar icon. `toggle`: a second click
    /// on the one already open closes the side bar, as for built-in views.
    pub(crate) fn surface_show_container(&mut self, idx: usize, toggle: bool) {
        let Some(c) = self.host.surface.containers.get(idx) else { return };
        let id = c.id.clone();
        let already = self.sidebar_visible && self.sidebar_view == SidebarView::Extension && self.host.surface.active_container.as_deref() == Some(id.as_str());
        if already && toggle {
            self.toggle_sidebar();
            return;
        }
        self.host.surface.active_container = Some(id);
        if !self.sidebar_visible {
            self.toggle_sidebar();
        }
        self.set_sidebar_view(SidebarView::Extension);
    }

    /// Bring view `view` on screen (an extension asked, or a test did).
    pub(crate) fn surface_show_view(&mut self, view: &str) {
        let Some(v) = self.host.surface.views.iter().find(|v| v.id == view).cloned() else { return };
        self.host.surface.chosen_view.insert(v.container.clone(), v.id.clone());
        if let Some(i) = self.host.surface.containers.iter().position(|c| c.id == v.container) {
            self.surface_show_container(i, false);
        }
        if let Some(id) = self.host.surface.web_of_view(view) {
            self.host.surface.webviews.focus(id);
        }
    }

    /// Click on one of the view names at the top of a container.
    pub(crate) fn surface_pick_view(&mut self, idx: usize) {
        let Some(c) = self.host.surface.active_container.clone() else { return };
        let Some(id) = self.host.surface.views_of(&c).get(idx).map(|v| v.id.clone()) else { return };
        self.host.surface.chosen_view.insert(c, id);
        self.request_redraw();
    }

    fn surface_current_view_id(&self) -> Option<String> {
        if !self.sidebar_visible || self.sidebar_view != SidebarView::Extension {
            return None;
        }
        let c = self.host.surface.active()?;
        self.host.surface.current_view(&c.id).map(|v| v.id.clone())
    }

    /// Click on row `row` of the tree on screen. `twistie`: on its arrow.
    pub(crate) fn surface_tree_click(&mut self, row: usize, twistie: bool) {
        let Some(view) = self.surface_current_view_id() else { return };
        let Some(t) = self.host.surface.trees.get_mut(&view) else { return };
        let Some(r) = t.rows.get(row) else { return };
        let handle = r.handle;
        t.selected = Some(handle);
        let method = if twistie && r.expandable { "ide2/treeToggle" } else { "ide2/treeClick" };
        self.surface_notify_host(method, json!({ "view": view, "handle": handle }));
        self.request_redraw();
    }

    /// Wheel over the tree on screen.
    pub(crate) fn surface_tree_scroll(&mut self, rows: i32) {
        let Some(view) = self.surface_current_view_id() else { return };
        if let Some(t) = self.host.surface.trees.get_mut(&view) {
            let max = t.rows.len().saturating_sub(1) as i32;
            t.scroll = (t.scroll as i32 + rows).clamp(0, max.max(0)) as usize;
            self.request_redraw();
        }
    }

    /// Click on a title-bar button (`view == false`) or a view-header one.
    pub(crate) fn surface_button(&mut self, idx: usize, view: bool) {
        let list = if view { &self.host.surface.view_buttons } else { &self.host.surface.title_buttons };
        let Some(b) = list.get(idx) else { return };
        let command = b.command.clone();
        self.host_run_command(&command, json!([]));
    }

    /// A key press that is an extension's shortcut runs its command.
    /// Returns true when the press was used.
    pub(crate) fn surface_key(&mut self, ev: &KeyInput) -> bool {
        if self.host.surface.keybindings.is_empty() || !self.lsps.contains_key(KEY) {
            return false;
        }
        let m = self.modifiers;
        let (ctrl, shift, alt, cmd) = (m.control_key(), m.shift_key(), m.alt_key(), m.super_key());
        let Some(s) = stroke(ev, ctrl, shift, alt, cmd) else { return false };
        let pending = self.host.surface.chord.take();
        let full = match &pending {
            Some(first) => format!("{first} {s}"),
            None => s.clone(),
        };
        // Plain typing is never a shortcut here: a modifier (or a function
        // key) is needed, so no extension can swallow letters.
        let is_function = matches!(&ev.base, Key::Named(n) if matches!(n, NamedKey::F1 | NamedKey::F2 | NamedKey::F3 | NamedKey::F4 | NamedKey::F5 | NamedKey::F6 | NamedKey::F7 | NamedKey::F8 | NamedKey::F9 | NamedKey::F10 | NamedKey::F11 | NamedKey::F12));
        if pending.is_none() && !(ctrl || alt || cmd || is_function) {
            return false;
        }
        // (The user's keybindings.json may remove one: `-command`, `keymap.rs`.)
        if let Some(k) = self.host.surface.keybindings.iter().rev().find(|k| k.key == full && !crate::keymap::ext_removed(&k.key, &k.command)).cloned() {
            let args = match k.args {
                Value::Null => json!([]),
                other => json!([other]),
            };
            self.host_run_command(&k.command, args);
            return true;
        }
        if pending.is_none() {
            let prefix = format!("{s} ");
            if self.host.surface.keybindings.iter().any(|k| k.key.starts_with(&prefix)) {
                self.host.surface.chord = Some(s);
                return true;
            }
        }
        false
    }

    fn surface_webview_open(&mut self, p: &Value) {
        let id = p["id"].as_u64().unwrap_or(0) as u32;
        let panel = p["kind"].as_str() == Some("panel");
        let title = text(p, "title");
        let mut roots: Vec<PathBuf> = p["localResourceRoots"].as_array().into_iter().flatten().filter_map(|r| r.as_str().map(PathBuf::from)).collect();
        let dir = text(p, "extensionDir");
        if !dir.is_empty() {
            roots.push(PathBuf::from(dir));
        }
        let th = self.renderer.as_ref().map(|r| r.theme).unwrap_or_else(|| crate::theme::Theme::from_name(&self.user_settings.theme));
        let vars = ext_webview::theme_vars(&th, &self.user_settings.ui_font_family, &self.user_settings.editor_font_family, self.user_settings.font_size);
        let background = if panel { th.bg_editor } else { th.bg_sidebar };
        let Some(window) = self.window.clone() else { return };
        if let Err(e) = self.host.surface.webviews.open(&window, &self.proxy, id, roots, &vars, !th.is_light, background) {
            self.toast(ToastKind::Error, format!("Could not create a web view for {title}: {e}"));
            return;
        }
        self.host.surface.themed = Some(self.user_settings.theme.clone());
        self.host.surface.web.insert(id, WebMeta { panel, view: text(p, "view"), view_type: text(p, "viewType"), title: title.clone(), extension: text(p, "extension"), ..WebMeta::default() });
        if panel {
            let buffer = self.next_buffer_id;
            self.next_buffer_id += 1;
            // The tab strip names tabs by their path's last part.
            let name: String = title.chars().map(|c| if c == '/' || c == '\\' { ' ' } else { c }).collect();
            let mut f = OpenFile::new(PathBuf::from(format!("/.ide2-webview/{id}/{}", if name.trim().is_empty() { "Webview" } else { name.trim() })), String::new(), buffer);
            f.webview = Some((id, title));
            f.group = self.focused_group();
            self.files.push(f);
            if !p["preserveFocus"].as_bool().unwrap_or(false) {
                self.active_idx = self.files.len() - 1;
                self.dismiss_overlays();
                self.on_active_file_changed();
            }
        }
        self.request_redraw();
    }

    fn surface_reveal(&mut self, id: u32, focus: bool) {
        let Some(m) = self.host.surface.web.get(&id).cloned() else { return };
        if m.panel {
            if let Some(idx) = self.files.iter().position(|f| f.webview.as_ref().is_some_and(|(w, _)| *w == id)) {
                self.switch_tab(idx);
            }
        } else {
            self.surface_show_view(&m.view);
        }
        if focus {
            self.host.surface.webviews.focus(id);
        }
        self.request_redraw();
    }

    /// The user closed a webview panel's tab.
    pub(crate) fn surface_tab_closed(&mut self, id: u32) {
        self.host.surface.webviews.close(id);
        if self.host.surface.web.remove(&id).is_some() {
            self.surface_notify_host("ide2/webview/closed", json!({ "id": id }));
        }
        if self.host.surface.focused_web == Some(id) {
            self.host.surface.focused_web = None;
        }
    }

    /// Something a webview page sent (`window.ipc.postMessage`).
    pub(crate) fn surface_on_ipc(&mut self, id: u32, body: &str) {
        let Some((kind, data)) = ext_webview::parse_ipc(body) else { return };
        match kind.as_str() {
            "message" => self.surface_notify_host("ide2/webview/message", json!({ "id": id, "message": data })),
            "focus" => {
                let on = data.as_bool().unwrap_or(false);
                if on {
                    self.host.surface.focused_web = Some(id);
                } else if self.host.surface.focused_web == Some(id) {
                    self.host.surface.focused_web = None;
                }
                self.request_redraw();
            }
            "link" => {
                let url = data.as_str().unwrap_or("");
                if let Some(rest) = url.strip_prefix("command:") {
                    let (command, query) = rest.split_once('?').unwrap_or((rest, ""));
                    let args = serde_json::from_str::<Value>(&crate::ext_webview::percent_decode(query)).unwrap_or(json!([]));
                    let args = if args.is_array() { args } else { json!([args]) };
                    self.host_run_command(command, args);
                } else if url.starts_with("http://") || url.starts_with("https://") || url.starts_with("mailto:") {
                    if !crate::external_suppressed(format!("open {url}")) {
                        let _ = std::process::Command::new("open").arg(url).spawn();
                    }
                }
            }
            "error" => tracing::warn!("webview {id}: {}", data.as_str().unwrap_or("")),
            "probe" => eprintln!("STATE surface-probe {id} {}", data),
            _ => {}
        }
    }

    /// Every frame, before drawing: tell the host which view is on screen
    /// and what has the keyboard (its `when` clauses depend on both).
    pub(crate) fn surface_tick(&mut self) {
        if !self.lsps.contains_key(KEY) {
            return;
        }
        let now = self.surface_current_view_id();
        if now != self.host.surface.told_visible {
            if let Some(old) = self.host.surface.told_visible.take() {
                self.surface_notify_host("ide2/viewVisible", json!({ "view": old, "visible": false }));
            }
            if let Some(new) = &now {
                self.surface_notify_host("ide2/viewVisible", json!({ "view": new, "visible": true }));
            }
            self.host.surface.told_visible = now.clone();
        }
        let in_web = self.host.surface.focused_web.is_some();
        let overlay = self.palette.is_some() || self.settings_panel.visible;
        let editor_text = !in_web && !overlay && !self.terminal_focused && !self.search_focused && !self.git_panel.focused && !self.ext.focused && self.active_file().is_doc();
        let side_web = self.host.surface.focused_web.and_then(|id| self.host.surface.web.get(&id)).filter(|m| !m.panel).map(|m| m.view.clone());
        let keys = json!({
            "editorTextFocus": editor_text,
            "editorFocus": editor_text,
            "textInputFocus": editor_text,
            "inputFocus": editor_text || in_web,
            "editorIsOpen": !self.files.is_empty(),
            "sideBarVisible": self.sidebar_visible,
            "sideBarFocus": side_web.is_some(),
            "focusedView": side_web.unwrap_or_default(),
            "panelFocus": self.terminal_focused,
            "terminalFocus": self.terminal_focused,
            "activeViewlet": match (&self.sidebar_view, &now) {
                (SidebarView::Extension, _) => format!("workbench.view.extension.{}", self.host.surface.active_container.clone().unwrap_or_default()),
                (SidebarView::Explorer, _) => "workbench.view.explorer".to_string(),
                (SidebarView::Search, _) => "workbench.view.search".to_string(),
                (SidebarView::SourceControl, _) => "workbench.view.scm".to_string(),
                (SidebarView::Debug, _) => "workbench.view.debug".to_string(),
                (SidebarView::Tests, _) => "workbench.view.testing".to_string(),
                (SidebarView::Extensions, _) => "workbench.view.extensions".to_string(),
                (SidebarView::Outline, _) => "outline".to_string(),
            },
        });
        if self.host.surface.ui_context.as_ref() != Some(&keys) {
            self.surface_notify_host("ide2/uiContext", json!({ "keys": keys }));
            self.host.surface.ui_context = Some(keys);
        }
        // A theme change reaches the pages too.
        if !self.host.surface.web.is_empty() && self.host.surface.themed.as_deref() != Some(self.user_settings.theme.as_str()) {
            let th = self.renderer.as_ref().map(|r| r.theme).unwrap_or_else(|| crate::theme::Theme::from_name(&self.user_settings.theme));
            let vars = ext_webview::theme_vars(&th, &self.user_settings.ui_font_family, &self.user_settings.editor_font_family, self.user_settings.font_size);
            self.host.surface.webviews.set_theme(&vars, !th.is_light);
            self.host.surface.themed = Some(self.user_settings.theme.clone());
        }
    }

    /// Every frame, after drawing: put each web view over the area drawn
    /// for it (none while a menu or a modal would sit under one), and tell
    /// the host what became visible or active.
    pub(crate) fn surface_sync_webviews(&mut self, modal: bool) {
        if self.host.surface.web.is_empty() {
            return;
        }
        let (rects, scale) = match self.renderer.as_ref() {
            Some(r) if !modal => (r.ext_webview_rects.clone(), r.scale),
            Some(r) => (Vec::new(), r.scale),
            None => return,
        };
        let changed = self.host.surface.webviews.sync(&rects, scale);
        let active_panel = if self.files.is_empty() { None } else { self.active_file().webview.as_ref().map(|(id, _)| *id) };
        let mut tell: Vec<u32> = changed.iter().map(|(id, _)| *id).collect();
        if active_panel != self.host.surface.told_active_panel {
            tell.extend(self.host.surface.told_active_panel.take());
            tell.extend(active_panel);
            self.host.surface.told_active_panel = active_panel;
        }
        tell.sort_unstable();
        tell.dedup();
        for id in tell {
            let visible = rects.iter().any(|(i, _)| *i == id) || (modal && changed.iter().all(|(i, _)| *i != id) && self.host.surface.web.get(&id).is_some_and(|m| m.visible));
            let Some(m) = self.host.surface.web.get_mut(&id) else { continue };
            let active = if m.panel { active_panel == Some(id) } else { visible };
            // A modal only covers the page for a moment: the extension is
            // not told its view went away and came back.
            if modal && !visible && m.visible {
                continue;
            }
            if m.visible != visible || m.active != active {
                m.visible = visible;
                m.active = active;
                self.surface_notify_host("ide2/webview/state", json!({ "id": id, "visible": visible, "active": active }));
            }
        }
    }

    /// The host stopped: its webviews and their tabs go with it.
    pub(crate) fn surface_reset(&mut self) {
        self.host.surface.webviews.clear();
        let mut i = 0;
        while i < self.files.len() {
            if self.files[i].webview.is_some() && self.files.len() > 1 {
                self.files[i].webview = None;
                self.close_tab(i);
            } else {
                i += 1;
            }
        }
        if self.sidebar_view == SidebarView::Extension {
            self.set_sidebar_view(SidebarView::Explorer);
        }
    }

    /// Test hooks: `surface:container:N`, `surface:view:ID`,
    /// `surface:row:N`, `surface:twistie:N`, `surface:button:N`,
    /// `surface:viewbutton:N`, `surface:probe:ID` (prints the page's text),
    /// `surface:eval:ID:JS`.
    pub(crate) fn surface_test_hook(&mut self, rest: &str) {
        let (verb, arg) = rest.split_once(':').unwrap_or((rest, ""));
        let n = arg.parse::<usize>().unwrap_or(0);
        match verb {
            "container" => self.surface_show_container(n, false),
            "view" => self.surface_show_view(arg),
            "row" => self.surface_tree_click(n, false),
            "twistie" => self.surface_tree_click(n, true),
            "button" => self.surface_button(n, false),
            "viewbutton" => self.surface_button(n, true),
            "probe" => {
                let js = "window.ipc.postMessage(JSON.stringify({t:'probe', d: {title: document.title, text: (document.body ? document.body.innerText : '').replace(/\\s+/g, ' ').slice(0, 400), bg: getComputedStyle(document.documentElement).backgroundColor, cls: document.body ? document.body.className : '', api: typeof acquireVsCodeApi, nodes: document.querySelectorAll('*').length}}))";
                self.host.surface.webviews.post_script(n as u32, js);
            }
            "snap" => {
                // `surface:snap:ID:PATH`: a picture of the webview's page.
                let (id, path) = arg.split_once(':').unwrap_or((arg, ""));
                self.host.surface.webviews.snapshot(id.parse().unwrap_or(0), PathBuf::from(path));
            }
            "channel" => {
                // Print the end of an output channel (`surface:channel:NAME`).
                if let Some(c) = self.host.channels.iter().find(|c| c.name == arg) {
                    let start = c.text.len().saturating_sub(200_000);
                    let start = (start..c.text.len()).find(|i| c.text.is_char_boundary(*i)).unwrap_or(0);
                    for line in c.text[start..].lines() {
                        eprintln!("CHANNEL {line}");
                    }
                }
            }
            "run" => {
                // Run an extension's command (`surface:run:COMMAND_ID`).
                self.host_run_command(arg, serde_json::json!([]));
            }
            "eval" => {
                let (id, js) = arg.split_once(':').unwrap_or((arg, ""));
                self.host.surface.webviews.post_script(id.parse().unwrap_or(0), js);
            }
            _ => eprintln!("SCRIPT ! unknown surface hook {rest:?}"),
        }
    }

    /// Lines for the status dump (tests).
    pub(crate) fn surface_state_lines(&self) -> Vec<String> {
        let s = &self.host.surface;
        let mut out = Vec::new();
        out.push(format!(
            "STATE surface containers=[{}] active={:?} view={:?} buttons=[{}] keys={} webviews={}",
            s.containers.iter().map(|c| format!("{}:{:?}:icon={}", c.id, c.title, if c.slot.is_some() { "picture" } else if c.icon.is_empty() { "none" } else { "name" })).collect::<Vec<_>>().join(", "),
            s.active_container,
            self.surface_current_view_id(),
            s.title_buttons.iter().map(|b| format!("{}:{:?}", b.command, b.title)).collect::<Vec<_>>().join(", "),
            s.keybindings.len(),
            s.webviews.len(),
        ));
        for v in &s.views {
            out.push(format!("STATE surface-view {} {:?} in={} type={} visible={} ready={}", v.id, v.name, v.container, if v.webview { "webview" } else { "tree" }, v.visible, v.ready));
        }
        for b in &s.view_buttons {
            out.push(format!("STATE surface-viewbutton {} {} {:?}", b.view, b.command, b.title));
        }
        for k in s.keybindings.iter().take(12) {
            out.push(format!("STATE surface-key {} -> {}", k.key, k.command));
        }
        let mut trees: Vec<(&String, &Tree)> = s.trees.iter().collect();
        trees.sort_by_key(|(k, _)| k.as_str());
        for (id, t) in trees {
            out.push(format!(
                "STATE surface-tree {id} rows={} message={:?} [{}]",
                t.rows.len(),
                t.message,
                t.rows.iter().take(12).map(|r| format!("{}{}{}{}", "  ".repeat(r.depth as usize), if r.expandable { if r.expanded { "v " } else { "> " } } else { "" }, r.label, if r.description.is_empty() { String::new() } else { format!(" ({})", r.description) })).collect::<Vec<_>>().join(" | ")
            ));
        }
        let mut webs: Vec<(&u32, &WebMeta)> = s.web.iter().collect();
        webs.sort_by_key(|(k, _)| **k);
        for (id, m) in webs {
            out.push(format!("STATE surface-webview {id} {} view={:?} type={:?} title={:?} html={} visible={} active={}", if m.panel { "panel" } else { "view" }, m.view, m.view_type, m.title, m.html_len, m.visible, m.active));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use winit::event::ElementState;

    fn press(base: Key) -> KeyInput {
        KeyInput { logical_key: base.clone(), text: None, state: ElementState::Pressed, base }
    }

    #[test]
    fn key_presses_are_named_the_way_the_host_normalises_shortcuts() {
        assert_eq!(stroke(&press(Key::Named(NamedKey::Escape)), false, true, false, true).as_deref(), Some("shift+cmd+escape"));
        assert_eq!(stroke(&press(Key::Character("K".into())), true, false, true, true).as_deref(), Some("ctrl+alt+cmd+k"));
        assert_eq!(stroke(&press(Key::Character(" ".into())), true, false, false, false).as_deref(), Some("ctrl+space"));
        assert_eq!(stroke(&press(Key::Named(NamedKey::F5)), false, false, false, false).as_deref(), Some("f5"));
        assert_eq!(stroke(&press(Key::Named(NamedKey::Shift)), false, true, false, false), None);
    }

    #[test]
    fn a_container_shows_its_chosen_view_or_the_first_visible_one() {
        let mut s = Surface::default();
        let view = |id: &str, visible: bool| ViewInfo { id: id.into(), name: id.into(), container: "c".into(), visible, ..ViewInfo::default() };
        s.views = vec![view("hidden", false), view("a", true), view("b", true)];
        assert_eq!(s.current_view("c").map(|v| v.id.as_str()), Some("a"));
        s.chosen_view.insert("c".into(), "b".into());
        assert_eq!(s.current_view("c").map(|v| v.id.as_str()), Some("b"));
        s.chosen_view.insert("c".into(), "hidden".into());
        assert_eq!(s.current_view("c").map(|v| v.id.as_str()), Some("a"));
        assert!(s.current_view("other").is_none());
        // Icon cells come from the block kept for the window's own icons.
        let first = (ICON_GRID * ICON_GRID - SURFACE_SLOTS) as u16;
        assert_eq!(s.take_slot(), first);
        assert_eq!(s.take_slot(), first + 1);
    }
}
