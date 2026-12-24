//! The app's side of layered settings (`settings_layers.rs`): loading them
//! at startup and for a new folder, live reload when `settings.json`, the
//! project's `.ide2/settings.json` or an `.editorconfig` changes on disk,
//! the per-file lookup (`settings_for`), "Open Project Settings", the
//! Copilot inline-completion switch, and the settings page's "overridden
//! by" notes.

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::Duration;

use notify::{RecursiveMode, Watcher};
use winit::event_loop::EventLoopProxy;

use crate::settings::{self, Settings};
use crate::settings_layers::{self, ReloadReport};
use crate::{App, ToastKind, UserEvent};

/// Watches the config folder for edits of `settings.json` (by hand, by
/// another window, by a dotfiles sync) and sends
/// `UserEvent::SettingsFileChanged` once a burst settles.
pub struct ConfigWatcher {
    _watcher: notify::RecommendedWatcher,
}

impl ConfigWatcher {
    pub fn start(proxy: EventLoopProxy<UserEvent>, file: &Path) -> Option<Self> {
        let dir = file.parent()?.to_path_buf();
        let name = file.file_name()?.to_os_string();
        let _ = std::fs::create_dir_all(&dir);
        let (tx, rx) = mpsc::channel::<notify::Result<notify::Event>>();
        let mut watcher = notify::recommended_watcher(tx).ok()?;
        if let Err(e) = watcher.watch(&dir, RecursiveMode::NonRecursive) {
            tracing::warn!("settings: can't watch {}: {e}", dir.display());
            return None;
        }
        let ours = move |ev: &notify::Result<notify::Event>| {
            ev.as_ref().is_ok_and(|e| !matches!(e.kind, notify::EventKind::Access(_)) && e.paths.iter().any(|p| p.file_name() == Some(name.as_os_str())))
        };
        std::thread::Builder::new()
            .name("ide2-settings-watch".into())
            .spawn(move || {
                while let Ok(ev) = rx.recv() {
                    if !ours(&ev) {
                        continue;
                    }
                    // Let the write (or an editor's save-and-rename) finish.
                    let until = std::time::Instant::now() + Duration::from_secs(1);
                    while std::time::Instant::now() < until && rx.recv_timeout(Duration::from_millis(150)).is_ok() {}
                    if proxy.send_event(UserEvent::SettingsFileChanged).is_err() {
                        break;
                    }
                }
            })
            .ok()?;
        Some(Self { _watcher: watcher })
    }
}

/// A scripted run may point Copilot at a capture file instead of GitHub
/// (`IDE2_COPILOT_STUB=<file>`): requests are written there, a fixed
/// suggestion comes back, and nothing leaves the machine. Background runs
/// only.
pub fn copilot_stub() -> Option<PathBuf> {
    if !crate::background_launch() {
        return None;
    }
    std::env::var_os("IDE2_COPILOT_STUB").filter(|v| !v.is_empty()).map(PathBuf::from)
}

impl App {
    /// The settings that apply to `path` (every layer; see
    /// `settings_layers`). Cached per file until a layer changes.
    pub(crate) fn settings_for(&self, path: &Path) -> Arc<Settings> {
        self.settings_store.settings_for(path, &self.user_settings)
    }

    /// The same as JSON, including keys `Settings` doesn't have a field for
    /// (`insert_spaces`, `end_of_line` from `.editorconfig`…).
    pub(crate) fn settings_json_for(&self, path: &Path) -> Arc<serde_json::Map<String, serde_json::Value>> {
        self.settings_store.json_for(path, &self.user_settings)
    }

    /// The settings for the file being edited.
    pub(crate) fn active_settings(&self) -> Arc<Settings> {
        let f = self.active_file();
        self.settings_for(&f.path)
    }

    /// Startup: read every layer, report what is wrong with them, and watch
    /// `settings.json`.
    pub(crate) fn settings_init(&mut self) {
        let root = self.workspace_root.clone();
        let mut reports = vec![self.settings_store.reload_user()];
        reports.push(self.settings_store.set_project_root(Some(root)));
        self.user_settings = self.settings_store.global();
        settings::set_save_baseline(&self.user_settings);
        self.settings_report(&reports);
        self.settings_watch = ConfigWatcher::start(self.proxy.clone(), self.settings_store.user_path());
    }

    /// Another folder was opened: its project settings and `.editorconfig`.
    pub(crate) fn settings_folder_changed(&mut self) {
        let root = self.workspace_root.clone();
        let r = self.settings_store.set_project_root(Some(root));
        self.settings_apply(vec![r]);
    }

