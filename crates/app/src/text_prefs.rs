//! Per-file text conventions: the line ending a file is written with (LF /
//! CRLF) and how it is indented (tabs, or N spaces), the status-bar buttons
//! and pick lists that change them, and where their defaults come from.
//!
//! Precedence for a file's indentation: a choice made for that file in the
//! status bar's menu, then an `.editorconfig` `indent_style` for the file,
//! then what its text shows (`detect_indentation`), then the settings
//! (`TextPrefs`); see `choose_indent`. Buffers hold `\n` line breaks; the file's own
//! line ending goes back on save (`ide_buffer::with_line_ending`).

use std::cell::Cell;
use std::path::Path;

use ide_buffer::LineEnding;
use ide_editor::indent::{self, Indent, IndentSource};

use crate::commands::Command;
use crate::{App, PickKind, ToastKind};

/// The settings that decide one file's line ending and indentation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextPrefs {
    /// Indent size in spaces, and the width tabs are drawn at.
    pub tab_width: u32,
    pub insert_spaces: bool,
    pub detect_indentation: bool,
    /// Line ending of a new file; `None`: the platform's.
    pub end_of_line: Option<LineEnding>,
    /// `.editorconfig` declares this file's indent style: it is followed
    /// even where the text shows another (see `choose_indent`).
    pub style_declared: bool,
}

/// Files whose language indents with tabs whatever the general setting
/// says (`make` requires them; `gofmt` writes them), as Zed's language
/// defaults do — unless a rule for that file says otherwise
/// (`insert_spaces_set_for_file`).
pub fn tabs_by_default(path: &Path) -> bool {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    matches!(name, "Makefile" | "makefile" | "GNUmakefile" | "go.mod" | "go.work") || matches!(ext.as_str(), "mk" | "mak" | "go")
}

/// A makefile (`make` needs tab-indented recipes).
fn is_makefile(path: &Path) -> bool {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    matches!(name, "Makefile" | "makefile" | "GNUmakefile") || matches!(ext.as_str(), "mk" | "mak")
}

/// A file's indentation from what its text shows (`detected`: tabs, or N
/// spaces) and its settings. The text wins, unless `.editorconfig` declares
/// the style for the file (as VS Code's EditorConfig extension does) — but
/// a makefile indented with tabs keeps them whatever `[*]` says.
fn choose_indent(detected: Option<(bool, u32)>, p: &TextPrefs, makefile: bool) -> Indent {
    let detected = match detected {
        Some((true, n)) if p.style_declared && makefile => Some((true, n)),
        _ if p.style_declared => None,
        d => d,
    };
    match detected {
        Some((true, _)) => Indent { hard_tabs: true, size: p.tab_width, source: IndentSource::Detected },
        Some((false, n)) => Indent { hard_tabs: false, size: if n > 0 { n } else { p.tab_width }, source: IndentSource::Detected },
        None => Indent { hard_tabs: !p.insert_spaces, size: p.tab_width, source: IndentSource::Settings },
    }
}

/// Whether `insert_spaces` for a file comes from a rule about that file —
/// a `"[language]"` block (the user's or the project's) or `.editorconfig`
/// — rather than the general setting (user or project top level), so it
/// wins over `tabs_by_default`.
pub fn insert_spaces_set_for_file(overrides: &[crate::settings_layers::Override]) -> bool {
    overrides.iter().any(|o| o.id == "insert_spaces" && (o.source == ".editorconfig" || o.source.contains('[')))
}

/// Labels of the line-ending pick list.
const EOL_ITEMS: [&str; 2] = ["LF", "CRLF"];
/// Labels of the indentation pick list (VS Code's).
const INDENT_ITEMS: [&str; 5] = ["Indent Using Spaces", "Indent Using Tabs", "Detect Indentation from Content", "Convert Indentation to Spaces", "Convert Indentation to Tabs"];

thread_local! {
    /// The text settings last applied to the open buffers; when they change
    /// every buffer not set by hand is settled again.
    static APPLIED: Cell<Option<(u32, bool, bool)>> = const { Cell::new(None) };
}

