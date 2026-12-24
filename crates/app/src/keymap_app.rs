//! The app's side of the keymap (`keymap.rs`): the context it reports for
//! `when` clauses, the step at the top of `handle_key` (chords, context
//! bindings), the actions of context bindings, loading and live reload of
//! `keybindings.json`, Import from VS Code, troubleshooting, and the test
//! hooks.

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use winit::event::ElementState;
use winit::event_loop::EventLoopProxy;
use winit::keyboard::NamedKey;

use crate::commands::{Command, KeyId, KeyInput};
use crate::keymap::{self, Binding, First, Focus, KeyContext, Target, Widget};
use crate::keymap_file;
use crate::{App, BottomTab, CtxAction, SidebarView, ToastKind, UserEvent};

/// Watches the config folder for edits of `keybindings.json` made outside
/// the app and sends `UserEvent::KeybindingsFileChanged` once they settle.
pub struct KeysWatcher {
    _watcher: notify::RecommendedWatcher,
}

impl KeysWatcher {
    pub fn start(proxy: EventLoopProxy<UserEvent>, file: &Path) -> Option<Self> {
        use notify::{RecursiveMode, Watcher};
        let dir = file.parent()?.to_path_buf();
        let name = file.file_name()?.to_os_string();
        let _ = std::fs::create_dir_all(&dir);
        let (tx, rx) = mpsc::channel::<notify::Result<notify::Event>>();
        let mut watcher = notify::recommended_watcher(tx).ok()?;
        watcher.watch(&dir, RecursiveMode::NonRecursive).ok()?;
        let ours = move |ev: &notify::Result<notify::Event>| ev.as_ref().is_ok_and(|e| !matches!(e.kind, notify::EventKind::Access(_)) && e.paths.iter().any(|p| p.file_name() == Some(name.as_os_str())));
        std::thread::Builder::new()
            .name("ide2-keys-watch".into())
            .spawn(move || {
                while let Ok(ev) = rx.recv() {
                    if !ours(&ev) {
                        continue;
                    }
                    let until = Instant::now() + Duration::from_millis(600);
                    while Instant::now() < until && rx.recv_timeout(Duration::from_millis(150)).is_ok() {}
                    if proxy.send_event(UserEvent::KeybindingsFileChanged).is_err() {
                        break;
                    }
                }
            })
            .ok()?;
        Some(Self { _watcher: watcher })
    }
}

fn vscode_keybindings_file() -> PathBuf {
    if crate::background_launch() {
        if let Some(p) = std::env::var_os("IDE2_VSCODE_KEYBINDINGS").filter(|v| !v.is_empty()) {
            return PathBuf::from(p);
        }
    }
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    if cfg!(target_os = "macos") {
        home.join("Library/Application Support/Code/User/keybindings.json")
    } else {
        home.join(".config/Code/User/keybindings.json")
    }
}

/// How an import of another editor's shortcuts went.
#[derive(Clone, Debug, Default)]
pub struct ImportedKeys {
    pub applied: usize,
    pub already: usize,
    /// Commands (or keys) that mean nothing here.
    pub unknown: Vec<String>,
}

