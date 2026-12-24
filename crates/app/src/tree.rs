//! Workspace file tree with expand/collapse. Lazy walk — we only enumerate
//! a directory when it's expanded. Caches the flattened row list so the
//! renderer + hit-test can index by visible-row number without rewalking
//! the filesystem each frame.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// One visible row in the tree.
#[derive(Debug, Clone)]
pub struct TreeRow {
    pub path: PathBuf,
    pub is_dir: bool,
    pub depth: usize,
    /// File or directory name only (no full path).
    pub name: String,
    /// Matched by `.gitignore` & co. (drawn dimmed, like VS Code).
    pub ignored: bool,
    /// The input row of an in-place New File / New Folder (not on disk).
    pub placeholder: bool,
}

pub struct WorkspaceTree {
    pub root: PathBuf,
    pub expanded: HashSet<PathBuf>,
    pub rows: Vec<TreeRow>,
    /// The keyboard selection (by path, so it survives rebuilds).
    pub selected: Option<PathBuf>,
    /// Multi-selection (⌘-click, ⇧-click, ⇧↑↓, ⌘A): every selected path,
    /// `selected` being the one the keyboard moves from. It only counts
    /// while it contains `selected`, so code that just sets `selected`
    /// gets a single selection again.
    pub marked: Vec<PathBuf>,
    /// Where a ⇧-click / ⇧↑↓ range starts.
    pub anchor: Option<PathBuf>,
    /// Single-child folder chains shown as one row (`a/b/c`), whose path
    /// is the innermost folder (setting `explorer_compact_folders`).
    pub compact: bool,
    /// Type-to-filter: only these entries are listed (matches and the
    /// folders holding them), and `filter_open` folders show expanded.
    pub filter_keep: Option<HashSet<PathBuf>>,
    pub filter_open: HashSet<PathBuf>,
    /// An in-place New File / New Folder: the directory it goes in and
    /// whether it is a folder. `rebuild` shows it as a placeholder row.
    pub pending_new: Option<(PathBuf, bool)>,
    ignore: crate::scan::IgnoreCache,
}

impl WorkspaceTree {
    pub fn new(root: PathBuf) -> Self {
        let mut t = Self {
            root: root.clone(),
            expanded: HashSet::new(),
            rows: Vec::new(),
            selected: None,
            marked: Vec::new(),
            anchor: None,
            compact: false,
            filter_keep: None,
            filter_open: HashSet::new(),
            pending_new: None,
            ignore: crate::scan::IgnoreCache::new(&root),
        };
        t.expanded.insert(root);
        t.rebuild();
        t
    }

    /// Re-anchor at a new project root.
    pub fn set_root(&mut self, root: PathBuf) {
        self.ignore = crate::scan::IgnoreCache::new(&root);
        self.root = root.clone();
        self.expanded.clear();
        self.expanded.insert(root);
        self.selected = None;
        self.marked.clear();
        self.anchor = None;
        self.filter_keep = None;
        self.filter_open.clear();
        self.pending_new = None;
        self.rebuild();
    }

    /// Whether a folder's row shows its contents (expanded, or opened by
    /// type-to-filter).
    pub fn is_open(&self, path: &Path) -> bool {
        self.expanded.contains(path) || self.filter_open.contains(path)
    }

    /// Whether more than one entry is selected.
    pub fn multi(&self) -> bool {
        self.marked.len() > 1 && self.selected.as_ref().is_some_and(|s| self.marked.contains(s))
    }

    /// Every selected path: the multi-selection in row order, or just the
    /// keyboard selection.
    pub fn selection(&self) -> Vec<PathBuf> {
        if !self.multi() {
            return self.selected.iter().cloned().collect();
        }
        let mut out: Vec<PathBuf> = self.rows.iter().filter(|r| !r.placeholder && self.marked.contains(&r.path)).map(|r| r.path.clone()).collect();
        // Selected entries inside a folder collapsed since: after the rest.
        for p in &self.marked {
            if !out.contains(p) {
                out.push(p.clone());
            }
        }
        out
    }

    /// Whether `path` is drawn selected.
    pub fn is_selected(&self, path: &Path) -> bool {
        if self.multi() {
            self.marked.iter().any(|p| p == path)
        } else {
            self.selected.as_deref() == Some(path)
        }
    }

    /// A plain click / arrow: just this entry.
    pub fn select_only(&mut self, path: PathBuf) {
        self.marked.clear();
        self.anchor = Some(path.clone());
        self.selected = Some(path);
    }

