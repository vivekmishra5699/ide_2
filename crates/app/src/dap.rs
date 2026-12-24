//! DAP integration: bridges the sync winit event loop and the async
//! `ide_dap_client::DapClient`. Owns a tokio runtime + DapClient; forwards
//! stopped/continued/terminated events back to the main thread via
//! `EventLoopProxy`.
//!
//! Phase 7.1 scope: start an adapter, launch a program with breakpoints,
//! handle stepping, surface stopped state with current line. Stack frames
//! + variables panel are deferred to Phase 7.2.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use ide_dap_client::client::EventHandler;
use ide_dap_client::types::{SourceBreakpoint, StackFrame, Variable};
use ide_dap_client::DapClient;
use serde_json::{json, Value};
use winit::event_loop::EventLoopProxy;

use crate::UserEvent;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DebugState {
    Launching,
    Running,
    Stopped,
    Terminated,
}

#[derive(Debug, Clone)]
pub struct DebugSession {
    pub program: PathBuf,
    pub state: DebugState,
    pub thread_id: Option<u32>,
    /// File URI + 1-based line of the stopped location.
    pub stopped_at: Option<(String, u32)>,
    /// Stack frames at the current stop point. Index 0 is the innermost.
    pub stack_frames: Vec<StackFrame>,
    /// Variables for the currently inspected frame, as a tree. Top-level
    /// entries come from the frame's first scope; children are lazy-loaded
    /// when the user clicks a node with `variables_reference > 0`.
    pub variables: Vec<VarNode>,
    /// The frame `variables` belong to: where Debug Console expressions
    /// are evaluated.
    pub frame_id: Option<u32>,
    /// Claude started this session and is driving it: what it did last
    /// ("step over", "continue…"), shown as a chip. `None`: a person's.
    pub claude: Option<String>,
}

/// One node in the variables tree.
#[derive(Debug, Clone)]
pub struct VarNode {
    pub name: String,
    pub value: String,
    pub var_type: Option<String>,
    /// DAP handle for `variables` request to fetch children. 0 = leaf.
    pub variables_reference: u32,
    pub expanded: bool,
    /// `None` until the first expansion fetches them.
    pub children: Option<Vec<VarNode>>,
}

impl From<Variable> for VarNode {
    fn from(v: Variable) -> Self {
        Self {
            name: v.name,
            value: v.value,
            var_type: v.var_type,
            variables_reference: v.variables_reference,
            expanded: false,
            children: None,
        }
    }
}

/// Flatten the var tree depth-first into (path, depth, &node) entries for
/// rendering + hit-testing. Each entry carries its index-path so click
/// handlers can target the right node via `find_var_node_mut`.
pub fn flatten_var_tree(nodes: &[VarNode]) -> Vec<(Vec<usize>, usize, &VarNode)> {
    let mut out = Vec::new();
    fn walk<'a>(
        nodes: &'a [VarNode],
        prefix: Vec<usize>,
        depth: usize,
        out: &mut Vec<(Vec<usize>, usize, &'a VarNode)>,
    ) {
        for (i, n) in nodes.iter().enumerate() {
            let mut path = prefix.clone();
            path.push(i);
            out.push((path.clone(), depth, n));
            if n.expanded {
                if let Some(kids) = &n.children {
                    walk(kids, path, depth + 1, out);
                }
            }
        }
    }
    walk(nodes, Vec::new(), 0, &mut out);
    out
}

impl DebugSession {
    pub fn new(program: PathBuf) -> Self {
        Self {
            program,
            state: DebugState::Launching,
            thread_id: None,
            stopped_at: None,
            stack_frames: Vec::new(),
            variables: Vec::new(),
            frame_id: None,
            claude: None,
        }
    }
}

/// How to reach a debug adapter.
#[derive(Debug, Clone)]
pub enum AdapterSpec {
    /// A process speaking DAP on stdio (lldb-dap, debugpy).
    Stdio { id: String, command: String, args: Vec<String> },
    /// vscode-js-debug: a DAP server on a local TCP port that opens a child
    /// session (`startDebugging`) per Node process.
    NodeServer { server_js: PathBuf },
    /// A program that serves DAP on a TCP port it is told (`dlv dap
    /// --listen 127.0.0.1:{port}`): `{port}` in `args` is replaced.
    TcpServer { id: String, command: String, args: Vec<String>, cwd: Option<PathBuf> },
    /// An adapter already listening at `addr` (a program started under
    /// `debugpy --listen` runs its own).
    Connect { id: String, addr: String },
}

/// "initialized" seen, per client.
type InitFlag = Arc<(std::sync::atomic::AtomicBool, tokio::sync::Notify)>;

struct Shared {
    proxy: EventLoopProxy<UserEvent>,
    /// The session commands go to: the root, or the child session that
    /// last stopped (vscode-js-debug runs the program in a child).
    focus: std::sync::Mutex<Arc<DapClient>>,
    /// Child sessions, kept alive here.
    children: std::sync::Mutex<Vec<Arc<DapClient>>>,
    /// Where child sessions connect (vscode-js-debug).
    tcp_addr: Option<String>,
    adapter_id: String,
    /// Breakpoints to send to every new session: file URI → 0-based lines.
    breakpoints: std::sync::Mutex<HashMap<String, Vec<u32>>>,
    /// Conditions / log messages of some of those breakpoints.
    extras: std::sync::Mutex<BpExtras>,
    /// Exception filters to break on (`uncaught`); empty: the adapter's default.
    exceptions: std::sync::Mutex<Vec<String>>,
    /// Frame id → the variablesReference of the scope its Variables come
    /// from (the container `setVariable` needs for a top-level variable).
    scope_refs: std::sync::Mutex<HashMap<u32, u32>>,
    /// The last request queued with `ordered` (breakpoints, continue, step,
    /// pause go out in the order they were asked for).
    last_op: std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
}

