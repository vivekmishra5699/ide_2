//! Which files belong to the workspace.
//!
//! The file finder, project search and @-mentions work from one flat list
//! built here with ripgrep's walker (`ignore`): `.gitignore` (at every
//! level), `.ignore`, `.git/info/exclude` and the global git excludes are
//! honoured, inside a repository or not. A few directories are always
//! skipped (VCS internals, `node_modules`, OS folders when `$HOME` is
//! opened), and build/virtualenv folders are skipped when they look like
//! one even without an ignore file.
//!
//! The explorer shows everything but dims ignored entries; `IgnoreCache`
//! answers that per entry with the same rules.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use ignore::gitignore::{Gitignore, GitignoreBuilder};
use ignore::{Match, WalkBuilder, WalkState};

/// Safety ceiling for the flat list (a whole disk opened by mistake).
pub const MAX_WORKSPACE_FILES: usize = 500_000;

/// Directories never descended into.
const ALWAYS_SKIP: &[&str] = &[".git", ".svn", ".hg", ".jj", "node_modules", ".DS_Store"];

/// Folders under `$HOME` that are not projects (only when the home folder
/// itself, or a parent of it, is the workspace).
const HOME_SKIP: &[&str] = &[
    "Library", "Pictures", "Movies", "Music", "Applications", ".Trash", ".cache", ".cargo", ".rustup", ".npm",
    ".yarn", ".m2", ".gradle", ".android", "Android", ".local", ".vscode", ".zed",
];

/// Whether `dir` (named `name`) is a generated folder we skip even when no
/// ignore file says so: a Cargo `target`, a Python virtualenv or cache.
fn generated_dir(dir: &Path, name: &str) -> bool {
    match name {
        "__pycache__" | ".pytest_cache" | ".mypy_cache" | ".ruff_cache" | ".tox" | ".next" | ".nuxt" | ".turbo"
        | ".parcel-cache" | ".dart_tool" | ".gradle" => true,
        "target" => dir.parent().is_some_and(|p| p.join("Cargo.toml").exists()),
        _ => dir.join("pyvenv.cfg").exists(),
    }
}

fn is_home_like(root: &Path) -> bool {
    dirs::home_dir().is_some_and(|h| h.starts_with(root))
}

/// Every text file of the workspace, sorted, plus whether the ceiling cut
/// the list short.
pub fn scan_workspace_files(root: &Path, is_binary_name: fn(&str) -> bool) -> (Vec<PathBuf>, bool) {
    let home_like = is_home_like(root);
    let out = Mutex::new(Vec::<PathBuf>::new());
    let full = std::sync::atomic::AtomicBool::new(false);
    let mut b = WalkBuilder::new(root);
    b.hidden(false)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .ignore(true)
        .parents(true)
        .require_git(false)
        .follow_links(false)
        .threads(std::thread::available_parallelism().map(|n| n.get().min(8)).unwrap_or(4))
        .filter_entry(move |e| {
            let Some(name) = e.file_name().to_str() else { return false };
            if ALWAYS_SKIP.contains(&name) {
                return false;
            }
            if e.file_type().is_some_and(|t| t.is_dir()) {
                if home_like && HOME_SKIP.contains(&name) {
                    return false;
                }
                if generated_dir(e.path(), name) {
                    return false;
                }
            }
            true
        });
    b.build_parallel().run(|| {
        let out = &out;
        let full = &full;
        Box::new(move |entry| {
            let Ok(entry) = entry else { return WalkState::Continue };
            if !entry.file_type().is_some_and(|t| t.is_file()) {
                return WalkState::Continue;
            }
            let Some(name) = entry.file_name().to_str() else { return WalkState::Continue };
            if is_binary_name(name) {
                return WalkState::Continue;
            }
            let mut v = out.lock().unwrap();
            if v.len() >= MAX_WORKSPACE_FILES {
                full.store(true, std::sync::atomic::Ordering::Relaxed);
                return WalkState::Quit;
            }
            v.push(entry.into_path());
            WalkState::Continue
        })
    });
    let mut v = out.into_inner().unwrap();
    v.sort_unstable();
    // The list lives as long as the folder is open, so store it compactly:
    // the walker builds each path by joining onto its parent, which leaves
    // it about twice the bytes it needs, in blocks scattered among what the
    // eight walker threads have since freed. Exact-size copies made here,
    // one after the other, take 37 MB instead of 65 for 210,000 files and
    // let the walkers' memory go back to the system.
    let v: Vec<PathBuf> = v.iter().map(|p| PathBuf::from(p.as_path())).collect();
    (v, full.into_inner())
}

/// Whether the folder holds at least one workspace text file (cheap: stops
/// at the first, looks at most three levels down).
pub fn has_any_file(root: &Path, is_binary_name: fn(&str) -> bool) -> bool {
    let home_like = is_home_like(root);
    WalkBuilder::new(root)
        .hidden(false)
        .require_git(false)
        .max_depth(Some(3))
        .filter_entry(move |e| {
            let name = e.file_name().to_str().unwrap_or("");
            !ALWAYS_SKIP.contains(&name) && !(home_like && HOME_SKIP.contains(&name))
        })
        .build()
        .flatten()
        .any(|e| e.file_type().is_some_and(|t| t.is_file()) && e.file_name().to_str().is_some_and(|n| !is_binary_name(n)))
}

/// Ignore rules for the explorer: one matcher per directory that has an
/// ignore file, built on first use.
pub struct IgnoreCache {
    root: PathBuf,
    per_dir: HashMap<PathBuf, Option<Gitignore>>,
    global: Option<Gitignore>,
}