    /// ⌘-click: add or remove one entry.
    pub fn toggle_mark(&mut self, path: PathBuf) {
        if !self.multi() {
            self.marked = self.selected.iter().cloned().collect();
        }
        if let Some(i) = self.marked.iter().position(|p| *p == path) {
            self.marked.remove(i);
            // The keyboard selection moves to another selected entry.
            if self.selected.as_ref() == Some(&path) {
                self.selected = self.marked.last().cloned();
            }
        } else {
            self.marked.push(path.clone());
            self.selected = Some(path.clone());
        }
        self.anchor = Some(path);
    }

    /// ⇧-click / ⇧↑↓: every row from the anchor to `path`.
    pub fn select_range(&mut self, path: PathBuf) {
        let anchor = self.anchor.clone().or_else(|| self.selected.clone()).unwrap_or_else(|| path.clone());
        let a = self.rows.iter().position(|r| r.path == anchor && !r.placeholder);
        let b = self.rows.iter().position(|r| r.path == path && !r.placeholder);
        let (Some(a), Some(b)) = (a, b) else {
            self.select_only(path);
            return;
        };
        let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
        self.marked = self.rows[lo..=hi].iter().filter(|r| !r.placeholder).map(|r| r.path.clone()).collect();
        self.anchor = Some(anchor);
        self.selected = Some(path);
    }

    /// ⌘A: every visible row.
    pub fn select_all(&mut self) {
        self.marked = self.rows.iter().filter(|r| !r.placeholder).map(|r| r.path.clone()).collect();
        if self.selected.as_ref().is_none_or(|s| !self.marked.contains(s)) {
            self.selected = self.marked.first().cloned();
        }
    }

    /// Row index of the selection, if it is visible.
    pub fn selected_index(&self) -> Option<usize> {
        let sel = self.selected.as_ref()?;
        self.rows.iter().position(|r| &r.path == sel && !r.placeholder)
    }

    /// Row index of the placeholder row, if one is showing.
    pub fn placeholder_index(&self) -> Option<usize> {
        self.rows.iter().position(|r| r.placeholder)
    }

    /// Path the placeholder row stands for (never exists on disk).
    pub fn placeholder_path(dir: &Path) -> PathBuf {
        dir.join("\u{0}new")
    }

    /// Collapse every directory except the root.
    pub fn collapse_all(&mut self) {
        self.expanded.clear();
        self.expanded.insert(self.root.clone());
        self.rebuild();
    }

    /// Expand every ancestor of `path` so it appears in `rows`.
    pub fn reveal(&mut self, path: &Path) {
        let mut changed = false;
        let mut cur = path.parent();
        while let Some(dir) = cur {
            if !dir.starts_with(&self.root) {
                break;
            }
            if self.expanded.insert(dir.to_path_buf()) {
                changed = true;
            }
            if dir == self.root {
                break;
            }
            cur = dir.parent();
        }
        if changed {
            self.rebuild();
        }
    }

    /// Toggle expand state for a directory and rebuild rows.
    pub fn toggle(&mut self, path: &Path) {
        if !self.expanded.remove(path) {
            self.expanded.insert(path.to_path_buf());
        }
        self.rebuild();
    }

    /// Rebuild the flat `rows` list from the current `expanded` set.
    pub fn rebuild(&mut self) {
        self.rows.clear();
        // Entries deleted or moved away leave the selection.
        if !self.marked.is_empty() {
            self.marked.retain(|p| std::fs::symlink_metadata(p).is_ok());
        }
        // An ignore file may have changed (rebuild follows fs events).
        self.ignore.clear();
        let root = self.root.clone();
        if let Some((dir, is_dir)) = self.pending_new.clone() {
            if dir == root {
                self.rows.push(TreeRow { path: Self::placeholder_path(&dir), is_dir, depth: 0, name: String::new(), ignored: false, placeholder: true });
            }
        }
        self.visit(&root, 0, false);
    }

