//! `.vscode/launch.json`: saved debug configurations (VS Code's format,
//! which Zed imports too). Read with comments and trailing commas allowed,
//! `${…}` variables filled in, `envFile` merged into `env`, and turned
//! into the arguments the adapter's `launch` / `attach` request takes.
//! Also: a starter file for the detected project, and the processes
//! "Attach to Process…" offers.

use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

/// The debug adapter a configuration's `type` asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// `python`, `debugpy`.
    Python,
    /// `node`, `pwa-node`.
    Node,
    /// `lldb`, `codelldb`, `lldb-dap`.
    Lldb,
    /// `go`.
    Go,
    /// `dart`.
    Dart,
}

impl Kind {
    pub fn from_type(t: &str) -> Option<Kind> {
        Some(match t {
            "python" | "debugpy" => Kind::Python,
            "node" | "pwa-node" | "node2" => Kind::Node,
            "lldb" | "codelldb" | "lldb-dap" | "rust" => Kind::Lldb,
            "go" => Kind::Go,
            "dart" | "flutter" => Kind::Dart,
            _ => return None,
        })
    }

    /// The adapter, as the picker shows it.
    pub fn adapter(self) -> &'static str {
        match self {
            Kind::Python => "debugpy",
            Kind::Node => "js-debug",
            Kind::Lldb => "lldb",
            Kind::Go => "Delve",
            Kind::Dart => "dart debug_adapter",
        }
    }
}

/// One entry of `configurations`.
#[derive(Debug, Clone)]
pub struct Config {
    pub name: String,
    pub kind: Kind,
    /// `launch` or `attach`.
    pub request: String,
    /// The entry as written (variables not yet filled in).
    pub raw: Value,
}

impl Config {
    /// It names `${command:pickProcess}`: a process has to be picked first.
    pub fn needs_process(&self) -> bool {
        self.raw.to_string().to_ascii_lowercase().contains("${command:pickprocess}")
    }
}

/// A configuration ready for the adapter.
#[derive(Debug, Clone)]
pub struct Resolved {
    pub name: String,
    pub kind: Kind,
    pub request: String,
    /// The `launch` / `attach` arguments.
    pub cfg: Value,
    /// A task (by label) to run first; the launch waits for it to succeed.
    pub pre_launch_task: Option<String>,
    /// What the session is about (the program, else the folder).
    pub program: PathBuf,
}

pub fn path(root: &Path) -> PathBuf {
    root.join(".vscode").join("launch.json")
}

/// The configurations of `root/.vscode/launch.json` (none when there is
/// no file). Entries with a `type` the IDE has no adapter for are left
/// out; an unreadable file is an error.
pub fn read(root: &Path) -> Result<Vec<Config>, String> {
    let Ok(text) = std::fs::read_to_string(path(root)) else { return Ok(Vec::new()) };
    parse(&text)
}

pub fn parse(text: &str) -> Result<Vec<Config>, String> {
    let v: Value = serde_json::from_str(&crate::tasks::strip_jsonc(text)).map_err(|e| format!("launch.json: {e}"))?;
    let mut out = Vec::new();
    for c in v.get("configurations").and_then(|c| c.as_array()).into_iter().flatten() {
        let Some(kind) = c.get("type").and_then(|t| t.as_str()).and_then(Kind::from_type) else { continue };
        let name = c.get("name").and_then(|n| n.as_str()).unwrap_or("Unnamed").to_string();
        let request = c.get("request").and_then(|r| r.as_str()).unwrap_or("launch").to_string();
        out.push(Config { name, kind, request, raw: c.clone() });
    }
    Ok(out)
}

/// What `${…}` stands for.
pub struct Vars<'a> {
    pub root: &'a Path,
    /// The active file.
    pub file: Option<&'a Path>,
    /// The picked process (`${command:pickProcess}`).
    pub pid: Option<u32>,
    /// The editor's caret, selection and symbol (`${lineNumber}`,
    /// `${selectedText}`… — `tasks::EditorCtx`).
    pub ctx: Option<&'a crate::tasks::EditorCtx>,
}

