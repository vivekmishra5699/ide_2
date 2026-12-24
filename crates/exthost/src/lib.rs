//! The extension host: runs the code of VS Code extensions.
//!
//! VS Code runs extensions in a Node.js process (40–50 MB before the first
//! extension loads). This host runs them on QuickJS — the engine LLRT, AWS's
//! Node-compatible runtime written in Rust, is built on — which idles at
//! ~2 MB. Node's built-in modules come from LLRT's Rust crates
//! (`llrt_modules`: buffer, fs, child_process, net, zlib…), completed in
//! JavaScript where extensions need more of Node than LLRT has (`js/node.js`).
//! The `vscode` API is implemented in `js/vscode.js`.
//!
//! The host is a separate process (`ide2 --extension-host`, or the
//! `ide2-exthost` binary), started only when an enabled extension has code:
//! a crash or a runaway loop in an extension cannot take the editor down,
//! and its memory is capped (`memoryLimitMb`).
//!
//! It talks to the editor over stdio as a *language server*: documents are
//! synchronized with `textDocument/did*`, the providers extensions register
//! (completion, hover, formatting…) are announced with
//! `client/registerCapability` and answered as ordinary LSP requests, so the
//! editor's language-server plumbing serves extensions unchanged. What LSP
//! has no words for (status bar items, decorations, quick picks, output
//! channels, commands for the palette) travels as `ide2/*` messages
//! (`js/server.js`).

mod esm;
mod http;
mod native;
mod proc;
mod watchdog;

use std::cell::Cell;
use std::io::{BufRead, Read, Write};
use std::rc::Rc;
use std::time::{Duration, Instant};

use llrt_modules::module_builder::ModuleBuilder;
use rquickjs::context::EvalOptions;
use rquickjs::{async_with, AsyncContext, AsyncRuntime, CatchResultExt, Ctx, Function, Object};

/// Node's modules as extensions expect them, on top of LLRT's.
const JS_NODE: &str = include_str!("js/node.js");
/// CommonJS `require` for extension files.
const JS_LOADER: &str = include_str!("js/loader.js");
/// The `vscode` API.
const JS_VSCODE: &str = include_str!("js/vscode.js");
/// The protocol with the editor, and extension activation.
const JS_SERVER: &str = include_str!("js/server.js");

/// How long one turn of extension code may run before it is interrupted
/// (an endless loop in one extension must not freeze all of them forever).
const TURN_BUDGET: Duration = Duration::from_secs(20);

/// How long extension code may keep the host busy before the editor is
/// told (and offers a restart): well before `TURN_BUDGET` stops it.
const WATCHDOG_SECS: f64 = 5.0;

thread_local! {
    /// Set by `__host.turn()`: the host is about to start a new piece of
    /// work (loading the next extension), so the turn clock starts again.
    static TURN_RESET: Cell<bool> = const { Cell::new(false) };
}

/// Start the turn clock again (see `TURN_BUDGET`): several extensions
/// loaded back to back are separate pieces of work, not one runaway turn.
pub(crate) fn mark_turn() {
    TURN_RESET.with(|r| r.set(true));
}

/// Default cap on the JavaScript heap; `--memory-limit-mb N` changes it.
const DEFAULT_MEMORY_LIMIT_MB: usize = 256;

/// Write one protocol message (`Content-Length` framing) to stdout.
pub(crate) fn write_frame(text: &str) {
    let out = std::io::stdout();
    let mut out = out.lock();
    let _ = write!(out, "Content-Length: {}\r\n\r\n", text.len());
    let _ = out.write_all(text.as_bytes());
    let _ = out.flush();
}

/// Read protocol messages from stdin until it closes.
fn read_frames(tx: tokio::sync::mpsc::UnboundedSender<String>) {
    let stdin = std::io::stdin();
    let mut r = std::io::BufReader::new(stdin.lock());
    loop {
        let mut len: Option<usize> = None;
        loop {
            let mut line = String::new();
            match r.read_line(&mut line) {
                Ok(0) | Err(_) => return,
                Ok(_) => {}
            }
            let line = line.trim_end();
            if line.is_empty() {
                break;
            }
            if let Some(v) = line.split_once(':').filter(|(k, _)| k.eq_ignore_ascii_case("content-length")).map(|(_, v)| v.trim()) {
                len = v.parse().ok();
            }
        }
        let Some(len) = len else { continue };
        let mut body = vec![0u8; len];
        if r.read_exact(&mut body).is_err() {
            return;
        }
        match String::from_utf8(body) {
            Ok(text) => {
                if tx.send(text).is_err() {
                    return;
                }
            }
            Err(_) => continue,
        }
    }
}

