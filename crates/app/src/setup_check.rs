//! The setup check: which of the programs this editor leans on (Git,
//! Node.js, Claude Code, the languages' own tools) are on this Mac, what
//! each is for, and one way to get each missing one.
//!
//! Nothing here touches the UI. `checks` lists what to look at for a
//! project, `probe` looks at one (it runs the program, so on a worker
//! thread), and `install` carries out a fix that runs in the background,
//! reporting a line at a time.
//!
//! macOS puts stand-ins for `git`, `python3` and `clangd` in `/usr/bin`
//! that open Apple's "install the developer tools" dialog when run without
//! them. A check must never cause that, so those are only run once
//! `xcode-select -p` says the tools are there.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CheckId {
    Git,
    GitIdentity,
    Node,
    Claude,
    ShellCommand,
    Python,
    Rust,
    Go,
    Clang,
    Flutter,
}

/// The order they are shown in; the first five matter to everybody.
pub const ESSENTIALS: &[CheckId] = &[CheckId::Git, CheckId::GitIdentity, CheckId::Node, CheckId::Claude, CheckId::ShellCommand];
pub const LANGUAGES: &[CheckId] = &[CheckId::Python, CheckId::Rust, CheckId::Go, CheckId::Clang, CheckId::Flutter];

impl CheckId {
    pub fn title(self) -> &'static str {
        match self {
            CheckId::Git => "Git",
            CheckId::GitIdentity => "Your name for commits",
            CheckId::Node => "Node.js",
            CheckId::Claude => "Claude Code",
            CheckId::ShellCommand => "The ide2 command",
            CheckId::Python => "Python",
            CheckId::Rust => "Rust",
            CheckId::Go => "Go",
            CheckId::Clang => "C and C++",
            CheckId::Flutter => "Flutter and Dart",
        }
    }

    /// What it is for, in one line.
    pub fn why(self) -> &'static str {
        match self {
            CheckId::Git => "Source control, blame, history and cloning.",
            CheckId::GitIdentity => "Git needs a name and email before the first commit.",
            CheckId::Node => "Code intelligence for TypeScript, JavaScript, Python, HTML and CSS runs on it.",
            CheckId::Claude => "The Claude panel, inline edits and commit messages.",
            CheckId::ShellCommand => "Open a folder from any terminal with \u{201c}ide2 .\u{201d}",
            CheckId::Python => "Running and debugging Python files.",
            CheckId::Rust => "rust-analyzer: completion, errors and navigation.",
            CheckId::Go => "Completion, errors and navigation (gopls installs itself).",
            CheckId::Clang => "clangd: completion, errors and navigation.",
            CheckId::Flutter => "Completion, running and hot reload.",
        }
    }

    /// File endings that make a language matter to a project.
    fn endings(self) -> &'static [&'static str] {
        match self {
            CheckId::Python => &["py", "pyi"],
            CheckId::Rust => &["rs"],
            CheckId::Go => &["go"],
            CheckId::Clang => &["c", "h", "cc", "cpp", "cxx", "hpp", "m", "mm"],
            CheckId::Flutter => &["dart"],
            _ => &[],
        }
    }
}

/// The languages (of `LANGUAGES`) the project's files are written in. One
/// stray file doesn't make a project a C project: a language counts with
/// three files, or when it is all there is.
pub fn languages_of<'a>(files: impl Iterator<Item = &'a Path>) -> Vec<CheckId> {
    let mut counts = vec![0usize; LANGUAGES.len()];
    let mut total = 0usize;
    for f in files {
        let Some(ext) = f.extension().and_then(|e| e.to_str()) else { continue };
        if let Some(i) = LANGUAGES.iter().position(|l| l.endings().contains(&ext)) {
            counts[i] += 1;
            total += 1;
        }
    }
    LANGUAGES.iter().zip(&counts).filter(|(_, n)| **n >= 3 || (**n > 0 && **n == total)).map(|(l, _)| *l).collect()
}

