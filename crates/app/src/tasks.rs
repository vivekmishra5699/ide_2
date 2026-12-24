//! Run, test and task commands for whatever kind of project is open.
//!
//! * **Run (⌘R)** runs the active file the way its language runs files:
//!   `python file.py` (with the project's virtualenv), `node file.js`,
//!   `npx tsx file.ts`, `cargo run` for the crate it belongs to, `go run`,
//!   `dart run` / `flutter run`, `bash file.sh`. A file with no runner
//!   falls back to the project's main script (`npm run dev` / `start`).
//! * **Run Tests (⇧⌘R)** runs the project's tests: `cargo test`,
//!   `npm test`, `pytest`, `go test ./...`, `flutter test` / `dart test`.
//! * **Run Task…** lists everything detected: package.json scripts (with
//!   the package manager the lockfile names), Cargo, Python, Go,
//!   Flutter/Dart, Makefile targets, the project's own `.ide2/tasks.json`
//!   (Zed's shape: label, command, args, env, cwd, use_new_terminal) and
//!   `.vscode/tasks.json` shell tasks (with `options.cwd` / `options.env`).
//!   A command typed into the picker runs as a one-shot task; recently run
//!   tasks come first (`tasks_ui.rs`).
//! * Variables (`expand_vars`), in tasks and launch configurations:
//!   `${file}`, `${relativeFile}`, `${fileBasename}`, `${fileDirname}`,
//!   `${lineNumber}`, `${columnNumber}`, `${selectedText}`, `${symbol}`,
//!   `${workspaceFolder}`… with `${name:default}`, `${env:NAME}`, and Zed's
//!   `$ZED_FILE` / `$ZED_ROW` / `$ZED_SYMBOL`… names.
//!
//! Every task becomes a command line typed into its own terminal tab.

use std::path::{Path, PathBuf};

use crate::tools::{project_python, shell_quote, venv_bin};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Task {
    /// Shown on the terminal tab and in the picker (`npm run dev`).
    pub label: String,
    /// Where it comes from (`npm`, `cargo`, `python`, `make`, …).
    pub source: &'static str,
    /// Shell command line.
    pub command: String,
    pub cwd: PathBuf,
    /// Extra environment (tasks.json `env`).
    pub env: Vec<(String, String)>,
    /// A terminal of its own each run, instead of replacing the last one.
    pub new_terminal: bool,
}

impl Task {
    fn new(label: impl Into<String>, source: &'static str, command: impl Into<String>, cwd: &Path) -> Self {
        Self { label: label.into(), source, command: command.into(), cwd: cwd.to_path_buf(), env: Vec::new(), new_terminal: false }
    }

    /// A command typed into the task picker.
    pub fn oneshot(command: &str, root: &Path) -> Self {
        Task::new(command.trim(), "oneshot", command.trim(), root)
    }

    /// The line to type into a shell started in `root`.
    pub fn line(&self, root: &Path) -> String {
        let mut out = String::new();
        if !self.env.is_empty() {
            let vars: Vec<String> = self.env.iter().map(|(k, v)| format!("{k}={}", shell_quote(v))).collect();
            out.push_str(&format!("export {}; ", vars.join(" ")));
        }
        if self.cwd != root {
            out.push_str(&format!("cd {} && ", shell_quote(&self.cwd.to_string_lossy())));
        }
        out.push_str(&self.command);
        out
    }
}

/// What `${…}` stands for, from the editor (`App::editor_ctx`).
#[derive(Clone, Debug, Default)]
pub struct EditorCtx {
    pub root: PathBuf,
    pub file: Option<PathBuf>,
    /// 1-based caret line and column.
    pub line: Option<u32>,
    pub column: Option<u32>,
    pub selected: Option<String>,
    /// The function / test / word at the caret.
    pub symbol: Option<String>,
    pub language: Option<String>,
}

/// Whether `name` is a variable the editor knows (VS Code's or Zed's).
fn known_var(name: &str) -> bool {
    matches!(
        name,
        "workspaceFolder" | "workspaceRoot" | "cwd" | "workspaceFolderBasename" | "file" | "relativeFile" | "relativeFileDirname" | "fileBasename" | "fileBasenameNoExtension" | "fileExtname" | "fileDirname" | "lineNumber" | "columnNumber" | "selectedText" | "symbol" | "language" | "pathSeparator" | "/" | "userHome"
    ) || name.starts_with("ZED_")
}

