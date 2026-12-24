//! The command line and the single running instance.
//!
//! `ide2 [-n] [-w] [PATH[:LINE[:COL]]]…` — a folder and / or files, each
//! file optionally at a line and column (`src/a.ts:12:5`).
//!
//! Every window process listens on a Unix socket `<config>/sockets/<pid>.sock`
//! (so with `IDE2_CONFIG_DIR` set, a test instance and the owner's never
//! hear each other). A later `ide2 PATH…` first asks each listening instance
//! whether the paths belong to its workspace; the one that does opens them
//! and the new process exits without a window. `-n` / `--new-window` skips
//! that; `--wait` blocks until the opened files' tabs are closed again (so
//! `git config core.editor "ide2 --wait"` works).
//!
//! The protocol is one JSON line each way: a request
//! `{"paths":[{"path","line","col"}],"wait":bool}`, the answer
//! `{"accepted":bool}`, and with `wait` a later `{"closed":true}`.
//!
//! Also here: "Install 'ide2' Command in PATH" (a symlink to this binary)
//! and the macOS open-documents event (Finder's Open With, a file dropped on
//! the Dock icon), which arrives through the same request path.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use winit::event_loop::EventLoopProxy;

use crate::UserEvent;

/// A path to open, with the 1-based line and column to put the cursor at.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct OpenTarget {
    pub path: PathBuf,
    #[serde(default)]
    pub line: Option<u32>,
    #[serde(default)]
    pub col: Option<u32>,
}

/// What the command line asked for.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Cli {
    pub new_window: bool,
    pub wait: bool,
    pub help: bool,
    pub version: bool,
    /// Folders and files, absolute, in the order given.
    pub targets: Vec<OpenTarget>,
    /// Arguments naming nothing that exists.
    pub missing: Vec<String>,
}

pub const USAGE: &str = "Usage: ide2 [options] [PATH[:LINE[:COLUMN]]...]

Opens a folder and files (at a line and column) in ide_2. A path inside a
folder already open in a running ide_2 opens in that window.

Options:
  -n, --new-window   always open a new window
  -w, --wait         wait until the opened files are closed (for $EDITOR / git)
  -v, --version      print the version
  -h, --help         print this help
";

/// `a.ts:12:5` → (`a.ts`, 12, 5) unless a file is really called that.
pub fn split_location(arg: &str, cwd: &Path) -> (String, Option<u32>, Option<u32>) {
    if cwd.join(arg).exists() {
        return (arg.to_string(), None, None);
    }
    let mut parts: Vec<&str> = arg.trim_end_matches(':').rsplitn(3, ':').collect();
    parts.reverse();
    let num = |s: &str| s.parse::<u32>().ok().filter(|_| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()));
    match parts.as_slice() {
        [p, l, c] if num(l).is_some() && num(c).is_some() => (p.to_string(), num(l), num(c)),
        [p, l] if num(l).is_some() => (p.to_string(), num(l), None),
        // `a:b:12`: only the last number is a line.
        [a, b, l] if num(l).is_some() => (format!("{a}:{b}"), num(l), None),
        _ => (arg.to_string(), None, None),
    }
}

/// Parse the arguments after the program name.
pub fn parse(args: &[String], cwd: &Path) -> Cli {
    let mut cli = Cli::default();
    let mut only_paths = false;
    for a in args {
        if !only_paths && a.starts_with('-') && a.len() > 1 {
            match a.as_str() {
                "--" => only_paths = true,
                "-n" | "--new-window" => cli.new_window = true,
                "-w" | "--wait" => cli.wait = true,
                "-h" | "--help" => cli.help = true,
                "-v" | "--version" => cli.version = true,
                // macOS adds `-psn_…` to apps started by Finder on old systems.
                s if s.starts_with("-psn_") => {}
                _ => cli.missing.push(a.clone()),
            }
            continue;
        }
        let (p, line, col) = split_location(a, cwd);
        let p = if let Some(rest) = p.strip_prefix("~/") { dirs::home_dir().map(|h| h.join(rest)).unwrap_or_else(|| PathBuf::from(&p)) } else { cwd.join(&p) };
        match std::fs::canonicalize(&p) {
            Ok(path) => cli.targets.push(OpenTarget { path, line, col }),
            Err(_) => cli.missing.push(a.clone()),
        }
    }
    cli
}