/// Fill in `${workspaceFolder}`, `${file}` and the rest in `s` (the
/// editor's variables and `${name:default}` too: `tasks::expand_with`).
pub fn substitute_str(s: &str, v: &Vars) -> String {
    if !s.contains('$') {
        return s.to_string();
    }
    let mut c = v.ctx.cloned().unwrap_or_default();
    c.root = v.root.to_path_buf();
    if let Some(f) = v.file {
        c.file = Some(f.to_path_buf());
    }
    let pid = v.pid;
    crate::tasks::expand_with(s, &c, &|name| if name.eq_ignore_ascii_case("command:pickProcess") { pid.map(|p| p.to_string()) } else { None })
}

fn substitute(v: &mut Value, vars: &Vars) {
    match v {
        Value::String(s) => *s = substitute_str(s, vars),
        Value::Array(a) => a.iter_mut().for_each(|x| substitute(x, vars)),
        Value::Object(o) => o.values_mut().for_each(|x| substitute(x, vars)),
        _ => {}
    }
}

/// `KEY=value` lines of an env file (`#` comments, optional quotes,
/// `export ` prefixes).
pub fn parse_env_file(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for line in text.lines() {
        let l = line.trim();
        if l.is_empty() || l.starts_with('#') {
            continue;
        }
        let l = l.strip_prefix("export ").unwrap_or(l);
        let Some((k, v)) = l.split_once('=') else { continue };
        let v = v.trim();
        let v = if v.len() >= 2 && ((v.starts_with('"') && v.ends_with('"')) || (v.starts_with('\'') && v.ends_with('\''))) { &v[1..v.len() - 1] } else { v };
        out.push((k.trim().to_string(), v.to_string()));
    }
    out
}

/// Turn `c` into the adapter's arguments.
pub fn resolve(c: &Config, vars: &Vars) -> Result<Resolved, String> {
    if c.needs_process() && vars.pid.is_none() {
        return Err(format!("“{}” needs a process: pick one", c.name));
    }
    let mut cfg = c.raw.clone();
    substitute(&mut cfg, vars);
    let Some(o) = cfg.as_object_mut() else { return Err(format!("“{}” is not an object", c.name)) };
    let pre_launch_task = o.remove("preLaunchTask").and_then(|t| t.as_str().map(str::to_string)).filter(|t| !t.is_empty());
    o.remove("postDebugTask");
    // envFile, then env on top (VS Code's order).
    if let Some(ef) = o.remove("envFile").and_then(|e| e.as_str().map(str::to_string)) {
        let p = if Path::new(&ef).is_absolute() { PathBuf::from(&ef) } else { vars.root.join(&ef) };
        let text = std::fs::read_to_string(&p).map_err(|e| format!("envFile {}: {e}", p.display()))?;
        let mut env = Map::new();
        for (k, v) in parse_env_file(&text) {
            env.insert(k, Value::String(v));
        }
        if let Some(Value::Object(given)) = o.get("env") {
            for (k, v) in given {
                env.insert(k.clone(), v.clone());
            }
        }
        o.insert("env".into(), Value::Object(env));
    }
    let request = c.request.clone();
    let launch = request == "launch";
    let rel_to_root = |s: &str| -> String { if Path::new(s).is_absolute() || s.is_empty() { s.to_string() } else { vars.root.join(s).to_string_lossy().to_string() } };
    if launch && !o.contains_key("cwd") && c.kind != Kind::Dart {
        o.insert("cwd".into(), json!(vars.root.to_string_lossy()));
    }
    match c.kind {
        Kind::Python => {
            o.insert("type".into(), json!("python"));
            if launch {
                o.entry("console").or_insert(json!("integratedTerminal"));
                o.entry("justMyCode").or_insert(json!(true));
                if !o.contains_key("python") {
                    let from = o.get("program").and_then(|p| p.as_str()).map(PathBuf::from);
                    o.insert("python".into(), json!(crate::tools::project_python(vars.root, from.as_deref()).to_string_lossy()));
                }
                if let Some(p) = o.get("program").and_then(|p| p.as_str()).map(|p| rel_to_root(p)) {
                    o.insert("program".into(), json!(p));
                }
            }
            // `"port": N` as VS Code's old attach form.
            if !launch && !o.contains_key("connect") && !o.contains_key("processId") {
                if let Some(port) = o.get("port").cloned() {
                    let host = o.get("host").cloned().unwrap_or(json!("127.0.0.1"));
                    o.insert("connect".into(), json!({ "host": host, "port": port }));
                }
            }
            if let Some(pid) = o.get("processId").and_then(|p| p.as_str()).and_then(|p| p.parse::<u64>().ok()) {
                o.insert("processId".into(), json!(pid));
            }
        }
        Kind::Node => {
            o.insert("type".into(), json!("pwa-node"));
            o.entry("skipFiles").or_insert(json!(["<node_internals>/**"]));
            o.entry("sourceMaps").or_insert(json!(true));
            if launch {
                o.entry("console").or_insert(json!("internalConsole"));
                if let Some(p) = o.get("program").and_then(|p| p.as_str()).map(|p| rel_to_root(p)) {
                    o.insert("program".into(), json!(p));
                }
            }
            if let Some(pid) = o.get("processId").and_then(|p| p.as_str()).and_then(|p| p.parse::<u64>().ok()) {
                o.insert("processId".into(), json!(pid));
            }
        }
        Kind::Lldb => {
            o.insert("type".into(), json!("lldb"));
            if let Some(p) = o.get("program").and_then(|p| p.as_str()).map(|p| rel_to_root(p)) {
                o.insert("program".into(), json!(p));
            }
            o.entry("stopOnEntry").or_insert(json!(false));
        }
        Kind::Go => {
            o.insert("type".into(), json!("go"));
            o.entry("mode").or_insert(json!(if launch { "debug" } else { "local" }));
            if let Some(m) = o.get("mode").and_then(|m| m.as_str()).filter(|m| *m == "auto") {
                let _ = m;
                o.insert("mode".into(), json!("debug"));
            }
        }
        Kind::Dart => {
            o.insert("type".into(), json!("dart"));
            if let Some(p) = o.get("program").and_then(|p| p.as_str()).map(|p| rel_to_root(p)) {
                o.insert("program".into(), json!(p));
            }
            o.entry("cwd").or_insert(json!(vars.root.to_string_lossy()));
        }
    }
    o.insert("name".into(), json!(c.name));
    o.insert("request".into(), json!(request));
    let program = o
        .get("program")
        .and_then(|p| p.as_str())
        .map(PathBuf::from)
        .or_else(|| o.get("cwd").and_then(|p| p.as_str()).map(PathBuf::from))
        .unwrap_or_else(|| vars.root.to_path_buf());
    Ok(Resolved { name: c.name.clone(), kind: c.kind, request, cfg, pre_launch_task, program })
}