    /// `settings.json` changed on disk.
    pub(crate) fn settings_user_file_changed(&mut self) {
        let r = self.settings_store.reload_user();
        self.settings_apply(vec![r]);
    }

    /// Files changed under the workspace: a project settings file or an
    /// `.editorconfig` among them reloads its layer.
    pub(crate) fn settings_paths_changed(&mut self, paths: &[PathBuf]) {
        let project = self.settings_store.project_path();
        let mut reports = Vec::new();
        if paths.iter().any(|p| Some(p) == project.as_ref() || p.file_name().is_some_and(|n| n == ".ide2")) {
            reports.push(self.settings_store.reload_project());
        }
        if paths.iter().any(|p| p.file_name().is_some_and(|n| n == ".editorconfig")) {
            self.settings_store.editorconfig_changed();
            reports.push(ReloadReport { changed: true, ..Default::default() });
        }
        if !reports.is_empty() {
            self.settings_apply(reports);
        }
    }

    /// A file was saved from the editor: if it is one of the settings files
    /// apply it now (the watchers would, a moment later).
    pub(crate) fn settings_file_saved(&mut self, path: &Path) {
        if path.parent() == Some(crate::ext::user_snippets_dir().as_path()) {
            self.ext_registry.forget_snippets();
        }
        if path == self.settings_store.user_path() {
            self.settings_user_file_changed();
        } else if Some(path) == self.settings_store.project_path().as_deref() || path.file_name().is_some_and(|n| n == ".editorconfig") {
            self.settings_paths_changed(&[path.to_path_buf()]);
        }
    }

    /// Toasts for syntax errors (with line and column) and keys that fell
    /// back to their defaults.
    fn settings_report(&mut self, reports: &[ReloadReport]) {
        for r in reports {
            if let Some(e) = &r.syntax_error {
                self.toast(ToastKind::Error, e.clone());
            }
            match r.problems.len() {
                0 => {}
                1..=2 => {
                    for p in &r.problems {
                        self.toast(ToastKind::Error, p.clone());
                    }
                }
                n => self.toast(ToastKind::Error, format!("{} (and {} more problems in the settings files)", r.problems[0], n - 1)),
            }
        }
    }

    /// After a layer changed: the new global settings take effect the way a
    /// change on the settings page does (renderer, servers, extension host,
    /// vim, Timeline…), and per-file settings are looked up afresh.
    fn settings_apply(&mut self, reports: Vec<ReloadReport>) {
        self.settings_report(&reports);
        // Extension settings (`eslint.run`…) may be what changed.
        if reports.iter().any(|r| r.changed) {
            self.host_settings_changed();
        }
        if reports.iter().any(|r| r.changed) {
            // Indentation and line endings are per file (`text_prefs.rs`).
            self.text_prefs_invalidate();
        }
        // Our own save comes back through the watcher: nothing new then.
        if reports.iter().any(|r| r.changed) && self.settings_store.global() != self.user_settings {
            let old = std::mem::replace(&mut self.user_settings, self.settings_store.global());
            settings::set_save_baseline(&self.user_settings);
            let new = self.user_settings.clone();
            if old.vim_mode != new.vim_mode {
                self.user_settings.vim_mode = old.vim_mode;
                self.set_vim_mode(new.vim_mode);
            }
            if let Some(v) = self.vim.as_mut() {
                v.relative_numbers = new.relative_line_numbers;
            }
            self.sidebar_visible = new.sidebar_visible;
            if new.inline_blame && !old.inline_blame {
                self.request_blame();
            }
            if new.live_values != old.live_values {
                self.live_values_setting_changed();
            }
            if new.claude_review_in_editor != old.claude_review_in_editor {
                self.agent_review_setting_changed();
            }
            for id in ["timeline_enabled", "timeline_retention_days", "timeline_max_mb", "timeline_shell_integration"] {
                if old.value(id) != new.value(id) || old.is_on(id) != new.is_on(id) {
                    self.timeline_setting_changed(id);
                }
            }
            if !new.inline_completions {
                self.ghost = None;
            }
            // Renderer, fonts, extension host; the save inside finds nothing
            // to write.
            self.persist_settings();
            tracing::info!("settings: reloaded ({})", self.settings_store.state_line());
        }
        self.settings_page_refresh();
        self.request_redraw();
    }