/// Where instances listen.
pub fn sockets_dir() -> PathBuf {
    crate::settings::config_dir().join("sockets")
}

// ---------------------------------------------------------------- sockets
//
// A socket's path must fit in `sockaddr_un` (104 bytes on macOS); a config
// folder deep in a temp directory doesn't. On macOS the socket is bound and
// connected by its bare file name from a thread whose own working directory
// (`pthread_fchdir_np`) is the socket's folder, so only the name has to fit.

#[cfg(target_os = "macos")]
fn in_dir<T: Send + 'static>(path: &Path, f: impl FnOnce(&Path) -> std::io::Result<T> + Send + 'static) -> std::io::Result<T> {
    use std::os::fd::AsRawFd;
    unsafe extern "C" {
        fn pthread_fchdir_np(fd: i32) -> i32;
    }
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else { return Err(std::io::ErrorKind::InvalidInput.into()) };
    if path.as_os_str().len() < 100 {
        return f(path);
    }
    let dir = std::fs::File::open(dir)?;
    let name = PathBuf::from(name);
    // A thread of its own: its working directory changes, nobody else's.
    std::thread::spawn(move || {
        // SAFETY: changes only this thread's working directory, with a
        // descriptor that is open for the call.
        if unsafe { pthread_fchdir_np(dir.as_raw_fd()) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        let r = f(&name);
        // SAFETY: -1 returns the thread to the process's directory.
        unsafe { pthread_fchdir_np(-1) };
        r
    })
    .join()
    .unwrap_or_else(|_| Err(std::io::ErrorKind::Other.into()))
}

#[cfg(not(target_os = "macos"))]
fn in_dir<T>(path: &Path, f: impl FnOnce(&Path) -> std::io::Result<T>) -> std::io::Result<T> {
    f(path)
}

fn bind(path: &Path) -> std::io::Result<UnixListener> {
    in_dir(path, |p| UnixListener::bind(p))
}

fn connect(path: &Path) -> std::io::Result<UnixStream> {
    in_dir(path, |p| UnixStream::connect(p))
}

// ---------------------------------------------------------------- client

#[derive(serde::Serialize, serde::Deserialize, Debug)]
struct WireRequest {
    paths: Vec<OpenTarget>,
    #[serde(default)]
    wait: bool,
}

#[derive(serde::Serialize, serde::Deserialize, Debug, Default)]
struct WireReply {
    #[serde(default)]
    accepted: bool,
    #[serde(default)]
    closed: bool,
}

/// Offer `cli`'s paths to the running instances. `true`: one took them
/// (and, with `--wait`, has closed them again) — this process is done.
pub fn hand_off(cli: &Cli) -> bool {
    if cli.new_window || cli.targets.is_empty() {
        return false;
    }
    let dir = sockets_dir();
    let Ok(read) = std::fs::read_dir(&dir) else { return false };
    // The most recently started instance first.
    let mut socks: Vec<(std::time::SystemTime, PathBuf)> = read
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "sock"))
        .map(|p| (std::fs::metadata(&p).and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH), p))
        .collect();
    socks.sort();
    let line = serde_json::to_string(&WireRequest { paths: cli.targets.clone(), wait: cli.wait }).unwrap_or_default();
    for (_, sock) in socks.into_iter().rev() {
        let mut stream = match connect(&sock) {
            Ok(s) => s,
            Err(e) => {
                // Nobody listens there any more (the instance crashed).
                if e.kind() == std::io::ErrorKind::ConnectionRefused {
                    let _ = std::fs::remove_file(&sock);
                }
                continue;
            }
        };
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        if writeln!(stream, "{line}").is_err() {
            continue;
        }
        let mut reader = BufReader::new(stream);
        let mut answer = String::new();
        if reader.read_line(&mut answer).is_err() {
            continue;
        }
        let reply: WireReply = serde_json::from_str(answer.trim()).unwrap_or_default();
        if !reply.accepted {
            continue;
        }
        eprintln!("ide2: opened in the running window ({})", sock.file_stem().map(|s| s.to_string_lossy()).unwrap_or_default());
        if cli.wait {
            let _ = reader.get_ref().set_read_timeout(None);
            eprintln!("ide2: waiting for the file to be closed…");
            // Until `{"closed":true}`, or the instance goes away.
            let mut l = String::new();
            let _ = reader.read_line(&mut l);
        }
        return true;
    }
    false
}

