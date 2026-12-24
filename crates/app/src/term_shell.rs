//! How a terminal's shell is started: which program, and the project's
//! Python environment activated in it.
//!
//! Activation runs the environment's own script *after* the user's startup
//! files, silently — the same state as typing `source .venv/bin/activate`
//! (prompt prefix, `deactivate`, `VIRTUAL_ENV`, its `bin` first on `PATH`)
//! without the typed line:
//! - zsh: the startup shim in `shell-integration/zsh` (`timeline.rs`) runs
//!   `$IDE2_ACTIVATE` after the user's `.zshrc`;
//! - bash: `--rcfile` with a small file that sources `~/.bashrc`, then that;
//! - fish: `--init-command` (runs after `config.fish`);
//! - any other shell: only `VIRTUAL_ENV` and `PATH` are set.
//!
//! Environments found, in order: `.venv`, `venv`, `env` in the workspace
//! (uv and `python -m venv` put them there; Poetry with in-project venvs),
//! Poetry's own cache folder for this project, the conda environment named
//! in `environment.yml`.

use std::path::{Path, PathBuf};

use base64::Engine;
use sha2::Digest;

/// A Python environment to activate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PyEnv {
    /// A virtualenv folder (with `bin/activate`).
    Venv(PathBuf),
    /// Conda environment `name` of the installation at `base`.
    Conda { base: PathBuf, name: String },
}

/// What the terminal runs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Launch {
    pub program: String,
    pub args: Vec<String>,
    /// Extra environment.
    pub env: Vec<(String, String)>,
    /// zsh only: a command its startup shim evaluates after `.zshrc`.
    pub zsh_activate: Option<String>,
    /// What was activated, for the log and `dump`.
    pub activated: Option<PyEnv>,
}

/// `'…'` quoting for sh-family shells and fish.
fn q(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

fn is_venv(dir: &Path) -> bool {
    dir.join("bin").join("activate").is_file() && dir.join("bin").join("python").exists()
}

/// The project's Python environment, if it has one.
pub fn python_env(root: &Path) -> Option<PyEnv> {
    for name in [".venv", "venv", "env"] {
        let d = root.join(name);
        if is_venv(&d) {
            return Some(PyEnv::Venv(d));
        }
    }
    if let Some(d) = std::env::var_os("UV_PROJECT_ENVIRONMENT").map(|v| root.join(v)).filter(|d| is_venv(d)) {
        return Some(PyEnv::Venv(d));
    }
    if let Some(d) = poetry_virtualenvs_dir().and_then(|v| poetry_env(root, &v)) {
        return Some(PyEnv::Venv(d));
    }
    conda_env(root, &conda_bases())
}

/// Where Poetry keeps the virtualenvs it makes outside projects.
fn poetry_virtualenvs_dir() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("POETRY_VIRTUALENVS_PATH") {
        return Some(PathBuf::from(p));
    }
    if let Some(c) = std::env::var_os("POETRY_CACHE_DIR") {
        return Some(PathBuf::from(c).join("virtualenvs"));
    }
    let home = dirs::home_dir()?;
    Some(if cfg!(target_os = "macos") { home.join("Library/Caches/pypoetry/virtualenvs") } else { home.join(".cache/pypoetry/virtualenvs") })
}

/// `name = "…"` in the `[tool.poetry]` (or `[project]`) table of a
/// `pyproject.toml` that Poetry manages.
fn poetry_project_name(pyproject: &str) -> Option<String> {
    if !pyproject.contains("[tool.poetry") {
        return None;
    }
    let mut section = "";
    let mut project_name = None;
    for line in pyproject.lines().map(str::trim) {
        if line.starts_with('[') {
            section = line;
            continue;
        }
        let Some(v) = line.strip_prefix("name").map(str::trim_start).and_then(|r| r.strip_prefix('=')) else { continue };
        let v = v.trim().trim_matches(|c| c == '"' || c == '\'').to_string();
        match section {
            "[tool.poetry]" => return Some(v),
            "[project]" => project_name = Some(v),
            _ => {}
        }
    }
    project_name
}

