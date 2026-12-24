//! The file finder's (⌘P) matching over the workspace file list.
//!
//! In a 200,000-file project the old per-keystroke loop took ~55 ms (and
//! ~300 ms on the first keystroke of every opening, which lowercased every
//! path into its own `String`). Now:
//! * the lowercased relative paths live in one buffer, built once per file
//!   list (in parallel) and kept across openings of the finder;
//! * a query that extends the previous one only looks at what that one
//!   matched (every rule below is a substring or subsequence test, so a
//!   longer query can only match a subset);
//! * the scan runs on all cores, and only the best `SHOWN` are sorted.
//! The scores are exactly the old ones (see `score`), so the order of the
//! results is unchanged.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Rows the finder shows.
pub const SHOWN: usize = 60;

static FILES_GEN: AtomicU64 = AtomicU64::new(0);

/// The workspace file list was replaced: the lowercased copy is stale.
pub fn files_changed() {
    FILES_GEN.fetch_add(1, Ordering::Relaxed);
}

/// Bumped by `files_changed` (a cache key for what is derived from the list).
pub fn generation() -> u64 {
    FILES_GEN.load(Ordering::Relaxed)
}

/// Lowercased workspace-relative paths, all in one buffer.
pub struct Lowered {
    key: (PathBuf, u64, usize, usize),
    buf: String,
    /// Per path: (start, name start, end) in `buf`.
    spans: Vec<(u32, u32, u32)>,
}

impl Lowered {
    fn path(&self, i: usize) -> &str {
        let (s, _, e) = self.spans[i];
        &self.buf[s as usize..e as usize]
    }
    fn name(&self, i: usize) -> &str {
        let (_, n, e) = self.spans[i];
        &self.buf[n as usize..e as usize]
    }
}

thread_local! {
    static LOWERED: RefCell<Option<Rc<Lowered>>> = const { RefCell::new(None) };
}

fn threads() -> usize {
    std::thread::available_parallelism().map(|n| n.get().min(8)).unwrap_or(4)
}

fn lower_into(buf: &mut String, spans: &mut Vec<(u32, u32, u32)>, base: usize, root: &Path, paths: &[PathBuf]) {
    for p in paths {
        let rel = p.strip_prefix(root).unwrap_or(p).to_string_lossy();
        let start = base + buf.len();
        if rel.is_ascii() {
            buf.extend(rel.bytes().map(|b| b.to_ascii_lowercase() as char));
        } else {
            buf.push_str(&rel.to_lowercase());
        }
        let end = base + buf.len();
        let name = buf[start - base..].rfind('/').map(|i| start + i + 1).unwrap_or(start);
        spans.push((start as u32, name as u32, end as u32));
    }
}