// ---------------------------------------------------------------- server

/// What the window is asked to do; `reply` answers the asking process.
#[derive(Clone, Debug)]
pub struct Request {
    pub paths: Vec<OpenTarget>,
    pub wait: bool,
    /// `None` for an open-documents event from macOS.
    pub reply: Option<mpsc::Sender<Reply>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reply {
    Accepted,
    Declined,
    /// The files waited for were closed.
    Closed,
}

/// Listen for other `ide2` processes. Returns the socket's path (removed
/// at exit by `stop_listening`).
pub fn listen(proxy: EventLoopProxy<UserEvent>) -> Option<PathBuf> {
    let dir = sockets_dir();
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join(format!("{}.sock", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let listener = match bind(&path) {
        Ok(l) => l,
        Err(e) => {
            tracing::warn!("cli: cannot listen on {}: {e}", path.display());
            return None;
        }
    };
    tracing::info!("cli: listening on {}", path.display());
    let _ = std::thread::Builder::new().name("ide2-cli".into()).spawn(move || {
        for stream in listener.incoming().flatten() {
            let proxy = proxy.clone();
            let _ = std::thread::Builder::new().name("ide2-cli-conn".into()).spawn(move || serve(stream, proxy));
        }
    });
    Some(path)
}

pub fn stop_listening(path: &Path) {
    let _ = std::fs::remove_file(path);
}

fn serve(stream: UnixStream, proxy: EventLoopProxy<UserEvent>) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    if reader.read_line(&mut line).is_err() {
        return;
    }
    let Ok(req) = serde_json::from_str::<WireRequest>(line.trim()) else { return };
    let (tx, rx) = mpsc::channel();
    let wait = req.wait;
    if proxy.send_event(UserEvent::CliRequest(Request { paths: req.paths, wait, reply: Some(tx) })).is_err() {
        return;
    }
    let mut stream = reader.into_inner();
    let accepted = matches!(rx.recv_timeout(Duration::from_secs(5)), Ok(Reply::Accepted));
    let _ = writeln!(stream, "{}", serde_json::to_string(&WireReply { accepted, closed: false }).unwrap_or_default());
    if accepted && wait {
        // Blocks until the window says the files were closed, or drops the
        // sender (it quit).
        while let Ok(r) = rx.recv() {
            if r == Reply::Closed {
                break;
            }
        }
        let _ = writeln!(stream, "{}", serde_json::to_string(&WireReply { accepted: true, closed: true }).unwrap_or_default());
    }
}

// ---------------------------------------------------------------- install

/// Put an `ide2` symlink to this binary in `dir` (default: `/usr/local/bin`
/// when it is writable, else `~/.local/bin`; `IDE2_CLI_INSTALL_DIR`
/// overrides). Returns the link made.
pub fn install_command(dir: Option<PathBuf>) -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let exe = std::fs::canonicalize(&exe).unwrap_or(exe);
    let dir = dir.or_else(|| std::env::var_os("IDE2_CLI_INSTALL_DIR").map(PathBuf::from)).unwrap_or_else(|| {
        let usr = PathBuf::from("/usr/local/bin");
        let writable = std::fs::metadata(&usr).is_ok_and(|m| m.is_dir()) && tempfile_ok(&usr);
        if writable {
            usr
        } else {
            dirs::home_dir().unwrap_or_default().join(".local/bin")
        }
    });
    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let link = dir.join("ide2");
    match std::fs::symlink_metadata(&link) {
        Ok(m) if m.file_type().is_symlink() => std::fs::remove_file(&link).map_err(|e| e.to_string())?,
        Ok(_) => return Err(format!("{} exists and is not a link; remove it first", link.display())),
        Err(_) => {}
    }
    std::os::unix::fs::symlink(&exe, &link).map_err(|e| format!("cannot create {}: {e}", link.display()))?;
    Ok(link)
}

/// The `ide2` command that is installed, if one is: a link that leads to a
/// program, on the PATH or where `install_command` puts it.
pub fn installed_command() -> Option<PathBuf> {
    let own = std::env::var_os("IDE2_CLI_INSTALL_DIR").map(PathBuf::from);
    let dirs: Vec<PathBuf> = match own {
        // A test run: its own folder, never the user's.
        Some(d) => vec![d],
        None => {
            let mut v: Vec<PathBuf> = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
            v.push(PathBuf::from("/usr/local/bin"));
            v.extend(dirs::home_dir().map(|h| h.join(".local/bin")));
            v
        }
    };
    dirs.into_iter().map(|d| d.join("ide2")).find(|p| p.is_file())
}

/// Whether a file can be created in `dir`.
fn tempfile_ok(dir: &Path) -> bool {
    let probe = dir.join(format!(".ide2-probe-{}", std::process::id()));
    let ok = std::fs::write(&probe, b"").is_ok();
    let _ = std::fs::remove_file(&probe);
    ok
}

/// Whether `dir` is on `$PATH`.
pub fn on_path(dir: &Path) -> bool {
    std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d == dir))
}