impl App {
    /// Text settings for `path`. The single place they are read: per
    /// language / per project / `.editorconfig` resolution belongs here.
    pub(crate) fn text_prefs_for(&self, path: &Path) -> TextPrefs {
        // Every layer: user, `[language]`, project, `.editorconfig`
        // (`settings_layers`); the plain settings where a key is absent.
        let s = &self.user_settings;
        let j = self.settings_json_for(path);
        let flag = |id: &str, or: bool| j.get(id).and_then(|v| v.as_bool()).unwrap_or(or);
        let eol = j.get("end_of_line").and_then(|v| v.as_str()).unwrap_or(s.end_of_line.as_str());
        let end_of_line = match eol {
            "lf" => Some(LineEnding::Lf),
            "crlf" => Some(LineEnding::CrLf),
            _ => None,
        };
        let tab_width = j.get("tab_width").and_then(|v| v.as_u64()).map(|n| n as u32).unwrap_or(s.tab_width);
        let ov = self.settings_store.overrides(Some(path));
        let forced_tabs = tabs_by_default(path) && !insert_spaces_set_for_file(&ov);
        TextPrefs {
            tab_width: tab_width.clamp(1, 16),
            insert_spaces: flag("insert_spaces", s.insert_spaces) && !forced_tabs,
            detect_indentation: flag("detect_indentation", s.detect_indentation),
            end_of_line,
            style_declared: ov.iter().any(|o| o.id == "insert_spaces" && o.source == ".editorconfig"),
        }
    }

    /// A settings layer changed (project file, `.editorconfig`, a
    /// `[language]` block): settle every buffer not set by hand again.
    pub(crate) fn text_prefs_invalidate(&mut self) {
        APPLIED.with(|a| a.set(None));
    }

    /// Settle the indentation (and a new file's line ending) of every open
    /// buffer that has none yet: just opened, or the settings changed. Runs
    /// before each frame; costs a flag check per tab when nothing is new.
    pub(crate) fn resolve_text_prefs(&mut self) {
        let s = &self.user_settings;
        let sig = (s.tab_width, s.insert_spaces, s.detect_indentation);
        if APPLIED.with(|a| a.replace(Some(sig))) != Some(sig) {
            for f in &mut self.files {
                if f.editor.indent.source != IndentSource::Explicit {
                    f.editor.indent.source = IndentSource::Unresolved;
                }
            }
        }
        for i in 0..self.files.len() {
            if self.files[i].editor.indent.source == IndentSource::Unresolved {
                self.resolve_file_text_prefs(i);
            }
        }
    }

    fn resolve_file_text_prefs(&mut self, i: usize) {
        let p = self.text_prefs_for(&self.files[i].path);
        let f = &mut self.files[i];
        if !f.is_doc() {
            f.editor.set_indent(Indent { hard_tabs: false, size: p.tab_width, source: IndentSource::Settings });
            return;
        }
        let detected = if p.detect_indentation { indent::detect(f.editor.buffer.rope()) } else { None };
        f.editor.set_indent(choose_indent(detected, &p, is_makefile(&f.path)));
        // A new file (or one without a line break yet) takes the setting's
        // line ending; files with lines keep their own.
        let buf = &mut f.editor.buffer;
        if let Some(le) = p.end_of_line {
            if buf.line_count() <= 1 && buf.line_ending() != le {
                let was_modified = buf.is_modified();
                buf.set_line_ending(le);
                if !was_modified {
                    buf.mark_saved();
                }
            }
        }
    }

    /// The commands of this module (palette, status bar). Returns false
    /// for any other command.
    pub(crate) fn text_command(&mut self, cmd: Command) -> bool {
        match cmd {
            Command::ChangeEndOfLine => self.open_eol_picker(),
            Command::ChangeIndentation => self.open_indent_picker(),
            Command::IndentUsingSpaces => self.open_tab_size_picker(false),
            Command::IndentUsingTabs => self.open_tab_size_picker(true),
            Command::DetectIndentation => self.detect_active_indentation(),
            Command::ConvertIndentationToSpaces => self.convert_active_indentation(false),
            Command::ConvertIndentationToTabs => self.convert_active_indentation(true),
            _ => return false,
        }
        true
    }

