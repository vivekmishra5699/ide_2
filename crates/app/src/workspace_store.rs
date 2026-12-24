//! What the app remembers about folders and files beyond the tab list of
//! `session.rs`: the recently opened folders (Open Recent), each folder's
//! window frame and editor layout (split groups, which tab is in which
//! group, pinned and preview tabs), and each file's view state (cursor,
//! scroll, folds) so a file reopened later — also after a restart — comes
//! back as it was left. Kept in `config_dir()/workspaces.json`.
//!
//! Every write reads the file first and changes only its own part, so two
//! windows (two processes) don't undo each other's recent list.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Folders kept in Open Recent.
pub const MAX_RECENT: usize = 30;
/// Files whose view state is kept (the oldest are forgotten).
pub const MAX_FILES: usize = 400;
/// Folders whose window frame and layout are kept.
pub const MAX_WORKSPACES: usize = 60;

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct Store {
    /// Newest first.
    #[serde(default)]
    pub recent: Vec<RecentEntry>,
    #[serde(default)]
    pub workspaces: HashMap<String, WorkspaceState>,
    /// Newest last.
    #[serde(default)]
    pub files: Vec<FileState>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct RecentEntry {
    pub path: PathBuf,
    /// Seconds since the epoch when it was last opened.
    #[serde(default)]
    pub opened: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct WorkspaceState {
    #[serde(default)]
    pub window: Option<WindowFrame>,
    #[serde(default)]
    pub layout: Option<Layout>,
    /// When this entry was last written (the oldest entries go first).
    #[serde(default)]
    pub touched: u64,
    /// The Problems panel's filter (`problems_filter.rs`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problems_filter: Option<crate::problems_filter::Saved>,
    /// Zen mode was on (it comes back on the next launch, as VS Code's
    /// `zenMode.restore`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub zen: bool,
}

/// The window's outer frame in logical points, and whether it was full
/// screen (the frame is then the one it had before going full screen).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, Default, PartialEq)]
pub struct WindowFrame {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    #[serde(default)]
    pub fullscreen: bool,
    #[serde(default)]
    pub maximized: bool,
}

/// The editor groups and their tabs, in strip order.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct Layout {
    pub groups: usize,
    pub ratio: f32,
    pub tabs: Vec<LayoutTab>,
    /// Index into `tabs` of the active tab.
    #[serde(default)]
    pub active: Option<usize>,
    /// Per group: index into `tabs` of the tab it shows.
    #[serde(default)]
    pub group_active: Vec<Option<usize>>,
    /// How the groups are split (`panes.rs`); absent in sessions from
    /// before panes, which had at most two groups side by side (`ratio`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tree: Option<crate::panes::Node>,
    /// The maximised group.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zoom: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct LayoutTab {
    pub path: PathBuf,
    #[serde(default)]
    pub group: usize,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub preview: bool,
}

/// Where a file was left: caret, first line on screen, folded headers.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct FileState {
    pub path: PathBuf,
    pub line: usize,
    pub col: usize,
    #[serde(default)]
    pub top: u32,
    /// Header lines of the folded regions.
    #[serde(default)]
    pub folds: Vec<u32>,
    /// Line count when saved: folds are only put back on the same text
    /// shape (a file changed elsewhere would fold the wrong blocks).
    #[serde(default)]
    pub lines: usize,
}

pub fn path() -> PathBuf {
    crate::settings::config_dir().join("workspaces.json")
}

pub fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

pub fn key(workspace: &Path) -> String {
    workspace.to_string_lossy().to_string()
}