// ---------------------------------------------------------------- macOS

/// Finder's Open With and files dropped on the Dock icon arrive as an
/// `application:openURLs:` message to the application delegate. winit's
/// delegate (`WinitApplicationDelegate`) doesn't implement it and offers no
/// hook, so the method is added to its class here (after the event loop is
/// built, before it runs) and turns the URLs into a `Request`.
#[cfg(target_os = "macos")]
pub fn install_open_urls_handler(proxy: EventLoopProxy<UserEvent>) {
    use objc2::runtime::{AnyClass, AnyObject, Imp, Sel};
    use objc2::{msg_send, sel};
    use std::sync::OnceLock;
    static PROXY: OnceLock<EventLoopProxy<UserEvent>> = OnceLock::new();
    let _ = PROXY.set(proxy);

    unsafe extern "C-unwind" fn open_urls(_this: *mut AnyObject, _cmd: Sel, _app: *mut AnyObject, urls: *mut AnyObject) {
        if urls.is_null() {
            return;
        }
        let mut paths = Vec::new();
        // SAFETY: `urls` is the NSArray<NSURL> AppKit passes.
        unsafe {
            let n: usize = msg_send![&*urls, count];
            for i in 0..n {
                let url: *mut AnyObject = msg_send![&*urls, objectAtIndex: i];
                if url.is_null() {
                    continue;
                }
                let is_file: bool = msg_send![&*url, isFileURL];
                if !is_file {
                    continue;
                }
                let s: *mut AnyObject = msg_send![&*url, path];
                if s.is_null() {
                    continue;
                }
                let c: *const std::ffi::c_char = msg_send![&*s, UTF8String];
                if !c.is_null() {
                    paths.push(OpenTarget { path: PathBuf::from(std::ffi::CStr::from_ptr(c).to_string_lossy().into_owned()), line: None, col: None });
                }
            }
        }
        tracing::info!("open documents event: {paths:?}");
        if let Some(p) = PROXY.get() {
            let _ = p.send_event(UserEvent::CliRequest(Request { paths, wait: false, reply: None }));
        }
    }

    let Some(cls) = AnyClass::get(c"WinitApplicationDelegate") else {
        tracing::warn!("open documents: winit's application delegate class not found");
        return;
    };
    let sel = sel!(application:openURLs:);
    // SAFETY: adds a method with the matching signature (v@:@@) to a class
    // that has none by that name; the function lives for the process.
    unsafe {
        let imp: Imp = std::mem::transmute(open_urls as unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject));
        let added = objc2::ffi::class_addMethod(cls as *const AnyClass as *mut AnyClass, sel, imp, c"v@:@@".as_ptr());
        // AppKit looks at what the delegate implements when it is set: set
        // it again so the new method is seen.
        let app: *mut AnyObject = msg_send![objc2::class!(NSApplication), sharedApplication];
        if !app.is_null() {
            let delegate: *mut AnyObject = msg_send![&*app, delegate];
            if !delegate.is_null() {
                let _: () = msg_send![&*app, setDelegate: delegate];
            }
        }
        tracing::debug!("open documents handler installed: {}", added.as_bool());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locations_split_off_the_path() {
        let d = std::env::temp_dir().join(format!("ide2-cli-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("src")).unwrap();
        std::fs::write(d.join("src/a.ts"), "x").unwrap();
        std::fs::write(d.join("odd:1"), "x").unwrap();
        assert_eq!(split_location("src/a.ts:12:5", &d), ("src/a.ts".into(), Some(12), Some(5)));
        assert_eq!(split_location("src/a.ts:12", &d), ("src/a.ts".into(), Some(12), None));
        assert_eq!(split_location("src/a.ts:12:", &d), ("src/a.ts".into(), Some(12), None));
        assert_eq!(split_location("src/a.ts", &d), ("src/a.ts".into(), None, None));
        assert_eq!(split_location("odd:1", &d), ("odd:1".into(), None, None), "a file really named so");
        let cli = parse(&["-n".into(), "src/a.ts:3:2".into(), ".".into(), "nope.txt".into(), "--wait".into()], &d);
        let real = std::fs::canonicalize(&d).unwrap();
        assert!(cli.new_window && cli.wait);
        assert_eq!(cli.targets, vec![OpenTarget { path: real.join("src/a.ts"), line: Some(3), col: Some(2) }, OpenTarget { path: real.clone(), line: None, col: None }]);
        assert_eq!(cli.missing, vec!["nope.txt".to_string()]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_second_process_reaches_the_first_through_a_long_socket_path() {
        // Deeper than `sockaddr_un` allows, like a test config folder.
        let d = std::env::temp_dir().join(format!("ide2-cli-sock-{}-{}", "x".repeat(80), std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let path = d.join("1.sock");
        assert!(path.as_os_str().len() > 104);
        let l = bind(&path).unwrap();
        let t = std::thread::spawn(move || {
            let (s, _) = l.accept().unwrap();
            let mut r = BufReader::new(s);
            let mut line = String::new();
            r.read_line(&mut line).unwrap();
            line
        });
        let mut c = connect(&path).unwrap();
        writeln!(c, "hello").unwrap();
        assert_eq!(t.join().unwrap(), "hello\n");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn install_makes_and_replaces_a_link() {
        let d = std::env::temp_dir().join(format!("ide2-cli-bin-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let link = install_command(Some(d.clone())).unwrap();
        assert_eq!(link, d.join("ide2"));
        assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
        install_command(Some(d.clone())).unwrap();
        std::fs::remove_file(&link).unwrap();
        std::fs::write(&link, "mine").unwrap();
        assert!(install_command(Some(d.clone())).is_err(), "a real file is left alone");
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// `--wait` with no window to hand the files to: start one (a separate
/// process, so this one can return when the files close) and wait on it.
pub fn start_window_and_wait(cli: &Cli) -> bool {
    let Ok(exe) = std::env::current_exe() else { return false };
    let mut args: Vec<String> = vec!["-n".into()];
    args.extend(cli.targets.iter().filter(|t| t.path.is_dir()).map(|t| t.path.display().to_string()));
    args.extend(cli.targets.iter().filter(|t| t.path.is_file()).map(|t| t.path.display().to_string()));
    let mut cmd = std::process::Command::new(exe);
    cmd.args(&args).env_remove("IDE2_SCRIPT").stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    if cmd.spawn().is_err() {
        return false;
    }
    // The new window listens once it is up.
    for _ in 0..150 {
        std::thread::sleep(Duration::from_millis(100));
        if hand_off(cli) {
            return true;
        }
    }
    false
}

/// What the window keeps for the command line.
#[derive(Default)]
pub struct CliState {
    /// Where this window listens.
    pub socket: Option<PathBuf>,
    /// `--wait` requests: the files, and who to tell when they are closed.
    pub waits: Vec<(Vec<PathBuf>, mpsc::Sender<Reply>)>,
    /// The last request handled (for `dump`).
    pub last: Option<String>,
}

impl crate::App {
    /// Start listening for other `ide2` processes, and for macOS
    /// open-documents events.
    pub(crate) fn cli_start(&mut self) {
        self.cli.socket = listen(self.proxy.clone());
        #[cfg(target_os = "macos")]
        install_open_urls_handler(self.proxy.clone());
    }

    /// Open command-line targets: every file (a folder is the workspace),
    /// then the first file again with the cursor at its line and column.
    /// Returns the files opened.
    pub(crate) fn cli_open(&mut self, targets: &[OpenTarget]) -> Vec<PathBuf> {
        let files: Vec<&OpenTarget> = targets.iter().filter(|t| t.path.is_file()).collect();
        for t in files.iter().rev() {
            self.open_file(t.path.clone());
            if self.active_file().path == t.path {
                if let Some(l) = t.line {
                    self.goto_line_col(l.saturating_sub(1), t.col.unwrap_or(1).saturating_sub(1));
                }
            }
        }
        // The first one ends up in front.
        files.iter().map(|t| t.path.clone()).collect()
    }

    /// Another `ide2` process (or macOS) asks this window to open paths.
    pub(crate) fn cli_request(&mut self, req: Request) {
        let real_root = std::fs::canonicalize(&self.workspace_root).unwrap_or_else(|_| self.workspace_root.clone());
        let ours = |p: &Path| p.starts_with(&real_root) || p.starts_with(&self.workspace_root);
        let from_cli = req.reply.is_some();
        // From the command line: only what belongs here. From Finder: files
        // open here; another folder gets a window of its own.
        let accept = !from_cli || (!req.paths.is_empty() && req.paths.iter().all(|t| ours(&t.path)));
        self.cli.last = Some(format!("{} {:?} wait={} -> {}", if from_cli { "cli" } else { "finder" }, req.paths.iter().map(|t| t.path.display().to_string()).collect::<Vec<_>>(), req.wait, if accept { "opened here" } else { "declined" }));
        if !accept {
            if let Some(r) = &req.reply {
                let _ = r.send(Reply::Declined);
            }
            return;
        }
        if !from_cli {
            // A folder for a window without one: it opens here.
            let mut elsewhere: Vec<&OpenTarget> = req.paths.iter().filter(|t| t.path.is_dir() && !ours(&t.path)).collect();
            if self.no_folder() && !elsewhere.is_empty() {
                let t = elsewhere.remove(0);
                self.open_recent_folder(t.path.clone(), false);
            }
            for t in elsewhere {
                if let Ok(exe) = std::env::current_exe() {
                    let _ = std::process::Command::new(exe).arg("-n").arg(&t.path).env_remove("IDE2_SCRIPT").spawn();
                }
            }
        }
        let opened = self.cli_open(&req.paths);
        if let Some(r) = req.reply {
            let _ = r.send(Reply::Accepted);
            if req.wait {
                self.cli.waits.push((opened, r));
            }
        }
        // Bring the window forward, as the user asked for it — never in a
        // background test run.
        if !crate::background_launch() {
            if let Some(w) = self.window.as_ref() {
                w.focus_window();
            }
        }
        self.request_redraw();
    }

    /// `--wait`: tell the waiting process once its files are all closed.
    pub(crate) fn cli_tick(&mut self) {
        if self.cli.waits.is_empty() {
            return;
        }
        let files = &self.files;
        self.cli.waits.retain(|(paths, reply)| {
            let open = paths.iter().any(|p| files.iter().any(|f| &f.path == p));
            if !open {
                let _ = reply.send(Reply::Closed);
            }
            open
        });
    }

    /// "Install 'ide2' Command in PATH".
    pub(crate) fn cli_install_command(&mut self) {
        match install_command(None) {
            Ok(link) => {
                let dir = link.parent().map(Path::to_path_buf).unwrap_or_default();
                let note = if on_path(&dir) { String::new() } else { format!(" — add {} to your PATH", dir.display()) };
                self.cli.last = Some(format!("installed {}", link.display()));
                self.toast(crate::ToastKind::Success, format!("Installed {} → this app{note}", link.display()));
            }
            Err(e) => self.toast(crate::ToastKind::Error, format!("Could not install the ide2 command: {e}")),
        }
    }

    pub(crate) fn cli_state_line(&self) -> String {
        format!("STATE cli: socket={:?} waits={} last={:?}", self.cli.socket.as_ref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()), self.cli.waits.len(), self.cli.last)
    }
}