impl App {
    /// What has the keyboard, asked in the order `handle_key` asks.
    pub(crate) fn key_focus(&self) -> Focus {
        if self.menu_bar.open.is_some() {
            return Focus::Menu;
        }
        if self.palette.is_some() {
            return Focus::Palette;
        }
        if self.tabs.popup.is_some() {
            return Focus::Popup;
        }
        if self.onb.sheet.is_some() {
            return Focus::Sheet;
        }
        if self.keymap.editor.is_some() {
            return Focus::KeymapEditor;
        }
        if self.search.quick.is_some() {
            return Focus::QuickFinder;
        }
        if self.dbg.edit.is_some() {
            return Focus::DebugField;
        }
        if self.tests.ex.focused && self.sidebar_visible && self.sidebar_view == SidebarView::Tests {
            return Focus::TestFilter;
        }
        if self.problems_filter.focused && self.terminal_visible && self.bottom_tab == crate::BottomTab::Problems {
            return Focus::ProblemsFilter;
        }
        // The inline assistant's field (`assist_key`).
        let active_buf = self.files.get(self.active_idx).map(|f| f.editor.buffer.id.0);
        if (self.assist.term.is_some() && self.terminal_focused)
            || self.assist.editor.as_ref().is_some_and(|s| s.focused && Some(s.buffer_id) == active_buf && !self.chat.focused && !self.terminal_focused && self.palette.is_none())
        {
            return Focus::AssistField;
        }
        if self.ext.detail.is_some() {
            return Focus::ExtDetail;
        }
        if self.sidebar_visible && self.sidebar_view == SidebarView::Extensions && self.ext.focused && !self.chat.focused && !self.terminal_focused && !self.settings_panel.visible {
            return Focus::ExtSearch;
        }
        if self.sidebar_visible && self.sidebar_view == SidebarView::Search && self.search_focused && !self.settings_panel.visible {
            return if self.search.ssr.active { Focus::Structural } else { Focus::SearchView };
        }
        if self.sidebar_visible && self.sidebar_view == SidebarView::SourceControl && self.git_panel.focused {
            return Focus::GitPanel;
        }
        if self.symbols.is_some() {
            return Focus::Symbols;
        }
        // `outline_key`: the breadcrumb drop-down, the Outline view.
        if self.outline.crumbs.is_some() {
            return Focus::Crumbs;
        }
        if self.outline.panel.focused && self.outline_panel_shown() {
            return Focus::Outline;
        }
        if self.rename_box.is_some() {
            return Focus::Rename;
        }
        if self.browser.visible && (self.browser.url_focused || self.browser.repl_focused || self.browser.filter_focused) {
            return Focus::BrowserField;
        }
        if self.code_actions.is_some() {
            return Focus::CodeActions;
        }
        if self.term_find_wants_keys() {
            return Focus::TermFind;
        }
        if self.find.visible && !self.find_lost_keyboard() {
            return Focus::FindBar;
        }
        if self.tree_edit.is_some() {
            return Focus::TreeEdit;
        }
        if self.explorer_focused && self.sidebar_visible && self.sidebar_view == SidebarView::Explorer {
            return Focus::Explorer;
        }
        if self.chat.visible && self.chat.focused {
            // `threads_key`: History and a rename field come first.
            if self.chat.threads_ui.history.is_some() {
                return Focus::ChatHistory;
            }
            if self.chat.threads_ui.rename.is_some() {
                return Focus::ChatRename;
            }
            return Focus::Chat;
        }
        if self.terminal_visible && self.terminal_focused && self.bottom_tab == BottomTab::DebugConsole {
            return Focus::DebugConsole;
        }
        if self.terminal_visible && self.terminal_focused && self.bottom_tab == BottomTab::Terminal && self.term().is_some() {
            return Focus::Terminal;
        }
        if self.settings_panel.visible {
            return Focus::Settings;
        }
        if self.canvas.visible {
            return Focus::Canvas;
        }
        if self.onb.welcome {
            return Focus::Welcome;
        }
        if self.files.get(self.active_idx).is_some_and(|f| f.image.is_some()) {
            return Focus::Image;
        }
        Focus::Editor
    }