/// The value of variable `name` (`None`: it has none here).
pub fn var_value(name: &str, c: &EditorCtx) -> Option<String> {
    let s = |p: &Path| p.to_string_lossy().to_string();
    let file = c.file.as_deref();
    let rel = file.map(|f| f.strip_prefix(&c.root).unwrap_or(f).to_path_buf());
    let v = match name {
        "workspaceFolder" | "workspaceRoot" | "cwd" | "ZED_WORKTREE_ROOT" => Some(s(&c.root)),
        "workspaceFolderBasename" => c.root.file_name().map(|n| n.to_string_lossy().to_string()),
        "file" | "ZED_FILE" => file.map(s),
        "relativeFile" | "ZED_RELATIVE_FILE" => rel.as_deref().map(s),
        "relativeFileDirname" | "ZED_RELATIVE_DIR" => rel.as_deref().and_then(|r| r.parent()).map(s),
        "fileBasename" | "ZED_FILENAME" => file.and_then(|f| f.file_name()).map(|n| n.to_string_lossy().to_string()),
        "fileBasenameNoExtension" | "ZED_STEM" => file.and_then(|f| f.file_stem()).map(|n| n.to_string_lossy().to_string()),
        "fileExtname" => file.and_then(|f| f.extension()).map(|n| format!(".{}", n.to_string_lossy())),
        "fileDirname" | "ZED_DIRNAME" => file.and_then(|f| f.parent()).map(s),
        "lineNumber" | "ZED_ROW" => c.line.map(|l| l.to_string()),
        "columnNumber" | "ZED_COLUMN" => c.column.map(|l| l.to_string()),
        "selectedText" | "ZED_SELECTED_TEXT" => c.selected.clone(),
        "symbol" | "ZED_SYMBOL" => c.symbol.clone(),
        "language" | "ZED_LANGUAGE" => c.language.clone(),
        "pathSeparator" | "/" => Some("/".into()),
        "userHome" => std::env::var("HOME").ok(),
        n => n.strip_prefix("env:").map(|k| std::env::var(k).unwrap_or_default()),
    };
    v.filter(|x| !x.is_empty())
}

/// Expand `${name}`, `${name:default}`, `${env:NAME}` and `$ZED_NAME` in `s`.
/// `extra` answers names this module doesn't know (`command:pickProcess`).
/// A known variable with no value becomes its default, else nothing; an
/// unknown one is left as written.
pub fn expand_with(s: &str, c: &EditorCtx, extra: &dyn Fn(&str) -> Option<String>) -> String {
    if !s.contains('$') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('$') {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        if let Some(body) = tail.strip_prefix("${") {
            let Some(j) = body.find('}') else {
                out.push_str(tail);
                rest = "";
                break;
            };
            let inner = &body[..j];
            let (name, default) = if inner.starts_with("env:") || inner.starts_with("command:") || inner.starts_with("config:") || inner.starts_with("input:") {
                (inner, None)
            } else {
                match inner.split_once(':') {
                    Some((n, d)) => (n, Some(d)),
                    None => (inner, None),
                }
            };
            let val = var_value(name, c).or_else(|| extra(name));
            match (val, default) {
                (Some(v), _) => out.push_str(&v),
                (None, Some(d)) => out.push_str(d),
                (None, None) if known_var(name) || name.starts_with("env:") => {}
                (None, None) => out.push_str(&tail[..j + 3]),
            }
            rest = &body[j + 1..];
        } else if tail[1..].starts_with("ZED_") {
            let n = tail[1..].find(|ch: char| !(ch.is_ascii_uppercase() || ch == '_' || ch.is_ascii_digit())).map(|k| k + 1).unwrap_or(tail.len());
            let name = &tail[1..n];
            match var_value(name, c) {
                Some(v) => out.push_str(&v),
                None if known_var(name) => {}
                None => out.push_str(&tail[..n]),
            }
            rest = &tail[n..];
        } else {
            out.push('$');
            rest = &tail[1..];
        }
    }
    out.push_str(rest);
    out
}