/// A way to put a missing program there.
#[derive(Clone, Debug, PartialEq)]
pub enum Fix {
    /// Run this here and show its output (it asks nothing).
    Run { label: &'static str, argv: Vec<String> },
    /// Download Node.js for this editor alone (`install_node`).
    PrivateNode,
    /// Apple's own installer dialog for the command line tools.
    AppleTools,
    /// Run in a terminal the user watches (`enter`: press Enter for them).
    Terminal { label: &'static str, line: String, enter: bool },
    /// Install the `ide2` command (`cli.rs`).
    ShellCommand,
    /// A download page.
    Page { label: &'static str, url: &'static str },
}

impl Fix {
    pub fn label(&self) -> &'static str {
        match self {
            Fix::Run { label, .. } | Fix::Terminal { label, .. } | Fix::Page { label, .. } => label,
            Fix::PrivateNode | Fix::AppleTools | Fix::ShellCommand => "Install",
        }
    }

    /// What pressing the button does, shown beside it: never a surprise.
    pub fn explain(&self) -> String {
        match self {
            Fix::Run { argv, .. } => format!("Runs: {}", argv.join(" ")),
            Fix::PrivateNode => "Downloads about 60 MB from nodejs.org into ide_2's own folder. Nothing else on your Mac changes.".into(),
            Fix::AppleTools => "Opens Apple's installer for the command line tools.".into(),
            Fix::Terminal { line, enter: true, .. } => format!("Runs in a terminal: {line}"),
            Fix::Terminal { .. } => "Types the command into a terminal for you to fill in.".into(),
            Fix::ShellCommand => "Adds a link to this app to a folder on your PATH.".into(),
            Fix::Page { url, .. } => format!("Opens {}", url.trim_start_matches("https://")),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum State {
    Checking,
    /// There: its version, and where when that is worth knowing.
    Ok(String),
    /// Not there, or not usable (said why), and what can be done.
    Missing(String, Option<Fix>),
}

impl State {
    pub fn ok(&self) -> bool {
        matches!(self, State::Ok(_))
    }
}

// ---------------------------------------------------------------------------
// Looking

/// Run a program that should answer at once. `None`: it couldn't start, or
/// took longer than `limit` (it is stopped).
fn ask(program: &Path, args: &[&str], cwd: Option<&Path>, limit: Duration) -> Option<(bool, String)> {
    let mut cmd = Command::new(program);
    cmd.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).env("GIT_TERMINAL_PROMPT", "0");
    if let Some(d) = cwd {
        cmd.current_dir(d);
    }
    let mut child = cmd.spawn().ok()?;
    // Read on the side: a child that fills its pipe must not look stuck.
    let (mut out, mut err) = (child.stdout.take()?, child.stderr.take()?);
    let reader = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = out.read_to_string(&mut text);
        if text.trim().is_empty() {
            let _ = err.read_to_string(&mut text);
        }
        text
    });
    let end = Instant::now() + limit;
    let status = loop {
        match child.try_wait().ok()? {
            Some(s) => break s,
            None if Instant::now() >= end => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            None => std::thread::sleep(Duration::from_millis(15)),
        }
    };
    Some((status.success(), reader.join().unwrap_or_default()))
}

const LIMIT: Duration = Duration::from_secs(6);

/// The first thing that looks like a version in `text` ("git version
/// 2.47.1 (Apple…)" → "2.47.1").
pub fn version_in(text: &str) -> Option<String> {
    text.split_whitespace().take(24).find_map(|w| {
        let w = w.trim_start_matches(['v', '(']).trim_start_matches("go").trim_end_matches([',', ')', ';']);
        let ok = w.starts_with(|c: char| c.is_ascii_digit()) && w.contains('.') && w.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+' | '_'));
        ok.then(|| w.to_string())
    })
}

/// Apple's command line tools (or Xcode) are installed.
fn apple_tools() -> bool {
    !cfg!(target_os = "macos") || ask(Path::new("/usr/bin/xcode-select"), &["-p"], None, LIMIT).is_some_and(|(ok, _)| ok)
}

/// `name` on the PATH, unless it is Apple's stand-in and there is nothing
/// behind it.
fn usable(name: &str) -> Option<PathBuf> {
    let p = crate::tools::which(name)?;
    if p.starts_with("/usr/bin") && !apple_tools() {
        return None;
    }
    Some(p)
}

fn brew() -> Option<PathBuf> {
    crate::tools::which("brew")
}

fn brew_install(what: &str) -> Option<Fix> {
    let b = brew()?;
    Some(Fix::Run { label: "Install", argv: vec![b.to_string_lossy().into_owned(), "install".into(), what.into()] })
}

/// `name --version` (or `args`) of the program at `p`.
fn version_of(p: &Path, args: &[&str]) -> Result<String, String> {
    match ask(p, args, None, LIMIT) {
        Some((true, out)) => Ok(version_in(&out).unwrap_or_else(|| "installed".into())),
        Some((false, out)) => Err(out.lines().find(|l| !l.trim().is_empty()).unwrap_or("it did not run").trim().to_string()),
        None => Err("it did not answer".into()),
    }
}

/// Look at one. Blocks; run it on a worker thread.
pub fn probe(id: CheckId, root: &Path) -> State {
    match id {
        CheckId::Git => match usable("git") {
            Some(p) => match version_of(&p, &["--version"]) {
                Ok(v) => State::Ok(v),
                Err(e) => State::Missing(format!("Found, but it doesn't run: {e}"), git_fix()),
            },
            None => State::Missing("Not installed".into(), git_fix()),
        },
        CheckId::GitIdentity => {
            let Some(git) = usable("git") else { return State::Missing("Needs Git first".into(), None) };
            let get = |key: &str| ask(&git, &["config", "--get", key], root.is_dir().then_some(root), LIMIT).filter(|(ok, _)| *ok).map(|(_, v)| v.trim().to_string()).filter(|v| !v.is_empty());
            match (get("user.name"), get("user.email")) {
                (Some(n), Some(e)) => State::Ok(format!("{n} <{e}>")),
                (name, _) => State::Missing(
                    if name.is_some() { "No email address set".into() } else { "Not set".into() },
                    Some(Fix::Terminal {
                        label: "Set up",
                        line: "git config --global user.name \"Your Name\" && git config --global user.email \"you@example.com\"".into(),
                        enter: false,
                    }),
                ),
            }
        }
        CheckId::Node => match crate::lsp::find_node_tool("node") {
            Some(p) => match version_of(&p, &["--version"]) {
                Ok(v) if p.starts_with(crate::settings::config_dir()) => State::Ok(format!("{v} (ide_2's own copy)")),
                Ok(v) => match crate::lsp::find_node_tool("npm") {
                    Some(_) => State::Ok(v),
                    None => State::Missing(format!("{v} is installed without npm, which installs the language servers"), Some(Fix::PrivateNode)),
                },
                Err(e) => State::Missing(format!("Found, but it doesn't run: {e}"), Some(Fix::PrivateNode)),
            },
            None => State::Missing("Not installed".into(), Some(Fix::PrivateNode)),
        },
        CheckId::Claude => {
            let bin = std::env::var_os("IDE2_CLAUDE_BIN").filter(|b| !b.is_empty()).map(PathBuf::from).or_else(|| crate::tools::which("claude"));
            let Some(p) = bin.filter(|p| p.is_file()) else {
                return State::Missing("Not installed".into(), Some(Fix::Terminal { label: "Install", line: "curl -fsSL https://claude.ai/install.sh | bash".into(), enter: true }));
            };
            let v = match version_of(&p, &["--version"]) {
                Ok(v) => v,
                Err(e) => return State::Missing(format!("Found, but it doesn't run: {e}"), None),
            };
            match signed_in(&p) {
                Some(false) if std::env::var_os("ANTHROPIC_API_KEY").is_none() => State::Missing(format!("{v} is installed, but you aren't signed in"), Some(Fix::Terminal { label: "Sign in", line: "claude auth login".into(), enter: true })),
                _ => State::Ok(v),
            }
        }
        CheckId::ShellCommand => match crate::cli::installed_command() {
            Some(p) => State::Ok(crate::tabs::tilde(&p)),
            None => State::Missing("Not installed".into(), Some(Fix::ShellCommand)),
        },
        CheckId::Python => {
            let py = usable("python3").or_else(|| usable("python"));
            match py.map(|p| version_of(&p, &["--version"])) {
                Some(Ok(v)) => State::Ok(v),
                Some(Err(e)) => State::Missing(format!("Found, but it doesn't run: {e}"), python_fix()),
                None => State::Missing("Not installed".into(), python_fix()),
            }
        }
        CheckId::Rust => match crate::tools::which("rust-analyzer").map(|p| version_of(&p, &["--version"])) {
            Some(Ok(v)) => State::Ok(format!("rust-analyzer {v}")),
            // rustup puts a stand-in there that only says it is missing.
            _ => match crate::tools::which("rustup") {
                Some(r) => State::Missing("Rust is installed, rust-analyzer isn't".into(), Some(Fix::Run { label: "Install", argv: vec![r.to_string_lossy().into_owned(), "component".into(), "add".into(), "rust-analyzer".into()] })),
                None => State::Missing("Not installed".into(), Some(Fix::Terminal { label: "Install", line: "curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh".into(), enter: true })),
            },
        },
        CheckId::Go => match crate::lsp::find_go().map(|p| version_of(&p, &["version"])) {
            Some(Ok(v)) => State::Ok(v),
            _ => State::Missing("Not installed".into(), brew_install("go").or(Some(Fix::Page { label: "Download", url: "https://go.dev/dl/" }))),
        },
        CheckId::Clang => match usable("clangd").map(|p| version_of(&p, &["--version"])) {
            Some(Ok(v)) => State::Ok(format!("clangd {v}")),
            _ => State::Missing("Not installed".into(), if cfg!(target_os = "macos") { Some(Fix::AppleTools) } else { None }),
        },
        CheckId::Flutter => match crate::tools::dart_tool("flutter").or_else(|| crate::tools::dart_tool("dart")) {
            // `flutter --version` may update itself first; its presence is
            // answer enough.
            Some(p) => State::Ok(crate::tabs::tilde(&p)),
            None => State::Missing("Not installed".into(), Some(Fix::Page { label: "Download", url: "https://docs.flutter.dev/get-started/install" })),
        },
    }
}

fn git_fix() -> Option<Fix> {
    if cfg!(target_os = "macos") { Some(Fix::AppleTools) } else { Some(Fix::Page { label: "Download", url: "https://git-scm.com/downloads" }) }
}

fn python_fix() -> Option<Fix> {
    brew_install("python").or(Some(Fix::Page { label: "Download", url: "https://www.python.org/downloads/" }))
}

/// Whether Claude Code has an account (`claude auth status`; only its
/// yes-or-no is read). `None`: this version doesn't say.
fn signed_in(claude: &Path) -> Option<bool> {
    let (_, out) = ask(claude, &["auth", "status"], None, LIMIT)?;
    let v: serde_json::Value = serde_json::from_str(out.trim()).ok()?;
    v.get("loggedIn")?.as_bool()
}

// ---------------------------------------------------------------------------
// Installing

/// Send `sig` to every process of the group `leader` started.
fn signal_group(leader: u32, sig: i32) {
    unsafe extern "C" {
        fn killpg(pgrp: i32, sig: i32) -> i32;
    }
    if let Ok(pid) = i32::try_from(leader) {
        if pid > 1 {
            // SAFETY: a plain system call; the group is our own child's,
            // which has not been waited for yet, so its id is still its own.
            unsafe { killpg(pid, sig) };
        }
    }
}

/// An installation (or a clone) in progress; `cancel` stops it. `cancel`
/// may wait a few seconds: call it off the UI thread.
#[derive(Clone, Default)]
pub struct Job {
    child: Arc<Mutex<Option<Child>>>,
    cancelled: Arc<AtomicBool>,
}

impl Job {
    /// Ask it to stop (a polite signal first, so git removes the folder it
    /// was filling), then make sure. Its helper processes go with it.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        let Some(mut c) = self.child.lock().unwrap_or_else(|e| e.into_inner()).take() else { return };
        signal_group(c.id(), 15);
        let end = Instant::now() + Duration::from_secs(3);
        while Instant::now() < end {
            if matches!(c.try_wait(), Ok(Some(_)) | Err(_)) {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        signal_group(c.id(), 9);
        let _ = c.kill();
        let _ = c.wait();
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    /// Run `cmd`, handing over each line it prints. `Err`: the last lines
    /// that say what went wrong, one per line in the order they came (the
    /// first is usually the cause, the rest what came of it).
    pub fn run(&self, mut cmd: Command, on_line: &(dyn Fn(String) + Sync)) -> Result<(), String> {
        if self.is_cancelled() {
            return Err("Cancelled".into());
        }
        cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        // A process group of its own, so `cancel` reaches its helpers.
        std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
        let mut child = cmd.spawn().map_err(|e| format!("Could not start: {e}"))?;
        let (out, err) = (child.stdout.take(), child.stderr.take());
        *self.child.lock().unwrap_or_else(|e| e.into_inner()) = Some(child);
        let last = Mutex::new(Vec::<String>::new());
        std::thread::scope(|s| {
            let read = |r: Box<dyn Read + Send>| {
                for line in split_progress(BufReader::new(r)) {
                    if let Ok(mut l) = last.lock() {
                        l.push(line.clone());
                        let n = l.len();
                        if n > 12 {
                            l.drain(..n - 12);
                        }
                    }
                    on_line(line);
                }
            };
            if let Some(o) = out {
                s.spawn(move || read(Box::new(o)));
            }
            if let Some(e) = err {
                s.spawn(move || read(Box::new(e)));
            }
        });
        let Some(mut child) = self.child.lock().unwrap_or_else(|e| e.into_inner()).take() else { return Err("Cancelled".into()) };
        let status = child.wait().map_err(|e| e.to_string())?;
        if self.is_cancelled() {
            return Err("Cancelled".into());
        }
        if status.success() {
            return Ok(());
        }
        let lines = last.into_inner().unwrap_or_default();
        let tells = |l: &&String| {
            let l = l.to_lowercase();
            ["error", "fatal", "denied", "failed", "not found"].iter().any(|w| l.contains(w))
        };
        let said: Vec<&str> = lines.iter().filter(tells).map(String::as_str).collect();
        // None that says so: its last words.
        Err(if !said.is_empty() { said.join("\n") } else { lines.last().cloned().unwrap_or_else(|| format!("It stopped with {status}")) })
    }
}

/// Lines of a program's output; a progress line rewritten in place (`\r`)
/// counts as a new line each time. Blank ones are left out.
pub fn split_progress(mut r: impl BufRead) -> impl Iterator<Item = String> {
    std::iter::from_fn(move || loop {
        let mut line = Vec::new();
        loop {
            let (used, done) = {
                let buf = match r.fill_buf() {
                    Ok(b) if !b.is_empty() => b,
                    _ => break,
                };
                match buf.iter().position(|b| *b == b'\n' || *b == b'\r') {
                    Some(i) => {
                        line.extend_from_slice(&buf[..i]);
                        (i + 1, true)
                    }
                    None => {
                        line.extend_from_slice(buf);
                        (buf.len(), false)
                    }
                }
            };
            r.consume(used);
            if done {
                break;
            }
            if line.len() > 64 * 1024 {
                break;
            }
        }
        let ended = line.is_empty() && matches!(r.fill_buf(), Ok(b) if b.is_empty()) | r.fill_buf().is_err();
        if ended {
            return None;
        }
        let text = String::from_utf8_lossy(&line).trim().to_string();
        if !text.is_empty() {
            return Some(text);
        }
    })
}

/// Where Node.js is published. A test run may point this at a copy.
fn node_dist() -> String {
    if crate::background_launch() {
        if let Ok(u) = std::env::var("IDE2_NODE_DIST") {
            if !u.is_empty() {
                return u.trim_end_matches('/').to_string();
            }
        }
    }
    "https://nodejs.org/dist".into()
}

/// The name nodejs.org gives this machine's builds.
fn node_platform() -> Option<(&'static str, &'static str)> {
    // (in the index's `files`, in the archive's name)
    Some(match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => ("osx-arm64-tar", "darwin-arm64"),
        ("macos", "x86_64") => ("osx-x64-tar", "darwin-x64"),
        ("linux", "aarch64") => ("linux-arm64", "linux-arm64"),
        ("linux", "x86_64") => ("linux-x64", "linux-x64"),
        _ => return None,
    })
}

/// The newest long-term-support version with a build for `platform`.
pub fn newest_lts(index: &serde_json::Value, platform: &str) -> Option<String> {
    index
        .as_array()?
        .iter()
        .filter(|v| v.get("lts").is_some_and(|l| l.is_string()))
        .filter(|v| v.get("files").and_then(|f| f.as_array()).is_some_and(|f| f.iter().any(|x| x.as_str() == Some(platform))))
        .filter_map(|v| v.get("version")?.as_str())
        // It becomes part of a URL and a file name.
        .filter(|v| v.starts_with('v') && v[1..].chars().all(|c| c.is_ascii_digit() || c == '.'))
        .max_by(|a, b| crate::ext::version_cmp(a, b))
        .map(str::to_string)
}

/// The checksum of `file` in a `SHASUMS256.txt`.
pub fn checksum_of(sums: &str, file: &str) -> Option<String> {
    sums.lines().find_map(|l| {
        let (sum, name) = l.split_once(char::is_whitespace)?;
        (name.trim() == file && sum.len() == 64).then(|| sum.to_ascii_lowercase())
    })
}

/// Download Node.js into `<config>/node`, where `lsp::find_node_tool` looks
/// after the PATH. The archive's checksum is compared before it is
/// unpacked, and an older copy stays until the new one is complete.
pub fn install_node(job: &Job, on_line: &(dyn Fn(String) + Sync)) -> Result<(), String> {
    let (in_index, in_name) = node_platform().ok_or("There is no ready-made Node.js for this kind of computer.")?;
    let base = node_dist();
    let client = reqwest::blocking::Client::builder().user_agent("ide2").timeout(Duration::from_secs(600)).connect_timeout(Duration::from_secs(20)).build().map_err(|e| e.to_string())?;
    let get = |url: &str| client.get(url).send().and_then(|r| r.error_for_status()).map_err(|e| if e.is_connect() || e.is_timeout() { "nodejs.org can't be reached. Check your internet connection.".to_string() } else { format!("The download failed: {}", e.without_url()) });
    on_line("Looking up the current version…".into());
    let index: serde_json::Value = get(&format!("{base}/index.json"))?.json().map_err(|_| "nodejs.org sent an answer that can't be read.".to_string())?;
    let version = newest_lts(&index, in_index).ok_or("nodejs.org lists no version for this Mac.")?;
    let file = format!("node-{version}-{in_name}.tar.gz");
    let want = checksum_of(&get(&format!("{base}/{version}/SHASUMS256.txt"))?.text().map_err(|e| e.without_url().to_string())?, &file).ok_or("nodejs.org lists no checksum for the download, so it was not used.")?;

    let home = crate::settings::config_dir();
    let (work, dest) = (home.join("node.installing"), home.join("node"));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).map_err(|e| format!("Could not write to {}: {e}", home.display()))?;
    let result = (|| {
        let mut resp = get(&format!("{base}/{version}/{file}"))?;
        let total = resp.content_length().unwrap_or(0);
        let archive = work.join(&file);
        let mut out = std::fs::File::create(&archive).map_err(|e| e.to_string())?;
        let mut hash = <sha2::Sha256 as sha2::Digest>::new();
        let (mut done, mut shown) = (0u64, u64::MAX);
        let mut buf = vec![0u8; 128 * 1024];
        loop {
            if job.is_cancelled() {
                return Err("Cancelled".to_string());
            }
            let n = resp.read(&mut buf).map_err(|e| format!("The download stopped: {e}"))?;
            if n == 0 {
                break;
            }
            sha2::Digest::update(&mut hash, &buf[..n]);
            out.write_all(&buf[..n]).map_err(|e| format!("Could not save the download: {e}"))?;
            done += n as u64;
            if let Some(pct) = (done * 100).checked_div(total).filter(|p| *p != shown) {
                shown = pct;
                on_line(format!("Downloading Node.js {version}: {pct}%"));
            }
        }
        drop(out);
        let got: String = sha2::Digest::finalize(hash).iter().map(|b| format!("{b:02x}")).collect();
        if got != want {
            return Err("The download is damaged (its checksum doesn't match). Try again.".into());
        }
        on_line("Unpacking…".into());
        let unpacked = work.join("node");
        std::fs::create_dir_all(&unpacked).map_err(|e| e.to_string())?;
        let mut tar = Command::new("tar");
        tar.arg("-xzf").arg(&archive).arg("-C").arg(&unpacked).args(["--strip-components", "1"]);
        job.run(tar, &|_| {})?;
        let node = unpacked.join("bin/node");
        version_of(&node, &["--version"]).map_err(|e| format!("The downloaded Node.js doesn't run: {e}"))?;
        // Swapped in whole, never over a half-removed copy.
        let old = work.join("old");
        if dest.exists() {
            std::fs::rename(&dest, &old).map_err(|e| e.to_string())?;
        }
        std::fs::rename(&unpacked, &dest).map_err(|e| {
            let _ = std::fs::rename(&old, &dest);
            format!("Could not put Node.js in place: {e}")
        })
    })();
    let _ = std::fs::remove_dir_all(&work);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn versions_out_of_what_programs_say() {
        for (said, v) in [
            ("git version 2.47.1 (Apple Git-154)", "2.47.1"),
            ("v26.15.1\n", "26.15.1"),
            ("go version go1.24.2 darwin/arm64", "1.24.2"),
            ("Apple clangd version 17.0.0 (clang-1700.0.13.5)", "17.0.0"),
            ("2.1.323 (Claude Code)", "2.1.323"),
            ("rust-analyzer 1.95.0 (59807616 2026-04-14)", "1.95.0"),
            ("Python 3.14.0", "3.14.0"),
        ] {
            assert_eq!(version_in(said).as_deref(), Some(v), "{said}");
        }
        assert_eq!(version_in("error: unknown command"), None);
    }