    /// The context `when` clauses are evaluated in.
    pub(crate) fn key_context(&self) -> KeyContext {
        let focus = self.key_focus();
        let f = self.files.get(self.active_idx);
        let path = f.map(|f| f.path.clone()).unwrap_or_default();
        KeyContext {
            focus,
            editor_text: focus == Focus::Editor && f.is_some_and(|f| f.is_doc()),
            has_selection: f.is_some_and(|f| !f.editor.buffer.selections.primary().is_empty()),
            multi_cursor: f.is_some_and(|f| f.editor.has_multiple_cursors()),
            readonly: f.is_some_and(|f| f.is_view()),
            lang: f.and_then(|_| crate::settings_layers::language_ids(&path).first().map(|s| s.to_string())).unwrap_or_default(),
            ext: path.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default(),
            filename: path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(),
            find_visible: self.find.visible,
            debug: match self.debug.as_ref().map(|d| d.state) {
                Some(crate::dap::DebugState::Stopped) => "stopped",
                Some(crate::dap::DebugState::Running | crate::dap::DebugState::Launching) => "running",
                _ => "inactive",
            },
            chat_visible: self.chat.visible,
            approval_pending: self.chat.visible && self.chat_pending_ask().is_some(),
            chat_find_visible: self.chat.threads_ui.find.is_some(),
            project_diff: f.is_some_and(|f| f.diff.is_some() && self.diff_tabs.is_project_diff(f.editor.buffer.id.0)),
            suggest: self.completion.is_some(),
            vim: match self.vim.as_ref().map(|v| v.mode) {
                None => "",
                Some(ide_editor::vim::Mode::Normal) => "normal",
                Some(ide_editor::vim::Mode::Insert) => "insert",
                Some(ide_editor::vim::Mode::Replace) => "replace",
                Some(_) => "visual",
            },
            diff: f.is_some_and(|f| f.diff.is_some()),
            sidebar_visible: self.sidebar_visible,
            viewlet: match self.sidebar_view {
                SidebarView::Explorer => "workbench.view.explorer",
                SidebarView::Search => "workbench.view.search",
                SidebarView::SourceControl => "workbench.view.scm",
                SidebarView::Debug => "workbench.view.debug",
                SidebarView::Extensions => "workbench.view.extensions",
                SidebarView::Extension => "workbench.view.extension",
                SidebarView::Tests => "workbench.view.testing",
                SidebarView::Outline => "outline",
            },
            panel_visible: self.terminal_visible,
            term_find_visible: self.term_ui.find.visible,
            terminals: self.terminals.len(),
            editor_open: !self.files.is_empty(),
            groups: self.group_count,
        }
    }

    /// The keymap's step at the top of `handle_key`: the second stroke of
    /// a chord, the first one, and bindings with a `when` of their own (or
    /// whose target is not an app command). Returns true when the key was
    /// used; otherwise the focus chain goes on (and its `commands::lookup`
    /// sees the same context).
    pub(crate) fn keymap_key(&mut self, ev: &KeyInput) -> bool {
        if ev.state != ElementState::Pressed {
            return false;
        }
        if self.onb.sheet.is_some() && self.palette.is_none() && self.menu_bar.open.is_none() && self.tabs.popup.is_none() {
            return self.onb_sheet_key(ev);
        }
        if self.keymap.editor.is_some() && self.palette.is_none() && self.menu_bar.open.is_none() {
            return self.keymap_editor_key(ev);
        }
        let Some(stroke) = keymap::stroke_of(ev, self.modifiers) else { return false };
        // Plain typing (no chord waiting) is never a binding: no context to
        // work out, and `commands::lookup` asks none for it either.
        if self.keymap.pending.is_none() && stroke.mods == 0 && matches!(stroke.key, KeyId::Char(_)) && !self.keymap.troubleshoot {
            return false;
        }
        let ctx = self.key_context();
        keymap::set_context(ctx.clone());
        if let Some((first, until)) = self.keymap.pending.take() {
            self.keymap_chord_message(None);
            if Instant::now() <= until && !ctx.focus.modal() {
                let shown = format!("({}, {})", keymap::keys_display((first, None)), keymap::keys_display((stroke, None)));
                if stroke.key == KeyId::Named(NamedKey::Escape) && stroke.mods == 0 {
                    self.keymap_trace(&ctx, &shown, "chord cancelled");
                    return true;
                }
                match keymap::resolve_second(first, stroke, &ctx) {
                    // An editing chord (⌘K ⌘C…) from a field or a panel: not
                    // the editor's keyboard, so not a command here.
                    Some(b) if !editor_has_keys(&ctx, &b) => {
                        self.keymap_trace(&ctx, &shown, &format!("{} — not run: the editor does not have the keyboard", binding_note(&b)));
                        self.vim_message = Some((format!("The key combination {shown} is not a command."), Instant::now() + Duration::from_secs(3)));
                        self.request_redraw();
                    }
                    Some(b) => {
                        self.keymap_trace(&ctx, &shown, &binding_note(&b));
                        self.keymap_run(&b);
                    }
                    None => {
                        self.keymap_trace(&ctx, &shown, "no command");
                        self.vim_message = Some((format!("The key combination {shown} is not a command."), Instant::now() + Duration::from_secs(3)));
                        self.request_redraw();
                    }
                }
                return true;
            }
        }
        if ctx.focus.modal() {
            return false;
        }
        // Plain typing is never a binding.
        if stroke.mods == 0 && matches!(stroke.key, KeyId::Char(_)) {
            return false;
        }
        let shown = keymap::keys_display((stroke, None));
        match keymap::resolve_first(stroke, &ctx) {
            (First::Prefix, _) => {
                let until = Instant::now() + keymap::CHORD_TIMEOUT;
                self.keymap.pending = Some((stroke, until));
                self.keymap_trace(&ctx, &shown, "chord started");
                self.keymap_chord_message(Some((format!("({shown}) was pressed. Waiting for second key of chord…"), until)));
                true
            }
            (First::Single(_), Some(b)) if (b.when.is_some() || !matches!(b.target, Target::Cmd(_))) && editor_has_keys(&ctx, &b) => {
                self.keymap_trace(&ctx, &shown, &binding_note(&b));
                self.keymap_run(&b)
            }
            (First::Single(_), Some(b)) => {
                // Left to the focus chain, which finds the same binding.
                self.keymap_trace(&ctx, &shown, &format!("{} (via the focus chain)", binding_note(&b)));
                false
            }
            _ => {
                self.keymap_trace(&ctx, &shown, "nothing bound");
                false
            }
        }
    }