impl IgnoreCache {
    pub fn new(root: &Path) -> Self {
        let (global, _) = Gitignore::global();
        Self { root: root.to_path_buf(), per_dir: HashMap::new(), global: (!global.is_empty()).then_some(global) }
    }

    /// Forget cached rules (an ignore file changed).
    pub fn clear(&mut self) {
        self.per_dir.clear();
    }

    fn matcher(&mut self, dir: &Path) -> Option<&Gitignore> {
        if !self.per_dir.contains_key(dir) {
            let mut b = GitignoreBuilder::new(dir);
            let mut any = false;
            for f in [".gitignore", ".ignore"] {
                let p = dir.join(f);
                if p.is_file() && b.add(&p).is_none() {
                    any = true;
                }
            }
            let exclude = dir.join(".git").join("info").join("exclude");
            if exclude.is_file() && b.add(&exclude).is_none() {
                any = true;
            }
            let m = if any { b.build().ok().filter(|g| !g.is_empty()) } else { None };
            self.per_dir.insert(dir.to_path_buf(), m);
        }
        self.per_dir.get(dir).and_then(|m| m.as_ref())
    }

    /// Whether `path` is ignored by the nearest rule that mentions it
    /// (deeper ignore files win, `!pattern` re-includes). Ancestors being
    /// ignored is the caller's business (the explorer passes it down).
    pub fn is_ignored(&mut self, path: &Path, is_dir: bool) -> bool {
        if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
            if ALWAYS_SKIP.contains(&name) {
                return true;
            }
            if is_dir && generated_dir(path, name) {
                return true;
            }
        }
        let mut cur = path.parent();
        let root = self.root.clone();
        while let Some(dir) = cur {
            if let Some(m) = self.matcher(dir) {
                match m.matched(path, is_dir) {
                    Match::Ignore(_) => return true,
                    Match::Whitelist(_) => return false,
                    Match::None => {}
                }
            }
            if dir == root || !dir.starts_with(&root) {
                break;
            }
            cur = dir.parent();
        }
        if let Some(g) = &self.global {
            if let Ok(rel) = path.strip_prefix(&root) {
                return g.matched(rel, is_dir).is_ignore();
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("ide2-scan-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn honours_gitignore_without_a_repo_and_has_no_small_cap() {
        let d = tmp("gi");
        std::fs::write(d.join(".gitignore"), "dist/\n*.log\n!keep.log\n").unwrap();
        std::fs::create_dir_all(d.join("dist")).unwrap();
        std::fs::write(d.join("dist/bundle.js"), "x").unwrap();
        std::fs::write(d.join("a.log"), "x").unwrap();
        std::fs::write(d.join("keep.log"), "x").unwrap();
        std::fs::write(d.join(".env"), "X=1").unwrap();
        std::fs::create_dir_all(d.join("src")).unwrap();
        for i in 0..6000 {
            std::fs::write(d.join(format!("src/f{i}.rs")), "").unwrap();
        }
        std::fs::create_dir_all(d.join("venv")).unwrap();
        std::fs::write(d.join("venv/pyvenv.cfg"), "home = /usr").unwrap();
        std::fs::write(d.join("venv/x.py"), "").unwrap();
        let (files, full) = scan_workspace_files(&d, |_| false);
        assert!(!full);
        let rel: Vec<String> = files.iter().map(|p| p.strip_prefix(&d).unwrap().to_string_lossy().to_string()).collect();
        assert!(rel.contains(&".env".to_string()));
        assert!(rel.contains(&"keep.log".to_string()));
        assert!(!rel.contains(&"a.log".to_string()));
        assert!(!rel.iter().any(|r| r.starts_with("dist")));
        assert!(!rel.iter().any(|r| r.starts_with("venv")));
        assert_eq!(rel.iter().filter(|r| r.starts_with("src/")).count(), 6000);

        let mut c = IgnoreCache::new(&d);
        assert!(c.is_ignored(&d.join("dist"), true));
        assert!(c.is_ignored(&d.join("a.log"), false));
        assert!(!c.is_ignored(&d.join("keep.log"), false));
        assert!(!c.is_ignored(&d.join("src"), true));
        assert!(c.is_ignored(&d.join("venv"), true));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn nested_gitignore_applies_below_its_folder() {
        let d = tmp("nested");
        std::fs::create_dir_all(d.join("web/out")).unwrap();
        std::fs::write(d.join("web/.gitignore"), "out\n").unwrap();
        std::fs::write(d.join("web/out/a.js"), "").unwrap();
        std::fs::write(d.join("web/app.js"), "").unwrap();
        std::fs::create_dir_all(d.join("out")).unwrap();
        std::fs::write(d.join("out/b.js"), "").unwrap();
        let (files, _) = scan_workspace_files(&d, |_| false);
        let rel: Vec<String> = files.iter().map(|p| p.strip_prefix(&d).unwrap().to_string_lossy().to_string()).collect();
        assert!(rel.contains(&"web/app.js".to_string()));
        assert!(rel.contains(&"out/b.js".to_string()));
        assert!(!rel.contains(&"web/out/a.js".to_string()));
        let mut c = IgnoreCache::new(&d);
        assert!(c.is_ignored(&d.join("web/out"), true));
        assert!(!c.is_ignored(&d.join("out"), true));
        let _ = std::fs::remove_dir_all(&d);
    }
}
