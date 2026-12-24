//! Developer tools the IDE finds or installs for itself: the project's
//! Python interpreter, debug adapters (debugpy, vscode-js-debug) and the
//! Python formatter (ruff).
//!
//! Installs go under `<config>/tools`, never into the project: a private
//! virtualenv (`tools/py`) holds debugpy and ruff, and the vscode-js-debug
//! release is unpacked in `tools/js-debug`. Installing is slow (network), so
//! callers run the `install_*` functions on a worker thread.

use std::path::{Path, PathBuf};
use std::process::Command;

pub fn tools_dir() -> PathBuf {
    crate::settings::config_dir().join("tools")
}

/// First `name` on `$PATH`.
pub fn which(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).map(|d| d.join(name)).find(|p| p.is_file())
}

/// Virtualenv folders a project keeps beside its code.
const VENV_DIRS: &[&str] = &[".venv", "venv", "env", ".env"];

/// The project's virtualenv: the nearest `.venv`/`venv`/`env` at or above
/// `from` (up to `root`), else `$VIRTUAL_ENV`.
pub fn project_venv(root: &Path, from: Option<&Path>) -> Option<PathBuf> {
    let start = from.and_then(|f| if f.is_dir() { Some(f) } else { f.parent() }).unwrap_or(root);
    for dir in start.ancestors() {
        for v in VENV_DIRS {
            let cand = dir.join(v);
            if cand.join("bin").join("python").exists() || cand.join("Scripts").join("python.exe").exists() {
                return Some(cand);
            }
        }
        if dir == root || !dir.starts_with(root) {
            break;
        }
    }
    std::env::var_os("VIRTUAL_ENV").map(PathBuf::from).filter(|p| p.join("bin").join("python").exists())
}

/// A program inside the project's virtualenv.
pub fn venv_bin(root: &Path, from: Option<&Path>, name: &str) -> Option<PathBuf> {
    let v = project_venv(root, from)?;
    let p = v.join("bin").join(name);
    p.exists().then_some(p)
}

/// The interpreter to run the project's Python with.
pub fn project_python(root: &Path, from: Option<&Path>) -> PathBuf {
    venv_bin(root, from, "python")
        .or_else(|| which("python3"))
        .or_else(|| which("python"))
        .unwrap_or_else(|| PathBuf::from("python3"))
}

// ---------------------------------------------------------------- python

/// The IDE's private virtualenv (debugpy, ruff).
fn py_env() -> PathBuf {
    tools_dir().join("py")
}

fn py_env_bin(name: &str) -> PathBuf {
    py_env().join("bin").join(name)
}

/// `pip install` `packages` into the IDE's virtualenv, creating it first.
fn pip_install(packages: &[&str]) -> Result<(), String> {
    let env = py_env();
    if !py_env_bin("python").exists() {
        let base = which("python3").or_else(|| which("python")).ok_or("Python 3 is not installed (python3 not found on PATH).")?;
        std::fs::create_dir_all(tools_dir()).map_err(|e| e.to_string())?;
        let out = Command::new(base).args(["-m", "venv"]).arg(&env).output().map_err(|e| e.to_string())?;
        if !out.status.success() {
            return Err(format!("Could not create a virtualenv: {}", String::from_utf8_lossy(&out.stderr).trim()));
        }
    }
    let out = Command::new(py_env_bin("python"))
        .args(["-m", "pip", "install", "--quiet", "--disable-pip-version-check", "--upgrade"])
        .args(packages)
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!("pip install {} failed: {}", packages.join(" "), String::from_utf8_lossy(&out.stderr).trim().lines().last().unwrap_or("")))
    }
}

/// Python that can run `debugpy.adapter`, if one is installed.
pub fn debugpy_python() -> Option<PathBuf> {
    let py = py_env_bin("python");
    let ok = py.exists()
        && py_env().join("lib").read_dir().ok()?.flatten().any(|d| d.path().join("site-packages").join("debugpy").is_dir());
    ok.then_some(py)
}

