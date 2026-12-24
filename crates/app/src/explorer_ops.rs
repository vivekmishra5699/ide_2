//! File operations behind the explorer's copy / cut / paste / duplicate and
//! drag and drop: names for copies (`name copy.ext`, `name copy 2.ext`),
//! recursive copies with progress, the checks that refuse a move into
//! itself, and the macOS pasteboard (file URLs, so Finder and the explorer
//! can paste each other's files).
//!
//! No UI here; `explorer.rs` drives these from the app.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

/// `name` split into the part a copy suffix goes after and the extension
/// kept at the end: `main.rs` → (`main`, `.rs`), `.env` → (`.env`, ``),
/// a folder keeps its whole name.
fn split_name(name: &str, is_dir: bool) -> (&str, &str) {
    if is_dir {
        return (name, "");
    }
    match name.rfind('.') {
        Some(dot) if dot > 0 => (&name[..dot], &name[dot..]),
        _ => (name, ""),
    }
}

/// The copy name number `n` of `name`: 1 → `name copy.ext`, 2 →
/// `name copy 2.ext`. A name that already ends in ` copy` / ` copy N`
/// counts on from there, so copying `a copy.rs` gives `a copy 2.rs`.
fn copy_name(name: &str, is_dir: bool, n: usize) -> String {
    let (stem, ext) = split_name(name, is_dir);
    let base = strip_copy_suffix(stem);
    if n <= 1 {
        format!("{base} copy{ext}")
    } else {
        format!("{base} copy {n}{ext}")
    }
}

fn strip_copy_suffix(stem: &str) -> &str {
    if let Some(b) = stem.strip_suffix(" copy") {
        return b;
    }
    if let Some((b, num)) = stem.rsplit_once(" copy ") {
        if !num.is_empty() && num.chars().all(|c| c.is_ascii_digit()) {
            return b;
        }
    }
    stem
}

/// Where a copy of `src` dropped / pasted into `dest_dir` goes: its own
/// name when that is free, else the first free `name copy…` name.
pub fn copy_target(src: &Path, dest_dir: &Path) -> PathBuf {
    let name = src.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let direct = dest_dir.join(&name);
    if !exists_or_link(&direct) {
        return direct;
    }
    let is_dir = src.is_dir();
    // Counting on from the source's own number (`a copy 3` → `a copy 4`).
    let (stem, _) = split_name(&name, is_dir);
    let start = if stem.ends_with(" copy") {
        2
    } else {
        stem.rsplit_once(" copy ").and_then(|(_, n)| n.parse::<usize>().ok()).map(|n| n + 1).unwrap_or(1)
    };
    let mut n = start;
    loop {
        let p = dest_dir.join(copy_name(&name, is_dir, n));
        if !exists_or_link(&p) {
            return p;
        }
        n += 1;
    }
}

fn exists_or_link(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok()
}

/// Why an entry can't go where it was dropped.
#[derive(Debug, PartialEq)]
pub enum MoveCheck {
    /// Fine: the entry's new path.
    To(PathBuf),
    /// Already there (dropped on its own folder): nothing to do.
    Same,
    /// A folder onto itself or something inside it.
    IntoItself,
    /// Something of that name is already in the folder.
    Exists(PathBuf),
}

/// Where `src` ends up when moved into `dest_dir`, or why it can't.
pub fn check_move(src: &Path, dest_dir: &Path) -> MoveCheck {
    if dest_dir == src || dest_dir.starts_with(src) {
        return MoveCheck::IntoItself;
    }
    if src.parent() == Some(dest_dir) {
        return MoveCheck::Same;
    }
    let Some(name) = src.file_name() else { return MoveCheck::IntoItself };
    let to = dest_dir.join(name);
    if exists_or_link(&to) {
        return MoveCheck::Exists(to);
    }
    MoveCheck::To(to)
}

/// Drop entries already covered by a selected ancestor (moving `a` and
/// `a/b` together moves `a`), keeping the order.
pub fn top_level(paths: &[PathBuf]) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for p in paths {
        if paths.iter().any(|q| q != p && p.starts_with(q)) || out.contains(p) {
            continue;
        }
        out.push(p.clone());
    }
    out
}

