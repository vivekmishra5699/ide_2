//! Child processes with what LLRT's `child_process.spawn` lacks: Node's IPC
//! channel (`fork`, `stdio: [..., 'ipc']`), `inherit`, and a reliable end of
//! the story (`exit`, then the end of each output).
//!
//! Language clients (`vscode-languageclient`) fork their server as a Node
//! module and talk to it over `process.send` / `'message'`. A real Node
//! runs the server (the QuickJS host could not); the channel is what Node
//! itself uses: a Unix socket pair whose child end is fd 3, announced with
//! `NODE_CHANNEL_FD`, carrying one JSON message per line
//! (`NODE_CHANNEL_SERIALIZATION_MODE=json`). The host reads its end on the
//! event loop, so a quiet server costs nothing.
//!
//! Events reach JavaScript through one callback, `onEvent(kind, a, b)`:
//! `stdout` / `stderr` (bytes), `stdoutEnd` / `stderrEnd`, `ipc` (one
//! message's JSON text), `ipcClose`, `exit` (code, signal).

use std::cell::RefCell;
use std::collections::HashSet;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::rc::Rc;

use rquickjs::{CatchResultExt, Ctx, Function, IntoJs, Object, Result, TypedArray, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};

thread_local! {
    /// Children still running: killed when the host leaves (their servers
    /// would otherwise outlive the editor until they notice on their own).
    static LIVE: RefCell<HashSet<i32>> = RefCell::new(HashSet::new());
}

/// End every child process the host started (the host is exiting).
pub fn kill_all() {
    LIVE.with(|l| {
        for pid in l.borrow_mut().drain() {
            // SAFETY: plain system call; the pid is one this process spawned
            // and has not reaped (it is removed from the set when reaped).
            unsafe {
                libc::kill(pid, libc::SIGTERM);
            }
        }
    });
}

fn signal_name(sig: i32) -> &'static str {
    match sig {
        libc::SIGHUP => "SIGHUP",
        libc::SIGINT => "SIGINT",
        libc::SIGQUIT => "SIGQUIT",
        libc::SIGILL => "SIGILL",
        libc::SIGABRT => "SIGABRT",
        libc::SIGKILL => "SIGKILL",
        libc::SIGSEGV => "SIGSEGV",
        libc::SIGPIPE => "SIGPIPE",
        libc::SIGTERM => "SIGTERM",
        libc::SIGUSR1 => "SIGUSR1",
        libc::SIGUSR2 => "SIGUSR2",
        libc::SIGBUS => "SIGBUS",
        _ => "SIGTERM",
    }
}

fn signal_number(name: &str) -> Option<i32> {
    Some(match name.trim_start_matches("SIG") {
        "HUP" => libc::SIGHUP,
        "INT" => libc::SIGINT,
        "QUIT" => libc::SIGQUIT,
        "KILL" => libc::SIGKILL,
        "TERM" => libc::SIGTERM,
        "USR1" => libc::SIGUSR1,
        "USR2" => libc::SIGUSR2,
        "STOP" => libc::SIGSTOP,
        "CONT" => libc::SIGCONT,
        "0" | "" => 0,
        n => return n.parse().ok(),
    })
}

/// A Unix socket pair, both ends close-on-exec.
fn socket_pair() -> std::io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [0; 2];
    // SAFETY: `fds` is a valid out-array of two ints.
    if unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_STREAM, 0, fds.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    for fd in fds {
        // SAFETY: fds just created by socketpair.
        unsafe {
            libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
        }
    }
    // SAFETY: both are fresh descriptors owned by nobody else.
    Ok(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
}

/// Call the JavaScript event callback; an exception is reported, not lost.
fn emit<'js>(ctx: &Ctx<'js>, f: &Function<'js>, kind: &str, a: Value<'js>, b: Value<'js>) {
    if let Err(e) = f.call::<_, ()>((kind, a, b)).catch(ctx) {
        eprintln!("extension host: child process {kind} handler: {e}");
    }
}

fn stdio_of(kind: &str, which: usize) -> std::process::Stdio {
    match kind {
        "ignore" => std::process::Stdio::null(),
        // The host's own stdin and stdout are the protocol with the editor:
        // a child must never read or write them. Its stderr goes to the
        // editor's log, as the host's does.
        "inherit" if which == 2 => std::process::Stdio::inherit(),
        "inherit" if which == 1 => std::io::stderr().as_raw_fd().pipe_dup().map(std::process::Stdio::from).unwrap_or_else(|_| std::process::Stdio::null()),
        "inherit" => std::process::Stdio::null(),
        _ => std::process::Stdio::piped(),
    }
}