/// What makes a breakpoint more than "stop here": a condition, a hit
/// count, a log message (a logpoint does not stop).
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct BpOpts {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub condition: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log: Option<String>,
}

impl BpOpts {
    pub fn is_plain(&self) -> bool {
        self.condition.is_none() && self.hit.is_none() && self.log.is_none()
    }
}

/// File URI → 0-based line → the options of a breakpoint.
pub type BpExtras = HashMap<String, HashMap<u32, BpOpts>>;

/// The `setBreakpoints` entries for `lines` of `uri`.
fn source_bps(uri: &str, lines: &[u32], extras: &BpExtras) -> Vec<SourceBreakpoint> {
    let ex = extras.get(uri);
    lines
        .iter()
        .map(|&l| {
            let o = ex.and_then(|m| m.get(&l)).cloned().unwrap_or_default();
            SourceBreakpoint { line: l + 1, column: None, condition: o.condition, hit_condition: o.hit, log_message: o.log }
        })
        .collect()
}

pub struct DapBridge {
    shared: Arc<Shared>,
    root: Arc<DapClient>,
    root_init: InitFlag,
    adapter_name: String,
    /// The js-debug server process; killed with the bridge.
    server: Option<std::process::Child>,
}

impl Drop for DapBridge {
    fn drop(&mut self) {
        if let Some(mut c) = self.server.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

fn new_init_flag() -> InitFlag {
    Arc::new((std::sync::atomic::AtomicBool::new(false), tokio::sync::Notify::new()))
}

fn make_event_handler(shared: std::sync::Weak<Shared>, me: std::sync::Weak<DapClient>, init: InitFlag, is_root: bool) -> EventHandler {
    Arc::new(move |event| {
        // "initialized" = the adapter will now take breakpoints.
        if event.event == "initialized" {
            init.0.store(true, std::sync::atomic::Ordering::Release);
            init.1.notify_waiters();
        }
        let Some(shared) = shared.upgrade() else { return };
        if event.event == "exited" {
            // Children's exits are otherwise swallowed below.
            if let Some(code) = event.body.as_ref().and_then(|b| b.get("exitCode")).and_then(|c| c.as_i64()) {
                let _ = shared.proxy.send_event(UserEvent::DebugExitCode { code });
            }
        }
        if event.event == "stopped" {
            // Step/continue/inspect the session that stopped.
            if let Some(me) = me.upgrade() {
                *shared.focus.lock().unwrap() = me;
            }
        }
        if !is_root && matches!(event.event.as_str(), "terminated" | "exited") {
            // One child process ended (npm's node, a worker); the debug
            // session goes on until the root ends.
            if let Some(me) = me.upgrade() {
                shared.children.lock().unwrap().retain(|c| !Arc::ptr_eq(c, &me));
                let mut f = shared.focus.lock().unwrap();
                if Arc::ptr_eq(&f, &me) {
                    if let Some(other) = shared.children.lock().unwrap().last().cloned() {
                        *f = other;
                    }
                }
            }
            return;
        }
        translate_event(&shared.proxy, event);
    })
}

fn make_request_handler(shared: std::sync::Weak<Shared>) -> ide_dap_client::client::RequestHandler {
    Arc::new(move |command, args| {
        let Some(shared) = shared.upgrade() else { return Err("session ended".into()) };
        match command {
            "runInTerminal" => {
                let title = args.get("title").and_then(|t| t.as_str()).unwrap_or("Debug").to_string();
                let cwd = args.get("cwd").and_then(|c| c.as_str()).map(PathBuf::from);
                let argv: Vec<String> = args.get("args").and_then(|a| a.as_array()).into_iter().flatten().filter_map(|a| a.as_str().map(str::to_string)).collect();
                let env: Vec<(String, Option<String>)> = args
                    .get("env")
                    .and_then(|e| e.as_object())
                    .into_iter()
                    .flatten()
                    .map(|(k, v)| (k.clone(), v.as_str().map(str::to_string)))
                    .collect();
                let _ = shared.proxy.send_event(UserEvent::DebugRunInTerminal { title, cwd, args: argv, env });
                Ok(json!({}))
            }
            "startDebugging" => {
                let Some(addr) = shared.tcp_addr.clone() else { return Err("child sessions are not supported by this adapter".into()) };
                let request = args.get("request").and_then(|r| r.as_str()).unwrap_or("launch").to_string();
                let config = args.get("configuration").cloned().unwrap_or(Value::Null);
                let weak = Arc::downgrade(&shared);
                crate::rt::rt().spawn(async move {
                    if let Err(e) = start_child(weak, addr, request, config).await {
                        tracing::warn!("debug child session failed: {e:#}");
                    }
                });
                Ok(json!({}))
            }
            other => Err(format!("{other} is not supported")),
        }
    })
}

/// A child session (vscode-js-debug): its own connection to the server,
/// configured like the root.
async fn start_child(shared: std::sync::Weak<Shared>, addr: String, request: String, config: Value) -> Result<()> {
    let Some(sh) = shared.upgrade() else { return Ok(()) };
    let child = Arc::new(DapClient::new(&sh.adapter_id));
    let init = new_init_flag();
    child.set_event_handler(make_event_handler(shared.clone(), Arc::downgrade(&child), init.clone(), false)).await;
    child.set_request_handler(make_request_handler(shared.clone())).await;
    child.connect_tcp(&addr).await?;
    child.initialize(&sh.adapter_id).await?;
    sh.children.lock().unwrap().push(child.clone());
    *sh.focus.lock().unwrap() = child.clone();
    let bps = sh.breakpoints.lock().unwrap().clone();
    let extras = (sh.extras.lock().unwrap().clone(), sh.exceptions.lock().unwrap().clone());
    let proxy = sh.proxy.clone();
    drop(sh);
    configure_session(child, init, &request, config, bps, extras, proxy).await;
    Ok(())
}

/// The protocol's order: `launch` → the adapter says "initialized" →
/// breakpoints → `configurationDone` → and only then does the adapter
/// answer `launch`. So `launch` runs in the background while the
/// configuration is sent; awaiting its reply first deadlocks with lldb-dap.
async fn configure_session(client: Arc<DapClient>, init: InitFlag, request: &str, args: Value, breakpoints: HashMap<String, Vec<u32>>, (extras, exceptions): (BpExtras, Vec<String>), proxy: EventLoopProxy<UserEvent>) {
    let launch = {
        let client = client.clone();
        let request = request.to_string();
        // Generous: Delve and Flutter compile the program before they answer.
        tokio::spawn(async move { client.request_raw_within(&request, args, std::time::Duration::from_secs(600)).await })
    };
    let mut launch = launch;
    let ready = async {
        loop {
            let waiting = init.1.notified();
            tokio::pin!(waiting);
            waiting.as_mut().enable();
            if init.0.load(std::sync::atomic::Ordering::Acquire) {
                break;
            }
            waiting.await;
        }
    };
    // Wait for `initialized` — however long a build takes — unless the
    // launch fails first. An adapter that answers `launch` without ever
    // saying `initialized` gets a short grace period.
    let mut launch_result = None;
    tokio::select! {
        _ = ready => {}
        r = &mut launch => {
            match r {
                Ok(Err(e)) => {
                    tracing::warn!("DAP {request} failed: {e:#}");
                    let _ = proxy.send_event(UserEvent::DebugFailed { message: format!("{e:#}") });
                    return;
                }
                other => launch_result = Some(other),
            }
            let ready = async {
                loop {
                    let waiting = init.1.notified();
                    tokio::pin!(waiting);
                    waiting.as_mut().enable();
                    if init.0.load(std::sync::atomic::Ordering::Acquire) {
                        break;
                    }
                    waiting.await;
                }
            };
            if tokio::time::timeout(std::time::Duration::from_secs(5), ready).await.is_err() {
                tracing::warn!("debug adapter never signalled it was ready for breakpoints; continuing anyway");
            }
        }
    }
    for (uri, lines) in &breakpoints {
        let Some(path) = crate::lsp::file_uri_to_path(uri) else { continue };
        let bps = source_bps(uri, lines, &extras);
        let result = client.set_breakpoints(&path.to_string_lossy(), &bps).await;
        if let Err(e) = &result {
            tracing::warn!("DAP set_breakpoints failed for {uri}: {e:#}");
        }
        // The gutter shows which ones the adapter could place.
        let _ = proxy.send_event(UserEvent::DebugUi(crate::debug_ui::DbgEvent::BpVerified { path, lines: lines.clone(), result: result.map_err(|e| format!("{e:#}")) }));
    }
    if !exceptions.is_empty() {
        if let Err(e) = client.request_raw("setExceptionBreakpoints", json!({ "filters": exceptions })).await {
            tracing::warn!("DAP setExceptionBreakpoints failed: {e:#}");
        }
    }
    if let Err(e) = client.configuration_done().await {
        tracing::warn!("DAP configurationDone failed: {e:#}");
    }
    // Configured: the program runs (until a stop says otherwise).
    let _ = proxy.send_event(UserEvent::DebugUi(crate::debug_ui::DbgEvent::Started));
    let launched = match launch_result {
        Some(r) => r,
        None => launch.await,
    };
    match launched {
        Ok(Ok(_)) => {}
        Ok(Err(e)) => {
            tracing::warn!("DAP {request} failed: {e:#}");
            let _ = proxy.send_event(UserEvent::DebugFailed { message: format!("{e:#}") });
        }
        Err(_) => {}
    }
}

impl DapBridge {
    pub fn adapter_name(&self) -> &str {
        &self.adapter_name
    }

    /// The adapter's processes (Resource Meter): the one it talks to over
    /// stdio, or the js-debug server.
    pub fn pids(&self) -> Vec<u32> {
        let mut v: Vec<u32> = self.root.pid().into_iter().collect();
        v.extend(self.server.as_ref().map(|c| c.id()));
        v
    }

    /// The lldb adapter for Rust/C (`None` when none is installed).
    pub fn lldb_spec() -> Option<AdapterSpec> {
        find_adapter().map(|(id, command)| AdapterSpec::Stdio { id: id.to_string(), command, args: Vec::new() })
    }

    /// Start the adapter and say `initialize`.
    pub fn start(proxy: EventLoopProxy<UserEvent>, spec: AdapterSpec) -> Result<Self> {
        let (adapter_id, mut server, addr) = match &spec {
            AdapterSpec::Stdio { id, .. } => (id.clone(), None, None),
            AdapterSpec::NodeServer { server_js } => {
                // A free port, handed to the server.
                let port = std::net::TcpListener::bind("127.0.0.1:0").and_then(|l| l.local_addr()).map(|a| a.port()).context("pick a port")?;
                let node = crate::tools::which("node").context("Node.js is not installed (node not found on PATH)")?;
                let child = std::process::Command::new(node)
                    .arg(server_js)
                    .arg(port.to_string())
                    .arg("127.0.0.1")
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn()
                    .context("start vscode-js-debug")?;
                ("pwa-node".to_string(), Some(child), Some(format!("127.0.0.1:{port}")))
            }
            AdapterSpec::TcpServer { id, command, args, cwd } => {
                let port = std::net::TcpListener::bind("127.0.0.1:0").and_then(|l| l.local_addr()).map(|a| a.port()).context("pick a port")?;
                let mut cmd = std::process::Command::new(command);
                cmd.args(args.iter().map(|a| a.replace("{port}", &port.to_string())))
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null());
                if let Some(d) = cwd {
                    cmd.current_dir(d);
                }
                let child = cmd.spawn().with_context(|| format!("start {command}"))?;
                (id.clone(), Some(child), Some(format!("127.0.0.1:{port}")))
            }
            AdapterSpec::Connect { id, addr } => (id.clone(), None, Some(addr.clone())),
        };
        let root = Arc::new(DapClient::new(&adapter_id));
        let shared = Arc::new(Shared {
            proxy,
            focus: std::sync::Mutex::new(root.clone()),
            children: std::sync::Mutex::new(Vec::new()),
            tcp_addr: addr.clone(),
            adapter_id: adapter_id.clone(),
            breakpoints: std::sync::Mutex::new(HashMap::new()),
            extras: std::sync::Mutex::new(HashMap::new()),
            exceptions: std::sync::Mutex::new(Vec::new()),
            scope_refs: std::sync::Mutex::new(HashMap::new()),
            last_op: std::sync::Mutex::new(None),
        });
        let init = new_init_flag();
        let r = root.clone();
        let (ev, rq) = (
            make_event_handler(Arc::downgrade(&shared), Arc::downgrade(&root), init.clone(), true),
            make_request_handler(Arc::downgrade(&shared)),
        );
        let id = adapter_id.clone();
        let result = crate::rt::rt().block_on(async move {
            r.set_event_handler(ev).await;
            r.set_request_handler(rq).await;
            match &spec {
                AdapterSpec::Stdio { command, args, .. } => r.start(command, args).await.context("spawn DAP adapter")?,
                AdapterSpec::NodeServer { .. } | AdapterSpec::TcpServer { .. } | AdapterSpec::Connect { .. } => {
                    // The server takes a moment to listen.
                    let addr = addr.clone().unwrap_or_default();
                    let mut last = None;
                    for _ in 0..60 {
                        match r.connect_tcp(&addr).await {
                            Ok(()) => {
                                last = None;
                                break;
                            }
                            Err(e) => {
                                last = Some(e);
                                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                            }
                        }
                    }
                    if let Some(e) = last {
                        return Err(e);
                    }
                }
            }
            r.initialize(&id).await.context("DAP initialize")?;
            Ok::<_, anyhow::Error>(())
        });
        if let Err(e) = result {
            if let Some(mut c) = server.take() {
                let _ = c.kill();
            }
            return Err(e).with_context(|| format!("initialize DAP adapter '{adapter_id}'"));
        }
        tracing::info!("DAP adapter '{}' ready", adapter_id);
        Ok(Self { shared, root, root_init: init, adapter_name: adapter_id, server })
    }

    /// Start debugging: `request` (`launch`/`attach`) with adapter-specific
    /// `args`, after sending `breakpoints`.
    pub fn launch(&self, request: &str, args: Value, breakpoints: HashMap<String, Vec<u32>>) {
        *self.shared.breakpoints.lock().unwrap() = breakpoints.clone();
        let extras = (self.shared.extras.lock().unwrap().clone(), self.shared.exceptions.lock().unwrap().clone());
        let (client, init, proxy) = (self.root.clone(), self.root_init.clone(), self.shared.proxy.clone());
        let request = request.to_string();
        crate::rt::rt().spawn(async move {
            configure_session(client, init, &request, args, breakpoints, extras, proxy).await;
        });
    }

    /// Breakpoints changed while debugging: resend `file`'s.
    pub fn update_breakpoints(&self, uri: String, lines: Vec<u32>) {
        self.update_breakpoints_then(uri, lines, |_| {});
    }

    /// `update_breakpoints`, then `done` with what the adapter made of them
    /// (verified, moved) or why it refused.
    pub fn update_breakpoints_then(&self, uri: String, lines: Vec<u32>, done: impl FnOnce(Result<Vec<ide_dap_client::types::Breakpoint>, String>) + Send + 'static) {
        self.shared.breakpoints.lock().unwrap().insert(uri.clone(), lines.clone());
        let bps = source_bps(&uri, &lines, &self.shared.extras.lock().unwrap());
        let client = self.focus();
        self.ordered(async move {
            let Some(path) = crate::lsp::file_uri_to_path(&uri) else { return done(Err("not a file".into())) };
            done(client.set_breakpoints(&path.to_string_lossy(), &bps).await.map_err(|e| format!("{e:#}")));
        });
    }

    /// Run `op` after every request queued this way before it: a Run to
    /// Cursor breakpoint must reach the adapter before the `continue`, and
    /// a removal sent just before must not overtake it.
    fn ordered(&self, op: impl std::future::Future<Output = ()> + Send + 'static) {
        let mut last = self.shared.last_op.lock().unwrap();
        let prev = last.take();
        *last = Some(crate::rt::rt().spawn(async move {
            if let Some(p) = prev {
                let _ = p.await;
            }
            op.await;
        }));
    }

    /// Conditions and log messages of breakpoints (sent with them from now on).
    pub fn set_breakpoint_extras(&self, extras: BpExtras) {
        *self.shared.extras.lock().unwrap() = extras;
    }

    /// Exception filters (`uncaught`) to set when the session is configured.
    pub fn set_exception_filters(&self, filters: Vec<String>) {
        *self.shared.exceptions.lock().unwrap() = filters;
    }

    /// The session requests go to (the child that last stopped, for
    /// vscode-js-debug).
    pub fn client(&self) -> Arc<DapClient> {
        self.focus()
    }

    /// What the adapter can do (the session commands go to, else the root).
    pub fn caps(&self) -> ide_dap_client::types::Capabilities {
        self.focus().capabilities().or_else(|| self.root.capabilities()).unwrap_or_default()
    }

    /// Exception filters changed during the session: send them to every
    /// session (root and children).
    pub fn update_exception_filters(&self, filters: Vec<String>) {
        *self.shared.exceptions.lock().unwrap() = filters.clone();
        let mut clients = vec![self.root.clone()];
        clients.extend(self.shared.children.lock().unwrap().iter().cloned());
        crate::rt::rt().spawn(async move {
            for c in clients {
                if let Err(e) = c.request_raw("setExceptionBreakpoints", json!({ "filters": filters })).await {
                    tracing::debug!("setExceptionBreakpoints: {e:#}");
                }
            }
        });
    }

    /// Pause the program: `thread`, else every thread the adapter lists
    /// (the first one is enough for the adapters here: they stop all).
    pub fn pause(&self, thread: Option<u32>) {
        let c = self.focus();
        self.ordered(async move {
            let tid = match thread {
                Some(t) => Some(t),
                None => c.threads().await.ok().and_then(|t| t.first().map(|t| t.id)),
            };
            match tid {
                Some(t) => {
                    if let Err(e) = c.pause(t).await {
                        tracing::warn!("DAP pause failed: {e:#}");
                    }
                }
                None => tracing::warn!("DAP pause: no thread to pause"),
            }
        });
    }

    /// The threads, then `done` with them.
    pub fn threads_then(&self, done: impl FnOnce(Result<Vec<ide_dap_client::types::Thread>, String>) + Send + 'static) {
        let c = self.focus();
        crate::rt::rt().spawn(async move { done(c.threads().await.map_err(|e| format!("{e:#}"))) });
    }

    /// Evaluate `expression` in `frame_id` (`context`: `watch`, `hover`,
    /// `repl`), then `done` with `(value, variablesReference, type)`.
    pub fn evaluate_then(&self, expression: String, frame_id: Option<u32>, context: &'static str, done: impl FnOnce(Result<(String, u32, Option<String>), String>) + Send + 'static) {
        let c = self.focus();
        crate::rt::rt().spawn(async move { done(c.evaluate_full(&expression, frame_id, context).await.map_err(|e| format!("{e:#}"))) });
    }

    /// The children of `variables_reference`, then `done` with them.
    pub fn variables_then(&self, variables_reference: u32, done: impl FnOnce(Result<Vec<Variable>, String>) + Send + 'static) {
        let c = self.focus();
        crate::rt::rt().spawn(async move { done(c.variables(variables_reference).await.map_err(|e| format!("{e:#}"))) });
    }

    /// `setVariable`, then `done` with the new value (or why not).
    pub fn set_variable_then(&self, container: u32, name: String, value: String, done: impl FnOnce(Result<String, String>) + Send + 'static) {
        let c = self.focus();
        crate::rt::rt().spawn(async move { done(c.set_variable(container, &name, &value).await.map_err(|e| format!("{e:#}"))) });
    }

    /// The scope `frame_id`'s Variables were read from (`setVariable`'s
    /// container for a top-level variable).
    pub fn scope_ref(&self, frame_id: u32) -> Option<u32> {
        self.shared.scope_refs.lock().unwrap().get(&frame_id).copied()
    }

    fn focus(&self) -> Arc<DapClient> {
        self.shared.focus.lock().unwrap().clone()
    }

    /// Launch a native program (lldb) for debugging.
    pub fn launch_program(
        &self,
        _proxy: EventLoopProxy<UserEvent>,
        program: PathBuf,
        cwd: PathBuf,
        breakpoints: HashMap<String, Vec<u32>>,
    ) {
        // lldb-dap requires `stopOnEntry: false` to actually run on launch.
        let args = json!({
            "name": "ide2 debug",
            "type": self.adapter_name,
            "request": "launch",
            "program": program.display().to_string(),
            "cwd": cwd.to_string_lossy(),
            "stopOnEntry": false,
        });
        self.launch("launch", args, breakpoints);
    }

    /// Evaluate a Debug Console expression in `frame_id` (`repl` context);
    /// the answer comes back as `DebugEvalResult`.
    pub fn evaluate(&self, proxy: EventLoopProxy<UserEvent>, expression: String, frame_id: Option<u32>) {
        let c = self.focus();
        crate::rt::rt().spawn(async move {
            let result = c.evaluate(&expression, frame_id, "repl").await.map_err(|e| format!("{e:#}"));
            let _ = proxy.send_event(UserEvent::DebugEvalResult { expression, result });
        });
    }

    /// An adapter-specific request (`hotReload`, `hotRestart` for Flutter).
    pub fn custom_request(&self, proxy: EventLoopProxy<UserEvent>, command: &'static str, args: Value) {
        let c = self.focus();
        crate::rt::rt().spawn(async move {
            if let Err(e) = c.request_raw(command, args).await {
                let _ = proxy.send_event(UserEvent::DebugOutput { category: "stderr".into(), text: format!("{command} failed: {e:#}\n") });
            }
        });
    }

    pub fn continue_exec(&self, thread_id: u32) {
        let c = self.focus();
        self.ordered(async move {
            if let Err(e) = c.continue_execution(thread_id).await {
                tracing::warn!("DAP continue failed: {e:#}");
            }
        });
    }
    pub fn step_over(&self, thread_id: u32) {
        let c = self.focus();
        self.ordered(async move {
            if let Err(e) = c.step_over(thread_id).await {
                tracing::warn!("DAP next failed: {e:#}");
            }
        });
    }
    pub fn step_into(&self, thread_id: u32) {
        let c = self.focus();
        self.ordered(async move {
            if let Err(e) = c.step_into(thread_id).await {
                tracing::warn!("DAP stepIn failed: {e:#}");
            }
        });
    }
    pub fn step_out(&self, thread_id: u32) {
        let c = self.focus();
        self.ordered(async move {
            if let Err(e) = c.step_out(thread_id).await {
                tracing::warn!("DAP stepOut failed: {e:#}");
            }
        });
    }
    pub fn terminate(&self) {
        // The root session ends its children (and the debuggee).
        let c = self.root.clone();
        let f = self.focus();
        crate::rt::rt().spawn(async move {
            if !Arc::ptr_eq(&c, &f) {
                let _ = f.terminate().await;
            }
            let _ = c.terminate().await;
        });
    }

    /// Fetch locals for a *specific* frame (by `frame_id`). Used when the
    /// user clicks a non-top stack frame in the sidebar.
    pub fn request_variables_for_frame(
        &self,
        proxy: EventLoopProxy<UserEvent>,
        frame_id: u32,
    ) {
        let c = self.focus();
        let refs = Arc::downgrade(&self.shared);
        crate::rt::rt().spawn(async move {
            if let Ok(scopes) = c.scopes(frame_id).await {
                if let Some(scope) = scopes
                    .iter()
                    .find(|s| {
                        s.name.eq_ignore_ascii_case("locals")
                            || s.name.eq_ignore_ascii_case("local")
                    })
                    .or_else(|| scopes.first())
                {
                    if let Some(sh) = refs.upgrade() {
                        sh.scope_refs.lock().unwrap().insert(frame_id, scope.variables_reference);
                    }
                    match c.variables(scope.variables_reference).await {
                        Ok(mut vars) => {
                            vars.extend(other_scopes(&scopes, scope.variables_reference));
                            let _ = proxy.send_event(UserEvent::DebugVariables { frame_id, vars });
                        }
                        Err(e) => tracing::warn!("DAP variables failed: {e:#}"),
                    }
                }
            }
        });
    }

    /// Fetch children of an expanded variable node. `path` is an index path
    /// into the App-side variable tree so the response handler can locate
    /// the parent and graft children in place.
    pub fn request_variable_children(
        &self,
        proxy: EventLoopProxy<UserEvent>,
        variables_reference: u32,
        path: Vec<usize>,
    ) {
        let c = self.focus();
        crate::rt::rt().spawn(async move {
            if let Ok(vars) = c.variables(variables_reference).await {
                let _ = proxy.send_event(UserEvent::DebugVariableChildren { path, vars });
            }
        });
    }

    /// On a `stopped` event we want to know *where* + the full stack +
    /// variables. Fires all three fetches; results are pushed back as
    /// `DebugStoppedAt`, `DebugStackFrames`, and `DebugVariables`.
    pub fn resolve_stopped_location(&self, proxy: EventLoopProxy<UserEvent>, thread_id: u32) {
        let c = self.focus();
        let refs = Arc::downgrade(&self.shared);
        crate::rt::rt().spawn(async move {
            let frames = match c.stack_trace(thread_id).await {
                Ok(f) => f,
                Err(e) => {
                    tracing::warn!("DAP stack_trace failed: {e:#}");
                    return;
                }
            };

            // Top-of-stack source for the "jump to stopped line" UX.
            if let Some(top) = frames.first() {
                let file_path = top.source.as_ref().and_then(|s| s.path.clone());
                let _ = proxy.send_event(UserEvent::DebugStoppedAt {
                    thread_id,
                    file_path,
                    line: top.line,
                });
            }

            // Send the full frame list to the App for sidebar rendering.
            let _ = proxy.send_event(UserEvent::DebugStackFrames {
                frames: frames.clone(),
            });

            // Locals for the top frame. Many adapters return a Local scope
            // at index 0; if not, take the first scope. Fan out by frame
            // would be Phase 7.3.
            if let Some(top) = frames.first() {
                if let Ok(scopes) = c.scopes(top.id).await {
                    if let Some(scope) = scopes.iter().find(|s| {
                        s.name.eq_ignore_ascii_case("locals")
                            || s.name.eq_ignore_ascii_case("local")
                    }).or_else(|| scopes.first()) {
                        if let Some(sh) = refs.upgrade() {
                            sh.scope_refs.lock().unwrap().insert(top.id, scope.variables_reference);
                        }
                        match c.variables(scope.variables_reference).await {
                            Ok(mut vars) => {
                                vars.extend(other_scopes(&scopes, scope.variables_reference));
                                let _ = proxy.send_event(UserEvent::DebugVariables { frame_id: top.id, vars });
                            }
                            Err(e) => tracing::warn!("DAP variables failed: {e:#}"),
                        }
                    }
                }
            }
        });
    }
}

/// The frame's other scopes (Globals, Closure…) as nodes to expand after
/// the first scope's variables.
fn other_scopes(scopes: &[ide_dap_client::types::Scope], shown: u32) -> Vec<Variable> {
    scopes
        .iter()
        .filter(|s| s.variables_reference != shown && s.variables_reference > 0)
        .map(|s| Variable { name: s.name.clone(), value: String::new(), var_type: Some("scope".into()), variables_reference: s.variables_reference, named_variables: None, indexed_variables: None })
        .collect()
}

fn translate_event(proxy: &EventLoopProxy<UserEvent>, event: ide_dap_client::types::DapEvent) {
    match event.event.as_str() {
        "stopped" => {
            let thread_id = event
                .body
                .as_ref()
                .and_then(|b| b.get("threadId"))
                .and_then(|v| v.as_u64())
                .unwrap_or(0) as u32;
            let reason = event
                .body
                .as_ref()
                .and_then(|b| b.get("reason"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let _ = proxy.send_event(UserEvent::DebugStopped { thread_id, reason });
        }
        "continued" => {
            let _ = proxy.send_event(UserEvent::DebugContinued);
        }
        "breakpoint" => {
            // The adapter placed (or moved) a breakpoint later, once the
            // script loaded (js-debug).
            if let Some(bp) = event.body.as_ref().and_then(|b| b.get("breakpoint")).cloned().and_then(|b| serde_json::from_value::<ide_dap_client::types::Breakpoint>(b).ok()) {
                let _ = proxy.send_event(UserEvent::DebugUi(crate::debug_ui::DbgEvent::BpChanged(bp)));
            }
        }
        "terminated" | "exited" => {
            let _ = proxy.send_event(UserEvent::DebugTerminated);
        }
        "output" => {
            if let Some(text) = event
                .body
                .as_ref()
                .and_then(|b| b.get("output"))
                .and_then(|v| v.as_str())
            {
                let category = event
                    .body
                    .as_ref()
                    .and_then(|b| b.get("category"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("console");
                tracing::debug!("[DAP {}] {}", category, text.trim_end());
                if category != "telemetry" {
                    let _ = proxy.send_event(UserEvent::DebugOutput { category: category.to_string(), text: text.to_string() });
                }
            }
        }
        _ => {
            let _ = json!(event.event); // suppress unused warning
        }
    }
}

/// Locate a debug adapter: `(adapter id, command)`. Xcode ships `lldb-dap`
/// but not on PATH, so ask `xcrun`; Homebrew's LLVM is the other usual home.
fn find_adapter() -> Option<(&'static str, String)> {
    if binary_on_path("lldb-dap") {
        return Some(("lldb", "lldb-dap".to_string()));
    }
    if let Ok(out) = std::process::Command::new("xcrun").args(["-f", "lldb-dap"]).stderr(std::process::Stdio::null()).output() {
        let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if out.status.success() && std::path::Path::new(&path).is_file() {
            return Some(("lldb", path));
        }
    }
    for path in ["/opt/homebrew/opt/llvm/bin/lldb-dap", "/usr/local/opt/llvm/bin/lldb-dap"] {
        if std::path::Path::new(path).is_file() {
            return Some(("lldb", path.to_string()));
        }
    }
    binary_on_path("codelldb").then(|| ("codelldb", "codelldb".to_string()))
}

fn binary_on_path(cmd: &str) -> bool {
    let Some(path) = std::env::var_os("PATH") else {
        return false;
    };
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join(cmd);
        if candidate.is_file() {
            return true;
        }
    }
    false
}

/// Walk `target/debug/` and return the first non-`.d`/`.rlib` regular file.
/// Used as the default "what to debug" target when the user hits F5 without
/// a launch config.
pub fn find_default_program(workspace_root: &Path) -> Option<PathBuf> {
    let dir = workspace_root.join("target").join("debug");
    let read = std::fs::read_dir(&dir).ok()?;
    let mut best: Option<(PathBuf, std::time::SystemTime)> = None;
    for entry in read.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        // Skip non-executable artifacts.
        let name = path.file_name()?.to_str()?;
        if name.ends_with(".d")
            || name.ends_with(".rlib")
            || name.ends_with(".rmeta")
            || name.ends_with(".pdb")
            || name.starts_with('.')
        {
            continue;
        }
        let meta = entry.metadata().ok()?;
        // Crude exec check: any non-zero-size regular file in target/debug/
        // that isn't a known artifact extension.
        let mtime = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
        match &best {
            Some((_, prev)) if *prev >= mtime => {}
            _ => best = Some((path, mtime)),
        }
    }
    best.map(|(p, _)| p)
}

/// What a Debug Console line is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsoleKind {
    /// Program stdout.
    Out,
    /// Program stderr / adapter errors.
    Err,
    /// Adapter messages (`console`, `important`), build commands.
    Info,
    /// An expression the user typed.
    Input,
    /// Its value.
    Result,
}

#[derive(Debug, Clone)]
pub struct ConsoleLine {
    pub text: String,
    pub kind: ConsoleKind,
}

/// The Debug Console: program/adapter output and a REPL that evaluates
/// expressions in the selected stack frame.
#[derive(Debug, Default)]
pub struct DebugConsole {
    pub lines: Vec<ConsoleLine>,
    /// The last line is still being written (no newline yet).
    open_line: bool,
    pub input: String,
    pub field: crate::field::FieldState,
    /// Lines scrolled up from the bottom (0 = following new output).
    pub scroll: usize,
    pub history: Vec<String>,
    pub hist_pos: Option<usize>,
}

const CONSOLE_MAX_LINES: usize = 20_000;

/// Drop ANSI escape sequences (colours, cursor moves) from program output.
pub fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c == '\u{1b}' {
            match it.peek() {
                Some('[') => {
                    it.next();
                    for d in it.by_ref() {
                        if ('@'..='~').contains(&d) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    // OSC: up to BEL or ESC \.
                    it.next();
                    while let Some(d) = it.next() {
                        if d == '\u{7}' || (d == '\u{1b}' && it.peek() == Some(&'\\')) {
                            if d == '\u{1b}' {
                                it.next();
                            }
                            break;
                        }
                    }
                }
                _ => {
                    it.next();
                }
            }
        } else if c != '\r' {
            out.push(c);
        }
    }
    out
}

impl DebugConsole {
    pub fn clear(&mut self) {
        self.lines.clear();
        self.open_line = false;
        self.scroll = 0;
    }