    /// A click ends a waiting chord: the next key is meant for what was
    /// clicked (the terminal, a field), not as the chord's second stroke.
    pub(crate) fn keymap_cancel_chord(&mut self) {
        if self.keymap.pending.take().is_some() {
            self.keymap_chord_message(None);
        }
    }

    /// The status-bar line of a pending chord (`None`: take it away).
    fn keymap_chord_message(&mut self, msg: Option<(String, Instant)>) {
        if let Some(old) = self.keymap.chord_msg.take() {
            if self.vim_message.as_ref().is_some_and(|(m, _)| *m == old) {
                self.vim_message = None;
            }
        }
        if let Some((m, until)) = msg {
            self.keymap.chord_msg = Some(m.clone());
            self.vim_message = Some((m, until));
        }
        self.request_redraw();
    }

    fn keymap_trace(&mut self, ctx: &KeyContext, key: &str, what: &str) {
        if !self.keymap.troubleshoot {
            return;
        }
        let line = format!("{key} → {what} | {}", ctx.summary());
        tracing::info!("keybindings: {line}");
        eprintln!("KEYMAP {line}");
        self.keymap.trace.push(line);
        if self.keymap.trace.len() > 40 {
            self.keymap.trace.remove(0);
        }
    }

    /// Run what a binding names. False when its action did not apply (the
    /// key then goes on down the focus chain).
    fn keymap_run(&mut self, b: &Binding) -> bool {
        match &b.target {
            Target::Cmd(c) => {
                if self.key_focus() == Focus::Editor {
                    self.completion = None;
                    self.hover = None;
                }
                self.run_command(*c);
                true
            }
            Target::Widget(w) => self.keymap_widget(*w),
            Target::Ext(cmd) => {
                let args = match &b.args {
                    None | Some(serde_json::Value::Null) => serde_json::json!([]),
                    Some(a) => serde_json::json!([a]),
                };
                self.host_run_command(cmd, args);
                true
            }
        }
    }