fn eval_file<'js>(ctx: &Ctx<'js>, name: &str, source: &str) -> Result<(), String> {
    let mut opts = EvalOptions::default();
    opts.global = true;
    opts.strict = false;
    opts.filename = Some(name.to_string());
    ctx.eval_with_options::<(), _>(source, opts).catch(ctx).map_err(|e| format!("{name}: {e}"))
}

/// Options from the command line.
struct HostArgs {
    memory_limit_mb: usize,
    /// A script to run instead of serving the protocol (tests, measuring).
    script: Option<String>,
}

fn parse_args(args: &[String]) -> HostArgs {
    let mut out = HostArgs { memory_limit_mb: DEFAULT_MEMORY_LIMIT_MB, script: None };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--memory-limit-mb" => {
                if let Some(n) = it.next().and_then(|v| v.parse().ok()) {
                    out.memory_limit_mb = n;
                }
            }
            "--run" => out.script = it.next().cloned(),
            _ => {}
        }
    }
    out
}

/// Run the extension host until the editor closes its end of the pipe.
/// `args` are the arguments after the program name (and after
/// `--extension-host`, when started through the editor's binary).
pub fn run_with_args(args: &[String]) -> i32 {
    let args = parse_args(args);
    // `IDE2_EXTHOST_LOG=FILE`: the host's own log (stderr: errors, traces)
    // goes to FILE as well as nowhere else — the editor only keeps it at
    // debug level.
    if let Some(file) = std::env::var_os("IDE2_EXTHOST_LOG") {
        use std::os::fd::AsRawFd;
        if let Ok(f) = std::fs::OpenOptions::new().create(true).append(true).open(file) {
            // SAFETY: replacing fd 2 with a file this process just opened.
            unsafe {
                libc::dup2(f.as_raw_fd(), 2);
            }
        }
    }
    let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("extension host: {e}");
            return 1;
        }
    };
    let local = tokio::task::LocalSet::new();
    local.block_on(&rt, serve(args))
}

/// `run_with_args` with this process's arguments.
pub fn run() -> i32 {
    let args: Vec<String> = std::env::args().skip(1).collect();
    run_with_args(&args)
}