    fn open_eol_picker(&mut self) {
        if self.active_file().is_view() {
            return;
        }
        let cur = self.active_file().editor.buffer.line_ending().label().to_string();
        let items: Vec<String> = EOL_ITEMS.iter().map(|s| s.to_string()).collect();
        let details = vec!["\\n (macOS, Linux)".to_string(), "\\r\\n (Windows)".to_string()];
        self.open_pick(PickKind::EndOfLine, "Select End of Line Sequence", items, details, Some(cur));
    }

    fn open_indent_picker(&mut self) {
        if self.active_file().is_view() {
            return;
        }
        let ind = self.active_file().editor.indent;
        let items: Vec<String> = INDENT_ITEMS.iter().map(|s| s.to_string()).collect();
        let details = vec![
            if ind.hard_tabs { String::new() } else { format!("now: {} spaces", ind.size) },
            if ind.hard_tabs { format!("now: tab size {}", ind.size) } else { String::new() },
            String::new(),
            String::new(),
            String::new(),
        ];
        let cur = Some(INDENT_ITEMS[usize::from(ind.hard_tabs)].to_string());
        self.open_pick(PickKind::Indentation, "Select Action", items, details, cur);
    }

    fn open_tab_size_picker(&mut self, hard_tabs: bool) {
        if self.active_file().is_view() {
            return;
        }
        let size = self.active_file().editor.tab_size();
        let items: Vec<String> = (1..=8).map(|n| n.to_string()).collect();
        let details: Vec<String> = (1..=8).map(|n| if n == size { "Current".to_string() } else { String::new() }).collect();
        let what = if hard_tabs { "Select Tab Size for Current File (indent with tabs)" } else { "Select Tab Size for Current File (indent with spaces)" };
        self.open_pick(PickKind::TabSize(hard_tabs), what, items, details, Some(size.to_string()));
    }

    /// Enter on a row of one of this module's pick lists.
    pub(crate) fn text_pick_accept(&mut self, kind: PickKind, item: &str) {
        match kind {
            PickKind::EndOfLine => {
                let le = if item == "CRLF" { LineEnding::CrLf } else { LineEnding::Lf };
                self.set_active_line_ending(le);
            }
            PickKind::Indentation => match INDENT_ITEMS.iter().position(|s| *s == item) {
                Some(0) => self.open_tab_size_picker(false),
                Some(1) => self.open_tab_size_picker(true),
                Some(2) => self.detect_active_indentation(),
                Some(3) => self.convert_active_indentation(false),
                Some(4) => self.convert_active_indentation(true),
                _ => {}
            },
            PickKind::TabSize(hard_tabs) => {
                if let Ok(n) = item.trim().parse::<u32>() {
                    self.set_active_indent(Indent { hard_tabs, size: n.clamp(1, 16), source: IndentSource::Explicit });
                }
            }
            _ => {}
        }
    }

    /// Every view of the active file (it and its split twins).
    fn active_views(&self) -> Vec<usize> {
        let a = self.active_idx;
        let f = &self.files[a];
        let mut out = vec![a];
        if f.is_doc() && !f.untitled {
            out.extend((0..self.files.len()).filter(|&i| i != a && self.files[i].is_doc() && !self.files[i].untitled && self.files[i].path == f.path));
        }
        out
    }

    /// Change End of Line Sequence: the text stays, the file is written
    /// with `le` from the next save (it reads as modified until then).
    fn set_active_line_ending(&mut self, le: LineEnding) {
        for i in self.active_views() {
            self.files[i].editor.buffer.set_line_ending(le);
        }
        self.request_redraw();
    }

    fn set_active_indent(&mut self, ind: Indent) {
        for i in self.active_views() {
            self.files[i].editor.set_indent(ind);
        }
        self.request_redraw();
    }

    fn detect_active_indentation(&mut self) {
        let p = self.text_prefs_for(&self.active_file().path.clone());
        match indent::detect(self.active_file().editor.buffer.rope()) {
            Some((hard_tabs, n)) => {
                let size = if hard_tabs || n == 0 { self.active_file().editor.tab_size() } else { n };
                self.set_active_indent(Indent { hard_tabs, size, source: IndentSource::Explicit });
                let what = if hard_tabs { "tabs".to_string() } else { format!("{size} spaces") };
                self.toast(ToastKind::Info, format!("Indentation detected: {what}"));
            }
            None => {
                self.set_active_indent(Indent { hard_tabs: !p.insert_spaces, size: p.tab_width, source: IndentSource::Settings });
                self.toast(ToastKind::Info, "No indentation to detect; using the settings");
            }
        }
    }