pub fn install_debugpy() -> Result<PathBuf, String> {
    pip_install(&["debugpy"])?;
    debugpy_python().ok_or_else(|| "debugpy did not install".to_string())
}

/// `ruff`: the project's, then `$PATH`, then the IDE's own.
pub fn find_ruff(root: &Path, file: &Path) -> Option<PathBuf> {
    venv_bin(root, Some(file), "ruff").or_else(|| which("ruff")).or_else(|| {
        let p = py_env_bin("ruff");
        p.exists().then_some(p)
    })
}

/// `black`: the project's, then `$PATH`.
pub fn find_black(root: &Path, file: &Path) -> Option<PathBuf> {
    venv_bin(root, Some(file), "black").or_else(|| which("black"))
}

pub fn install_ruff() -> Result<PathBuf, String> {
    pip_install(&["ruff"])?;
    let p = py_env_bin("ruff");
    if p.exists() { Ok(p) } else { Err("ruff did not install".into()) }
}

// ---------------------------------------------------------------- node

fn js_debug_dir() -> PathBuf {
    tools_dir().join("js-debug")
}

/// `dapDebugServer.js` of an unpacked vscode-js-debug release.
pub fn js_debug_server() -> Option<PathBuf> {
    let p = js_debug_dir().join("js-debug").join("src").join("dapDebugServer.js");
    p.exists().then_some(p)
}

/// Download the latest vscode-js-debug DAP release from GitHub and unpack
/// it (the same adapter VS Code and Zed use for Node).
pub fn install_js_debug() -> Result<PathBuf, String> {
    let client = reqwest::blocking::Client::builder()
        .user_agent("ide2")
        .timeout(std::time::Duration::from_secs(120))
        .build()
        .map_err(|e| e.to_string())?;
    let rel: serde_json::Value = client
        .get("https://api.github.com/repos/microsoft/vscode-js-debug/releases/latest")
        .send()
        .and_then(|r| r.error_for_status())
        .map_err(|e| format!("Could not look up vscode-js-debug: {e}"))?
        .json()
        .map_err(|e| e.to_string())?;
    let url = rel["assets"]
        .as_array()
        .and_then(|a| {
            a.iter().find_map(|x| {
                let name = x["name"].as_str()?;
                (name.starts_with("js-debug-dap-") && name.ends_with(".tar.gz")).then(|| x["browser_download_url"].as_str().map(str::to_string))?
            })
        })
        .ok_or("The vscode-js-debug release has no DAP package")?;
    let bytes = client.get(&url).send().and_then(|r| r.error_for_status()).and_then(|r| r.bytes()).map_err(|e| format!("Download failed: {e}"))?;
    let dir = js_debug_dir();
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let archive = dir.join("js-debug.tar.gz");
    std::fs::write(&archive, &bytes).map_err(|e| e.to_string())?;
    let out = Command::new("tar").arg("-xzf").arg(&archive).arg("-C").arg(&dir).output().map_err(|e| e.to_string())?;
    let _ = std::fs::remove_file(&archive);
    if !out.status.success() {
        return Err(format!("Could not unpack vscode-js-debug: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    js_debug_server().ok_or_else(|| "vscode-js-debug unpacked without dapDebugServer.js".to_string())
}

// ---------------------------------------------------------------- go

fn go_bin_dir() -> PathBuf {
    tools_dir().join("go").join("bin")
}

/// Delve: the user's own, else the one the IDE built.
pub fn dlv() -> Option<PathBuf> {
    which("dlv")
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join("go/bin/dlv")).filter(|p| p.is_file()))
        .or_else(|| Some(go_bin_dir().join("dlv")).filter(|p| p.is_file()))
}

/// `go install` Delve into the IDE's tools.
pub fn install_dlv() -> Result<PathBuf, String> {
    crate::lsp::go_install("github.com/go-delve/delve/cmd/dlv@latest", &go_bin_dir())?;
    dlv().ok_or_else(|| "dlv did not install".to_string())
}

/// macOS "Developer mode" (`DevToolsSecurity`). When it is off, the system
/// asks for an administrator password before lldb / Delve may control a
/// program (`None` off macOS or when it can't be told).
pub fn dev_tools_enabled() -> Option<bool> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let out = Command::new("/usr/sbin/DevToolsSecurity").arg("-status").output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout).to_lowercase() + &String::from_utf8_lossy(&out.stderr).to_lowercase();
    if text.contains("enabled") {
        Some(true)
    } else if text.contains("disabled") {
        Some(false)
    } else {
        None
    }
}

