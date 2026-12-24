//! Whole-file texts of every file a set of changes touches, for the diff
//! views of many files (`diff_tab.rs`): the project's uncommitted changes
//! (staged and unstaged, as `git diff --cached` and `git diff` see them,
//! untracked files included), one commit or stash (against its first
//! parent), and the work tree against the merge base with another branch.
//!
//! libgit2, blocking: callers run these on a worker thread.

use std::path::{Path, PathBuf};

/// Which list a file of the project diff belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Section {
    /// A commit, a branch, two files: one list.
    Plain,
    /// HEAD ↔ index.
    Staged,
    /// Index ↔ work tree.
    Unstaged,
}

/// One changed file with both of its texts.
#[derive(Clone, Debug)]
pub struct Loaded {
    pub path: PathBuf,
    pub rel: String,
    pub section: Section,
    /// `M`odified, `A`dded, `D`eleted, `R`enamed, `U`ntracked, `T`ype changed.
    pub status: char,
    pub old: String,
    pub new: String,
    /// Shown instead of the text diff ("Binary file", "Too large to show").
    pub note: Option<String>,
}

/// Files larger than this are listed without their text.
const MAX_BYTES: usize = 2 << 20;

fn text_of(bytes: &[u8]) -> Result<String, String> {
    if bytes.len() > MAX_BYTES {
        return Err(format!("Too large to show ({} KB)", bytes.len() / 1024));
    }
    // A NUL in the first 8 KB: git's own binary test.
    if bytes[..bytes.len().min(8000)].contains(&0) {
        return Err("Binary file".into());
    }
    Ok(String::from_utf8_lossy(bytes).replace("\r\n", "\n"))
}

fn blob(repo: &git2::Repository, id: git2::Oid) -> Result<String, String> {
    if id.is_zero() {
        return Ok(String::new());
    }
    let b = repo.find_blob(id).map_err(|e| e.message().to_string())?;
    text_of(b.content())
}

fn disk(path: &Path) -> Result<String, String> {
    match std::fs::read(path) {
        Ok(b) => text_of(&b),
        Err(_) => Ok(String::new()),
    }
}

fn status_char(s: git2::Delta) -> char {
    match s {
        git2::Delta::Added => 'A',
        git2::Delta::Deleted => 'D',
        git2::Delta::Renamed | git2::Delta::Copied => 'R',
        git2::Delta::Untracked => 'U',
        git2::Delta::Typechange => 'T',
        _ => 'M',
    }
}

/// Every file of `diff`; the new side read from the work tree when
/// `new_from_disk`.
fn collect(repo: &git2::Repository, diff: &git2::Diff, section: Section, new_from_disk: bool, out: &mut Vec<Loaded>) {
    let workdir = repo.workdir().map(Path::to_path_buf).unwrap_or_default();
    for d in diff.deltas() {
        let status = d.status();
        if matches!(status, git2::Delta::Unmodified | git2::Delta::Ignored | git2::Delta::Unreadable) {
            continue;
        }
        let Some(rel_path) = d.new_file().path().or_else(|| d.old_file().path()).map(Path::to_path_buf) else { continue };
        let path = workdir.join(&rel_path);
        // A directory listed as untracked (an empty one, a nested repo).
        if new_from_disk && path.is_dir() {
            continue;
        }
        let old = blob(repo, d.old_file().id());
        let new = if status == git2::Delta::Deleted {
            Ok(String::new())
        } else if new_from_disk {
            disk(&path)
        } else {
            blob(repo, d.new_file().id())
        };
        let (old, new, note) = match (old, new) {
            (Ok(o), Ok(n)) => (o, n, None),
            (Err(e), _) | (_, Err(e)) => (String::new(), String::new(), Some(e)),
        };
        let mut rel = rel_path.to_string_lossy().replace('\\', "/");
        if status == git2::Delta::Renamed {
            if let Some(from) = d.old_file().path() {
                rel = format!("{} → {rel}", from.to_string_lossy());
            }
        }
        out.push(Loaded { path, rel, section, status: status_char(status), old, new, note });
    }
}

fn untracked_opts() -> git2::DiffOptions {
    let mut o = git2::DiffOptions::new();
    o.include_untracked(true).recurse_untracked_dirs(true).show_untracked_content(true);
    o
}

/// Staged (HEAD ↔ index) then unstaged (index ↔ work tree) changes.
pub fn project(root: &Path) -> Result<Vec<Loaded>, String> {
    let repo = git2::Repository::discover(root).map_err(|e| e.message().to_string())?;
    let head_tree = repo.head().ok().and_then(|h| h.peel_to_tree().ok());
    let index = repo.index().map_err(|e| e.message().to_string())?;
    let mut out = Vec::new();
    let staged = repo.diff_tree_to_index(head_tree.as_ref(), Some(&index), None).map_err(|e| e.message().to_string())?;
    collect(&repo, &staged, Section::Staged, false, &mut out);
    let unstaged = repo.diff_index_to_workdir(Some(&index), Some(&mut untracked_opts())).map_err(|e| e.message().to_string())?;
    collect(&repo, &unstaged, Section::Unstaged, true, &mut out);
    Ok(out)
}