    /// The actions of context bindings (what used to be `handle_key`
    /// branches).
    pub(crate) fn keymap_widget(&mut self, w: Widget) -> bool {
        use Widget::*;
        match w {
            ChatAllowOnce | ChatAllowAlways | ChatDeny => {
                let Some(slot) = self.chat_pending_ask() else { return false };
                self.chat_answer_ask(slot, match w {
                    ChatAllowOnce => 1,
                    ChatAllowAlways => 2,
                    _ => 0,
                });
            }
            TerminalCopy => {
                // The mouse selection, if there is one.
                if let Some(text) = self.term().and_then(|t| t.selection_text()) {
                    if let Ok(mut clip) = crate::clip::Clipboard::new() {
                        let _ = clip.set_text(text);
                    }
                }
            }
            TerminalPaste => {
                if let Ok(text) = crate::clip::Clipboard::new().and_then(|mut c| c.get_text()) {
                    if let Some(t) = self.term() {
                        t.paste(&text);
                    }
                }
            }
            TerminalFind => self.term_find_open(),
            TerminalFindNext => self.term_find_step(1),
            TerminalFindPrev => self.term_find_step(-1),
            TerminalFindToggleCase => return self.term_find_toggle(crate::term_ui::TermFindHit::Case),
            SearchToggleCase => self.search_toggle(crate::search_ui::SearchZone::ToggleCase),
            ExplorerCopy => self.explorer_copy(false),
            ExplorerCut => self.explorer_copy(true),
            ExplorerPaste => self.explorer_paste(None),
            ExplorerDuplicate => self.explorer_duplicate(),
            ExplorerSelectAll => self.tree.select_all(),
            ExplorerUndo => self.explorer_undo(None),
            ExplorerCopyPath | ExplorerCopyRelativePath => {
                let a = if w == ExplorerCopyPath { CtxAction::CopyPath } else { CtxAction::CopyRelativePath };
                let p = self.tree.selected.clone();
                self.run_ctx_action(a, p);
            }
            ExplorerTrash => self.explorer_trash_selection(None),
            ExplorerOpen => {
                if let Some(p) = self.tree.selected.clone().filter(|p| p.is_file()) {
                    self.open_file_bg(p);
                    self.focus_editor();
                }
            }
            DebugConsoleClear => {
                if self.key_focus() != Focus::DebugConsole {
                    return false;
                }
                self.debug_console.clear();
            }
            TabSwitcher => return self.open_switcher(false),
            TabSwitcherBack => return self.open_switcher(true),
            ChatFind => self.threads_find_open(),
            ChatFindNext | ChatFindPrev => {
                if self.chat.threads_ui.find.is_none() {
                    return false;
                }
                self.threads_find_step(if w == ChatFindNext { 1 } else { -1 });
            }
        }
        self.request_redraw();
        true
    }

    /// The keymap's own commands.
    pub(crate) fn keymap_command(&mut self, c: Command) {
        match c {
            Command::OpenKeyboardShortcuts => self.keymap_editor_open(),
            Command::ImportVsCodeKeybindings => self.keymap_import_vscode(),
            Command::ToggleKeybindingsTroubleshooting => {
                self.keymap.troubleshoot = !self.keymap.troubleshoot;
                self.keymap.trace.clear();
                let on = self.keymap.troubleshoot;
                self.toast(ToastKind::Info, if on { "Keyboard shortcuts troubleshooting on: every key, its context and the binding chosen go to the log" } else { "Keyboard shortcuts troubleshooting off" });
            }
            Command::AddLineComment | Command::RemoveLineComment => self.keymap_line_comment(c == Command::AddLineComment),
            _ => {}
        }
    }

    /// ⌘K ⌘C / ⌘K ⌘U: comment, or uncomment, the selected lines (the
    /// toggle, when it would go the asked way).
    fn keymap_line_comment(&mut self, add: bool) {
        // As Toggle Line Comment picks it (the syntax at the caret, else the
        // file type's); a block-only language just toggles.
        let prefix = match self.comment_style_at_cursor() {
            Some(crate::syntax::CommentStyle { line: Some(p), .. }) => p.to_string(),
            Some(_) => {
                if add {
                    self.run_command(Command::ToggleLineComment);
                }
                return;
            }
            None => self.comment_prefix(),
        };
        let prefix = prefix.as_str();
        let Some(f) = self.files.get(self.active_idx) else { return };
        let buf = &f.editor.buffer;
        let (mut any, mut all) = (false, true);
        for s in buf.selections.all() {
            let (sl, _) = buf.offset_to_line_col(s.start());
            let (el, ec) = buf.offset_to_line_col(s.end());
            let el = if !s.is_empty() && ec == 0 && el > sl { el - 1 } else { el };
            for l in sl..=el {
                let t = buf.line(l).unwrap_or_default();
                if t.trim().is_empty() {
                    continue;
                }
                any = true;
                if !t.trim_start().starts_with(prefix) {
                    all = false;
                }
            }
        }
        let commented = any && all;
        if (add && !commented) || (!add && commented) {
            self.run_command(Command::ToggleLineComment);
        }
    }