    /// Append output from a DAP `output` event (`category` as sent).
    pub fn push_output(&mut self, category: &str, text: &str) {
        let kind = match category {
            "stdout" => ConsoleKind::Out,
            "stderr" => ConsoleKind::Err,
            _ => ConsoleKind::Info,
        };
        self.push(kind, text);
    }

    pub fn push(&mut self, kind: ConsoleKind, text: &str) {
        let text = strip_ansi(text);
        let mut parts = text.split('\n').peekable();
        let mut added = 0;
        while let Some(part) = parts.next() {
            let last = parts.peek().is_none();
            if last && part.is_empty() {
                // Text ended with a newline.
                self.open_line = false;
                break;
            }
            let part = part.replace('\t', "    ");
            match self.lines.last_mut() {
                Some(l) if self.open_line && l.kind == kind => l.text.push_str(&part),
                _ => {
                    self.lines.push(ConsoleLine { text: part, kind });
                    added += 1;
                }
            }
            self.open_line = last;
            if !last {
                self.open_line = false;
            }
        }
        if self.scroll > 0 {
            // Keep what the user scrolled to in place.
            self.scroll += added;
        }
        if self.lines.len() > CONSOLE_MAX_LINES {
            let cut = self.lines.len() - CONSOLE_MAX_LINES;
            self.lines.drain(..cut);
        }
    }

