//! File watcher: tells the app when something under the workspace changed on
//! disk — an edit by Claude or another editor, a `git checkout`, a build
//! script writing a file — so open buffers, the explorer and git status can
//! catch up without a restart.
//!
//! The OS reports changes in bursts (a save is several events; a checkout is
//! hundreds), so events are collected for a short quiet period and delivered
//! as one `UserEvent::FsChanged`.

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use notify::{RecursiveMode, Watcher};
use winit::event_loop::EventLoopProxy;

use crate::UserEvent;

/// Quiet time after the last event before the batch is delivered.
const SETTLE: Duration = Duration::from_millis(180);

pub struct FsWatcher {
    // Dropping the watcher stops it (and ends the debounce thread).
    _watcher: notify::RecommendedWatcher,
}

/// Build output and dependency trees change constantly and are never shown;
/// git's own files matter only as "the repository state changed".
fn classify(root: &Path, path: &Path) -> Option<Change> {
    let rel = path.strip_prefix(root).unwrap_or(path);
    let mut parts = rel.components().map(|c| c.as_os_str().to_string_lossy());
    let first = parts.next()?;
    match first.as_ref() {
        "target" | "node_modules" | ".DS_Store" => None,
        ".git" => {
            // Lock files and object writes are noise; HEAD, the index and
            // refs are what status depends on.
            let name = rel.file_name()?.to_string_lossy();
            let second = parts.next().unwrap_or_default();
            if name.ends_with(".lock") || second == "objects" || second == "logs" {
                None
            } else {
                Some(Change::Git)
            }
        }
        _ => Some(Change::File),
    }
}

enum Change {
    File,
    Git,
}

impl FsWatcher {
    pub fn start(proxy: EventLoopProxy<UserEvent>, root: &Path) -> Option<Self> {
        let (tx, rx) = mpsc::channel::<notify::Result<notify::Event>>();
        let mut watcher = match notify::recommended_watcher(tx) {
            Ok(w) => w,
            Err(e) => {
                tracing::warn!("file watcher unavailable: {e}");
                return None;
            }
        };
        if let Err(e) = watcher.watch(root, RecursiveMode::Recursive) {
            tracing::warn!("could not watch {}: {e}", root.display());
            return None;
        }
        let root = root.to_path_buf();
        let spawned = std::thread::Builder::new().name("ide2-watch".into()).spawn(move || {
            // Ends when the watcher (the sender) is dropped.
            while let Ok(first) = rx.recv() {
                let mut paths: Vec<PathBuf> = Vec::new();
                let mut git = false;
                let mut structure = false;
                let mut take = |ev: notify::Result<notify::Event>| {
                    let Ok(ev) = ev else { return };
                    if matches!(ev.kind, notify::EventKind::Access(_)) {
                        return;
                    }
                    let creates_or_removes = matches!(
                        ev.kind,
                        notify::EventKind::Create(_) | notify::EventKind::Remove(_) | notify::EventKind::Modify(notify::event::ModifyKind::Name(_))
                    );
                    for p in ev.paths {
                        match classify(&root, &p) {
                            Some(Change::Git) => git = true,
                            Some(Change::File) => {
                                structure |= creates_or_removes;
                                if !paths.contains(&p) && paths.len() < 512 {
                                    paths.push(p);
                                }
                            }
                            None => {}
                        }
                    }
                };
                take(first);
                // Keep collecting until the burst has been quiet for a while.
                while let Ok(ev) = rx.recv_timeout(SETTLE) {
                    take(ev);
                }
                if !paths.is_empty() || git {
                    let _ = proxy.send_event(UserEvent::FsChanged { paths, structure, git });
                }
            }
        });
        if spawned.is_err() {
            return None;
        }
        Some(Self { _watcher: watcher })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_output_and_git_internals_are_filtered() {
        let root = Path::new("/w");
        assert!(classify(root, Path::new("/w/target/debug/app")).is_none());
        assert!(classify(root, Path::new("/w/node_modules/x/index.js")).is_none());
        assert!(classify(root, Path::new("/w/.git/index.lock")).is_none());
        assert!(classify(root, Path::new("/w/.git/objects/ab/cdef")).is_none());
        assert!(matches!(classify(root, Path::new("/w/.git/HEAD")), Some(Change::Git)));
        assert!(matches!(classify(root, Path::new("/w/.git/refs/heads/main")), Some(Change::Git)));
        assert!(matches!(classify(root, Path::new("/w/src/main.rs")), Some(Change::File)));
    }
}