/// Poetry's name for a project's environment: the sanitized project name
/// and the start of a hash of the project's real path
/// (`EnvManager.generate_env_name`), before `-py3.X`.
pub fn poetry_env_prefix(name: &str, project_dir: &Path) -> String {
    // `package.name` is the canonical name: lower case, runs of `-_.` → `-`.
    let lower = regex::Regex::new(r"[-_.]+").map(|re| re.replace_all(&name.to_lowercase(), "-").into_owned()).unwrap_or_else(|_| name.to_lowercase());
    let sanitized: String = lower.chars().map(|c| if " $`!*@\"\\\r\n\t".contains(c) { '_' } else { c }).take(42).collect();
    let real = std::fs::canonicalize(project_dir).unwrap_or_else(|_| project_dir.to_path_buf());
    let digest = sha2::Sha256::digest(real.to_string_lossy().as_bytes());
    let b64 = base64::engine::general_purpose::URL_SAFE.encode(digest);
    format!("{sanitized}-{}", &b64[..8])
}

/// The Poetry environment of the project at `root` in `venvs_dir`.
fn poetry_env(root: &Path, venvs_dir: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(root.join("pyproject.toml")).ok()?;
    let name = poetry_project_name(&text)?;
    let prefix = format!("{}-py", poetry_env_prefix(&name, root));
    let mut found: Vec<PathBuf> = std::fs::read_dir(venvs_dir)
        .ok()?
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(&prefix))
        .map(|e| e.path())
        .filter(|p| is_venv(p))
        .collect();
    // The newest Python when there are several.
    found.sort();
    found.pop()
}

/// Conda installations in their usual places.
fn conda_bases() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(exe) = std::env::var_os("CONDA_EXE").map(PathBuf::from) {
        if let Some(base) = exe.parent().and_then(Path::parent) {
            out.push(base.to_path_buf());
        }
    }
    if let Some(h) = dirs::home_dir() {
        for d in ["miniconda3", "anaconda3", "miniforge3", "mambaforge", "micromamba", "opt/miniconda3", "opt/anaconda3"] {
            out.push(h.join(d));
        }
    }
    for d in ["/opt/homebrew/Caskroom/miniconda/base", "/opt/homebrew/Caskroom/miniforge/base", "/usr/local/Caskroom/miniconda/base", "/opt/miniconda3", "/opt/anaconda3"] {
        out.push(PathBuf::from(d));
    }
    out.retain(|b| b.join("bin").join("conda").exists());
    out
}

/// The conda environment `environment.yml` names, if it exists in one of
/// `bases`.
fn conda_env(root: &Path, bases: &[PathBuf]) -> Option<PyEnv> {
    let text = ["environment.yml", "environment.yaml"].iter().find_map(|f| std::fs::read_to_string(root.join(f)).ok())?;
    let name = text.lines().find_map(|l| l.strip_prefix("name:")).map(|n| n.trim().trim_matches(|c| c == '"' || c == '\'').to_string())?;
    if name.is_empty() {
        return None;
    }
    bases.iter().find(|b| name == "base" || b.join("envs").join(&name).join("bin").join("python").exists()).map(|b| PyEnv::Conda { base: b.clone(), name })
}

/// The shell name (`zsh`, `bash`, `fish`) of a program path.
pub fn shell_kind(program: &str) -> &str {
    Path::new(program).file_name().and_then(|n| n.to_str()).unwrap_or("sh")
}

/// The command that activates `env` in shell `kind`.
fn activate_command(env: &PyEnv, kind: &str) -> String {
    match (env, kind) {
        (PyEnv::Venv(d), "fish") => format!("source {}", q(&d.join("bin/activate.fish").to_string_lossy())),
        (PyEnv::Venv(d), _) => format!("source {}", q(&d.join("bin/activate").to_string_lossy())),
        (PyEnv::Conda { base, name }, "fish") => format!("{} shell.fish hook | source; and conda activate {}", q(&base.join("bin/conda").to_string_lossy()), q(name)),
        (PyEnv::Conda { base, name }, k) => format!("eval \"$({} shell.{} hook 2>/dev/null)\" && conda activate {}", q(&base.join("bin/conda").to_string_lossy()), if k == "zsh" { "zsh" } else { "bash" }, q(name)),
    }
}

