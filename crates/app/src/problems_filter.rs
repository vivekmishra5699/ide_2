//! The Problems panel's filter row: toggles for errors, warnings and infos
//! (hints count as infos), "current file only", and a text box matching
//! the message, the file's name, the source and the code. The counts on
//! the toggles follow the other filters; the status bar's totals do not
//! change (they come from `problem_rows`, unfiltered). The choice is kept
//! per workspace (`workspaces.json`). Typing while the box has the keyboard
//! goes into it; Esc clears it, a second Esc gives the keyboard back.
//! Drawing is `renderer/problems_filter_view.rs`.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use serde::{Deserialize, Serialize};

use crate::commands::KeyInput;
use crate::field::{FieldEvent, FieldState};
use crate::renderer::{OverlayHit, ProblemRow};
use crate::App;

/// What is remembered per workspace.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Saved {
    #[serde(default = "yes")]
    pub errors: bool,
    #[serde(default = "yes")]
    pub warnings: bool,
    #[serde(default = "yes")]
    pub infos: bool,
    #[serde(default)]
    pub current_only: bool,
    #[serde(default)]
    pub text: String,
}

fn yes() -> bool {
    true
}

impl Default for Saved {
    fn default() -> Self {
        Self { errors: true, warnings: true, infos: true, current_only: false, text: String::new() }
    }
}

#[derive(Default)]
pub struct ProblemsFilter {
    pub s: Saved,
    pub field: FieldState,
    /// The box has the keyboard.
    pub focused: bool,
    /// The workspace whose choice is loaded.
    loaded: Option<PathBuf>,
    /// (key, rows shown).
    cache: RefCell<Option<(u64, Rc<Vec<ProblemRow>>)>>,
}

/// What the renderer draws in the filter row.
pub struct FilterView {
    pub s: Saved,
    pub field: FieldState,
    pub focused: bool,
    /// Errors, warnings, infos passing the text and file filters.
    pub counts: (usize, usize, usize),
    /// Rows shown, and all rows.
    pub shown: usize,
    pub total: usize,
}

/// Severity bucket: 0 errors, 1 warnings, 2 infos and hints.
fn bucket(severity: u32) -> usize {
    match severity {
        1 => 0,
        2 => 1,
        _ => 2,
    }
}

/// Whether `row` passes the text (lower-cased) and file filters.
pub fn row_matches(row: &ProblemRow, text: &str, file: Option<&std::path::Path>) -> bool {
    if file.is_some_and(|p| row.path != p) {
        return false;
    }
    if text.is_empty() {
        return true;
    }
    let name = row.path.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    row.message.to_lowercase().contains(text) || name.contains(text) || row.where_.to_lowercase().contains(text) || row.source.to_lowercase().contains(text)
}

impl App {
    /// Load the workspace's choice the first time it is needed.
    pub(crate) fn pf_load(&mut self) {
        if self.problems_filter.loaded.as_ref() == Some(&self.workspace_root) {
            return;
        }
        let saved = crate::workspace_store::load().workspace(&self.workspace_root).and_then(|w| w.problems_filter.clone()).unwrap_or_default();
        let pf = &mut self.problems_filter;
        pf.field = FieldState { cursor: saved.text.chars().count(), anchor: None };
        pf.s = saved;
        pf.loaded = Some(self.workspace_root.clone());
        *pf.cache.borrow_mut() = None;
    }

    fn pf_save(&self) {
        let (root, s) = (self.workspace_root.clone(), self.problems_filter.s.clone());
        crate::workspace_store::update(|st| {
            let w = st.workspace_mut(&root);
            w.problems_filter = (s != Saved::default()).then_some(s);
        });
    }

    /// The Problems rows the panel lists: `problem_rows` through the filter
    /// (kept until the rows, the filter or the active file change).
    pub(crate) fn problem_rows_shown(&self) -> Rc<Vec<ProblemRow>> {
        let all = self.problem_rows();
        let pf = &self.problems_filter;
        let s = &pf.s;
        if s.errors && s.warnings && s.infos && !s.current_only && s.text.is_empty() {
            return all;
        }
        let key = {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            (Rc::as_ptr(&all) as usize, all.len(), s.errors, s.warnings, s.infos, s.current_only, &s.text).hash(&mut h);
            if s.current_only {
                self.active_file().path.hash(&mut h);
            }
            h.finish()
        };
        if let Some((k, rows)) = &*pf.cache.borrow() {
            if *k == key {
                return rows.clone();
            }
        }
        let text = s.text.to_lowercase();
        let file = s.current_only.then(|| self.active_file().path.clone());
        let on = [s.errors, s.warnings, s.infos];
        let rows: Vec<ProblemRow> = all.iter().filter(|r| on[bucket(r.severity)] && row_matches(r, &text, file.as_deref())).cloned().collect();
        let rows = Rc::new(rows);
        *pf.cache.borrow_mut() = Some((key, rows.clone()));
        rows
    }