pub fn expand_vars(s: &str, c: &EditorCtx) -> String {
    expand_with(s, c, &|_| None)
}

/// A task with its variables filled in from the editor.
pub fn expand_task(t: &Task, c: &EditorCtx) -> Task {
    let mut out = t.clone();
    out.command = expand_vars(&t.command, c);
    out.cwd = PathBuf::from(expand_vars(&t.cwd.to_string_lossy(), c));
    if out.cwd.is_relative() {
        out.cwd = c.root.join(&out.cwd);
    }
    out.env = t.env.iter().map(|(k, v)| (k.clone(), expand_vars(v, c))).collect();
    out
}

/// Nearest directory at or above `from` (within `root`) containing `marker`.
pub fn find_up(root: &Path, from: Option<&Path>, marker: &str) -> Option<PathBuf> {
    let start = from.and_then(|f| if f.is_dir() { Some(f) } else { f.parent() }).unwrap_or(root);
    for dir in start.ancestors() {
        if dir.join(marker).exists() {
            return Some(dir.to_path_buf());
        }
        if dir == root || !dir.starts_with(root) {
            break;
        }
    }
    root.join(marker).exists().then(|| root.to_path_buf())
}

/// Outermost directory between `root` and `from` containing `marker`: the
/// top `CMakeLists.txt` of a project whose `src/` has its own (an
/// `add_subdirectory` layout), not the nearest one.
pub fn find_top(root: &Path, from: Option<&Path>, marker: &str) -> Option<PathBuf> {
    let start = from.and_then(|f| if f.is_dir() { Some(f) } else { f.parent() }).unwrap_or(root);
    let mut best = None;
    for dir in start.ancestors() {
        if !dir.starts_with(root) {
            break;
        }
        if dir.join(marker).exists() {
            best = Some(dir.to_path_buf());
        }
        if dir == root {
            break;
        }
    }
    best
}

/// `npm`, `pnpm`, `yarn` or `bun`, by lockfile.
pub fn package_manager(dir: &Path) -> &'static str {
    for d in dir.ancestors().take(4) {
        if d.join("pnpm-lock.yaml").exists() {
            return "pnpm";
        }
        if d.join("yarn.lock").exists() {
            return "yarn";
        }
        if d.join("bun.lockb").exists() || d.join("bun.lock").exists() {
            return "bun";
        }
        if d.join("package-lock.json").exists() {
            return "npm";
        }
    }
    "npm"
}

fn run_script(pm: &str, name: &str) -> String {
    match pm {
        "npm" => if matches!(name, "test" | "start") { format!("npm {name}") } else { format!("npm run {name}") },
        "yarn" => format!("yarn {name}"),
        _ => format!("{pm} run {name}"),
    }
}

/// `scripts` of a package.json, in file order.
fn package_scripts(dir: &Path) -> Vec<(String, String)> {
    let Ok(text) = std::fs::read_to_string(dir.join("package.json")) else { return Vec::new() };
    // serde_json keeps object order with `preserve_order` off? It doesn't;
    // read the keys in source order instead.
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else { return Vec::new() };
    let Some(scripts) = v.get("scripts").and_then(|s| s.as_object()) else { return Vec::new() };
    let mut out: Vec<(String, String)> = scripts.iter().map(|(k, v)| (k.clone(), v.as_str().unwrap_or("").to_string())).collect();
    out.sort_by_key(|(k, _)| text.find(&format!("\"{k}\"")).unwrap_or(usize::MAX));
    out
}

pub fn is_flutter(dir: &Path) -> bool {
    std::fs::read_to_string(dir.join("pubspec.yaml")).is_ok_and(|t| t.lines().any(|l| l.trim_start().starts_with("flutter:") || l.contains("sdk: flutter")))
}

/// Make targets (plain `name:` rules, no pattern or special targets).
fn make_targets(dir: &Path) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(dir.join("Makefile")) else { return Vec::new() };
    let mut out = Vec::new();
    for line in text.lines() {
        if line.starts_with(['\t', ' ', '#', '.']) {
            continue;
        }
        let Some((name, rest)) = line.split_once(':') else { continue };
        if rest.starts_with('=') {
            continue;
        }
        let name = name.trim();
        if !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || "-_/".contains(c)) && !out.iter().any(|n| n == name) {
            out.push(name.to_string());
        }
    }
    out
}