    #[test]
    fn a_project_is_written_in_what_most_of_it_is() {
        let p = |v: &[&str]| v.iter().map(PathBuf::from).collect::<Vec<_>>();
        let of = |v: Vec<PathBuf>| languages_of(v.iter().map(PathBuf::as_path));
        assert_eq!(of(p(&["a.rs", "b.rs", "c.rs", "tool.py"])), vec![CheckId::Rust]);
        assert_eq!(of(p(&["main.py", "README.md"])), vec![CheckId::Python], "all there is");
        assert_eq!(of(p(&["a.ts", "b.ts"])), vec![]);
    }

    #[test]
    fn node_lts_and_its_checksum() {
        let index = json!([
            {"version": "v27.0.0", "lts": false, "files": ["osx-arm64-tar"]},
            {"version": "v24.20.1", "lts": "Krypton", "files": ["osx-arm64-tar"]},
            {"version": "v26.9.0", "lts": "Lithium", "files": ["osx-arm64-tar"]},
            {"version": "v26.10.0", "lts": "Lithium", "files": ["linux-x64"]},
            {"version": "v99/../../x", "lts": "Bad", "files": ["osx-arm64-tar"]}
        ]);
        assert_eq!(newest_lts(&index, "osx-arm64-tar").as_deref(), Some("v26.9.0"));
        assert_eq!(newest_lts(&index, "osx-x64-tar"), None);
        let sum = "a".repeat(64);
        let sums = format!("{}  node-v1-darwin-arm64.tar.gz.asc\n{sum}  node-v1-darwin-arm64.tar.gz\n", "b".repeat(64));
        assert_eq!(checksum_of(&sums, "node-v1-darwin-arm64.tar.gz"), Some(sum));
        assert_eq!(checksum_of(&sums, "other"), None);
    }