/// Files and folders under `src` (itself included), stopping at `cap`.
pub fn count_entries(src: &Path, cap: usize) -> usize {
    let mut n = 0;
    let mut stack = vec![src.to_path_buf()];
    while let Some(p) = stack.pop() {
        n += 1;
        if n >= cap {
            return n;
        }
        let is_dir = std::fs::symlink_metadata(&p).map(|m| m.is_dir()).unwrap_or(false);
        if is_dir {
            if let Ok(rd) = std::fs::read_dir(&p) {
                stack.extend(rd.flatten().map(|e| e.path()));
            }
        }
    }
    n
}

/// Copy a file or a whole folder to `dst` (which must not exist). Symbolic
/// links are copied as links. `done` counts entries as they are written.
pub fn copy_entry(src: &Path, dst: &Path, done: &AtomicUsize) -> std::io::Result<()> {
    let meta = std::fs::symlink_metadata(src)?;
    if meta.file_type().is_symlink() {
        let target = std::fs::read_link(src)?;
        #[cfg(unix)]
        std::os::unix::fs::symlink(&target, dst)?;
        #[cfg(not(unix))]
        std::fs::copy(src, dst).map(|_| ())?;
        done.fetch_add(1, Ordering::Relaxed);
        return Ok(());
    }
    if meta.is_dir() {
        std::fs::create_dir(dst)?;
        done.fetch_add(1, Ordering::Relaxed);
        let mut entries: Vec<PathBuf> = std::fs::read_dir(src)?.flatten().map(|e| e.path()).collect();
        entries.sort();
        for e in entries {
            let Some(name) = e.file_name() else { continue };
            copy_entry(&e, &dst.join(name), done)?;
        }
        return Ok(());
    }
    std::fs::copy(src, dst)?;
    done.fetch_add(1, Ordering::Relaxed);
    Ok(())
}

/// Pairs of (source, destination) for pasting / dropping copies of `srcs`
/// into `dest_dir`. A folder pasted into itself (or into something inside
/// it) is copied beside itself instead, so a copy never contains itself.
pub fn plan_copies(srcs: &[PathBuf], dest_dir: &Path) -> Vec<(PathBuf, PathBuf)> {
    let mut out: Vec<(PathBuf, PathBuf)> = Vec::new();
    for src in top_level(srcs) {
        let dir = if src.is_dir() && dest_dir.starts_with(&src) { src.parent().unwrap_or(dest_dir).to_path_buf() } else { dest_dir.to_path_buf() };
        let to = copy_target(&src, &dir);
        // Two sources with the same name pasted at once: the second gets
        // a copy name too.
        let to = if out.iter().any(|(_, t)| *t == to) {
            let mut n = 1;
            loop {
                let name = src.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                let p = dir.join(copy_name(&name, src.is_dir(), n));
                if !exists_or_link(&p) && !out.iter().any(|(_, t)| *t == p) {
                    break p;
                }
                n += 1;
            }
        } else {
            to
        };
        out.push((src, to));
    }
    out
}

// ---- The pasteboard ----------------------------------------------------
//
// The general pasteboard, except in a background test run, which never
// touches it (the person at the machine is copying and pasting in other
// apps): there the file clipboard stays in this process, and what would
// have been put on the pasteboard is recorded (`STATE external: …`).

/// The in-process stand-in for the pasteboard in a background test run:
/// (change count, file paths).
fn fake_pasteboard() -> &'static std::sync::Mutex<(isize, Vec<PathBuf>)> {
    static PB: std::sync::OnceLock<std::sync::Mutex<(isize, Vec<PathBuf>)>> = std::sync::OnceLock::new();
    PB.get_or_init(|| std::sync::Mutex::new((1, Vec::new())))
}

/// Test hook: files "copied in Finder" (lands on the stand-in pasteboard).
pub fn fake_finder_copy(paths: Vec<PathBuf>) {
    if let Ok(mut pb) = fake_pasteboard().lock() {
        pb.0 += 1;
        pb.1 = paths;
    }
}

/// The pasteboard's change count (it changes each time anything is copied).
pub fn pasteboard_change_count() -> isize {
    if crate::background_launch() {
        return fake_pasteboard().lock().map(|pb| pb.0).unwrap_or(0);
    }
    pb::change_count()
}