/// Strip `//` and `/* */` comments and trailing commas from JSONC.
pub fn strip_jsonc(src: &str) -> String {
    let b = src.as_bytes();
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    let mut in_str = false;
    while i < b.len() {
        let c = b[i] as char;
        if in_str {
            out.push(c);
            if c == '\\' && i + 1 < b.len() {
                out.push(b[i + 1] as char);
                i += 2;
                continue;
            }
            if c == '"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if c == '"' {
            in_str = true;
            out.push(c);
            i += 1;
        } else if c == '/' && b.get(i + 1) == Some(&b'/') {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
        } else if c == '/' && b.get(i + 1) == Some(&b'*') {
            i += 2;
            while i + 1 < b.len() && !(b[i] == b'*' && b[i + 1] == b'/') {
                i += 1;
            }
            i += 2;
        } else {
            out.push(c);
            i += 1;
        }
    }
    // Trailing commas before } or ].
    let re = regex::Regex::new(r",(\s*[}\]])").unwrap();
    re.replace_all(&out, "$1").into_owned()
}

/// Shell tasks from `.vscode/tasks.json`.
fn vscode_tasks(root: &Path) -> Vec<Task> {
    file_tasks(root, &root.join(".vscode").join("tasks.json"), "tasks.json")
}

/// The tasks of a tasks file: VS Code's (`{"tasks": […]}`, `options.cwd`,
/// `options.env`, `presentation.panel: "new"`) or Zed's (a list; `cwd`,
/// `env`, `use_new_terminal`). Variables stay as written: they are filled
/// in when the task runs (`expand_task`).
pub fn file_tasks(root: &Path, path: &Path, source: &'static str) -> Vec<Task> {
    let Ok(text) = std::fs::read_to_string(path) else { return Vec::new() };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&strip_jsonc(&text)) else { return Vec::new() };
    let list = v.as_array().or_else(|| v.get("tasks").and_then(|t| t.as_array()));
    let mut out = Vec::new();
    for t in list.into_iter().flatten() {
        let Some(cmd) = t.get("command").and_then(|c| c.as_str()) else { continue };
        if t.get("type").and_then(|x| x.as_str()).is_some_and(|ty| ty != "shell" && ty != "process") {
            continue;
        }
        let args: Vec<String> = t.get("args").and_then(|a| a.as_array()).into_iter().flatten().filter_map(|a| a.as_str().map(shell_quote)).collect();
        let command = if args.is_empty() { cmd.to_string() } else { format!("{cmd} {}", args.join(" ")) };
        let label = t.get("label").and_then(|l| l.as_str()).unwrap_or(cmd).to_string();
        let opts = t.get("options");
        let cwd = t.get("cwd").or_else(|| opts.and_then(|o| o.get("cwd"))).and_then(|c| c.as_str()).map(|c| if Path::new(c).is_absolute() || c.starts_with("${") { PathBuf::from(c) } else { root.join(c) }).unwrap_or_else(|| root.to_path_buf());
        let mut task = Task::new(label, source, command, &cwd);
        if let Some(env) = t.get("env").or_else(|| opts.and_then(|o| o.get("env"))).and_then(|e| e.as_object()) {
            task.env = env.iter().map(|(k, v)| (k.clone(), v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string()))).collect();
        }
        task.new_terminal = t.get("use_new_terminal").and_then(|b| b.as_bool()).unwrap_or(false) || t.get("presentation").and_then(|p| p.get("panel")).and_then(|p| p.as_str()) == Some("new");
        out.push(task);
    }
    out
}