pub fn load() -> Store {
    std::fs::read_to_string(path()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

/// Read, change, write back (only when something changed).
pub fn update(f: impl FnOnce(&mut Store)) -> Store {
    let mut store = load();
    let before = store.clone();
    f(&mut store);
    store.trim();
    if store != before {
        save(&store);
    }
    store
}

fn save(store: &Store) {
    let p = path();
    if let Some(parent) = p.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    match serde_json::to_string(store) {
        Ok(json) => {
            // Written beside and renamed over, so a crash mid-write never
            // leaves half a file.
            let tmp = p.with_extension("json.tmp");
            if std::fs::write(&tmp, json).is_ok() {
                let _ = std::fs::rename(&tmp, &p);
            }
        }
        Err(e) => tracing::warn!("workspaces.json encode failed: {e}"),
    }
}

impl Store {
    /// Put `folder` first in the recent list.
    pub fn note_recent(&mut self, folder: &Path) {
        self.recent.retain(|r| r.path != folder);
        self.recent.insert(0, RecentEntry { path: folder.to_path_buf(), opened: now_secs() });
    }

    pub fn remove_recent(&mut self, folder: &Path) {
        self.recent.retain(|r| r.path != folder);
    }

    pub fn workspace(&self, folder: &Path) -> Option<&WorkspaceState> {
        self.workspaces.get(&key(folder))
    }

    pub fn workspace_mut(&mut self, folder: &Path) -> &mut WorkspaceState {
        let w = self.workspaces.entry(key(folder)).or_default();
        w.touched = now_secs();
        w
    }

    pub fn file_state(&self, path: &Path) -> Option<&FileState> {
        self.files.iter().rev().find(|f| f.path == path)
    }

    /// Remember `state` (replacing what was known about its file).
    pub fn put_file_state(&mut self, state: FileState) {
        self.files.retain(|f| f.path != state.path);
        self.files.push(state);
    }

    /// Keep every list within its bound.
    pub fn trim(&mut self) {
        self.recent.truncate(MAX_RECENT);
        if self.files.len() > MAX_FILES {
            let extra = self.files.len() - MAX_FILES;
            self.files.drain(..extra);
        }
        if self.workspaces.len() > MAX_WORKSPACES {
            let mut by_age: Vec<(u64, String)> = self.workspaces.iter().map(|(k, w)| (w.touched, k.clone())).collect();
            by_age.sort();
            for (_, k) in by_age.into_iter().take(self.workspaces.len() - MAX_WORKSPACES) {
                self.workspaces.remove(&k);
            }
        }
    }
}

/// `frame` moved onto one of `screens` (`(x, y, w, h)` in logical points):
/// unchanged when its title bar is on a screen; otherwise placed on the
/// first screen (the main one). Never larger than the screen it lands on,
/// never smaller than `min`.
pub fn clamp_frame(frame: WindowFrame, screens: &[(f64, f64, f64, f64)], min: (f64, f64)) -> WindowFrame {
    let mut f = frame;
    f.w = f.w.max(min.0);
    f.h = f.h.max(min.1);
    if screens.is_empty() {
        return f;
    }
    // The strip the window is dragged by must be reachable: at least 80
    // points of its top 30 on one screen.
    let grab = |s: &(f64, f64, f64, f64)| {
        let ix = (f.x + f.w).min(s.0 + s.2) - f.x.max(s.0);
        let iy = (f.y + 30.0).min(s.1 + s.3) - f.y.max(s.1);
        ix >= 80.0 && iy >= 10.0
    };
    let screen = match screens.iter().find(|s| grab(s)) {
        Some(s) => *s,
        None => {
            let s = screens[0];
            f.x = s.0 + 40.0;
            f.y = s.1 + 40.0;
            s
        }
    };
    f.w = f.w.min(screen.2).max(min.0.min(screen.2));
    f.h = f.h.min(screen.3).max(min.1.min(screen.3));
    // Inside the screen it is on.
    f.x = f.x.clamp(screen.0, (screen.0 + screen.2 - f.w).max(screen.0));
    f.y = f.y.clamp(screen.1, (screen.1 + screen.3 - f.h).max(screen.1));
    f
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recent_is_newest_first_without_duplicates_and_bounded() {
        let mut s = Store::default();
        for i in 0..40 {
            s.note_recent(Path::new(&format!("/p/{i}")));
        }
        s.note_recent(Path::new("/p/5"));
        s.trim();
        assert_eq!(s.recent.len(), MAX_RECENT);
        assert_eq!(s.recent[0].path, PathBuf::from("/p/5"));
        assert_eq!(s.recent.iter().filter(|r| r.path == Path::new("/p/5")).count(), 1);
        s.remove_recent(Path::new("/p/5"));
        assert_eq!(s.recent[0].path, PathBuf::from("/p/39"));
    }

    #[test]
    fn file_states_are_bounded_and_replaced() {
        let mut s = Store::default();
        for i in 0..(MAX_FILES + 10) {
            s.put_file_state(FileState { path: PathBuf::from(format!("/f/{i}")), line: i, ..Default::default() });
        }
        s.put_file_state(FileState { path: PathBuf::from("/f/20"), line: 7, ..Default::default() });
        s.trim();
        assert_eq!(s.files.len(), MAX_FILES);
        assert_eq!(s.file_state(Path::new("/f/20")).map(|f| f.line), Some(7));
        assert!(s.file_state(Path::new("/f/0")).is_none(), "oldest forgotten");
    }

    #[test]
    fn frames_off_every_screen_come_back_onto_the_main_one() {
        let screens = [(0.0, 0.0, 1920.0, 1080.0)];
        let on = WindowFrame { x: 100.0, y: 120.0, w: 1100.0, h: 700.0, ..Default::default() };
        assert_eq!(clamp_frame(on, &screens, (880.0, 520.0)), on);
        let off = WindowFrame { x: 5000.0, y: 3000.0, w: 1100.0, h: 700.0, ..Default::default() };
        let c = clamp_frame(off, &screens, (880.0, 520.0));
        assert!(c.x >= 0.0 && c.x + c.w <= 1920.0 && c.y >= 0.0 && c.y + c.h <= 1080.0, "{c:?}");
        let huge = WindowFrame { x: 0.0, y: 0.0, w: 5000.0, h: 4000.0, ..Default::default() };
        let c = clamp_frame(huge, &screens, (880.0, 520.0));
        assert_eq!((c.w, c.h), (1920.0, 1080.0));
        // A second screen to the left (negative x) keeps a window there.
        let two = [(0.0, 0.0, 1920.0, 1080.0), (-1440.0, 0.0, 1440.0, 900.0)];
        let left = WindowFrame { x: -1300.0, y: 50.0, w: 1000.0, h: 700.0, ..Default::default() };
        assert_eq!(clamp_frame(left, &two, (880.0, 520.0)), left);
    }
}