/// Put file URLs on the pasteboard, as Finder's Copy does. Returns the new
/// change count.
pub fn pasteboard_set_files(paths: &[PathBuf]) -> Option<isize> {
    if crate::background_launch() {
        let list: Vec<String> = paths.iter().map(|p| p.display().to_string()).collect();
        crate::external_suppressed(format!("pasteboard files {}", list.join(", ")));
        let mut pb = fake_pasteboard().lock().ok()?;
        pb.0 += 1;
        pb.1 = paths.to_vec();
        return Some(pb.0);
    }
    pb::set_files(paths)
}

/// File paths on the pasteboard (copied in Finder or by us).
pub fn pasteboard_files() -> Vec<PathBuf> {
    if crate::background_launch() {
        return fake_pasteboard().lock().map(|pb| pb.1.clone()).unwrap_or_default();
    }
    pb::files()
}

#[cfg(target_os = "macos")]
mod pb {
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    use std::path::PathBuf;

    unsafe fn ns_string(s: &str) -> *mut AnyObject {
        let c = std::ffi::CString::new(s.replace('\0', "")).unwrap_or_default();
        unsafe { msg_send![class!(NSString), stringWithUTF8String: c.as_ptr()] }
    }

    unsafe fn pasteboard() -> *mut AnyObject {
        unsafe { msg_send![class!(NSPasteboard), generalPasteboard] }
    }

    pub fn change_count() -> isize {
        unsafe {
            let pb = pasteboard();
            if pb.is_null() {
                return 0;
            }
            msg_send![pb, changeCount]
        }
    }

    pub fn set_files(paths: &[PathBuf]) -> Option<isize> {
        unsafe {
            let pb = pasteboard();
            if pb.is_null() || paths.is_empty() {
                return None;
            }
            let urls: Vec<*mut AnyObject> = paths
                .iter()
                .filter_map(|p| {
                    let ns = ns_string(&p.to_string_lossy());
                    let url: *mut AnyObject = msg_send![class!(NSURL), fileURLWithPath: ns];
                    (!url.is_null()).then_some(url)
                })
                .collect();
            if urls.is_empty() {
                return None;
            }
            let arr: *mut AnyObject = msg_send![class!(NSArray), arrayWithObjects: urls.as_ptr(), count: urls.len()];
            let _: isize = msg_send![pb, clearContents];
            let ok: bool = msg_send![pb, writeObjects: arr];
            ok.then(|| msg_send![pb, changeCount])
        }
    }