    #[test]
    fn progress_lines_split_at_carriage_returns() {
        let got: Vec<String> = split_progress(BufReader::with_capacity(3, "one\r 50%\r\n\n100%\nlast".as_bytes())).collect();
        assert_eq!(got, vec!["one", "50%", "100%", "last"]);
    }

    #[test]
    fn a_job_reports_lines_its_failure_and_a_cancel() {
        let sh = |s: &str| {
            let mut c = Command::new("/bin/sh");
            c.args(["-c", s]);
            c
        };
        let seen = Mutex::new(Vec::new());
        let line = |l: String| seen.lock().unwrap().push(l);
        assert_eq!(Job::default().run(sh("echo a; echo b >&2"), &line), Ok(()));
        let mut got = seen.lock().unwrap().clone();
        got.sort();
        assert_eq!(got, vec!["a", "b"]);
        assert_eq!(Job::default().run(sh("echo 'error: no such thing'; echo bye; exit 3"), &|_| {}), Err("error: no such thing".into()));
        assert_eq!(Job::default().run(sh("echo 'ERROR: cause'; echo between; echo 'fatal: result'; exit 3"), &|_| {}), Err("ERROR: cause\nfatal: result".into()));
        assert_eq!(Job::default().run(sh("echo hello; echo bye; exit 3"), &|_| {}), Err("bye".into()));
        let job = Job::default();
        let j = job.clone();
        let t = std::thread::spawn(move || j.run(sh("exec sleep 30"), &|_| {}));
        std::thread::sleep(Duration::from_millis(200));
        let t0 = Instant::now();
        job.cancel();
        assert_eq!(t.join().unwrap(), Err("Cancelled".into()));
        assert!(t0.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn a_program_that_hangs_is_given_up_on() {
        let t0 = Instant::now();
        assert_eq!(ask(Path::new("/bin/sleep"), &["20"], None, Duration::from_millis(200)), None);
        assert!(t0.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn every_fix_says_what_it_does() {
        for f in [Fix::PrivateNode, Fix::AppleTools, Fix::ShellCommand, Fix::Page { label: "Download", url: "https://go.dev/dl/" }, Fix::Run { label: "Install", argv: vec!["brew".into(), "install".into(), "go".into()] }] {
            assert!(!f.label().is_empty() && !f.explain().is_empty());
        }
        assert_eq!(Fix::Run { label: "Install", argv: vec!["brew".into(), "install".into(), "go".into()] }.explain(), "Runs: brew install go");
    }
}