/// A starter `launch.json` for the project in `root`, with `file` the
/// active file: a configuration for what is there, plus an attach entry.
pub fn starter(root: &Path, file: Option<&Path>) -> String {
    let ext = file.and_then(|f| f.extension()).and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    let has = |m: &str| root.join(m).exists();
    let mut cfgs: Vec<Value> = Vec::new();
    let node = has("package.json") || matches!(ext.as_str(), "js" | "mjs" | "cjs" | "ts" | "mts" | "tsx" | "jsx");
    let python = has("pyproject.toml") || has("requirements.txt") || has("setup.py") || ext == "py";
    if python || (!node && !has("Cargo.toml") && !has("go.mod") && !has("pubspec.yaml")) {
        cfgs.push(json!({"name": "Python: Current File", "type": "debugpy", "request": "launch", "program": "${file}", "args": [], "console": "integratedTerminal"}));
        cfgs.push(json!({"name": "Python: Attach (port 5678)", "type": "debugpy", "request": "attach", "connect": {"host": "127.0.0.1", "port": 5678}}));
    }
    if node {
        let main = ["index.js", "src/index.js", "main.js", "server.js", "app.js", "src/index.ts", "index.ts"].into_iter().find(|m| has(m));
        let program = match (main, ext.as_str()) {
            (_, "js" | "mjs" | "cjs" | "ts" | "mts" | "tsx" | "jsx") => "${file}".to_string(),
            (Some(m), _) => format!("${{workspaceFolder}}/{m}"),
            (None, _) => "${workspaceFolder}/index.js".to_string(),
        };
        cfgs.push(json!({"name": "Node: Launch Program", "type": "node", "request": "launch", "program": program, "args": [], "skipFiles": ["<node_internals>/**"]}));
        cfgs.push(json!({"name": "Node: Attach to Process", "type": "node", "request": "attach", "processId": "${command:pickProcess}"}));
    }
    if has("Cargo.toml") {
        let name = crate::debug_ui::cargo_bin_name(root).unwrap_or_else(|| "main".into());
        cfgs.push(json!({"name": format!("Rust: Debug {name}"), "type": "lldb", "request": "launch", "program": format!("${{workspaceFolder}}/target/debug/{name}"), "args": [], "cwd": "${workspaceFolder}", "preLaunchTask": "cargo build"}));
    }
    if has("go.mod") {
        cfgs.push(json!({"name": "Go: Launch Package", "type": "go", "request": "launch", "mode": "auto", "program": "${workspaceFolder}"}));
    }
    if has("pubspec.yaml") {
        let main = if has("lib/main.dart") { "lib/main.dart" } else { "bin/main.dart" };
        cfgs.push(json!({"name": "Dart", "type": "dart", "request": "launch", "program": main}));
    }
    // Written by hand so each entry reads name, type, request first.
    let entries: Vec<String> = cfgs.iter().map(ordered_entry).collect();
    format!(
        "// Debug configurations: F5 runs the one picked last (Debug: Select and Start Debugging…).\n// Variables: ${{workspaceFolder}}, ${{file}}, ${{fileBasename}}, ${{env:NAME}}; also args, env, envFile, cwd, preLaunchTask.\n{{\n  \"version\": \"0.2.0\",\n  \"configurations\": [\n{}\n  ]\n}}\n",
        entries.join(",\n")
    )
}