    /// The settings page opened (or the active file changed under it): work
    /// out which values a project / language / `.editorconfig` overrides.
    pub(crate) fn settings_page_refresh(&mut self) {
        if !self.settings_panel.visible {
            return;
        }
        let path = self.files.get(self.active_idx).filter(|f| !f.untitled && f.is_doc()).map(|f| f.path.clone());
        self.settings_panel.overrides = self
            .settings_store
            .overrides(path.as_deref())
            .into_iter()
            .filter(|o| settings::SCHEMA.iter().any(|d| d.id == o.id))
            .map(|o| (o.id, o.source, serde_json::to_string(&o.value).unwrap_or_default()))
            .collect();
        self.settings_panel.project_file = self.settings_store.project_path().filter(|p| p.exists());
    }

    /// A settings-page control for a value the project's own file sets:
    /// changing the user's value would not change what applies, so say
    /// where it comes from instead. True when the click was handled here.
    pub(crate) fn settings_set_by_project(&mut self, id: &str) -> bool {
        let Some((_, _, v)) = self.settings_panel.overrides.iter().find(|(i, src, _)| i == id && src == "Project").cloned() else {
            return false;
        };
        self.toast(ToastKind::Info, format!("This project sets \u{201c}{id}\u{201d} to {v} in .ide2/settings.json (\u{201c}Edit project settings\u{201d} below); your own value is used in other folders."));
        true
    }

    /// "Open Project Settings": `<project>/.ide2/settings.json`, created
    /// with a short explanation if it doesn't exist yet.
    pub(crate) fn open_project_settings(&mut self) {
        let Some(path) = self.settings_store.project_path() else { return };
        if !path.exists() {
            let starter = "// Project settings: applied on top of your own settings.json for files in this\n// folder, live. Same keys, and \"[language]\" blocks such as \"[python]\": { \"tab_width\": 4 }.\n// Settings that could run programs or send data (language servers, extensions,\n// Copilot, Claude) are ignored here.\n{\n}\n";
            if let Some(dir) = path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            if let Err(e) = std::fs::write(&path, starter) {
                self.toast(ToastKind::Error, format!("Could not create {}: {e}", path.display()));
                return;
            }
        }
        self.settings_panel.visible = false;
        self.open_file(path);
    }

    /// The encoding `.editorconfig`'s `charset` asks for when opening
    /// `path`. Only where the bytes can't say otherwise: never over a
    /// byte-order mark, `latin1` only for a file that is plain ASCII or not
    /// UTF-8 (valid UTF-8 with accents is UTF-8, whatever the config says),
    /// `utf-8-bom` only for valid UTF-8 (the BOM is added on save). UTF-16
    /// without a BOM is left to detection, which recognises it, rather than
    /// forced (forcing it on ASCII would garble the file).
    pub(crate) fn charset_for(&self, path: &Path) -> Option<crate::encoding::TextEncoding> {
        use encoding_rs::{UTF_8, WINDOWS_1252};
        let cs = self.settings_json_for(path).get("charset")?.as_str()?.to_string();
        if cs != "latin1" && cs != "utf-8-bom" {
            return None;
        }
        let bytes = std::fs::read(path).ok()?;
        if encoding_rs::Encoding::for_bom(&bytes).is_some() || bytes.len() as u64 > crate::encoding::MAX_TEXT_FILE_BYTES {
            return None;
        }
        let utf8 = std::str::from_utf8(&bytes).is_ok();
        match cs.as_str() {
            "latin1" if bytes.is_ascii() || !utf8 => Some(crate::encoding::TextEncoding { encoding: WINDOWS_1252, bom: false }),
            "utf-8-bom" if utf8 => Some(crate::encoding::TextEncoding { encoding: UTF_8, bom: true }),
            _ => None,
        }
    }

    /// Copilot ghost text can be asked for: signed in (or the test stub).
    pub(crate) fn inline_completions_ready(&self) -> bool {
        matches!(self.chat.copilot_auth, crate::ai::CopilotAuth::SignedIn { .. }) || copilot_stub().is_some()
    }

    /// The ghost text belongs to the active file as it is now (same buffer
    /// version and caret), so it may be drawn or accepted.
    pub(crate) fn ghost_is_current(&self) -> bool {
        let f = self.active_file();
        self.ghost.as_ref().is_some_and(|g| g.file_uri == f.uri && g.version == f.editor.buffer.version() && g.offset == f.editor.buffer.selections.primary().head)
    }

    /// Whether `path`'s text may be sent for inline completions.
    pub(crate) fn inline_completions_allowed(&self, path: &Path) -> bool {
        let s = self.settings_for(path);
        s.inline_completions && !crate::inline_policy::is_excluded(path, &self.workspace_root, &s.inline_completions_disabled_globs)
    }