/// Every task the project offers.
pub fn detect(root: &Path, active: Option<&Path>) -> Vec<Task> {
    // The project's own tasks first.
    let mut out = file_tasks(root, &root.join(".ide2").join("tasks.json"), "ide2");
    // JavaScript / TypeScript.
    for dir in [find_up(root, active, "package.json"), root.join("package.json").exists().then(|| root.to_path_buf())].into_iter().flatten() {
        if out.iter().any(|t: &Task| t.source == "npm" && t.cwd == dir) {
            continue;
        }
        let pm = package_manager(&dir);
        if !dir.join("node_modules").exists() {
            out.push(Task::new(format!("{pm} install"), "npm", format!("{pm} install"), &dir));
        }
        for (name, _) in package_scripts(&dir) {
            let cmd = run_script(pm, &name);
            out.push(Task::new(cmd.clone(), "npm", cmd, &dir));
        }
    }
    // Rust.
    if let Some(dir) = find_up(root, active, "Cargo.toml") {
        for sub in ["run", "build", "test", "check", "clippy", "fmt"] {
            out.push(Task::new(format!("cargo {sub}"), "cargo", format!("cargo {sub}"), &dir));
        }
    }
    // Python.
    let py_dir = ["pyproject.toml", "requirements.txt", "setup.py", "manage.py", "Pipfile"].iter().find_map(|m| find_up(root, active, m));
    if let Some(dir) = py_dir.as_ref() {
        let py = shell_quote(&project_python(root, Some(dir)).to_string_lossy());
        if dir.join("requirements.txt").exists() {
            out.push(Task::new("pip install -r requirements.txt", "python", format!("{py} -m pip install -r requirements.txt"), dir));
        }
        if dir.join("uv.lock").exists() {
            out.push(Task::new("uv sync", "python", "uv sync", dir));
        }
        out.push(Task::new("pytest", "python", format!("{py} -m pytest"), dir));
        if dir.join("manage.py").exists() {
            out.push(Task::new("Django: runserver", "python", format!("{py} manage.py runserver"), dir));
        }
        if let Some(app) = fastapi_app(dir) {
            out.push(Task::new(format!("uvicorn {app} --reload"), "python", format!("{py} -m uvicorn {app} --reload"), dir));
        }
    }
    // Go.
    if let Some(dir) = find_up(root, active, "go.mod") {
        out.push(Task::new("go run .", "go", "go run .", &dir));
        out.push(Task::new("go test ./...", "go", "go test ./...", &dir));
        out.push(Task::new("go build ./...", "go", "go build ./...", &dir));
    }
    // Flutter / Dart.
    if let Some(dir) = find_up(root, active, "pubspec.yaml") {
        let tool = if is_flutter(&dir) { "flutter" } else { "dart" };
        out.push(Task::new(format!("{tool} pub get"), tool, format!("{tool} pub get"), &dir));
        out.push(Task::new(format!("{tool} run"), tool, format!("{tool} run"), &dir));
        out.push(Task::new(format!("{tool} test"), tool, format!("{tool} test"), &dir));
        if tool == "flutter" {
            out.push(Task::new("flutter analyze", tool, "flutter analyze", &dir));
            out.push(Task::new("flutter clean", tool, "flutter clean", &dir));
            out.push(Task::new("flutter pub upgrade", tool, "flutter pub upgrade", &dir));
        } else {
            out.push(Task::new("dart analyze", tool, "dart analyze", &dir));
            out.push(Task::new("dart compile exe", tool, "dart compile exe bin/main.dart", &dir));
        }
        out.push(Task::new(format!("{tool} format ."), tool, "dart format .", &dir));
        if std::fs::read_to_string(dir.join("pubspec.yaml")).is_ok_and(|t| t.contains("build_runner")) {
            out.push(Task::new("build_runner build", tool, "dart run build_runner build --delete-conflicting-outputs", &dir));
        }
    }
    // CMake.
    if let Some(dir) = find_top(root, active, "CMakeLists.txt") {
        let b = crate::native::cmake_build_dir(&dir);
        let rel = shell_quote(&b.strip_prefix(&dir).unwrap_or(&b).to_string_lossy());
        out.push(Task::new("cmake: configure (Debug)", "cmake", crate::native::cmake_configure_command(&dir), &dir));
        out.push(Task::new("cmake: build", "cmake", crate::native::cmake_build_command(&dir), &dir));
        out.push(Task::new("cmake: test (ctest)", "cmake", format!("{} && ctest --test-dir {rel} --output-on-failure", crate::native::cmake_build_command(&dir)), &dir));
        out.push(Task::new("cmake: clean", "cmake", format!("cmake --build {rel} --target clean"), &dir));
    }
    // Go extras.
    if let Some(dir) = find_up(root, active, "go.mod") {
        out.push(Task::new("go mod tidy", "go", "go mod tidy", &dir));
        out.push(Task::new("go vet ./...", "go", "go vet ./...", &dir));
    }
    // Make.
    if let Some(dir) = find_up(root, active, "Makefile") {
        for t in make_targets(&dir) {
            out.push(Task::new(format!("make {t}"), "make", format!("make {t}"), &dir));
        }
    }
    out.extend(vscode_tasks(root));
    out
}