/// One configuration as JSON text, `name` / `type` / `request` first.
fn ordered_entry(c: &Value) -> String {
    const FIRST: [&str; 3] = ["name", "type", "request"];
    let Some(o) = c.as_object() else { return String::new() };
    let keys = FIRST.iter().map(|k| k.to_string()).filter(|k| o.contains_key(k)).chain(o.keys().filter(|k| !FIRST.contains(&k.as_str())).cloned());
    let fields: Vec<String> = keys.map(|k| format!("      {}: {}", json!(k), serde_json::to_string(&o[&k]).unwrap_or_default())).collect();
    format!("    {{\n{}\n    }}", fields.join(",\n"))
}

/// Node / Python processes "Attach to Process…" offers: `(pid, command)`,
/// newest first, without the IDE's own debug adapters.
pub fn processes() -> Vec<(u32, String)> {
    let Ok(out) = std::process::Command::new("/bin/ps").args(["-axo", "pid=,command="]).stdin(std::process::Stdio::null()).output() else { return Vec::new() };
    let me = std::process::id();
    let mut v: Vec<(u32, String)> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| {
            let l = l.trim_start();
            let (pid, cmd) = l.split_once(' ')?;
            let pid: u32 = pid.parse().ok()?;
            let cmd = cmd.trim().to_string();
            let exe = cmd.split_whitespace().next().unwrap_or("");
            // macOS's framework Python shows as `…/MacOS/Python`.
            let exe = exe.rsplit('/').next().unwrap_or(exe).to_ascii_lowercase();
            let interesting = exe == "node" || exe.starts_with("python") || exe == "bun" || exe == "deno";
            let ours = cmd.contains("dapDebugServer") || cmd.contains("debugpy.adapter") || cmd.contains("debugpy/adapter") || cmd.contains("lsp-servers") || cmd.contains("language-server") || cmd.contains("langserver");
            (interesting && !ours && pid != me).then_some((pid, cmd))
        })
        .collect();
    v.sort_by(|a, b| b.0.cmp(&a.0));
    v
}

/// The adapter for a process's command line.
pub fn kind_of_process(cmd: &str) -> Kind {
    let exe = cmd.split_whitespace().next().unwrap_or("");
    if exe.rsplit('/').next().unwrap_or(exe).to_ascii_lowercase().starts_with("python") { Kind::Python } else { Kind::Node }
}