    /// Step through typed history (`-1` older, `1` newer).
    pub fn history_step(&mut self, dir: i32) {
        if self.history.is_empty() {
            return;
        }
        let n = self.history.len();
        let pos = match (self.hist_pos, dir) {
            (None, d) if d < 0 => Some(n - 1),
            (None, _) => None,
            (Some(0), d) if d < 0 => Some(0),
            (Some(p), d) if d < 0 => Some(p - 1),
            (Some(p), _) if p + 1 < n => Some(p + 1),
            (Some(_), _) => None,
        };
        self.hist_pos = pos;
        self.input = pos.map(|p| self.history[p].clone()).unwrap_or_default();
        self.field = crate::field::FieldState::at_end(&self.input);
    }
}

#[cfg(test)]
mod console_tests {
    use super::*;

    #[test]
    fn output_is_split_into_lines_and_partial_lines_join() {
        let mut c = DebugConsole::default();
        c.push_output("stdout", "hello ");
        c.push_output("stdout", "world\nsecond\n");
        c.push_output("stderr", "\u{1b}[31mboom\u{1b}[0m\n");
        let t: Vec<_> = c.lines.iter().map(|l| (l.text.as_str(), l.kind)).collect();
        assert_eq!(t, vec![("hello world", ConsoleKind::Out), ("second", ConsoleKind::Out), ("boom", ConsoleKind::Err)]);
    }

    #[test]
    fn history_walks_back_and_forward() {
        let mut c = DebugConsole::default();
        c.history = vec!["a".into(), "b".into()];
        c.history_step(-1);
        assert_eq!(c.input, "b");
        c.history_step(-1);
        assert_eq!(c.input, "a");
        c.history_step(1);
        assert_eq!(c.input, "b");
        c.history_step(1);
        assert_eq!(c.input, "");
    }
}