    /// For the renderer (after `pf_load`).
    pub(crate) fn problems_filter_view(&self) -> FilterView {
        let all = self.problem_rows();
        let shown = self.problem_rows_shown().len();
        let s = &self.problems_filter.s;
        let text = s.text.to_lowercase();
        let file = s.current_only.then(|| self.active_file().path.clone());
        let mut counts = [0usize; 3];
        for r in all.iter().filter(|r| row_matches(r, &text, file.as_deref())) {
            counts[bucket(r.severity)] += 1;
        }
        let pf = &self.problems_filter;
        FilterView { s: pf.s.clone(), field: pf.field, focused: pf.focused, counts: (counts[0], counts[1], counts[2]), shown, total: all.len() }
    }

    /// A click on a toggle (0 errors, 1 warnings, 2 infos, 3 current file)
    /// or the box (`None`).
    pub(crate) fn problems_filter_click(&mut self, which: Option<u8>) {
        self.pf_load();
        let pf = &mut self.problems_filter;
        match which {
            Some(0) => pf.s.errors = !pf.s.errors,
            Some(1) => pf.s.warnings = !pf.s.warnings,
            Some(2) => pf.s.infos = !pf.s.infos,
            Some(3) => pf.s.current_only = !pf.s.current_only,
            _ => {
                pf.focused = true;
                pf.field = FieldState { cursor: pf.s.text.chars().count(), anchor: None };
            }
        }
        self.problems_scroll = 0;
        if which.is_some() {
            self.pf_save();
        }
        self.request_redraw();
    }

    /// The panel was clicked (a row, its background): typing goes to the box.
    pub(crate) fn problems_filter_click_outside(&mut self, hit: Option<OverlayHit>) {
        let inside = matches!(hit, Some(OverlayHit::ProblemsFilter(_) | OverlayHit::ProblemsFilterField | OverlayHit::ProblemOpen(..)));
        if self.problems_filter.focused && !inside {
            self.problems_filter.focused = false;
            self.request_redraw();
        } else if matches!(hit, Some(OverlayHit::ProblemOpen(..))) {
            // Opening a row moves the keyboard to the editor.
            self.problems_filter.focused = false;
        }
    }

    /// Keys while the box has the keyboard (from `handle_key`, like the
    /// Test Explorer's filter): editing keys edit it; Esc clears it, then
    /// gives the keyboard back.
    pub(crate) fn problems_filter_key(&mut self, ev: &KeyInput) -> bool {
        let shown = self.terminal_visible && self.bottom_tab == crate::BottomTab::Problems;
        if !self.problems_filter.focused || !shown {
            if self.problems_filter.focused && !shown {
                self.problems_filter.focused = false;
            }
            return false;
        }
        let pf = &mut self.problems_filter;
        let ev_mods = self.modifiers;
        match pf.field.key(&mut pf.s.text, ev, ev_mods, false) {
            FieldEvent::Cancel => {
                if pf.s.text.is_empty() {
                    pf.focused = false;
                } else {
                    pf.s.text.clear();
                    pf.field = FieldState::default();
                    self.problems_scroll = 0;
                    self.pf_save();
                }
            }
            FieldEvent::Submit => self.problems_filter.focused = false,
            FieldEvent::Edited => {
                self.problems_scroll = 0;
                self.pf_save();
            }
            FieldEvent::Moved => {}
            FieldEvent::Ignored => self.field_fallthrough(ev),
        }
        self.request_redraw();
        true
    }

    /// `STATE problems-filter: …` for `dump`.
    pub(crate) fn problems_filter_state(&self) -> String {
        let v = self.problems_filter_view();
        // The status bar's totals: never filtered.
        let (e, w) = self.problem_totals();
        format!(
            "STATE problems-filter: errors={} warnings={} infos={} current={} text={:?} focused={} counts={},{},{} shown={} of {} statusbar={e},{w}",
            v.s.errors, v.s.warnings, v.s.infos, v.s.current_only, v.s.text, v.focused, v.counts.0, v.counts.1, v.counts.2, v.shown, v.total
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(path: &str, sev: u32, msg: &str, source: &str) -> ProblemRow {
        ProblemRow { path: path.into(), where_: format!("{path}:1"), line: 0, col: 0, severity: sev, message: msg.into(), source: source.into() }
    }

    #[test]
    fn text_matches_message_file_source_and_code() {
        let r = row("/p/src/main.ts", 1, "Cannot find name 'x'.", "ts 2304");
        assert!(row_matches(&r, "", None));
        assert!(row_matches(&r, "cannot", None));
        assert!(row_matches(&r, "main.ts", None));
        assert!(row_matches(&r, "2304", None));
        assert!(row_matches(&r, "ts", None));
        assert!(!row_matches(&r, "eslint", None));
        assert!(row_matches(&r, "", Some(std::path::Path::new("/p/src/main.ts"))));
        assert!(!row_matches(&r, "", Some(std::path::Path::new("/p/src/util.ts"))));
    }

    #[test]
    fn hints_count_as_infos_and_saved_defaults_show_everything() {
        assert_eq!((bucket(1), bucket(2), bucket(3), bucket(4)), (0, 1, 2, 2));
        let s: Saved = serde_json::from_str("{}").unwrap();
        assert_eq!(s, Saved::default());
        assert!(s.errors && s.warnings && s.infos && !s.current_only);
    }
}