/// The port a Python process listens on for debugpy (`-m debugpy --listen
/// [host:]port`), if it was started that way.
pub fn debugpy_listen_port(cmd: &str) -> Option<u16> {
    let mut it = cmd.split_whitespace();
    while let Some(w) = it.next() {
        if w == "--listen" {
            let a = it.next()?;
            return a.rsplit(':').next()?.parse().ok();
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_jsonc_and_skips_unknown_types() {
        let text = r#"{
            // comment
            "version": "0.2.0",
            "configurations": [
                { "name": "Py", "type": "debugpy", "request": "launch", "program": "${file}", /* inline */ },
                { "name": "Chrome", "type": "chrome", "request": "launch" },
                { "name": "Node attach", "type": "node", "request": "attach", "processId": "${command:pickProcess}" },
            ],
        }"#;
        let c = parse(text).unwrap();
        assert_eq!(c.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), vec!["Py", "Node attach"]);
        assert_eq!(c[0].kind, Kind::Python);
        assert!(c[1].needs_process() && !c[0].needs_process());
    }

    #[test]
    fn substitutes_variables() {
        let root = Path::new("/w/proj");
        let file = Path::new("/w/proj/src/app.py");
        let v = Vars { root, file: Some(file), pid: Some(42), ctx: None };
        assert_eq!(substitute_str("${workspaceFolder}/x", &v), "/w/proj/x");
        assert_eq!(substitute_str("${file}|${fileBasename}|${fileBasenameNoExtension}|${fileDirname}|${relativeFile}|${fileExtname}", &v), "/w/proj/src/app.py|app.py|app|/w/proj/src|src/app.py|.py");
        assert_eq!(substitute_str("${command:pickProcess}", &v), "42");
        assert_eq!(substitute_str("${unknown} ${", &v), "${unknown} ${");
    }

    #[test]
    fn resolves_env_file_args_and_types() {
        let d = std::env::temp_dir().join(format!("ide2-launch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join(".env"), "# c\nA=1\nexport B=\"two words\"\nC='x'\n").unwrap();
        let text = r#"{"configurations": [{"name": "P", "type": "python", "request": "launch", "program": "main.py", "args": ["--n", "${workspaceFolderBasename}"], "envFile": "${workspaceFolder}/.env", "env": {"A": "override"}, "preLaunchTask": "build"}]}"#;
        let c = &parse(text).unwrap()[0];
        let r = resolve(c, &Vars { root: &d, file: None, pid: None, ctx: None }).unwrap();
        assert_eq!(r.pre_launch_task.as_deref(), Some("build"));
        assert_eq!(r.cfg["env"]["A"], "override");
        assert_eq!(r.cfg["env"]["B"], "two words");
        assert_eq!(r.cfg["env"]["C"], "x");
        assert_eq!(r.cfg["program"], d.join("main.py").to_string_lossy().as_ref());
        assert_eq!(r.cfg["args"][1], d.file_name().unwrap().to_string_lossy().as_ref());
        assert_eq!(r.cfg["console"], "integratedTerminal");
        assert!(r.cfg.get("envFile").is_none() && r.cfg.get("preLaunchTask").is_none());
        let node = parse(r#"{"configurations": [{"name": "N", "type": "node", "request": "attach", "processId": "${command:pickProcess}"}]}"#).unwrap();
        assert!(resolve(&node[0], &Vars { root: &d, file: None, pid: None, ctx: None }).is_err());
        let r = resolve(&node[0], &Vars { root: &d, file: None, pid: Some(77), ctx: None }).unwrap();
        assert_eq!((r.cfg["type"].as_str(), r.cfg["processId"].as_u64()), (Some("pwa-node"), Some(77)));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn starter_is_valid_and_reads_back() {
        let d = std::env::temp_dir().join(format!("ide2-starter-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("package.json"), "{}").unwrap();
        let text = starter(&d, None);
        let c = parse(&text).unwrap();
        assert!(text.find("\"name\"").unwrap() < text.find("\"program\"").unwrap());
        assert!(c.iter().any(|c| c.kind == Kind::Node && c.request == "launch"));
        assert!(c.iter().any(|c| c.kind == Kind::Node && c.request == "attach"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn reads_debugpy_listen_port() {
        assert_eq!(debugpy_listen_port("/usr/bin/python3 -m debugpy --listen 127.0.0.1:5679 app.py"), Some(5679));
        assert_eq!(debugpy_listen_port("python3 -m debugpy --listen 5678 app.py"), Some(5678));
        assert_eq!(debugpy_listen_port("python3 app.py"), None);
        assert_eq!(kind_of_process("/opt/homebrew/Cellar/python@3.14/3.14.7/Frameworks/Python.framework/Versions/3.14/Resources/Python.app/Contents/MacOS/Python -m x"), Kind::Python);
        assert_eq!(kind_of_process("node wait.js"), Kind::Node);
    }
}