/// One commit (any revision: a hash, `stash@{0}`) against its first
/// parent. Returns its title (`abc1234 Summary`) and files.
pub fn commit(root: &Path, rev: &str) -> Result<(String, Vec<Loaded>), String> {
    let repo = git2::Repository::discover(root).map_err(|e| e.message().to_string())?;
    let c = repo.revparse_single(rev).and_then(|o| o.peel_to_commit()).map_err(|e| e.message().to_string())?;
    let tree = c.tree().map_err(|e| e.message().to_string())?;
    let parent = c.parent(0).ok().and_then(|p| p.tree().ok());
    let mut diff = repo.diff_tree_to_tree(parent.as_ref(), Some(&tree), None).map_err(|e| e.message().to_string())?;
    let _ = diff.find_similar(None);
    let mut out = Vec::new();
    collect(&repo, &diff, Section::Plain, false, &mut out);
    let short = c.as_object().short_id().ok().and_then(|b| b.as_str().map(str::to_string)).unwrap_or_default();
    Ok((format!("{short}  {}", c.summary().unwrap_or("")), out))
}

/// The work tree (with everything committed since) against the merge base
/// of HEAD and `base`.
pub fn branch(root: &Path, base: &str) -> Result<(String, Vec<Loaded>), String> {
    let repo = git2::Repository::discover(root).map_err(|e| e.message().to_string())?;
    let head = repo.head().and_then(|h| h.peel_to_commit()).map_err(|e| e.message().to_string())?;
    let other = repo.revparse_single(base).and_then(|o| o.peel_to_commit()).map_err(|e| e.message().to_string())?;
    let mb = repo.merge_base(head.id(), other.id()).map_err(|e| e.message().to_string())?;
    let mb_tree = repo.find_commit(mb).and_then(|c| c.tree()).map_err(|e| e.message().to_string())?;
    let diff = repo.diff_tree_to_workdir_with_index(Some(&mb_tree), Some(&mut untracked_opts())).map_err(|e| e.message().to_string())?;
    let mut out = Vec::new();
    collect(&repo, &diff, Section::Plain, true, &mut out);
    let short = mb.to_string().chars().take(7).collect::<String>();
    Ok((format!("Changes since {base} (merge base {short})"), out))
}

/// Two files picked by hand.
pub fn files(a: &Path, b: &Path, root: &Path) -> Vec<Loaded> {
    let rel = |p: &Path| p.strip_prefix(root).unwrap_or(p).to_string_lossy().replace('\\', "/");
    let (old, new) = (disk(a), disk(b));
    let (old, new, note) = match (old, new) {
        (Ok(o), Ok(n)) => (o, n, None),
        (Err(e), _) | (_, Err(e)) => (String::new(), String::new(), Some(e)),
    };
    vec![Loaded { path: b.to_path_buf(), rel: format!("{} ↔ {}", rel(a), rel(b)), section: Section::Plain, status: 'M', old, new, note }]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sh(dir: &Path, args: &[&str]) {
        let ok = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@t")
            .output()
            .unwrap()
            .status
            .success();
        assert!(ok, "git {args:?}");
    }

    #[test]
    fn project_branch_and_commit_lists() {
        let dir = std::env::temp_dir().join(format!("ide2-diffgit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        sh(&dir, &["init", "-q", "-b", "main"]);
        std::fs::write(dir.join("a.txt"), "one\ntwo\n").unwrap();
        std::fs::write(dir.join("b.txt"), "bee\n").unwrap();
        sh(&dir, &["add", "-A"]);
        sh(&dir, &["commit", "-qm", "init"]);
        sh(&dir, &["checkout", "-qb", "topic"]);
        std::fs::write(dir.join("b.txt"), "bee\nbuzz\n").unwrap();
        sh(&dir, &["commit", "-qam", "buzz"]);
        // Staged change to a, unstaged change on top, an untracked file.
        std::fs::write(dir.join("a.txt"), "one\nTWO\n").unwrap();
        sh(&dir, &["add", "a.txt"]);
        std::fs::write(dir.join("a.txt"), "one\nTWO\nthree\n").unwrap();
        std::fs::write(dir.join("new.txt"), "fresh\n").unwrap();
        std::fs::write(dir.join("bin.dat"), [0u8, 1, 2, 3]).unwrap();

        let p = project(&dir).unwrap();
        let got: Vec<(Section, &str, char)> = p.iter().map(|l| (l.section, l.rel.as_str(), l.status)).collect();
        assert_eq!(got, vec![(Section::Staged, "a.txt", 'M'), (Section::Unstaged, "a.txt", 'M'), (Section::Unstaged, "bin.dat", 'U'), (Section::Unstaged, "new.txt", 'U')]);
        assert_eq!((p[0].old.as_str(), p[0].new.as_str()), ("one\ntwo\n", "one\nTWO\n"));
        assert_eq!((p[1].old.as_str(), p[1].new.as_str()), ("one\nTWO\n", "one\nTWO\nthree\n"));
        assert_eq!(p[2].note.as_deref(), Some("Binary file"));

        let (title, c) = commit(&dir, "HEAD").unwrap();
        assert!(title.ends_with("buzz"), "{title}");
        assert_eq!(c.len(), 1);
        assert_eq!((c[0].old.as_str(), c[0].new.as_str()), ("bee\n", "bee\nbuzz\n"));

        let (_, b) = branch(&dir, "main").unwrap();
        let names: Vec<&str> = b.iter().map(|l| l.rel.as_str()).collect();
        assert_eq!(names, vec!["a.txt", "b.txt", "bin.dat", "new.txt"]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