/// The bash rc file used when an environment is activated: the user's
/// `~/.bashrc`, then the activation.
const BASHRC: &str = r#"# ide2: your ~/.bashrc, then the project's Python environment.
[ -f "$HOME/.bashrc" ] && . "$HOME/.bashrc"
if [ -n "$IDE2_ACTIVATE" ]; then eval "$IDE2_ACTIVATE"; fi
unset IDE2_ACTIVATE
"#;

/// How to start the shell for a new terminal in `root`. `shell`: the
/// program (empty = `$SHELL`), `args` its arguments; `activate`: whether to
/// activate the project's Python environment.
pub fn launch(shell: &str, args: &[String], root: &Path, activate: bool, config_dir: &Path) -> Launch {
    let program = if shell.trim().is_empty() { std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".to_string()) } else { shell.trim().to_string() };
    let mut l = Launch { program, args: args.to_vec(), ..Default::default() };
    let Some(env) = activate.then(|| python_env(root)).flatten() else { return l };
    let kind = shell_kind(&l.program).to_string();
    let cmd = activate_command(&env, &kind);
    match kind.as_str() {
        "zsh" => l.zsh_activate = Some(cmd),
        "bash" => {
            let rc = config_dir.join("shell-integration").join("bash").join("bashrc");
            let ok = std::fs::read_to_string(&rc).is_ok_and(|t| t == BASHRC) || (rc.parent().is_some_and(|p| std::fs::create_dir_all(p).is_ok()) && std::fs::write(&rc, BASHRC).is_ok());
            // The user's own `--rcfile` / `--norc` wins.
            if ok && !l.args.iter().any(|a| a == "--rcfile" || a == "--norc" || a == "--init-file") {
                l.args.splice(0..0, ["--rcfile".to_string(), rc.to_string_lossy().into_owned()]);
                l.env.push(("IDE2_ACTIVATE".into(), cmd));
            }
        }
        "fish" => {
            l.args.push("--init-command".into());
            l.args.push(cmd);
        }
        _ => {
            // No startup hook to run a script from: the variables only.
            if let PyEnv::Venv(d) = &env {
                l.env.push(("VIRTUAL_ENV".into(), d.to_string_lossy().into_owned()));
                let path = std::env::var("PATH").unwrap_or_default();
                l.env.push(("PATH".into(), format!("{}:{path}", d.join("bin").display())));
            }
        }
    }
    tracing::info!("terminal: activating {env:?} in {kind}");
    l.activated = Some(env);
    l
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("ide2-shell-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn fake_venv(d: &Path) {
        std::fs::create_dir_all(d.join("bin")).unwrap();
        std::fs::write(d.join("bin/activate"), "").unwrap();
        std::fs::write(d.join("bin/activate.fish"), "").unwrap();
        std::fs::write(d.join("bin/python"), "").unwrap();
    }

    #[test]
    fn finds_an_in_project_venv_and_nothing_elsewhere() {
        let d = tmp("venv");
        assert_eq!(python_env(&d), None, "a project without one");
        // A `.venv` folder without an activate script is not one.
        std::fs::create_dir_all(d.join(".venv")).unwrap();
        assert_eq!(python_env(&d), None);
        fake_venv(&d.join("venv"));
        assert_eq!(python_env(&d), Some(PyEnv::Venv(d.join("venv"))));
        fake_venv(&d.join(".venv"));
        assert_eq!(python_env(&d), Some(PyEnv::Venv(d.join(".venv"))), ".venv first");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn each_shell_gets_its_own_activation() {
        let d = tmp("launch");
        let cfg = d.join("cfg");
        fake_venv(&d.join(".venv"));
        let z = launch("/bin/zsh", &[], &d, true, &cfg);
        assert_eq!(z.zsh_activate, Some(format!("source '{}'", d.join(".venv/bin/activate").display())));
        let b = launch("/bin/bash", &[], &d, true, &cfg);
        assert_eq!(b.args[0], "--rcfile");
        assert!(std::fs::read_to_string(&b.args[1]).unwrap().contains(". \"$HOME/.bashrc\""));
        assert!(b.env.iter().any(|(k, v)| k == "IDE2_ACTIVATE" && v.ends_with("bin/activate'")));
        let f = launch("/opt/homebrew/bin/fish", &["-l".into()], &d, true, &cfg);
        assert_eq!(f.args, vec!["-l".to_string(), "--init-command".into(), format!("source '{}'", d.join(".venv/bin/activate.fish").display())]);
        let s = launch("/bin/sh", &[], &d, true, &cfg);
        assert!(s.env.iter().any(|(k, v)| k == "PATH" && v.starts_with(&d.join(".venv/bin").display().to_string())));
        // Off, or no environment: the shell as it is.
        let off = launch("/bin/zsh", &[], &d, false, &cfg);
        assert_eq!((off.zsh_activate, off.args.len(), off.activated), (None, 0, None));
        let none = launch("/bin/bash", &[], &cfg, true, &cfg);
        assert!(none.args.is_empty() && none.env.is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn poetry_environment_name_matches_poetry() {
        // Poetry 1.8: generate_env_name("demo", "/tmp/demo-proj") on a path
        // with no symlinks → "demo-" + urlsafe_b64(sha256(path))[:8].
        let d = tmp("poetry");
        let proj = d.join("Demo Proj");
        std::fs::create_dir_all(&proj).unwrap();
        let real = std::fs::canonicalize(&proj).unwrap();
        let digest = sha2::Sha256::digest(real.to_string_lossy().as_bytes());
        let expect = format!("my_app-x-{}", &base64::engine::general_purpose::URL_SAFE.encode(digest)[..8]);
        assert_eq!(poetry_env_prefix("My App_X", &proj), expect);
        std::fs::write(proj.join("pyproject.toml"), "[tool.poetry]\nname = \"My App_X\"\nversion = \"0.1.0\"\n\n[tool.poetry.dependencies]\npython = \"^3.11\"\n").unwrap();
        let venvs = d.join("virtualenvs");
        fake_venv(&venvs.join(format!("{expect}-py3.11")));
        fake_venv(&venvs.join(format!("{expect}-py3.12")));
        fake_venv(&venvs.join("other-abcdefgh-py3.12"));
        assert_eq!(poetry_env(&proj, &venvs), Some(venvs.join(format!("{expect}-py3.12"))));
        assert_eq!(poetry_project_name("[project]\nname = \"x\"\n[tool.poetry]\npackage-mode = false\n"), Some("x".into()));
        assert_eq!(poetry_project_name("[project]\nname = \"x\"\n"), None, "not a Poetry project");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn conda_environment_from_environment_yml() {
        let d = tmp("conda");
        let base = d.join("miniconda3");
        std::fs::create_dir_all(base.join("bin")).unwrap();
        std::fs::write(base.join("bin/conda"), "").unwrap();
        std::fs::create_dir_all(base.join("envs/sci/bin")).unwrap();
        std::fs::write(base.join("envs/sci/bin/python"), "").unwrap();
        let proj = d.join("p");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::write(proj.join("environment.yml"), "name: sci\ndependencies:\n  - numpy\n").unwrap();
        let env = conda_env(&proj, &[base.clone()]).unwrap();
        assert_eq!(env, PyEnv::Conda { base: base.clone(), name: "sci".into() });
        assert!(activate_command(&env, "zsh").contains("shell.zsh hook") && activate_command(&env, "zsh").ends_with("conda activate 'sci'"));
        std::fs::write(proj.join("environment.yml"), "name: missing\n").unwrap();
        assert_eq!(conda_env(&proj, &[base]), None);
        let _ = std::fs::remove_dir_all(&d);
    }
}