/// `module:app` for a FastAPI app defined in the project (`main.py` with
/// `app = FastAPI(`), for `uvicorn`.
fn fastapi_app(dir: &Path) -> Option<String> {
    for rel in ["main.py", "app/main.py", "app.py", "src/main.py", "api/main.py"] {
        let p = dir.join(rel);
        let Ok(text) = std::fs::read_to_string(&p) else { continue };
        if let Some(line) = text.lines().find(|l| l.contains("FastAPI(") && l.contains('=')) {
            let var = line.split('=').next()?.trim();
            let module = rel.trim_end_matches(".py").replace('/', ".");
            return Some(format!("{module}:{var}"));
        }
    }
    None
}

/// What ⌘R runs for `file`.
pub fn run_file(root: &Path, file: &Path) -> Option<Task> {
    let ext = file.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    let dir = file.parent().unwrap_or(root);
    let f = shell_quote(&file.to_string_lossy());
    let name = file.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let t = |label: String, source, cmd: String, cwd: &Path| Some(Task::new(label, source, cmd, cwd));
    match ext.as_str() {
        "py" => {
            let py = project_python(root, Some(file));
            let run_dir = find_up(root, Some(file), "pyproject.toml").unwrap_or_else(|| root.to_path_buf());
            t(format!("python {name}"), "python", format!("{} {f}", shell_quote(&py.to_string_lossy())), &run_dir)
        }
        "js" | "mjs" | "cjs" => t(format!("node {name}"), "node", format!("node {f}"), find_up(root, Some(file), "package.json").as_deref().unwrap_or(root)),
        "ts" | "mts" | "cts" | "tsx" => {
            let pkg = find_up(root, Some(file), "package.json");
            let local_tsx = pkg.as_ref().map(|d| d.join("node_modules/.bin/tsx")).filter(|p| p.exists());
            let cmd = match local_tsx {
                Some(p) => format!("{} {f}", shell_quote(&p.to_string_lossy())),
                None => format!("npx --yes tsx {f}"),
            };
            t(format!("tsx {name}"), "node", cmd, pkg.as_deref().unwrap_or(root))
        }
        "rs" => {
            let dir = find_up(root, Some(file), "Cargo.toml")?;
            // A file under src/bin is its own binary.
            let bin = file.parent().filter(|p| p.ends_with("src/bin")).and_then(|_| file.file_stem()).and_then(|s| s.to_str());
            let cmd = match bin {
                Some(b) => format!("cargo run --bin {b}"),
                None => "cargo run".to_string(),
            };
            t(cmd.clone(), "cargo", cmd, &dir)
        }
        e if crate::native::is_c_family(e) => {
            let (label, cmd, cwd) = crate::native::run_command(root, file);
            t(label, "c++", cmd, &cwd)
        }
        "go" => t(format!("go run {name}"), "go", if name.ends_with("_test.go") { "go test .".to_string() } else { "go run .".to_string() }, dir),
        "dart" => {
            let pd = find_up(root, Some(file), "pubspec.yaml");
            match pd {
                Some(d) if is_flutter(&d) => t("flutter run".into(), "flutter", "flutter run".into(), &d),
                _ => t(format!("dart run {name}"), "dart", format!("dart run {f}"), dir),
            }
        }
        "sh" | "bash" | "zsh" => t(format!("bash {name}"), "shell", format!("{} {f}", if ext == "zsh" { "zsh" } else { "bash" }), dir),
        "rb" => t(format!("ruby {name}"), "ruby", format!("ruby {f}"), dir),
        "php" => t(format!("php {name}"), "php", format!("php {f}"), dir),
        "java" => t(format!("java {name}"), "java", format!("java {f}"), dir),
        "swift" => t(format!("swift {name}"), "swift", format!("swift {f}"), dir),
        "lua" => t(format!("lua {name}"), "lua", format!("lua {f}"), dir),
        _ => {
            // The project's main script.
            let pkg = find_up(root, Some(file), "package.json")?;
            let scripts = package_scripts(&pkg);
            let pm = package_manager(&pkg);
            let name = ["dev", "start", "serve"].iter().find(|n| scripts.iter().any(|(k, _)| k == *n))?;
            let cmd = run_script(pm, name);
            t(cmd.clone(), "npm", cmd, &pkg)
        }
    }
}