    /// Status bar: `Some((on, on for this file))` once Copilot can be used.
    pub(crate) fn inline_completions_chip(&self) -> Option<(bool, bool)> {
        if !self.inline_completions_ready() {
            return None;
        }
        let f = self.active_file();
        let here = f.is_doc() && self.inline_completions_allowed(&f.path);
        Some((self.user_settings.inline_completions, here))
    }

    /// The status bar switch: inline completions on / off everywhere.
    pub(crate) fn toggle_inline_completions(&mut self) {
        self.user_settings.inline_completions = !self.user_settings.inline_completions;
        if !self.user_settings.inline_completions {
            self.ghost = None;
            self.ghost_due = None;
        }
        let msg = if self.user_settings.inline_completions { "Copilot inline completions on" } else { "Copilot inline completions off" };
        self.toast(ToastKind::Info, msg);
        self.persist_settings();
        self.settings_page_refresh();
    }

    /// `dump` lines.
    pub(crate) fn settings_state_lines(&self) -> Vec<String> {
        let f = self.active_file();
        let s = self.settings_for(&f.path);
        let j = self.settings_json_for(&f.path);
        let key = |k: &str| j.get(k).map(|v| v.to_string()).unwrap_or_else(|| "-".into());
        let (sent, blocked) = crate::inline_policy::record_counts();
        vec![
            format!("STATE settings: {}", self.settings_store.state_line()),
            // Every setting on the page, as its control shows it (`qa/app` settings check).
            format!(
                "STATE settings values: {}",
                crate::settings::SCHEMA.iter().map(|d| format!("{}={}", d.id, self.user_settings.value_label(d))).collect::<Vec<_>>().join(" | ")
            ),
            format!(
                "STATE settings global: tab_width={} font_size={} minimap={} word_wrap={} format_on_save={} trim={} final_newline={} inline_completions={} vim={} theme={}",
                self.user_settings.tab_width,
                self.user_settings.font_size,
                self.user_settings.minimap,
                self.user_settings.word_wrap,
                self.user_settings.format_on_save,
                self.user_settings.trim_trailing_whitespace,
                self.user_settings.ensure_final_newline,
                self.user_settings.inline_completions,
                self.user_settings.vim_mode,
                self.user_settings.theme,
            ),
            format!(
                "STATE settings file: path={} langs={:?} tab_width={} format_on_save={} trim={} final_newline={} word_wrap={} wraps={} inline_completions={} insert_spaces={} end_of_line={} charset={} preferred_line_length={}",
                f.path.display(),
                settings_layers::language_ids(&f.path),
                s.tab_width,
                s.format_on_save,
                s.trim_trailing_whitespace,
                s.ensure_final_newline,
                s.word_wrap,
                s.wraps(&f.path),
                self.inline_completions_allowed(&f.path),
                key("insert_spaces"),
                key("end_of_line"),
                key("charset"),
                key("preferred_line_length"),
            ),
            format!(
                "STATE settings page: overrides={:?}",
                self.settings_panel.overrides.iter().map(|(id, src, v)| format!("{id}={v}@{src}")).collect::<Vec<_>>()
            ),
            format!("STATE inline: ready={} chip={:?} sent={sent} blocked={blocked} ghost={:?}", self.inline_completions_ready(), self.inline_completions_chip(), self.ghost.as_ref().map(|g| g.text.as_str())),
            // Only ever the file store here: `dump` runs in scripted
            // (background) runs, which never reach the Keychain.
            if crate::secrets::use_file_store() {
                let store = crate::secrets::store();
                format!(
                    "STATE secrets: store={} copilot_auth={} legacy_file={}",
                    store.kind(),
                    store.get("copilot-auth").is_some(),
                    settings::config_dir().join("copilot-auth.json").exists()
                )
            } else {
                "STATE secrets: (keychain; not read by dump)".to_string()
            },
        ]
    }

    /// Script hooks (`cmd settings:…`): `settings:ghost` asks for ghost text
    /// now (skipping the debounce), `settings:toggle-inline` is the status
    /// bar switch, `settings:project` opens the project settings, `settings:page`
    /// refreshes the page's notes.
    pub(crate) fn settings_test_hook(&mut self, rest: &str) {
        match rest {
            "ghost" => self.request_ghost(),
            "toggle-inline" => self.toggle_inline_completions(),
            "project" => self.open_project_settings(),
            "page" => self.settings_page_refresh(),
            "reload" => self.settings_user_file_changed(),
            _ => eprintln!("SCRIPT ! unknown settings hook {rest:?}"),
        }
    }
}