    pub fn files() -> Vec<PathBuf> {
        unsafe {
            let pb = pasteboard();
            if pb.is_null() {
                return Vec::new();
            }
            let cls: *const AnyObject = msg_send![class!(NSURL), class];
            let classes: *mut AnyObject = msg_send![class!(NSArray), arrayWithObject: cls];
            let key = ns_string("NSPasteboardURLReadingFileURLsOnlyKey");
            let yes: *mut AnyObject = msg_send![class!(NSNumber), numberWithBool: true];
            let opts: *mut AnyObject = msg_send![class!(NSDictionary), dictionaryWithObject: yes, forKey: key];
            let arr: *mut AnyObject = msg_send![pb, readObjectsForClasses: classes, options: opts];
            if arr.is_null() {
                return Vec::new();
            }
            let n: usize = msg_send![arr, count];
            let mut out = Vec::new();
            for i in 0..n {
                let url: *mut AnyObject = msg_send![arr, objectAtIndex: i];
                if url.is_null() {
                    continue;
                }
                let path: *mut AnyObject = msg_send![url, path];
                if path.is_null() {
                    continue;
                }
                let utf8: *const std::ffi::c_char = msg_send![path, UTF8String];
                if !utf8.is_null() {
                    out.push(PathBuf::from(std::ffi::CStr::from_ptr(utf8).to_string_lossy().into_owned()));
                }
            }
            out
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod pb {
    use std::path::PathBuf;
    pub fn change_count() -> isize {
        0
    }
    pub fn set_files(_paths: &[PathBuf]) -> Option<isize> {
        None
    }
    pub fn files() -> Vec<PathBuf> {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("ide2-xops-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn copy_names_count_up() {
        assert_eq!(copy_name("main.rs", false, 1), "main copy.rs");
        assert_eq!(copy_name("main.rs", false, 2), "main copy 2.rs");
        assert_eq!(copy_name(".env", false, 1), ".env copy");
        assert_eq!(copy_name("a.tar.gz", false, 1), "a.tar copy.gz");
        assert_eq!(copy_name("src.v2", true, 1), "src.v2 copy");
        assert_eq!(copy_name("main copy.rs", false, 2), "main copy 2.rs");
        assert_eq!(copy_name("main copy 7.rs", false, 8), "main copy 8.rs");
        assert_eq!(copy_name("Makefile", false, 3), "Makefile copy 3");
    }

    #[test]
    fn copy_target_finds_a_free_name() {
        let d = tmp("target");
        std::fs::write(d.join("a.txt"), "x").unwrap();
        let other = tmp("target-other");
        std::fs::write(other.join("b.txt"), "x").unwrap();
        // Free name in another folder: kept.
        assert_eq!(copy_target(&other.join("b.txt"), &d), d.join("b.txt"));
        // Taken: `copy`, then `copy 2`.
        assert_eq!(copy_target(&d.join("a.txt"), &d), d.join("a copy.txt"));
        std::fs::write(d.join("a copy.txt"), "x").unwrap();
        assert_eq!(copy_target(&d.join("a.txt"), &d), d.join("a copy 2.txt"));
        // Copying the copy counts on.
        assert_eq!(copy_target(&d.join("a copy.txt"), &d), d.join("a copy 2.txt"));
        let _ = std::fs::remove_dir_all(&d);
        let _ = std::fs::remove_dir_all(&other);
    }

    #[test]
    fn moves_into_itself_are_refused() {
        let d = tmp("move");
        std::fs::create_dir_all(d.join("a/b")).unwrap();
        std::fs::create_dir_all(d.join("c")).unwrap();
        std::fs::write(d.join("c/a"), "").unwrap();
        assert_eq!(check_move(&d.join("a"), &d.join("a")), MoveCheck::IntoItself);
        assert_eq!(check_move(&d.join("a"), &d.join("a/b")), MoveCheck::IntoItself);
        assert_eq!(check_move(&d.join("a/b"), &d.join("a")), MoveCheck::Same);
        assert_eq!(check_move(&d.join("a/b"), &d), MoveCheck::To(d.join("b")));
        assert_eq!(check_move(&d.join("a"), &d.join("c")), MoveCheck::Exists(d.join("c/a")));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn top_level_drops_nested_entries() {
        let p = |s: &str| PathBuf::from(s);
        assert_eq!(top_level(&[p("/w/a/b"), p("/w/a"), p("/w/c"), p("/w/c")]), vec![p("/w/a"), p("/w/c")]);
    }

    #[test]
    fn folders_copy_recursively_and_never_into_themselves() {
        let d = tmp("rec");
        std::fs::create_dir_all(d.join("src/inner")).unwrap();
        std::fs::write(d.join("src/a.rs"), "a").unwrap();
        std::fs::write(d.join("src/inner/b.rs"), "b").unwrap();
        assert_eq!(count_entries(&d.join("src"), 100), 4);
        // Pasted into itself: beside it, as `src copy`.
        let plan = plan_copies(&[d.join("src")], &d.join("src/inner"));
        assert_eq!(plan, vec![(d.join("src"), d.join("src copy"))]);
        let done = AtomicUsize::new(0);
        copy_entry(&plan[0].0, &plan[0].1, &done).unwrap();
        assert_eq!(done.load(Ordering::Relaxed), 4);
        assert_eq!(std::fs::read_to_string(d.join("src copy/inner/b.rs")).unwrap(), "b");
        // Two same-named sources at once.
        std::fs::create_dir_all(d.join("x")).unwrap();
        std::fs::create_dir_all(d.join("y")).unwrap();
        std::fs::write(d.join("x/n.txt"), "1").unwrap();
        std::fs::write(d.join("y/n.txt"), "2").unwrap();
        let plan = plan_copies(&[d.join("x/n.txt"), d.join("y/n.txt")], &d);
        assert_eq!(plan[0].1, d.join("n.txt"));
        assert_eq!(plan[1].1, d.join("n copy.txt"));
        let _ = std::fs::remove_dir_all(&d);
    }
}
