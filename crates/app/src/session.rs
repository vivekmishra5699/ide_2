//! Per-workspace session: which files were open, the active tab, cursor
//! positions and the recent-files list. Saved to `sessions.json` in the
//! config dir (`settings::config_dir()`: `~/Library/Application
//! Support/ide2` on macOS) on quit and after tab changes; restored
//! when the same workspace is opened again (Zed/VS Code "restore last
//! session").

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SessionFile {
    pub path: PathBuf,
    pub line: usize,
    pub col: usize,
    pub top_line: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Session {
    pub open: Vec<SessionFile>,
    pub active: usize,
    #[serde(default)]
    pub recent: Vec<PathBuf>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct Store {
    sessions: HashMap<String, Session>,
}

fn path() -> PathBuf {
    crate::settings::config_dir().join("sessions.json")
}

fn load_store() -> Store {
    std::fs::read_to_string(path())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

/// The saved session for `workspace`, if any.
pub fn load(workspace: &Path) -> Option<Session> {
    let store = load_store();
    store.sessions.get(&workspace.to_string_lossy().to_string()).cloned()
}

/// Persist `session` for `workspace`. Best-effort; failures are logged.
pub fn save(workspace: &Path, session: &Session) {
    let mut store = load_store();
    store
        .sessions
        .insert(workspace.to_string_lossy().to_string(), session.clone());
    // Keep the file from growing forever.
    if store.sessions.len() > 40 {
        let mut keys: Vec<String> = store.sessions.keys().cloned().collect();
        keys.sort();
        for k in keys.into_iter().take(store.sessions.len() - 40) {
            store.sessions.remove(&k);
        }
    }
    let p = path();
    if let Some(parent) = p.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    match serde_json::to_string_pretty(&store) {
        Ok(json) => {
            if let Err(e) = std::fs::write(&p, json) {
                tracing::warn!("session save failed: {e}");
            }
        }
        Err(e) => tracing::warn!("session encode failed: {e}"),
    }
}