async fn serve(args: HostArgs) -> i32 {
    let runtime = match AsyncRuntime::new() {
        Ok(r) => r,
        Err(e) => {
            eprintln!("extension host: could not start the JavaScript engine: {e}");
            return 1;
        }
    };
    runtime.set_memory_limit(args.memory_limit_mb.max(16) * 1024 * 1024).await;
    runtime.set_max_stack_size(4 * 1024 * 1024).await;

    // One turn of extension code may not run forever. The engine calls
    // this every few thousand operations while JavaScript runs; a pause
    // between calls means the previous turn ended (or sat in a native call),
    // so the clock starts again.
    {
        let now = Instant::now();
        let turn: Rc<(Cell<Instant>, Cell<Instant>)> = Rc::new((Cell::new(now), Cell::new(now)));
        runtime
            .set_interrupt_handler(Some(Box::new(move || {
                let now = Instant::now();
                let (start, last) = (&turn.0, &turn.1);
                let new_turn = now.duration_since(last.get()) > Duration::from_millis(100) || TURN_RESET.with(|r| r.replace(false));
                if new_turn {
                    start.set(now);
                }
                last.set(now);
                watchdog::code_running(start.get(), new_turn);
                if now.duration_since(start.get()) > TURN_BUDGET {
                    start.set(now);
                    eprintln!("extension host: interrupted code that ran for more than {} s without yielding", TURN_BUDGET.as_secs());
                    return true;
                }
                false
            })))
            .await;
    }

    // `IDE2_EXTHOST_TRACE=1`: a rejected promise nobody handles is logged
    // (extensions often lose the reason they stopped this way).
    if std::env::var_os("IDE2_EXTHOST_TRACE").is_some() {
        runtime
            .set_host_promise_rejection_tracker(Some(Box::new(|_ctx, _promise, reason, handled| {
                if handled {
                    return;
                }
                let text = reason
                    .as_object()
                    .map(|o| format!("{}\n{}", o.get::<_, rquickjs::Coerced<String>>("message").map(|m| m.0).unwrap_or_default(), o.get::<_, rquickjs::Coerced<String>>("stack").map(|m| m.0).unwrap_or_default()))
                    .or_else(|| reason.get::<rquickjs::Coerced<String>>().ok().map(|s| s.0))
                    .unwrap_or_default();
                eprintln!("[trace] unhandled rejection: {text}");
            })))
            .await;
    }

    let (resolver, loader, globals) = ModuleBuilder::default().build();
    // Extension ES modules first (`esm.rs`), then LLRT's built-in modules.
    runtime.set_loader((esm::EsmResolver, resolver), (esm::EsmLoader, loader)).await;
    let context = match AsyncContext::full(&runtime).await {
        Ok(c) => c,
        Err(e) => {
            eprintln!("extension host: {e}");
            return 1;
        }
    };

    let memory_limit_mb = args.memory_limit_mb;
    let script = args.script.clone();
    let booted: Result<(), String> = async_with!(context => |ctx| {
        globals.attach(&ctx).map_err(|e| format!("node modules: {e}"))?;
        let host = Object::new(ctx.clone()).map_err(|e| e.to_string())?;
        native::install(&ctx, &host).map_err(|e| format!("native functions: {e}"))?;
        host.set("memoryLimitMb", memory_limit_mb as f64).map_err(|e| e.to_string())?;
        host.set("standalone", script.is_some()).map_err(|e| e.to_string())?;
        ctx.globals().set("__host", host).map_err(|e| e.to_string())?;
        eval_file(&ctx, "ide2:node.js", JS_NODE)?;
        eval_file(&ctx, "ide2:loader.js", JS_LOADER)?;
        eval_file(&ctx, "ide2:vscode.js", JS_VSCODE)?;
        eval_file(&ctx, "ide2:server.js", JS_SERVER)?;
        Ok(())
    })
    .await;
    if let Err(e) = booted {
        eprintln!("extension host: {e}");
        return 1;
    }

    // `--run file.js`: run a script with the Node layer (no editor).
    if let Some(path) = args.script {
        let source = match std::fs::read_to_string(&path) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("{path}: {e}");
                return 1;
            }
        };
        let code = async_with!(context => |ctx| {
            let run: Result<(), String> = (|| {
                let f: Function = ctx.globals().get::<_, Object>("__host").and_then(|h| h.get("runScript")).map_err(|e| e.to_string())?;
                f.call::<_, ()>((source, path.clone())).catch(&ctx).map_err(|e| e.to_string())
            })();
            match run {
                Ok(()) => 0,
                Err(e) => {
                    eprintln!("{e}");
                    1
                }
            }
        })
        .await;
        runtime.idle().await;
        // Leave without tearing the engine down (see the end of `serve`).
        std::process::exit(code);
    }

    // The editor hears when extension code keeps the host busy for long
    // (`watchdog.rs`); `IDE2_EXTHOST_WATCHDOG_SECS` changes how long.
    let watchdog_secs = std::env::var("IDE2_EXTHOST_WATCHDOG_SECS").ok().and_then(|v| v.parse::<f64>().ok()).filter(|s| *s > 0.0).unwrap_or(WATCHDOG_SECS);
    watchdog::start(Duration::from_secs_f64(watchdog_secs));

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    let reader = std::thread::Builder::new().name("exthost-stdin".into()).spawn(move || read_frames(tx));
    if reader.is_err() {
        eprintln!("extension host: could not start the input thread");
        return 1;
    }

    // Timers, sockets and child processes are futures inside the engine.
    // They wake whichever task polled them last — this one, while it runs a
    // message — so this loop must be the one that drives them between
    // messages too; a separate driver task would be left asleep.
    let mut drive = std::pin::pin!(runtime.drive());
    loop {
        let message = tokio::select! {
            m = rx.recv() => m,
            _ = &mut drive => None,
        };
        let Some(message) = message else { break };
        watchdog::message(true);
        async_with!(context => |ctx| {
            let dispatched: Result<(), String> = (|| {
                let f: Function = ctx.globals().get::<_, Object>("__host").and_then(|h| h.get("dispatch")).map_err(|e| e.to_string())?;
                f.call::<_, ()>((message,)).catch(&ctx).map_err(|e| e.to_string())
            })();
            if let Err(e) = dispatched {
                eprintln!("extension host: {e}");
            }
        })
        .await;
        // Promise reactions queued by that message run now, in order,
        // before the next message is looked at.
        loop {
            match runtime.execute_pending_job().await {
                Ok(true) => continue,
                Ok(false) => break,
                Err(_) => continue,
            }
        }
        watchdog::message(false);
    }
    // The editor closed its end (it quit, or stopped the host). Extensions'
    // saved state is written out; then the process ends here, without
    // freeing the engine object by object — pointless work at exit, and
    // QuickJS asserts when values are still alive at that point (an
    // extension's timers and sockets always are).
    async_with!(context => |ctx| {
        if let Ok(f) = ctx.globals().get::<_, Object>("__host").and_then(|h| h.get::<_, Function>("closing")) {
            let _ = f.call::<_, ()>(()).catch(&ctx);
        }
    })
    .await;
    // Language servers and tools extensions started go with the host.
    proc::kill_all();
    std::process::exit(0);
}