    /// Convert Indentation to Spaces / Tabs: rewrites leading whitespace
    /// (one undo step) and indents that way from now on.
    fn convert_active_indentation(&mut self, hard_tabs: bool) {
        if self.active_file().is_view() {
            return;
        }
        let size = self.active_file().editor.tab_size();
        let n = self.active_file_mut().editor.convert_indentation(hard_tabs);
        self.set_active_indent(Indent { hard_tabs, size, source: IndentSource::Explicit });
        self.sync_lsp_after_edit();
        let what = if hard_tabs { "tabs" } else { "spaces" };
        self.toast(ToastKind::Info, if n == 1 { format!("Converted 1 line to {what}") } else { format!("Converted {n} lines to {what}") });
    }

    /// `STATE text: …` for scripted tests.
    pub(crate) fn text_state_line(&self) -> String {
        let f = self.active_file();
        let ind = f.editor.indent;
        format!(
            "STATE text: eol={} indent={} size={} source={:?} modified={} wrap={:?}",
            f.editor.buffer.line_ending().label(),
            if ind.hard_tabs { "tabs" } else { "spaces" },
            ind.size,
            ind.source,
            f.editor.buffer.is_modified(),
            f.editor.wrap_width(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn makefiles_and_go_use_tabs() {
        assert!(tabs_by_default(Path::new("/p/Makefile")));
        assert!(tabs_by_default(Path::new("/p/rules.mk")));
        assert!(tabs_by_default(Path::new("/p/main.go")));
        assert!(tabs_by_default(Path::new("/p/go.mod")));
        assert!(!tabs_by_default(Path::new("/p/main.rs")));
        assert!(!tabs_by_default(Path::new("/p/Makefile.md")));
    }

    #[test]
    fn a_declared_editorconfig_style_beats_detection_but_not_a_makefile_with_tabs() {
        let p = |insert_spaces: bool, style_declared: bool| TextPrefs { tab_width: 3, insert_spaces, detect_indentation: true, end_of_line: None, style_declared };
        // Nothing declared: the text decides.
        assert_eq!(choose_indent(Some((false, 2)), &p(false, false), false), Indent { hard_tabs: false, size: 2, source: IndentSource::Detected });
        // `.editorconfig` says tabs: tabs, whatever the text shows.
        assert_eq!(choose_indent(Some((false, 2)), &p(false, true), false), Indent { hard_tabs: true, size: 3, source: IndentSource::Settings });
        assert_eq!(choose_indent(Some((true, 0)), &p(true, true), false), Indent { hard_tabs: false, size: 3, source: IndentSource::Settings });
        // A makefile with tab-indented recipes keeps tabs under `[*]` spaces.
        assert_eq!(choose_indent(Some((true, 0)), &p(true, true), true).hard_tabs, true);
        // Nothing to detect: the settings.
        assert_eq!(choose_indent(None, &p(true, false), false), Indent { hard_tabs: false, size: 3, source: IndentSource::Settings });
    }

    #[test]
    fn a_rule_for_the_file_beats_forced_tabs() {
        use crate::settings_layers::Override;
        let o = |id: &str, source: &str| Override { id: id.into(), source: source.into(), value: serde_json::json!(true) };
        assert!(insert_spaces_set_for_file(&[o("insert_spaces", ".editorconfig")]));
        assert!(insert_spaces_set_for_file(&[o("insert_spaces", "[makefile]")]));
        assert!(insert_spaces_set_for_file(&[o("insert_spaces", "Project [go]")]));
        // The general setting (user or project top level) does not.
        assert!(!insert_spaces_set_for_file(&[o("insert_spaces", "Project")]));
        assert!(!insert_spaces_set_for_file(&[o("tab_width", ".editorconfig")]));
        assert!(!insert_spaces_set_for_file(&[]));
    }
}