    /// (Re)load keybindings.json. A syntax error keeps the shortcuts in use
    /// and says where it is; the file is never written here.
    pub(crate) fn keymap_reload(&mut self, report: bool) {
        let path = keymap::keybindings_path();
        if self.keymap.watch.is_none() && !cfg!(test) {
            self.keymap.watch = KeysWatcher::start(self.proxy.clone(), &path);
        }
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        if !report && self.keymap.loaded.as_deref() == Some(text.as_str()) {
            return;
        }
        self.keymap.loaded = Some(text.clone());
        match keymap::build(&text) {
            Err(e) => {
                self.toast(ToastKind::Error, format!("keybindings.json has an error at {e}. Your keyboard shortcuts are unchanged until it is fixed."));
            }
            Ok(k) => {
                let (n, problems) = (k.applied, k.problems.clone());
                keymap::install(k);
                match problems.len() {
                    0 if report => self.toast(ToastKind::Info, format!("Keyboard shortcuts applied ({n} custom)")),
                    0 => {}
                    1..=2 => {
                        for p in &problems {
                            self.toast(ToastKind::Error, format!("keybindings.json {p}"));
                        }
                    }
                    more => self.toast(ToastKind::Error, format!("keybindings.json {} (and {} more problems)", problems[0], more - 1)),
                }
            }
        }
        #[cfg(target_os = "macos")]
        crate::native_menu::refresh_keys();
        self.keymap_editor_refresh();
        self.request_redraw();
    }

    /// Preferences › Import Keybindings from VS Code: VS Code's
    /// `keybindings.json`, said in a toast.
    pub(crate) fn keymap_import_vscode(&mut self) {
        let src = vscode_keybindings_file();
        if !src.is_file() {
            self.toast(ToastKind::Info, format!("No VS Code keybindings found ({})", src.display()));
            return;
        }
        let k = match self.keymap_import_from(&src) {
            Ok(k) => k,
            Err(e) => {
                self.toast(ToastKind::Error, format!("Nothing imported: {e}"));
                return;
            }
        };
        let mut msg = format!("Imported {} keybinding{} from VS Code", k.applied, if k.applied == 1 { "" } else { "s" });
        if !k.unknown.is_empty() {
            let names: Vec<&str> = k.unknown.iter().take(4).map(String::as_str).collect();
            msg.push_str(&format!("; {} unknown here ({}{})", k.unknown.len(), names.join(", "), if k.unknown.len() > 4 { ", …" } else { "" }));
        }
        if k.already > 0 {
            msg.push_str(&format!("; {} already there", k.already));
        }
        self.toast(if k.applied > 0 { ToastKind::Success } else { ToastKind::Info }, msg);
    }

    /// Append the entries of a VS Code `keybindings.json` (read only) to
    /// ours, those whose command exists here; the rest are counted.
    pub(crate) fn keymap_import_from(&mut self, src: &std::path::Path) -> Result<ImportedKeys, String> {
        let text = std::fs::read_to_string(src).map_err(|e| format!("could not read {}: {e}", src.display()))?;
        let entries = keymap_file::parse(&text).map_err(|e| format!("the other editor's keybindings.json has an error at {e}"))?;
        let path = keymap::keybindings_path();
        let mut ours = std::fs::read_to_string(&path).unwrap_or_else(|_| keymap::TEMPLATE.to_string());
        let existing = keymap_file::parse(&ours).map_err(|e| format!("your keybindings.json has an error at {e}; fix it first"))?;
        let mut out = ImportedKeys::default();
        for e in &entries {
            let Some(cmd) = e.command.as_deref() else { continue };
            let name = cmd.trim_start_matches('-');
            if !matches!(keymap::target_by_id(name), Some(Target::Cmd(_) | Target::Widget(_))) {
                if !out.unknown.iter().any(|u| u == name) {
                    out.unknown.push(name.to_string());
                }
                continue;
            }
            if e.key.as_deref().is_some_and(|k| keymap::parse_keys(k).is_err()) {
                out.unknown.push(format!("{name} (key {})", e.key.as_deref().unwrap_or("")));
                continue;
            }
            if existing.iter().any(|x| x.key == e.key && x.command == e.command && x.when == e.when) {
                out.already += 1;
                continue;
            }
            ours = keymap_file::append(&ours, &keymap_file::entry_text(e.key.as_deref(), cmd, e.when.as_deref(), e.args.as_ref()));
            out.applied += 1;
        }
        if out.applied > 0 {
            std::fs::create_dir_all(crate::settings::config_dir()).and_then(|_| std::fs::write(&path, &ours)).map_err(|e| format!("could not write keybindings.json: {e}"))?;
            self.keymap_reload(false);
        }
        eprintln!("STATE keymap-import: applied={} unknown={} already={} from={}", out.applied, out.unknown.len(), out.already, src.display());
        Ok(out)
    }

