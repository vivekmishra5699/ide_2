//! The Problems panel's rows: every diagnostic of the open files and of the
//! project, sorted by severity, file and line, at most `MAX_ROWS`.
//!
//! Built once per change of the diagnostics and kept: building them for
//! 50,000 diagnostics cost ~50 ms, and it used to happen every frame (and on
//! every wheel notch) while the panel was open. The cache key is the
//! diagnostics generation (`App::diag_gen`, bumped where diagnostics are
//! replaced) together with a cheap structural fingerprint (which files are
//! open, how many diagnostics each list holds), so a change made elsewhere
//! that alters the lists' shape is never missed.

use std::path::Path;
use std::rc::Rc;

use crate::lsp::{self, Diagnostic};
use crate::renderer::ProblemRow;
use crate::App;

/// Rows beyond this are not listed.
const MAX_ROWS: usize = 5000;

/// `App::problem_cache`: (key, rows).
pub type ProblemCache = std::cell::RefCell<Option<(u64, Rc<Vec<ProblemRow>>)>>;

fn mix(h: u64, v: u64) -> u64 {
    (h.rotate_left(5) ^ v).wrapping_mul(0x517c_c1b7_2722_0a95)
}

fn hash_str(s: &str) -> u64 {
    s.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ b as u64).wrapping_mul(0x100_0000_01b3))
}

impl App {
    /// The Problems rows (cached; see the module docs).
    pub(crate) fn problem_rows(&self) -> Rc<Vec<ProblemRow>> {
        let key = self.problem_rows_key();
        if let Some((k, rows)) = &*self.problem_cache.borrow() {
            if *k == key {
                return rows.clone();
            }
        }
        let rows = Rc::new(self.build_problem_rows());
        *self.problem_cache.borrow_mut() = Some((key, rows.clone()));
        rows
    }

    /// Errors and warnings over the whole workspace, as the Problems tab
    /// lists them (the status bar shows these, not just the active file's).
    pub(crate) fn problem_totals(&self) -> (u32, u32) {
        let rows = self.problem_rows();
        let errors = rows.iter().filter(|r| r.severity == 1).count() as u32;
        let warnings = rows.iter().filter(|r| r.severity == 2).count() as u32;
        (errors, warnings)
    }

    fn problem_rows_key(&self) -> u64 {
        let mut h = mix(self.diag_gen, self.files.len() as u64);
        h = mix(h, hash_str(&self.workspace_root.to_string_lossy()));
        for f in &self.files {
            h = mix(h, hash_str(&f.uri));
            h = mix(h, (f.diagnostics.len() as u64) << 1 | f.is_view() as u64);
        }
        // Order-independent over the map (its iteration order is arbitrary).
        let mut p = self.project_diags.len() as u64;
        for (uri, (_, d)) in &self.project_diags {
            p = p.wrapping_add(mix(hash_str(uri), d.len() as u64));
        }
        mix(h, p)
    }

    fn build_problem_rows(&self) -> Vec<ProblemRow> {
        // The lists in the order the rows were always gathered: open files
        // (each once), then the project's other files.
        let mut groups: Vec<(&Path, &[Diagnostic])> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for f in &self.files {
            if f.is_view() || !seen.insert(f.uri.as_str()) {
                continue;
            }
            groups.push((&f.path, &f.diagnostics));
        }
        for (uri, (path, diags)) in &self.project_diags {
            if self.files.iter().any(|f| f.is_doc() && lsp::same_uri(&f.uri, uri)) {
                continue;
            }
            groups.push((path, diags));
        }
        // Sort by (severity, path, line), ties in gathering order: paths
        // compared once each, as ranks, instead of per pair of rows.
        let mut paths: Vec<&Path> = groups.iter().map(|g| g.0).collect();
        paths.sort();
        paths.dedup();
        let mut keys: Vec<(u32, u32, u32, u32)> = Vec::new();
        let mut refs: Vec<(u32, u32)> = Vec::new();
        for (gi, (path, diags)) in groups.iter().enumerate() {
            let rank = paths.binary_search(path).unwrap_or(0) as u32;
            for (di, d) in diags.iter().enumerate() {
                keys.push((d.severity, rank, d.start_line, refs.len() as u32));
                refs.push((gi as u32, di as u32));
            }
        }
        let take = keys.len().min(MAX_ROWS);
        if take < keys.len() {
            keys.select_nth_unstable(take);
            keys.truncate(take);
        }
        keys.sort_unstable();
        let rel = |p: &Path| p.strip_prefix(&self.workspace_root).unwrap_or(p).display().to_string();
        keys.iter()
            .map(|&(_, _, _, seq)| {
                let (gi, di) = refs[seq as usize];
                let (path, diags) = groups[gi as usize];
                let d = &diags[di as usize];
                let source = [d.source.as_deref(), d.code.as_deref()].into_iter().flatten().collect::<Vec<_>>().join(" ");
                ProblemRow { path: path.to_path_buf(), where_: format!("{}:{}", rel(path), d.start_line + 1), line: d.start_line, col: d.start_col, severity: d.severity, message: d.message.lines().next().unwrap_or("").to_string(), source }
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    /// The rank sort gives the order of the stable sort by (severity, path,
    /// line) it replaces, including ties and the cut at the row limit.
    #[test]
    fn rank_sort_matches_stable_path_sort() {
        let mut x: u64 = 3;
        let mut rnd = |m: u32| {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((x >> 33) % m as u64) as u32
        };
        let names = ["b/x.rs", "a/y.rs", "a/b/c.rs", "a.rs", "z.rs", "a/y.rs"];
        for _ in 0..200 {
            // (severity, path, line, id)
            let rows: Vec<(u32, &str, u32, usize)> = (0..rnd(300) as usize).map(|i| (1 + rnd(3), names[rnd(names.len() as u32) as usize], rnd(20), i)).collect();
            let mut want = rows.clone();
            want.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| std::path::Path::new(a.1).cmp(std::path::Path::new(b.1))).then(a.2.cmp(&b.2)));
            let limit = 1 + rnd(250) as usize;
            want.truncate(limit);
            let mut paths: Vec<&std::path::Path> = rows.iter().map(|r| std::path::Path::new(r.1)).collect();
            paths.sort();
            paths.dedup();
            let mut keys: Vec<(u32, u32, u32, u32)> = rows.iter().map(|r| (r.0, paths.binary_search(&std::path::Path::new(r.1)).unwrap() as u32, r.2, r.3 as u32)).collect();
            let take = keys.len().min(limit);
            if take < keys.len() {
                keys.select_nth_unstable(take);
                keys.truncate(take);
            }
            keys.sort_unstable();
            let got: Vec<usize> = keys.iter().map(|k| k.3 as usize).collect();
            assert_eq!(got, want.iter().map(|r| r.3).collect::<Vec<_>>());
        }
    }
}
