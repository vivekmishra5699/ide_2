//! Which files may be sent to Copilot for inline completions (ghost text),
//! and the one place the request's text is put together.
//!
//! A file is sent only when `inline_completions` is on for it (globally,
//! from the status bar, or per language) and its path matches none of
//! `inline_completions_disabled_globs`. The same check filters any other
//! file offered as context, so an excluded file's text never leaves the
//! machine as part of another file's request either.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use globset::{GlobBuilder, GlobSet, GlobSetBuilder};

/// Never sent unless the user removes them: environment files, private
/// keys, certificates and key stores, credential files.
pub const DEFAULT_DISABLED_GLOBS: &[&str] = &[
    "**/.env*",
    "**/*.env",
    "**/*.pem",
    "**/*.key",
    "**/*.p12",
    "**/*.pfx",
    "**/*.keystore",
    "**/*.jks",
    "**/secrets.*",
    "**/*.secret",
    "**/*.secrets",
    "**/id_rsa*",
    "**/id_dsa*",
    "**/id_ecdsa*",
    "**/id_ed25519*",
    "**/.ssh/**",
    "**/.aws/**",
    "**/.gnupg/**",
    "**/.netrc",
    "**/.npmrc",
    "**/.pypirc",
    "**/.git-credentials",
    "**/credentials.json",
    "**/service-account*.json",
];

thread_local! {
    /// The last glob list compiled (it changes only with the settings).
    static COMPILED: RefCell<Option<(Vec<String>, GlobSet)>> = const { RefCell::new(None) };
}

fn compile(globs: &[String]) -> GlobSet {
    let mut b = GlobSetBuilder::new();
    for g in globs {
        let g = g.trim();
        if g.is_empty() {
            continue;
        }
        // A bare name or pattern (`.env*`) means "at any depth".
        let pat = if g.contains('/') { g.to_string() } else { format!("**/{g}") };
        match GlobBuilder::new(&pat).literal_separator(true).case_insensitive(true).build() {
            Ok(glob) => {
                b.add(glob);
            }
            Err(e) => tracing::warn!("inline_completions_disabled_globs: {g:?} is not a glob ({e})"),
        }
    }
    b.build().unwrap_or_else(|_| GlobSet::empty())
}

/// Whether `path` matches one of `globs` (as an absolute path, or relative
/// to the workspace `root` for patterns such as `config/*.json`).
pub fn is_excluded(path: &Path, root: &Path, globs: &[String]) -> bool {
    COMPILED.with(|c| {
        let mut c = c.borrow_mut();
        if c.as_ref().map(|(g, _)| g.as_slice()) != Some(globs) {
            *c = Some((globs.to_vec(), compile(globs)));
        }
        let set = &c.as_ref().expect("compiled above").1;
        set.is_match(path) || path.strip_prefix(root).is_ok_and(|rel| set.is_match(rel))
    })
}

static SENT: AtomicUsize = AtomicUsize::new(0);
static BLOCKED: AtomicUsize = AtomicUsize::new(0);

/// Count a request sent / one refused by the policy (for `dump`).
pub fn record(sent: bool) {
    let counter = if sent { &SENT } else { &BLOCKED };
    counter.fetch_add(1, Ordering::Relaxed);
}

/// `(sent, blocked)` since start.
pub fn record_counts() -> (usize, usize) {
    (SENT.load(Ordering::Relaxed), BLOCKED.load(Ordering::Relaxed))
}

/// Everything sent for one inline completion.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct InlineRequest {
    pub path: PathBuf,
    pub language: String,
    pub prefix: String,
    pub suffix: String,
    /// Other files' text offered as context. Nothing fills this yet (only
    /// the file being edited is sent); it is here so that whatever does
    /// later goes through the same filter.
    pub related: Vec<(PathBuf, String)>,
}

/// Build the request for a caret at character `offset` of `text` — or
/// `None` when `allowed(path)` says the file must not be sent. Related
/// files that aren't allowed are dropped.
pub fn build_request(path: &Path, text: &str, offset: usize, language: &str, related: Vec<(PathBuf, String)>, allowed: impl Fn(&Path) -> bool) -> Option<InlineRequest> {
    if !allowed(path) {
        return None;
    }
    let split = text.char_indices().nth(offset).map(|(b, _)| b).unwrap_or(text.len());
    let (prefix, suffix) = text.split_at(split);
    // Bound the context so requests stay small.
    let prefix: String = {
        let mut v: Vec<char> = prefix.chars().rev().take(4000).collect();
        v.reverse();
        v.into_iter().collect()
    };
    let suffix: String = suffix.chars().take(1000).collect();
    let related = related.into_iter().filter(|(p, _)| allowed(p)).collect();
    Some(InlineRequest { path: path.to_path_buf(), language: language.to_string(), prefix, suffix, related })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn defaults() -> Vec<String> {
        DEFAULT_DISABLED_GLOBS.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn default_globs_cover_secrets_and_spare_code() {
        let root = Path::new("/w/proj");
        let g = defaults();
        for p in ["/w/proj/.env", "/w/proj/api/.env.local", "/w/proj/.ENV", "/w/proj/certs/server.pem", "/w/proj/k/tls.key", "/w/proj/a.p12", "/w/proj/config/secrets.yaml", "/Users/u/.ssh/id_rsa", "/Users/u/.ssh/config", "/w/proj/id_ed25519.pub", "/Users/u/.aws/credentials", "/w/proj/prod.env"] {
            assert!(is_excluded(Path::new(p), root, &g), "{p} should be excluded");
        }
        for p in ["/w/proj/src/main.py", "/w/proj/environment.ts", "/w/proj/keys.rs", "/w/proj/src/secret_santa.py", "/w/proj/README.md"] {
            assert!(!is_excluded(Path::new(p), root, &g), "{p} should be allowed");
        }
        // Root-relative patterns and bare names.
        let g = vec!["fixtures/**".to_string(), "*.sql".to_string()];
        assert!(is_excluded(Path::new("/w/proj/fixtures/a/b.json"), root, &g));
        assert!(is_excluded(Path::new("/w/proj/db/x.sql"), root, &g));
        assert!(!is_excluded(Path::new("/w/proj/src/fixtures.rs"), root, &g));
    }

    #[test]
    fn excluded_files_are_never_in_a_request() {
        // The seam every inline request goes through: capture what would be
        // sent.
        let root = PathBuf::from("/w/proj");
        let g = defaults();
        let allowed = |p: &Path| !is_excluded(p, &root, &g);
        let env = root.join(".env");
        assert_eq!(build_request(&env, "API_KEY=sk-live-123\nDB=", 23, "plaintext", vec![], allowed), None);
        let main = root.join("src/app.py");
        let req = build_request(&main, "import os\nprint(os.environ[", 27, "python", vec![(env.clone(), "API_KEY=sk-live-123".into()), (root.join("src/util.py"), "def f(): pass".into())], allowed).unwrap();
        assert_eq!(req.prefix, "import os\nprint(os.environ[");
        assert_eq!(req.suffix, "");
        assert_eq!(req.related.len(), 1);
        assert!(!format!("{req:?}").contains("sk-live-123"), "an excluded file's text leaked as context");
        // Bounds: prefix 4000 chars, suffix 1000, split at a char offset.
        let long = "é".repeat(5000);
        let req = build_request(&main, &long, 4500, "python", vec![], |_| true).unwrap();
        assert_eq!((req.prefix.chars().count(), req.suffix.chars().count()), (4000, 500));
    }
}