// ---------------------------------------------------------------- dart

/// `dart` / `flutter`: from `$PATH`, else a Flutter SDK in a usual place.
pub fn dart_tool(name: &str) -> Option<PathBuf> {
    which(name).or_else(|| {
        let home = PathBuf::from(std::env::var_os("HOME")?);
        let roots = [home.join("develop/flutter"), home.join("flutter"), home.join("fvm/default"), PathBuf::from("/opt/homebrew/share/flutter")];
        roots.into_iter().map(|r| r.join("bin").join(name)).find(|p| p.is_file())
    })
}

/// A device Flutter can run on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlutterDevice {
    pub id: String,
    pub name: String,
    /// `ios`, `android-arm64`, `darwin`, `web-javascript`, …
    pub platform: String,
    pub emulator: bool,
}

/// The JSON list in what a tool printed: banners may come before it, and
/// after it (Flutter's welcome message on its first run). Empty without one.
fn list_in(text: &str) -> Vec<serde_json::Value> {
    text.match_indices('[')
        .find_map(|(i, _)| serde_json::Deserializer::from_str(&text[i..]).into_iter::<Vec<serde_json::Value>>().next()?.ok())
        .unwrap_or_default()
}

/// `flutter devices --machine` (slow: seconds). Blocking.
pub fn flutter_devices() -> Result<Vec<FlutterDevice>, String> {
    let flutter = dart_tool("flutter").ok_or("Flutter is not installed (flutter not found)")?;
    let out = Command::new(flutter).args(["devices", "--machine"]).stdin(std::process::Stdio::null()).output().map_err(|e| e.to_string())?;
    let text = String::from_utf8_lossy(&out.stdout);
    Ok(list_in(&text)
        .into_iter()
        .filter(|d| d["isSupported"].as_bool() != Some(false))
        .filter_map(|d| {
            Some(FlutterDevice {
                id: d["id"].as_str()?.to_string(),
                name: d["name"].as_str().unwrap_or("?").to_string(),
                platform: d["targetPlatform"].as_str().unwrap_or("").to_string(),
                emulator: d["emulator"].as_bool().unwrap_or(false),
            })
        })
        .collect())
}

/// Quote `arg` for a POSIX shell.
pub fn shell_quote(arg: &str) -> String {
    if !arg.is_empty() && arg.chars().all(|c| c.is_ascii_alphanumeric() || "-_./:=@%+,".contains(c)) {
        return arg.to_string();
    }
    format!("'{}'", arg.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_list_between_banners() {
        assert_eq!(list_in("Building…\n[{\"id\": \"macos\"}]\n\n  ╔═══╗ Welcome to Flutter! [y/n]")[0]["id"], "macos");
        assert_eq!(list_in("[!] A notice\n[1, 2]").len(), 2);
        assert!(list_in("[]\nWelcome").is_empty() && list_in("nothing").is_empty());
    }

    #[test]
    fn quotes_only_when_needed() {
        assert_eq!(shell_quote("python3"), "python3");
        assert_eq!(shell_quote("/a b/c.py"), "'/a b/c.py'");
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
        assert_eq!(shell_quote(""), "''");
    }

    #[test]
    fn finds_a_project_venv_above_the_file() {
        let d = std::env::temp_dir().join(format!("ide2-venv-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join(".venv/bin")).unwrap();
        std::fs::write(d.join(".venv/bin/python"), "").unwrap();
        std::fs::create_dir_all(d.join("pkg/sub")).unwrap();
        let py = project_python(&d, Some(&d.join("pkg/sub/x.py")));
        assert_eq!(py, d.join(".venv/bin/python"));
        let _ = std::fs::remove_dir_all(&d);
    }
}
