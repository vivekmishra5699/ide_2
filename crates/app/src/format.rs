//! External formatters, used in place of the language server's formatter
//! where projects expect them:
//!
//! * **Prettier** for JavaScript, TypeScript, JSON, CSS, HTML, Markdown and
//!   YAML when the project has it installed (`node_modules/.bin/prettier`
//!   at or above the file) — that is how those projects are formatted in CI.
//! * **Ruff**, else **Black**, for Python (the project's virtualenv first,
//!   then `$PATH`, then the IDE's own ruff, installed on first use). Pyright
//!   has no formatter, so without these Python couldn't be formatted.
//!
//! Anything else goes to the language server as before.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Formatter {
    Prettier(PathBuf),
    Ruff(PathBuf),
    Black(PathBuf),
    /// Ruff isn't installed anywhere yet; install it, then format.
    InstallRuff,
    /// The language server's `textDocument/formatting`.
    Lsp,
}

impl Formatter {
    pub fn name(&self) -> &'static str {
        match self {
            Formatter::Prettier(_) => "Prettier",
            Formatter::Ruff(_) | Formatter::InstallRuff => "Ruff",
            Formatter::Black(_) => "Black",
            Formatter::Lsp => "language server",
        }
    }
}

const PRETTIER_EXTS: &[&str] = &[
    "js", "jsx", "mjs", "cjs", "ts", "tsx", "mts", "cts", "json", "jsonc", "json5", "css", "scss", "less", "html", "vue", "svelte",
    "md", "markdown", "mdx", "yml", "yaml", "graphql", "gql",
];

/// Local Prettier for `file`: `node_modules/.bin/prettier` at or above it.
fn local_prettier(root: &Path, file: &Path) -> Option<PathBuf> {
    for dir in file.parent()?.ancestors() {
        let p = dir.join("node_modules").join(".bin").join("prettier");
        if p.exists() {
            return Some(p);
        }
        if dir == root || !dir.starts_with(root) {
            break;
        }
    }
    None
}

/// The formatter for `file`. `auto_install` allows installing Ruff.
pub fn pick(root: &Path, file: &Path, auto_install: bool) -> Formatter {
    let ext = file.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    if PRETTIER_EXTS.contains(&ext.as_str()) {
        if let Some(p) = local_prettier(root, file) {
            return Formatter::Prettier(p);
        }
        return Formatter::Lsp;
    }
    if matches!(ext.as_str(), "py" | "pyi") {
        // A project that pins Black (and not Ruff) formats with Black.
        let venv_black = crate::tools::venv_bin(root, Some(file), "black");
        let venv_ruff = crate::tools::venv_bin(root, Some(file), "ruff");
        if let (Some(b), None) = (&venv_black, &venv_ruff) {
            return Formatter::Black(b.clone());
        }
        if let Some(r) = crate::tools::find_ruff(root, file) {
            return Formatter::Ruff(r);
        }
        if let Some(b) = crate::tools::find_black(root, file) {
            return Formatter::Black(b);
        }
        return if auto_install { Formatter::InstallRuff } else { Formatter::Lsp };
    }
    Formatter::Lsp
}

/// Format `text` (the contents of `file`) with an external formatter.
/// Blocking: call from a worker thread.
pub fn run(f: &Formatter, root: &Path, file: &Path, text: &str) -> Result<String, String> {
    let path = file.to_string_lossy().to_string();
    let (prog, args): (PathBuf, Vec<String>) = match f {
        Formatter::Prettier(p) => (p.clone(), vec!["--stdin-filepath".into(), path]),
        Formatter::Ruff(p) => (p.clone(), vec!["format".into(), "--quiet".into(), "--stdin-filename".into(), path, "-".into()]),
        Formatter::Black(p) => (p.clone(), vec!["--quiet".into(), "--stdin-filename".into(), path, "-".into()]),
        Formatter::InstallRuff => {
            let ruff = crate::tools::install_ruff()?;
            return run(&Formatter::Ruff(ruff), root, file, text);
        }
        Formatter::Lsp => return Err("not an external formatter".into()),
    };
    // Run where the project's config (.prettierrc, pyproject.toml) is found.
    let cwd = file.parent().filter(|p| p.starts_with(root)).unwrap_or(root);
    let mut child = Command::new(&prog)
        .args(&args)
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{}: {e}", prog.display()))?;
    {
        let mut stdin = child.stdin.take().ok_or("no stdin")?;
        let input = text.to_string();
        // Write on a thread so a formatter that streams output while
        // reading can't deadlock against a full pipe.
        std::thread::spawn(move || {
            let _ = stdin.write_all(input.as_bytes());
        });
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if out.status.success() {
        String::from_utf8(out.stdout).map_err(|_| "formatter output is not UTF-8".to_string())
    } else {
        let err = String::from_utf8_lossy(&out.stderr);
        let first = err.lines().find(|l| !l.trim().is_empty()).unwrap_or("failed").trim();
        Err(format!("{} could not format this file: {first}", f.name()))
    }
}

/// The smallest single replacement turning `old` into `new`: `(start char,
/// end char in old, replacement)`. Keeps the undo step and the cursor
/// stable when only part of the file changed.
pub fn minimal_edit(old: &str, new: &str) -> Option<(usize, usize, String)> {
    if old == new {
        return None;
    }
    let (o, n): (Vec<char>, Vec<char>) = (old.chars().collect(), new.chars().collect());
    let mut pre = 0;
    while pre < o.len() && pre < n.len() && o[pre] == n[pre] {
        pre += 1;
    }
    let mut suf = 0;
    while suf < o.len() - pre && suf < n.len() - pre && o[o.len() - 1 - suf] == n[n.len() - 1 - suf] {
        suf += 1;
    }
    Some((pre, o.len() - suf, n[pre..n.len() - suf].iter().collect()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minimal_edit_trims_common_ends() {
        assert_eq!(minimal_edit("abc", "abc"), None);
        assert_eq!(minimal_edit("let x=1;\n", "let x = 1;\n"), Some((5, 6, " = ".into())));
        assert_eq!(minimal_edit("aaa", "aaaa"), Some((3, 3, "a".into())));
        assert_eq!(minimal_edit("héllo", "hello"), Some((1, 2, "e".into())));
    }

    #[test]
    fn picks_by_language() {
        let d = std::env::temp_dir().join(format!("ide2-fmt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("node_modules/.bin")).unwrap();
        std::fs::write(d.join("node_modules/.bin/prettier"), "").unwrap();
        assert!(matches!(pick(&d, &d.join("src/a.ts"), false), Formatter::Prettier(_)));
        assert_eq!(pick(&d, &d.join("main.rs"), false), Formatter::Lsp);
        std::fs::create_dir_all(d.join(".venv/bin")).unwrap();
        std::fs::write(d.join(".venv/bin/python"), "").unwrap();
        std::fs::write(d.join(".venv/bin/black"), "").unwrap();
        assert!(matches!(pick(&d, &d.join("x.py"), false), Formatter::Black(_)));
        let _ = std::fs::remove_dir_all(&d);
    }
}