    fn visit(&mut self, dir: &Path, depth: usize, parent_ignored: bool) {
        let Ok(read) = std::fs::read_dir(dir) else { return };
        let mut entries: Vec<(PathBuf, bool, String)> = read
            .flatten()
            .filter_map(|e| {
                let p = e.path();
                let name_os = p.file_name()?;
                let name = name_os.to_str()?.to_string();
                if !show_entry(&name) {
                    return None;
                }
                let is_dir = e.file_type().ok()?.is_dir();
                Some((p, is_dir, name))
            })
            .collect();
        // Directories first, then files; alphabetical within each group.
        entries.sort_by(|a, b| {
            // is_dir DESC then name ASC
            b.1.cmp(&a.1)
                .then_with(|| a.2.to_lowercase().cmp(&b.2.to_lowercase()))
        });

        for (path, is_dir, name) in entries {
            if self.filter_keep.as_ref().is_some_and(|k| !k.contains(&path)) {
                continue;
            }
            let ignored = parent_ignored || self.ignore.is_ignored(&path, is_dir);
            // A folder whose only entry is a folder: one row `a/b/c`.
            let (path, name) = if is_dir && self.compact && self.filter_keep.is_none() { compact_chain(path, name, self.pending_new.as_ref().map(|p| p.0.as_path())) } else { (path, name) };
            self.rows.push(TreeRow {
                path: path.clone(),
                is_dir,
                depth,
                name,
                ignored,
                placeholder: false,
            });
            if is_dir && (self.expanded.contains(&path) || self.filter_open.contains(&path)) {
                if let Some((dir, new_is_dir)) = self.pending_new.clone() {
                    if dir == path {
                        self.rows.push(TreeRow { path: Self::placeholder_path(&dir), is_dir: new_is_dir, depth: depth + 1, name: String::new(), ignored: false, placeholder: true });
                    }
                }
                self.visit(&path, depth + 1, ignored);
            }
        }
    }
}

/// Follow a chain of folders that each hold just one folder: the innermost
/// one's path, and the names joined by `/`. A pending New File / Folder in
/// a folder of the chain stops it there (so the input row has its place).
fn compact_chain(mut path: PathBuf, mut name: String, stop: Option<&Path>) -> (PathBuf, String) {
    for _ in 0..64 {
        if stop == Some(path.as_path()) {
            break;
        }
        let Ok(rd) = std::fs::read_dir(&path) else { break };
        let mut only: Option<(PathBuf, String)> = None;
        let mut count = 0;
        for e in rd.flatten() {
            let Some(n) = e.file_name().to_str().map(str::to_string) else { continue };
            if !show_entry(&n) {
                continue;
            }
            count += 1;
            if count > 1 {
                break;
            }
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                only = Some((e.path(), n));
            }
        }
        match only {
            Some((p, n)) if count == 1 => {
                path = p;
                name = format!("{name}/{n}");
            }
            _ => break,
        }
    }
    (path, name)
}

/// Names never shown in the tree: VCS internals and Finder metadata.
/// Everything else is listed; ignored entries are only dimmed.
fn show_entry(name: &str) -> bool {
    !matches!(name, ".git" | ".svn" | ".hg" | ".jj" | ".DS_Store")
}

/// In a background test run (`IDE2_SCRIPT` / `IDE2_BACKGROUND`) "the
/// Trash" is a folder in the config dir, so fixture deletes never pile up
/// in the real one. `None`: not a test run.
fn test_trash(path: &Path) -> Option<Result<(), String>> {
    // Unit tests never touch the real Trash (nor the real config folder).
    let dir = if cfg!(test) {
        std::env::temp_dir().join(format!("ide2-test-trash-{}", std::process::id()))
    } else if crate::background_launch() {
        crate::settings::config_dir().join("test-trash")
    } else {
        return None;
    };
    let name = path.file_name()?.to_string_lossy().to_string();
    let _ = std::fs::create_dir_all(&dir);
    let mut to = dir.join(&name);
    let mut n = 2;
    while std::fs::symlink_metadata(&to).is_ok() {
        to = dir.join(format!("{name} {n}"));
        n += 1;
    }
    Some(std::fs::rename(path, &to).map_err(|e| e.to_string()))
}

/// Move `path` (file or folder) to the Trash, where Finder can put it back.
#[cfg(target_os = "macos")]
pub fn move_to_trash(path: &Path) -> Result<(), String> {
    if let Some(r) = test_trash(path) {
        return r;
    }
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    let c = std::ffi::CString::new(path.to_string_lossy().as_bytes()).map_err(|e| e.to_string())?;
    unsafe {
        let ns: *mut AnyObject = msg_send![class!(NSString), stringWithUTF8String: c.as_ptr()];
        if ns.is_null() {
            return Err("bad path".into());
        }
        let url: *mut AnyObject = msg_send![class!(NSURL), fileURLWithPath: ns];
        let fm: *mut AnyObject = msg_send![class!(NSFileManager), defaultManager];
        let mut err: *mut AnyObject = std::ptr::null_mut();
        let ok: bool = msg_send![fm, trashItemAtURL: url, resultingItemURL: std::ptr::null_mut::<*mut AnyObject>(), error: &mut err];
        if ok {
            return Ok(());
        }
        if !err.is_null() {
            let desc: *mut AnyObject = msg_send![err, localizedDescription];
            let utf8: *const std::ffi::c_char = msg_send![desc, UTF8String];
            if !utf8.is_null() {
                return Err(std::ffi::CStr::from_ptr(utf8).to_string_lossy().into_owned());
            }
        }
        Err("could not move to the Trash".into())
    }
}