/// What ⇧⌘R runs.
pub fn test_task(root: &Path, file: Option<&Path>) -> Option<Task> {
    let ext = file.and_then(|f| f.extension()).and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    let pick = |marker: &str| find_up(root, file, marker);
    let py = |dir: &Path| shell_quote(&project_python(root, Some(dir)).to_string_lossy());
    match ext.as_str() {
        "rs" => pick("Cargo.toml").map(|d| Task::new("cargo test", "cargo", "cargo test", &d)),
        "py" => {
            let d = ["pyproject.toml", "pytest.ini", "setup.cfg", "requirements.txt"].iter().find_map(|m| pick(m)).unwrap_or_else(|| root.to_path_buf());
            Some(Task::new("pytest", "python", format!("{} -m pytest", py(&d)), &d))
        }
        "go" => pick("go.mod").map(|d| Task::new("go test ./...", "go", "go test ./...", &d)),
        e if crate::native::is_c_family(e) => find_top(root, file, "CMakeLists.txt").map(|d| {
            let b = crate::native::cmake_build_dir(&d);
            let rel = b.strip_prefix(&d).unwrap_or(&b).to_string_lossy().to_string();
            Task::new("ctest", "cmake", format!("{} && ctest --test-dir {} --output-on-failure", crate::native::cmake_build_command(&d), shell_quote(&rel)), &d)
        }),
        "dart" => pick("pubspec.yaml").map(|d| {
            let tool = if is_flutter(&d) { "flutter" } else { "dart" };
            Task::new(format!("{tool} test"), tool, format!("{tool} test"), &d)
        }),
        _ => None,
    }
    .or_else(|| {
        let d = pick("package.json")?;
        package_scripts(&d).iter().any(|(k, _)| k == "test").then(|| {
            let cmd = run_script(package_manager(&d), "test");
            Task::new(cmd.clone(), "npm", cmd, &d)
        })
    })
    .or_else(|| pick("Cargo.toml").map(|d| Task::new("cargo test", "cargo", "cargo test", &d)))
    .or_else(|| pick("go.mod").map(|d| Task::new("go test ./...", "go", "go test ./...", &d)))
    .or_else(|| {
        let d = pick("pyproject.toml").or_else(|| pick("requirements.txt"))?;
        Some(Task::new("pytest", "python", format!("{} -m pytest", py(&d)), &d))
    })
    .or_else(|| {
        let d = pick("pubspec.yaml")?;
        let tool = if is_flutter(&d) { "flutter" } else { "dart" };
        Some(Task::new(format!("{tool} test"), tool, format!("{tool} test"), &d))
    })
}