    /// `STATE keymap…` lines for scripted tests.
    pub(crate) fn keymap_state_lines(&self) -> Vec<String> {
        let (list, user, _, problems) = keymap::snapshot();
        let pending = self.keymap.pending.filter(|(_, until)| Instant::now() <= *until).map(|(c, _)| keymap::keys_display((c, None)));
        let mut out = vec![format!(
            "STATE keymap: user_entries={} user_bindings={} problems={:?} pending={:?} troubleshoot={} focus={} status={:?}",
            user.entries.len(),
            list.iter().filter(|b| b.source == keymap::Source::User).count(),
            problems,
            pending,
            self.keymap.troubleshoot,
            self.key_focus().name(),
            self.vim_message.as_ref().filter(|(_, until)| Instant::now() < *until).map(|(m, _)| m.as_str()),
        )];
        for t in self.keymap.trace.iter().rev().take(6) {
            out.push(format!("STATE keymap-trace: {t}"));
        }
        if let Some(e) = &self.keymap.editor {
            out.extend(e.state_lines());
        }
        out
    }

    /// `cmd keymap:…` test hooks: `context`, `resolve:KEYS`,
    /// `shortcut:Command`, `import`, `editor:…` (`keymap_editor.rs`).
    pub(crate) fn keymap_test_hook(&mut self, rest: &str) {
        let (verb, arg) = rest.split_once(':').unwrap_or((rest, ""));
        match verb {
            "context" => eprintln!("STATE keymap-context: {}", self.key_context().summary()),
            "resolve" => {
                let ctx = self.key_context();
                let out = match keymap::parse_keys(arg) {
                    Ok((a, None)) => match keymap::resolve_first(a, &ctx) {
                        (First::Prefix, _) => "chord prefix".to_string(),
                        (First::Single(_), Some(b)) => binding_note(&b),
                        _ => "nothing".to_string(),
                    },
                    Ok((a, Some(b))) => keymap::resolve_second(a, b, &ctx).map(|b| binding_note(&b)).unwrap_or_else(|| "nothing".into()),
                    Err(e) => format!("bad key: {e}"),
                };
                eprintln!("STATE keymap-resolve: {arg} → {out}");
            }
            "shortcut" => {
                let c = crate::keymap::all_commands().into_iter().find(|c| format!("{c:?}") == arg);
                eprintln!("STATE keymap-shortcut: {arg} = {:?}", c.and_then(|c| c.shortcut()));
            }
            "import" => self.keymap_import_vscode(),
            "file" => {
                let text = std::fs::read_to_string(keymap::keybindings_path()).unwrap_or_else(|_| "(no keybindings.json)".into());
                for (i, l) in text.lines().enumerate() {
                    eprintln!("KEYFILE {:>3} | {l}", i + 1);
                }
            }
            "editor" => self.keymap_editor_hook(arg),
            _ => eprintln!("SCRIPT ! unknown keymap hook {rest:?}"),
        }
    }
}

/// Whether a binding may run where the keyboard is: one that edits the
/// editor (`keymap::edits_editor`) needs the editor to have the keys,
/// unless its own `when` says otherwise.
fn editor_has_keys(ctx: &KeyContext, b: &Binding) -> bool {
    match b.target {
        Target::Cmd(c) if b.when.is_none() && keymap::edits_editor(c) => ctx.focus == Focus::Editor,
        _ => true,
    }
}

/// `ide2.save [user, when …]` for traces.
fn binding_note(b: &Binding) -> String {
    let when = b.when_text();
    format!("{} [{}{}]", b.target.id(), b.source.label().to_lowercase(), if when.is_empty() { String::new() } else { format!(", when {when}") })
}