/// Without a Trash to use, delete for good.
#[cfg(not(target_os = "macos"))]
pub fn move_to_trash(path: &Path) -> Result<(), String> {
    if let Some(r) = test_trash(path) {
        return r;
    }
    let r = if path.is_dir() { std::fs::remove_dir_all(path) } else { std::fs::remove_file(path) };
    r.map_err(|e| e.to_string())
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    #[test]
    fn trash_moves_a_file_away() {
        let dir = std::env::temp_dir().join(format!("ide2-trash-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("gone.txt");
        std::fs::write(&f, "x").unwrap();
        super::move_to_trash(&f).unwrap();
        assert!(!f.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod selection_tests {
    use super::*;

    fn fixture(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("ide2-tree-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("a/b/c")).unwrap();
        std::fs::create_dir_all(d.join("src")).unwrap();
        std::fs::write(d.join("a/b/c/x.rs"), "").unwrap();
        std::fs::write(d.join("src/one.rs"), "").unwrap();
        std::fs::write(d.join("src/two.rs"), "").unwrap();
        std::fs::write(d.join("z.txt"), "").unwrap();
        d
    }

    fn names(t: &WorkspaceTree) -> Vec<String> {
        t.rows.iter().map(|r| r.name.clone()).collect()
    }

    #[test]
    fn multi_selection_toggles_ranges_and_survives_rebuilds() {
        let d = fixture("sel");
        let mut t = WorkspaceTree::new(d.clone());
        t.expanded.insert(d.join("src"));
        t.rebuild();
        assert_eq!(names(&t), ["a", "src", "one.rs", "two.rs", "z.txt"]);
        t.select_only(d.join("src/one.rs"));
        assert!(!t.multi());
        t.toggle_mark(d.join("z.txt"));
        assert_eq!(t.selection(), vec![d.join("src/one.rs"), d.join("z.txt")]);
        // Code that just sets `selected` gets a single selection back.
        t.selected = Some(d.join("a"));
        assert_eq!(t.selection(), vec![d.join("a")]);
        // A range from the anchor, either direction.
        t.select_only(d.join("src/two.rs"));
        t.select_range(d.join("a"));
        assert_eq!(t.selection(), vec![d.join("a"), d.join("src"), d.join("src/one.rs"), d.join("src/two.rs")]);
        t.select_range(d.join("z.txt"));
        assert_eq!(t.selection(), vec![d.join("src/two.rs"), d.join("z.txt")]);
        // A rebuild keeps it; an entry deleted on disk leaves it.
        std::fs::remove_file(d.join("z.txt")).unwrap();
        t.rebuild();
        assert_eq!(t.marked, vec![d.join("src/two.rs")]);
        t.select_all();
        assert_eq!(t.selection().len(), t.rows.len());
        // ⌘-click off the keyboard selection moves it to another entry.
        t.select_only(d.join("a"));
        t.toggle_mark(d.join("src"));
        t.toggle_mark(d.join("src"));
        assert_eq!(t.selected, Some(d.join("a")));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn compact_folders_join_single_child_chains() {
        let d = fixture("compact");
        let mut t = WorkspaceTree::new(d.clone());
        t.compact = true;
        t.rebuild();
        assert_eq!(names(&t), ["a/b/c", "src", "z.txt"]);
        assert_eq!(t.rows[0].path, d.join("a/b/c"));
        t.toggle(&d.join("a/b/c"));
        assert_eq!(names(&t), ["a/b/c", "x.rs", "src", "z.txt"]);
        // A second entry in `b` breaks the chain there.
        std::fs::write(d.join("a/b/y.rs"), "").unwrap();
        t.rebuild();
        assert_eq!(t.rows[0].name, "a/b");
        // A New File placeholder in `a` stops the chain at `a`.
        t.pending_new = Some((d.join("a"), false));
        t.expanded.insert(d.join("a"));
        t.rebuild();
        assert_eq!(names(&t)[..3], ["a".to_string(), String::new(), "b".to_string()]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn filter_lists_only_kept_entries_opened() {
        let d = fixture("filter");
        let mut t = WorkspaceTree::new(d.clone());
        t.filter_keep = Some([d.join("src"), d.join("src/two.rs")].into_iter().collect());
        t.filter_open = [d.join("src")].into_iter().collect();
        t.rebuild();
        assert_eq!(names(&t), ["src", "two.rs"]);
        assert!(t.is_open(&d.join("src")));
        let _ = std::fs::remove_dir_all(&d);
    }
}