#[allow(dead_code)]
pub fn venv_tool(root: &Path, file: &Path, name: &str) -> Option<PathBuf> {
    venv_bin(root, Some(file), name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("ide2-tasks-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn node_project_scripts_and_runner() {
        let d = tmp("node");
        std::fs::write(d.join("package.json"), r#"{"scripts":{"dev":"vite","build":"vite build","test":"vitest"}}"#).unwrap();
        std::fs::write(d.join("pnpm-lock.yaml"), "").unwrap();
        std::fs::create_dir_all(d.join("node_modules")).unwrap();
        let tasks = detect(&d, None);
        let labels: Vec<&str> = tasks.iter().map(|t| t.label.as_str()).collect();
        assert_eq!(labels, vec!["pnpm run dev", "pnpm run build", "pnpm run test"]);
        assert_eq!(run_file(&d, &d.join("x.ts")).unwrap().command, format!("npx --yes tsx {}", d.join("x.ts").display()));
        assert_eq!(run_file(&d, &d.join("README")).unwrap().command, "pnpm run dev");
        assert_eq!(test_task(&d, Some(&d.join("a.ts"))).unwrap().command, "pnpm run test");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn python_project_uses_its_venv_and_finds_fastapi() {
        let d = tmp("py");
        std::fs::write(d.join("pyproject.toml"), "[project]\nname='x'\n").unwrap();
        std::fs::create_dir_all(d.join(".venv/bin")).unwrap();
        std::fs::write(d.join(".venv/bin/python"), "").unwrap();
        std::fs::write(d.join("main.py"), "from fastapi import FastAPI\napp = FastAPI()\n").unwrap();
        let run = run_file(&d, &d.join("main.py")).unwrap();
        assert!(run.command.starts_with(&d.join(".venv/bin/python").display().to_string()), "{}", run.command);
        let tasks = detect(&d, Some(&d.join("main.py")));
        assert!(tasks.iter().any(|t| t.label == "uvicorn main:app --reload"), "{tasks:?}");
        assert!(test_task(&d, Some(&d.join("main.py"))).unwrap().command.ends_with("-m pytest"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn variables_with_defaults_and_zed_names() {
        let c = EditorCtx { root: PathBuf::from("/w/p"), file: Some(PathBuf::from("/w/p/src/a.ts")), line: Some(12), column: Some(5), selected: Some("two words".into()), symbol: Some("adds".into()), language: None };
        assert_eq!(expand_vars("${relativeFile}:${lineNumber}:${columnNumber} ${fileBasename} ${fileDirname}", &c), "src/a.ts:12:5 a.ts /w/p/src");
        assert_eq!(expand_vars("echo '${selectedText}' $ZED_SYMBOL ${ZED_ROW}", &c), "echo 'two words' adds 12");
        let none = EditorCtx { root: PathBuf::from("/w/p"), ..Default::default() };
        assert_eq!(expand_vars("x${selectedText:fallback}y ${symbol:main} ${selectedText}|", &none), "xfallbacky main |");
        assert_eq!(expand_vars("${unknown} ${env:IDE2_NOPE_X:} $HOME ${", &none), "${unknown}  $HOME ${");
    }

    #[test]
    fn project_tasks_file() {
        let d = tmp("ide2tasks");
        std::fs::create_dir_all(d.join(".ide2")).unwrap();
        std::fs::write(d.join(".ide2/tasks.json"), r#"[
          // Zed's shape
          {"label": "echo file", "command": "echo", "args": ["${relativeFile}", "a b"], "env": {"GREETING": "hi ${symbol:there}"}, "cwd": "sub", "use_new_terminal": true},
        ]"#).unwrap();
        let tasks = detect(&d, None);
        let t = tasks.iter().find(|t| t.source == "ide2").unwrap();
        assert_eq!(t.label, "echo file");
        assert!(t.new_terminal);
        let c = EditorCtx { root: d.clone(), file: Some(d.join("x.py")), ..Default::default() };
        let e = expand_task(t, &c);
        assert_eq!(e.command, "echo 'x.py' 'a b'");
        assert_eq!(e.env, vec![("GREETING".to_string(), "hi there".to_string())]);
        assert_eq!(e.line(&d), format!("export GREETING='hi there'; cd {} && echo 'x.py' 'a b'", d.join("sub").display()));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn jsonc_and_make_targets() {
        let v: serde_json::Value = serde_json::from_str(&strip_jsonc("{\n // c\n \"a\": \"http://x\", /* b */ \"b\": [1,2,],\n}")).unwrap();
        assert_eq!(v["a"], "http://x");
        let d = tmp("make");
        std::fs::write(d.join("Makefile"), "VAR := 1\n.PHONY: all\nall: build\n\tcc x\nbuild:\n\tcc y\n%.o: %.c\n").unwrap();
        assert_eq!(make_targets(&d), vec!["all", "build"]);
        let _ = std::fs::remove_dir_all(&d);
    }
}
