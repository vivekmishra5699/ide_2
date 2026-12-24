//! The editor's side of tasks (`tasks.rs`): the context `${…}` variables
//! are filled from (caret, selection, symbol, file), one-shot commands
//! typed into Run Task…, recently run tasks first in the picker (kept per
//! folder in `task-history.json` in the config folder), and a terminal of
//! its own for a task that asks for one (`use_new_terminal`).

use std::path::PathBuf;

use crate::tasks::{self, EditorCtx, Task};
use crate::App;

/// Entries kept per folder.
const KEEP: usize = 20;

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct HistEntry {
    pub label: String,
    pub command: String,
    /// Typed into the picker (not a detected / configured task).
    #[serde(default)]
    pub oneshot: bool,
}

fn store() -> PathBuf {
    crate::settings::config_dir().join("task-history.json")
}

fn load_all() -> std::collections::BTreeMap<String, Vec<HistEntry>> {
    std::fs::read_to_string(store()).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

impl App {
    /// What `${…}` stands for now.
    pub(crate) fn editor_ctx(&self) -> EditorCtx {
        let f = self.active_file();
        let mut c = EditorCtx { root: self.workspace_root.clone(), ..Default::default() };
        if !f.is_doc() || f.untitled {
            return c;
        }
        let b = &f.editor.buffer;
        let (line, col) = b.offset_to_line_col(b.selections.primary().head);
        c.file = Some(f.path.clone());
        c.line = Some(line as u32 + 1);
        c.column = Some(col as u32 + 1);
        c.selected = f.editor.selected_text().filter(|s| !s.is_empty());
        c.language = crate::syntax::Lang::from_path(&f.path).map(|l| format!("{l:?}").to_lowercase());
        // The test the caret is in, else the innermost symbol of the
        // outline (Zed's ZED_SYMBOL: the breadcrumbs' last segment) when it
        // is for this text, else the word under the caret.
        let version = b.version();
        c.symbol = self
            .tests
            .files
            .get(&f.path)
            .and_then(|t| crate::runnables::at_line(&t.runnables, line as u32))
            .map(|r| r.name.clone())
            .or_else(|| {
                let o = self.outline_for(self.active_idx).filter(|o| o.version == version)?;
                o.innermost_at(line as u32).map(|i| o.symbols[i].name.clone())
            })
            .or_else(|| b.line(line).and_then(|text| crate::canvas::word_at(&text, col)).map(|w| w.2));
        c
    }

    pub(crate) fn task_expand(&self, t: Task) -> Task {
        tasks::expand_task(&t, &self.editor_ctx())
    }

    /// The terminal a task runs in: its label (the last run's tab is
    /// replaced), or a new one for `use_new_terminal` while that one runs.
    pub(crate) fn task_terminal_label(&self, t: &Task) -> String {
        if !t.new_terminal {
            return t.label.clone();
        }
        let mut n = 1;
        let mut label = t.label.clone();
        while self.terminals.iter().any(|x| x.task.as_deref() == Some(label.as_str())) {
            n += 1;
            label = format!("{} ({n})", t.label);
        }
        label
    }

    fn task_history(&mut self) -> &mut Vec<HistEntry> {
        if self.tests.task_hist.is_none() {
            let key = self.workspace_root.to_string_lossy().to_string();
            self.tests.task_hist = Some(load_all().remove(&key).unwrap_or_default());
        }
        self.tests.task_hist.get_or_insert_with(Vec::new)
    }

    /// Remember a run (most recent first), on disk too.
    pub(crate) fn task_note_run(&mut self, t: &Task) {
        let e = HistEntry { label: t.label.clone(), command: t.command.clone(), oneshot: t.source == "oneshot" };
        let h = self.task_history();
        h.retain(|x| x.label != e.label);
        h.insert(0, e);
        h.truncate(KEEP);
        let mine = h.clone();
        let key = self.workspace_root.to_string_lossy().to_string();
        let mut all = load_all();
        all.insert(key, mine);
        if let Ok(text) = serde_json::to_string_pretty(&all) {
            let _ = std::fs::write(store(), text);
        }
    }

    /// The picker's tasks: recently run ones first (one-shot commands
    /// among them), then the rest as detected.
    pub(crate) fn tasks_ordered(&mut self, detected: Vec<Task>) -> Vec<Task> {
        let root = self.workspace_root.clone();
        let hist = self.task_history().clone();
        let mut out: Vec<Task> = Vec::new();
        for h in &hist {
            if let Some(t) = detected.iter().find(|t| t.label == h.label) {
                out.push(t.clone());
            } else if h.oneshot {
                out.push(Task::oneshot(&h.command, &root));
            }
        }
        for t in detected {
            if !out.iter().any(|x| x.label == t.label) {
                out.push(t);
            }
        }
        out
    }

    /// A command typed into Run Task…
    pub(crate) fn run_oneshot(&mut self, typed: &str) {
        let t = Task::oneshot(typed, &self.workspace_root);
        self.run_task(t);
    }
}