trait PipeDup {
    fn pipe_dup(self) -> std::io::Result<OwnedFd>;
}
impl PipeDup for i32 {
    fn pipe_dup(self) -> std::io::Result<OwnedFd> {
        // SAFETY: duplicating a descriptor this process owns (stderr).
        let fd = unsafe { libc::dup(self) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: fresh descriptor from dup.
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }
}

/// `__host.spawn(file, args, options, onEvent)`.
///
/// `options`: `cwd`, `env` (an object: the whole environment; absent:
/// the host's), `stdio` (three of `pipe` / `ignore` / `inherit`), `ipc`
/// (bool), `detached` (bool). Returns `{ pid, write(bytes), end(), send(text),
/// disconnect(), kill(signal) }`, or `{ error, code }` when it could not start.
pub fn spawn<'js>(ctx: Ctx<'js>, file: String, args: Vec<String>, opts: Object<'js>, on_event: Function<'js>) -> Result<Object<'js>> {
    let out = Object::new(ctx.clone())?;
    let mut cmd = std::process::Command::new(&file);
    cmd.args(&args);
    if let Ok(Some(cwd)) = opts.get::<_, Option<String>>("cwd") {
        if !cwd.is_empty() {
            cmd.current_dir(cwd);
        }
    }
    if let Ok(Some(env)) = opts.get::<_, Option<Object>>("env") {
        cmd.env_clear();
        for key in env.keys::<String>().flatten() {
            if let Ok(Some(val)) = env.get::<_, Option<rquickjs::Coerced<String>>>(key.as_str()) {
                cmd.env(key, val.0);
            }
        }
    }
    let stdio: Vec<String> = opts.get::<_, Option<Vec<String>>>("stdio").ok().flatten().unwrap_or_default();
    let kind = |i: usize| stdio.get(i).map(String::as_str).unwrap_or("pipe").to_string();
    let (k0, k1, k2) = (kind(0), kind(1), kind(2));
    cmd.stdin(stdio_of(&k0, 0));
    cmd.stdout(stdio_of(&k1, 1));
    cmd.stderr(stdio_of(&k2, 2));
    let ipc = opts.get::<_, Option<bool>>("ipc").ok().flatten().unwrap_or(false);
    let detached = opts.get::<_, Option<bool>>("detached").ok().flatten().unwrap_or(false);
    let pair = if ipc {
        match socket_pair() {
            Ok(p) => Some(p),
            Err(e) => {
                out.set("error", format!("spawn {file}: could not open the IPC channel: {e}"))?;
                out.set("code", "EMFILE")?;
                return Ok(out);
            }
        }
    } else {
        None
    };
    if let Some((_, child_end)) = &pair {
        cmd.env("NODE_CHANNEL_FD", "3");
        cmd.env("NODE_CHANNEL_SERIALIZATION_MODE", "json");
        let fd = child_end.as_raw_fd();
        // SAFETY: only async-signal-safe calls (dup2, fcntl) between fork and exec.
        unsafe {
            cmd.pre_exec(move || {
                if fd == 3 {
                    libc::fcntl(3, libc::F_SETFD, 0);
                } else if libc::dup2(fd, 3) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    if detached {
        cmd.process_group(0);
    }
    let mut child = match tokio::process::Command::from(cmd).spawn() {
        Ok(c) => c,
        Err(e) => {
            let code = match e.kind() {
                std::io::ErrorKind::NotFound => "ENOENT",
                std::io::ErrorKind::PermissionDenied => "EACCES",
                _ => "EUNKNOWN",
            };
            out.set("error", format!("spawn {file} {code}"))?;
            out.set("code", code)?;
            return Ok(out);
        }
    };
    let pid = child.id().map(|p| p as i32).unwrap_or(0);
    out.set("pid", pid)?;
    LIVE.with(|l| l.borrow_mut().insert(pid));
    let exited = Rc::new(std::cell::Cell::new(false));

    // Output: read on the event loop, handed over as it arrives.
    let pipe_reader = |stream: Option<Box<dyn tokio::io::AsyncRead + Unpin>>, data: &'static str, end: &'static str| {
        let Some(mut stream) = stream else { return };
        let (ctx2, f) = (ctx.clone(), on_event.clone());
        ctx.spawn(async move {
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                match stream.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if let Ok(arr) = TypedArray::<u8>::new(ctx2.clone(), buf[..n].to_vec()) {
                            emit(&ctx2, &f, data, arr.into_value(), Value::new_undefined(ctx2.clone()));
                        }
                    }
                }
            }
            emit(&ctx2, &f, end, Value::new_undefined(ctx2.clone()), Value::new_undefined(ctx2.clone()));
        });
    };
    pipe_reader(child.stdout.take().map(|s| Box::new(s) as Box<dyn tokio::io::AsyncRead + Unpin>), "stdout", "stdoutEnd");
    pipe_reader(child.stderr.take().map(|s| Box::new(s) as Box<dyn tokio::io::AsyncRead + Unpin>), "stderr", "stderrEnd");

    // Input: queued from JavaScript, written in order without blocking it.
    let stdin_tx: Rc<RefCell<Option<UnboundedSender<Vec<u8>>>>> = Rc::new(RefCell::new(None));
    if let Some(mut stdin) = child.stdin.take() {
        let (tx, mut rx) = unbounded_channel::<Vec<u8>>();
        *stdin_tx.borrow_mut() = Some(tx);
        ctx.spawn(async move {
            while let Some(bytes) = rx.recv().await {
                if stdin.write_all(&bytes).await.is_err() {
                    break;
                }
            }
            let _ = stdin.shutdown().await;
        });
    }

    // The IPC channel: one JSON message per line each way.
    let ipc_tx: Rc<RefCell<Option<UnboundedSender<Vec<u8>>>>> = Rc::new(RefCell::new(None));
    if let Some((parent_end, child_end)) = pair {
        drop(child_end);
        let std_sock = std::os::unix::net::UnixStream::from(parent_end);
        let _ = std_sock.set_nonblocking(true);
        match tokio::net::UnixStream::from_std(std_sock) {
            Ok(sock) => {
                let (mut rd, mut wr) = sock.into_split();
                let (tx, mut rx) = unbounded_channel::<Vec<u8>>();
                *ipc_tx.borrow_mut() = Some(tx);
                ctx.spawn(async move {
                    while let Some(bytes) = rx.recv().await {
                        if wr.write_all(&bytes).await.is_err() {
                            break;
                        }
                    }
                    let _ = wr.shutdown().await;
                });
                let (ctx2, f) = (ctx.clone(), on_event.clone());
                ctx.spawn(async move {
                    let mut buf = vec![0u8; 64 * 1024];
                    let mut pending: Vec<u8> = Vec::new();
                    loop {
                        match rd.read(&mut buf).await {
                            Ok(0) | Err(_) => break,
                            Ok(n) => {
                                pending.extend_from_slice(&buf[..n]);
                                let mut start = 0;
                                while let Some(i) = pending[start..].iter().position(|b| *b == b'\n') {
                                    let line = String::from_utf8_lossy(&pending[start..start + i]).into_owned();
                                    start += i + 1;
                                    if line.is_empty() {
                                        continue;
                                    }
                                    if let Ok(v) = line.into_js(&ctx2) {
                                        emit(&ctx2, &f, "ipc", v, Value::new_undefined(ctx2.clone()));
                                    }
                                }
                                pending.drain(..start);
                            }
                        }
                    }
                    emit(&ctx2, &f, "ipcClose", Value::new_undefined(ctx2.clone()), Value::new_undefined(ctx2.clone()));
                });
            }
            Err(e) => eprintln!("extension host: IPC channel to {file}: {e}"),
        }
    }

    // The end of the process.
    {
        let (ctx2, f, exited) = (ctx.clone(), on_event.clone(), exited.clone());
        let (stdin_tx, ipc_tx) = (stdin_tx.clone(), ipc_tx.clone());
        ctx.spawn(async move {
            let status = child.wait().await;
            exited.set(true);
            // Nothing more can be written: the writers finish (they would
            // otherwise wait for input forever).
            stdin_tx.borrow_mut().take();
            ipc_tx.borrow_mut().take();
            LIVE.with(|l| l.borrow_mut().remove(&pid));
            let (code, signal) = match status {
                Ok(st) => match st.signal() {
                    Some(sig) => (Value::new_null(ctx2.clone()), signal_name(sig).into_js(&ctx2).unwrap_or_else(|_| Value::new_null(ctx2.clone()))),
                    None => (Value::new_int(ctx2.clone(), st.code().unwrap_or(0)), Value::new_null(ctx2.clone())),
                },
                Err(_) => (Value::new_null(ctx2.clone()), Value::new_null(ctx2.clone())),
            };
            emit(&ctx2, &f, "exit", code, signal);
        });
    }

    {
        let tx = stdin_tx.clone();
        out.set(
            "write",
            Function::new(ctx.clone(), move |data: Value<'js>| -> bool {
                let Some(bytes) = crate::native::bytes_of(&data) else { return false };
                tx.borrow().as_ref().is_some_and(|t| t.send(bytes).is_ok())
            })?,
        )?;
    }
    {
        let tx = stdin_tx;
        out.set("end", Function::new(ctx.clone(), move || drop(tx.borrow_mut().take()))?)?;
    }
    {
        let tx = ipc_tx.clone();
        out.set(
            "send",
            Function::new(ctx.clone(), move |text: String| -> bool {
                let mut bytes = text.into_bytes();
                bytes.push(b'\n');
                tx.borrow().as_ref().is_some_and(|t| t.send(bytes).is_ok())
            })?,
        )?;
    }
    {
        let tx = ipc_tx;
        out.set("disconnect", Function::new(ctx.clone(), move || drop(tx.borrow_mut().take()))?)?;
    }
    out.set(
        "kill",
        Function::new(ctx.clone(), move |signal: Option<String>| -> bool {
            if exited.get() || pid <= 0 {
                return false;
            }
            let Some(sig) = signal_number(signal.as_deref().unwrap_or("SIGTERM")) else { return false };
            // SAFETY: the child has not been reaped (`exited`), so the pid is still ours.
            unsafe { libc::kill(pid, sig) == 0 }
        })?,
    )?;
    Ok(out)
}