/// The lowercased list for `all` (relative to `root`), built if needed.
pub fn lowered(root: &Path, all: &[PathBuf]) -> Rc<Lowered> {
    let key = (root.to_path_buf(), FILES_GEN.load(Ordering::Relaxed), all.as_ptr() as usize, all.len());
    if let Some(l) = LOWERED.with(|c| c.borrow().as_ref().filter(|l| l.key == key).cloned()) {
        return l;
    }
    let chunk = all.len().div_ceil(threads()).max(1);
    let parts: Vec<(String, Vec<(u32, u32, u32)>)> = std::thread::scope(|sc| {
        let handles: Vec<_> = all
            .chunks(chunk)
            .map(|part| {
                sc.spawn(move || {
                    let mut buf = String::with_capacity(part.len() * 48);
                    let mut spans = Vec::with_capacity(part.len());
                    lower_into(&mut buf, &mut spans, 0, root, part);
                    (buf, spans)
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap_or_default()).collect()
    });
    let total: usize = parts.iter().map(|p| p.0.len()).sum();
    let mut buf = String::with_capacity(total);
    let mut spans = Vec::with_capacity(all.len());
    for (b, s) in parts {
        let base = buf.len() as u32;
        buf.push_str(&b);
        spans.extend(s.into_iter().map(|(a, n, e)| (a + base, n + base, e + base)));
    }
    let l = Rc::new(Lowered { key, buf, spans });
    LOWERED.with(|c| *c.borrow_mut() = Some(l.clone()));
    l
}

fn subsequence(needle: &str, haystack: &str) -> bool {
    let mut chars = haystack.chars();
    needle.chars().all(|c| chars.any(|h| h == c))
}

/// The old finder's score of one path (lower is better), or `None`:
/// the query in the name, else in the path, else spread over the name,
/// else spread over the path. Tested in the order that rejects most paths
/// soonest (the name is the path's tail, so a miss in the path is a miss
/// in the name too); the values are the old ones.
fn score(q: &str, path: &str, name: &str, recent: bool) -> Option<u32> {
    let recent_bonus = if recent { 0 } else { 5 };
    if let Some(ppos) = path.find(q) {
        if let Some(pos) = name.find(q) {
            return Some(pos as u32 + name.len() as u32 / 100 + recent_bonus);
        }
        return Some(10_000 + ppos as u32 + recent_bonus);
    }
    if !subsequence(q, path) {
        return None;
    }
    if subsequence(q, name) {
        return Some(5_000 + name.len() as u32 + recent_bonus);
    }
    Some(20_000 + path.len() as u32)
}

/// The previous query of this finder and every index it matched.
#[derive(Debug, Clone, Default)]
pub struct Narrow {
    query: String,
    key: (u64, usize, usize),
    hits: Vec<u32>,
}

/// Matches of `q` (already lowercased, non-empty) among `all`: indices
/// of the best `SHOWN`, best first (ties in list order).
pub fn filter(root: &Path, all: &[PathBuf], recent: &[PathBuf], q: &str, narrow: &mut Narrow) -> Vec<usize> {
    let lower_rc = lowered(root, all);
    let lower: &Lowered = &lower_rc;
    // Recently opened files score better; looked up by length first.
    let mut by_len: HashMap<usize, Vec<&std::ffi::OsStr>> = HashMap::new();
    for r in recent {
        by_len.entry(r.as_os_str().len()).or_default().push(r.as_os_str());
    }
    let is_recent = |i: usize| -> bool {
        let p = all[i].as_os_str();
        by_len.get(&p.len()).is_some_and(|v| v.contains(&p))
    };
    let key = (FILES_GEN.load(Ordering::Relaxed), all.as_ptr() as usize, all.len());
    let from_prev = !narrow.query.is_empty() && q.starts_with(narrow.query.as_str()) && narrow.key == key;
    let cand: Vec<u32> = if from_prev { std::mem::take(&mut narrow.hits) } else { Vec::new() };
    let n = if from_prev { cand.len() } else { all.len() };
    let chunk = n.div_ceil(threads()).max(4096);
    let ranges: Vec<std::ops::Range<usize>> = (0..n).step_by(chunk).map(|a| a..(a + chunk).min(n)).collect();
    let parts: Vec<Vec<(u32, u32)>> = std::thread::scope(|sc| {
        let handles: Vec<_> = ranges
            .into_iter()
            .map(|r| {
                let (cand, is_recent) = (&cand, &is_recent);
                sc.spawn(move || {
                    let mut out = Vec::new();
                    for k in r {
                        let i = if from_prev { cand[k] as usize } else { k };
                        if let Some(s) = score(q, lower.path(i), lower.name(i), is_recent(i)) {
                            out.push((s, i as u32));
                        }
                    }
                    out
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap_or_default()).collect()
    });
    let mut scored: Vec<(u32, u32)> = parts.into_iter().flatten().collect();
    narrow.query = q.to_string();
    narrow.key = key;
    narrow.hits = scored.iter().map(|&(_, i)| i).collect();
    // The best SHOWN by (score, index): what a stable sort by score and a
    // truncation gave.
    if scored.len() > SHOWN {
        scored.select_nth_unstable(SHOWN);
        scored.truncate(SHOWN);
    }
    scored.sort_unstable();
    scored.into_iter().map(|(_, i)| i as usize).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The old loop, as it was.
    fn old_filter(root: &Path, all: &[PathBuf], recent: &[PathBuf], q: &str) -> Vec<usize> {
        let lower: Vec<String> = all.iter().map(|p| p.strip_prefix(root).unwrap_or(p).to_string_lossy().to_lowercase()).collect();
        let recent_set: std::collections::HashSet<&PathBuf> = recent.iter().collect();
        let mut scored: Vec<(usize, u32)> = all
            .iter()
            .enumerate()
            .filter_map(|(i, p)| {
                let path = lower[i].as_str();
                let name = path.rsplit('/').next().unwrap_or(path);
                let recent_bonus = if recent_set.contains(p) { 0 } else { 5 };
                if let Some(pos) = name.find(q) {
                    return Some((i, pos as u32 + name.len() as u32 / 100 + recent_bonus));
                }
                if let Some(pos) = path.find(q) {
                    return Some((i, 10_000 + pos as u32 + recent_bonus));
                }
                if subsequence(q, name) {
                    return Some((i, 5_000 + name.len() as u32 + recent_bonus));
                }
                if subsequence(q, path) {
                    return Some((i, 20_000 + path.len() as u32));
                }
                None
            })
            .collect();
        scored.sort_by_key(|&(_, s)| s);
        scored.truncate(SHOWN);
        scored.into_iter().map(|(i, _)| i).collect()
    }

    #[test]
    fn same_results_as_the_old_loop_while_typing() {
        let root = PathBuf::from("/w");
        let mut x: u64 = 11;
        let mut rnd = |m: usize| {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (x >> 33) as usize % m.max(1)
        };
        let words = ["src", "lib", "Buffer", "state", "main", "ÉtÉ", "test", "util", "a", "b"];
        let all: Vec<PathBuf> = (0..20_000)
            .map(|i| {
                let depth = 1 + rnd(3);
                let mut p = root.clone();
                for _ in 0..depth {
                    p.push(words[rnd(words.len())]);
                }
                p.push(format!("{}_{}{i}.rs", words[rnd(words.len())], words[rnd(words.len())]));
                p
            })
            .collect();
        let recent: Vec<PathBuf> = (0..15).map(|_| all[rnd(all.len())].clone()).collect();
        files_changed();
        for query in ["bufferstate", "srcmain", "étét", "zz", "a_b1", "test/util"] {
            let mut narrow = Narrow::default();
            for k in 1..=query.chars().count() {
                let q: String = query.chars().take(k).collect();
                assert_eq!(filter(&root, &all, &recent, &q, &mut narrow), old_filter(&root, &all, &recent, &q), "query {q:?}");
            }
        }
    }
}
