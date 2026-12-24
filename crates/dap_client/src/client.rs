use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, oneshot, Mutex};
use tokio::task::JoinHandle;
use tracing::{debug, info};

use crate::transport;
use crate::types::*;

/// Callback for debug adapter events (stopped, output, breakpoint, etc.)
pub type EventHandler = Arc<dyn Fn(DapEvent) + Send + Sync>;

/// Callback for requests the *adapter* sends to the IDE (`runInTerminal`,
/// `startDebugging`): `(command, arguments)` → the response body, or an
/// error message.
pub type RequestHandler = Arc<dyn Fn(&str, &Value) -> std::result::Result<Value, String> + Send + Sync>;

/// Request timeout duration.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Bounded channel capacity.
const CHANNEL_CAPACITY: usize = 256;

/// Debug Adapter Protocol client.
pub struct DapClient {
    adapter_name: String,
    child: Mutex<Option<Child>>,
    /// Outgoing messages; a writer task owns the stream (stdin or socket).
    out: Mutex<Option<mpsc::Sender<Value>>>,
    next_seq: Arc<AtomicI64>,
    pending: Arc<Mutex<HashMap<i64, oneshot::Sender<DapResponse>>>>,
    event_handler: Arc<Mutex<Option<EventHandler>>>,
    request_handler: Arc<Mutex<Option<RequestHandler>>>,
    /// Written once after `initialize`. The only reader checks a single bool
    /// (`supports_terminate_request`) — OnceLock avoids lock overhead on that.
    capabilities: OnceLock<Capabilities>,
    running: AtomicBool,
    tasks: Mutex<Vec<JoinHandle<()>>>,
    /// The adapter process (0 when it was not spawned here), for the
    /// editor's Resource Meter.
    pid: AtomicU32,
}

impl DapClient {
    pub fn new(name: &str) -> Self {
        Self {
            adapter_name: name.to_string(),
            child: Mutex::new(None),
            out: Mutex::new(None),
            next_seq: Arc::new(AtomicI64::new(1)),
            pending: Arc::new(Mutex::new(HashMap::new())),
            event_handler: Arc::new(Mutex::new(None)),
            request_handler: Arc::new(Mutex::new(None)),
            capabilities: OnceLock::new(),
            running: AtomicBool::new(false),
            tasks: Mutex::new(Vec::new()),
            pid: AtomicU32::new(0),
        }
    }

    /// The adapter's process id, when this client spawned it.
    pub fn pid(&self) -> Option<u32> {
        Some(self.pid.load(Ordering::Acquire)).filter(|&p| p != 0)
    }

    pub fn adapter_name(&self) -> &str {
        &self.adapter_name
    }

    /// What the adapter said it can do (`initialize`), once known.
    pub fn capabilities(&self) -> Option<Capabilities> {
        self.capabilities.get().cloned()
    }

    pub async fn is_running(&self) -> bool {
        self.running.load(Ordering::Acquire)
    }

    /// Set a handler for debug adapter events.
    pub async fn set_event_handler(&self, handler: EventHandler) {
        *self.event_handler.lock().await = Some(handler);
    }

    /// Set a handler for reverse requests (adapter → IDE).
    pub async fn set_request_handler(&self, handler: RequestHandler) {
        *self.request_handler.lock().await = Some(handler);
    }

    /// Start the debug adapter process.
    pub async fn start(&self, command: &str, args: &[String]) -> Result<()> {
        self.start_with(command, args, &[], None).await
    }

    /// Start the adapter process with extra environment and a working
    /// directory, talking DAP over its stdio.
    pub async fn start_with(&self, command: &str, args: &[String], env: &[(String, String)], cwd: Option<&std::path::Path>) -> Result<()> {
        info!("Starting debug adapter '{}': {} {:?}", self.adapter_name, command, args);

        let mut cmd = Command::new(command);
        cmd.args(args)
            .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        if let Some(d) = cwd {
            cmd.current_dir(d);
        }
        let mut child = cmd.spawn().with_context(|| format!("Failed to spawn debug adapter: {}", command))?;
        self.pid.store(child.id().unwrap_or(0), Ordering::Release);

        let stdout = child.stdout.take().context("No stdout from debug adapter")?;
        let stdin = child.stdin.take().context("No stdin from debug adapter")?;
        // An undrained stderr pipe would eventually block the adapter.
        if let Some(mut err) = child.stderr.take() {
            let name = self.adapter_name.clone();
            tokio::spawn(async move {
                use tokio::io::AsyncBufReadExt;
                let mut lines = tokio::io::BufReader::new(&mut err).lines();
                while let Ok(Some(l)) = lines.next_line().await {
                    debug!("[{name} stderr] {l}");
                }
            });
        }
        *self.child.lock().await = Some(child);
        self.attach_streams(stdout, stdin).await
    }

    /// Talk DAP over a TCP connection (adapters that run as a server, such
    /// as vscode-js-debug).
    pub async fn connect_tcp(&self, addr: &str) -> Result<()> {
        let stream = tokio::net::TcpStream::connect(addr).await.with_context(|| format!("connect to debug adapter at {addr}"))?;
        let _ = stream.set_nodelay(true);
        let (r, w) = stream.into_split();
        self.attach_streams(r, w).await
    }

    async fn attach_streams<R, W>(&self, reader: R, mut writer: W) -> Result<()>
    where
        R: tokio::io::AsyncRead + Unpin + Send + 'static,
        W: tokio::io::AsyncWrite + Unpin + Send + 'static,
    {
        let (out_tx, mut out_rx) = mpsc::channel::<Value>(CHANNEL_CAPACITY);
        *self.out.lock().await = Some(out_tx.clone());

        let writer_task = tokio::spawn(async move {
            while let Some(msg) = out_rx.recv().await {
                if let Err(e) = transport::send_message(&mut writer, &msg).await {
                    debug!("DAP write failed: {e:#}");
                    break;
                }
            }
        });

        // Bounded channel for backpressure
        let pending = self.pending.clone();
        let event_handler = self.event_handler.clone();
        let request_handler = self.request_handler.clone();
        let next_seq = self.next_seq.clone();
        let (msg_tx, mut msg_rx) = mpsc::channel::<Value>(CHANNEL_CAPACITY);

        let reader_task = tokio::spawn(async move {
            transport::read_messages(reader, msg_tx).await;
        });

        // Dispatcher: clone handler out of lock before calling
        let dispatcher_task = tokio::spawn(async move {
            while let Some(msg) = msg_rx.recv().await {
                let msg_type = msg.get("type").and_then(|t| t.as_str()).unwrap_or("");

                match msg_type {
                    "response" => {
                        if let Some(req_seq) = msg.get("request_seq").and_then(|v| v.as_i64()) {
                            if let Ok(response) = serde_json::from_value::<DapResponse>(msg) {
                                let mut pending = pending.lock().await;
                                if let Some(tx) = pending.remove(&req_seq) {
                                    let _ = tx.send(response);
                                }
                            }
                        }
                    }
                    "event" => {
                        if let Ok(event) = serde_json::from_value::<DapEvent>(msg) {
                            // Clone handler out of lock, then call
                            let handler = event_handler.lock().await.clone();
                            if let Some(h) = handler {
                                h(event);
                            }
                        }
                    }
                    "request" => {
                        // Reverse request: answer it, success or not, so the
                        // adapter never waits forever.
                        let command = msg.get("command").and_then(|c| c.as_str()).unwrap_or("").to_string();
                        let args = msg.get("arguments").cloned().unwrap_or(Value::Null);
                        let seq = msg.get("seq").and_then(|v| v.as_i64()).unwrap_or(0);
                        let handler = request_handler.lock().await.clone();
                        let result = match handler {
                            Some(h) => h(&command, &args),
                            None => Err(format!("{command} is not supported")),
                        };
                        let mut reply = serde_json::json!({
                            "seq": next_seq.fetch_add(1, Ordering::SeqCst),
                            "type": "response",
                            "request_seq": seq,
                            "command": command,
                            "success": result.is_ok(),
                        });
                        match result {
                            Ok(body) => reply["body"] = body,
                            Err(m) => reply["message"] = Value::String(m),
                        }
                        let _ = out_tx.send(reply).await;
                    }
                    _ => {
                        debug!("Unknown DAP message type: {}", msg_type);
                    }
                }
            }
        });

        {
            let mut tasks = self.tasks.lock().await;
            tasks.push(reader_task);
            tasks.push(dispatcher_task);
            tasks.push(writer_task);
        }

        self.running.store(true, Ordering::Release);
        Ok(())
    }

    /// Send a DAP request and wait for response (with timeout).
    async fn send_request(&self, command: &str, arguments: Option<Value>) -> Result<DapResponse> {
        self.send_request_within(command, arguments, REQUEST_TIMEOUT).await
    }

    /// `send_request` with its own time limit (`launch` may build the
    /// program first: Delve, Flutter).
    async fn send_request_within(&self, command: &str, arguments: Option<Value>, limit: Duration) -> Result<DapResponse> {
        let seq = self.next_seq.fetch_add(1, Ordering::SeqCst);

        let msg = serde_json::json!({
            "seq": seq,
            "type": "request",
            "command": command,
            "arguments": arguments.unwrap_or(Value::Null)
        });

        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(seq, tx);

        let out = self.out.lock().await.clone().context("Debug adapter not started")?;
        out.send(msg).await.map_err(|_| anyhow::anyhow!("Debug adapter connection closed"))?;

        let response = match tokio::time::timeout(limit, rx).await {
            Ok(Ok(resp)) => resp,
            Ok(Err(_)) => {
                self.pending.lock().await.remove(&seq);
                bail!("DAP response channel closed for request {}", seq);
            }
            Err(_) => {
                self.pending.lock().await.remove(&seq);
                bail!("DAP request '{}' timed out after {}s", command, limit.as_secs());
            }
        };

        if !response.success {
            bail!("DAP error ({}): {}", command, response.message.unwrap_or_default());
        }

        Ok(response)
    }

    // ---- DAP Lifecycle ----

    // DAP command-name constants. See LSP client for the same pattern.
    pub const C_INITIALIZE: &'static str = "initialize";
    pub const C_LAUNCH: &'static str = "launch";
    pub const C_ATTACH: &'static str = "attach";
    pub const C_CONFIGURATION_DONE: &'static str = "configurationDone";
    pub const C_SET_BREAKPOINTS: &'static str = "setBreakpoints";
    pub const C_CONTINUE: &'static str = "continue";
    pub const C_NEXT: &'static str = "next";
    pub const C_STEP_IN: &'static str = "stepIn";
    pub const C_STEP_OUT: &'static str = "stepOut";
    pub const C_PAUSE: &'static str = "pause";
    pub const C_THREADS: &'static str = "threads";
    pub const C_STACK_TRACE: &'static str = "stackTrace";
    pub const C_SCOPES: &'static str = "scopes";
    pub const C_VARIABLES: &'static str = "variables";
    pub const C_EVALUATE: &'static str = "evaluate";
    pub const C_DISCONNECT: &'static str = "disconnect";
    pub const C_TERMINATE: &'static str = "terminate";

    /// `{ threadId: <id> }` — shape used by all execution-control commands.
    fn thread_arg(thread_id: u32) -> Value {
        serde_json::json!({ "threadId": thread_id })
    }

    pub async fn initialize(&self, adapter_id: &str) -> Result<Capabilities> {
        let response = self.send_request(Self::C_INITIALIZE, Some(serde_json::json!({
            "clientID": "ide2",
            "clientName": "IDE 2",
            "adapterID": adapter_id,
            "pathFormat": "path",
            "linesStartAt1": true,
            "columnsStartAt1": true,
            "supportsVariableType": true,
            "supportsVariablePaging": false,
            // The IDE answers `runInTerminal` (program I/O in a terminal
            // tab) and `startDebugging` (child sessions, vscode-js-debug).
            "supportsRunInTerminalRequest": true,
            "supportsStartDebuggingRequest": true,
            "supportsArgsCanBeInterpretedByShell": false,
            "locale": "en-us"
        }))).await?;

        let caps: Capabilities = serde_json::from_value(
            response.body.unwrap_or(Value::Null)
        ).unwrap_or_default();

        let _ = self.capabilities.set(caps.clone());
        Ok(caps)
    }

    /// Send any request with raw JSON arguments; returns the response body.
    pub async fn request_raw(&self, command: &str, args: Value) -> Result<Value> {
        let r = self.send_request(command, Some(args)).await?;
        Ok(r.body.unwrap_or(Value::Null))
    }

    /// `request_raw` with its own time limit.
    pub async fn request_raw_within(&self, command: &str, args: Value, limit: Duration) -> Result<Value> {
        let r = self.send_request_within(command, Some(args), limit).await?;
        Ok(r.body.unwrap_or(Value::Null))
    }

    pub async fn launch(&self, config: &DebugConfig) -> Result<()> {
        self.send_launch_or_attach(Self::C_LAUNCH, config).await
    }

    pub async fn attach(&self, config: &DebugConfig) -> Result<()> {
        self.send_launch_or_attach(Self::C_ATTACH, config).await
    }

    /// Shared body for `launch`/`attach` — strip our internal `type`/`name`
    /// fields before forwarding the adapter-specific config.
    async fn send_launch_or_attach(&self, command: &str, config: &DebugConfig) -> Result<()> {
        let mut args = serde_json::to_value(config)?;
        if let Some(obj) = args.as_object_mut() {
            obj.remove("type");
            obj.remove("name");
        }
        self.send_request(command, Some(args)).await?;
        Ok(())
    }

    pub async fn configuration_done(&self) -> Result<()> {
        self.send_request(Self::C_CONFIGURATION_DONE, None).await?;
        Ok(())
    }

    // ---- Breakpoints ----

    pub async fn set_breakpoints(
        &self,
        source_path: &str,
        breakpoints: &[SourceBreakpoint],
    ) -> Result<Vec<Breakpoint>> {
        let source_name = std::path::Path::new(source_path)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(source_path);

        let response = self.send_request(Self::C_SET_BREAKPOINTS, Some(serde_json::json!({
            "source": { "name": source_name, "path": source_path },
            "breakpoints": breakpoints,
            "sourceModified": false
        }))).await?;

        let body = response.body.unwrap_or(Value::Null);
        let bps: Vec<Breakpoint> = serde_json::from_value(
            body.get("breakpoints").cloned().unwrap_or(Value::Array(vec![]))
        )?;

        Ok(bps)
    }

    // ---- Execution Control ----

    pub async fn continue_execution(&self, thread_id: u32) -> Result<()> {
        self.thread_command(Self::C_CONTINUE, thread_id).await
    }
    pub async fn step_over(&self, thread_id: u32) -> Result<()> {
        self.thread_command(Self::C_NEXT, thread_id).await
    }
    pub async fn step_into(&self, thread_id: u32) -> Result<()> {
        self.thread_command(Self::C_STEP_IN, thread_id).await
    }
    pub async fn step_out(&self, thread_id: u32) -> Result<()> {
        self.thread_command(Self::C_STEP_OUT, thread_id).await
    }
    pub async fn pause(&self, thread_id: u32) -> Result<()> {
        self.thread_command(Self::C_PAUSE, thread_id).await
    }

    /// Shared shape for continue/step_over/step_into/step_out/pause: same
    /// `{ threadId }` argument, same fire-and-forget response handling.
    async fn thread_command(&self, command: &str, thread_id: u32) -> Result<()> {
        self.send_request(command, Some(Self::thread_arg(thread_id))).await?;
        Ok(())
    }

    // ---- Inspection ----

    pub async fn threads(&self) -> Result<Vec<Thread>> {
        self.send_list(Self::C_THREADS, None, "threads").await
    }

    pub async fn stack_trace(&self, thread_id: u32) -> Result<Vec<StackFrame>> {
        self.send_list(
            Self::C_STACK_TRACE,
            Some(serde_json::json!({ "threadId": thread_id, "startFrame": 0, "levels": 200 })),
            "stackFrames",
        ).await
    }

    pub async fn scopes(&self, frame_id: u32) -> Result<Vec<Scope>> {
        self.send_list(
            Self::C_SCOPES,
            Some(serde_json::json!({ "frameId": frame_id })),
            "scopes",
        ).await
    }

    pub async fn variables(&self, variables_reference: u32) -> Result<Vec<Variable>> {
        self.send_list(
            Self::C_VARIABLES,
            Some(serde_json::json!({ "variablesReference": variables_reference })),
            "variables",
        ).await
    }

    /// Shared shape for threads/stack_trace/scopes/variables: send a request,
    /// pull `body[field]` as an array, deserialize into T. Each consumer
    /// previously hand-wrote the same `unwrap_or(Value::Array(vec![]))` chain.
    async fn send_list<T: serde::de::DeserializeOwned>(
        &self,
        command: &str,
        arguments: Option<Value>,
        field: &str,
    ) -> Result<Vec<T>> {
        let response = self.send_request(command, arguments).await?;
        let body = response.body.unwrap_or(Value::Null);
        Ok(serde_json::from_value(
            body.get(field).cloned().unwrap_or(Value::Array(vec![])),
        )?)
    }

    pub async fn evaluate(&self, expression: &str, frame_id: Option<u32>, context: &str) -> Result<String> {
        let mut args = serde_json::json!({ "expression": expression, "context": context });
        if let Some(fid) = frame_id {
            args["frameId"] = serde_json::json!(fid);
        }
        let response = self.send_request(Self::C_EVALUATE, Some(args)).await?;
        let body = response.body.unwrap_or(Value::Null);
        Ok(body.get("result").and_then(|r| r.as_str()).unwrap_or("").to_string())
    }

    /// `evaluate`, keeping what a tree needs: `(result, variablesReference, type)`.
    pub async fn evaluate_full(&self, expression: &str, frame_id: Option<u32>, context: &str) -> Result<(String, u32, Option<String>)> {
        let mut args = serde_json::json!({ "expression": expression, "context": context });
        if let Some(fid) = frame_id {
            args["frameId"] = serde_json::json!(fid);
        }
        let response = self.send_request(Self::C_EVALUATE, Some(args)).await?;
        let body = response.body.unwrap_or(Value::Null);
        Ok((
            body.get("result").and_then(|r| r.as_str()).unwrap_or("").to_string(),
            body.get("variablesReference").and_then(|r| r.as_u64()).unwrap_or(0) as u32,
            body.get("type").and_then(|r| r.as_str()).map(str::to_string),
        ))
    }

    /// `setVariable`: `name` in container `variables_reference` becomes
    /// `value`; returns the value the adapter now shows.
    pub async fn set_variable(&self, variables_reference: u32, name: &str, value: &str) -> Result<String> {
        let response = self
            .send_request("setVariable", Some(serde_json::json!({ "variablesReference": variables_reference, "name": name, "value": value })))
            .await?;
        let body = response.body.unwrap_or(Value::Null);
        Ok(body.get("value").and_then(|r| r.as_str()).unwrap_or(value).to_string())
    }

    // ---- Termination ----

    pub async fn disconnect(&self, terminate: bool) -> Result<()> {
        let _ = self.send_request(Self::C_DISCONNECT, Some(serde_json::json!({
            "restart": false, "terminateDebuggee": terminate
        }))).await;

        self.running.store(false, Ordering::Release);

        // Abort tasks
        {
            let mut tasks = self.tasks.lock().await;
            for handle in tasks.drain(..) {
                handle.abort();
            }
        }

        // Clear pending
        self.pending.lock().await.clear();

        // Kill child
        {
            let mut child = self.child.lock().await;
            if let Some(ref mut c) = *child {
                let _ = c.kill().await;
            }
            *child = None;
        }
        *self.out.lock().await = None;

        info!("Debug adapter '{}' disconnected", self.adapter_name);
        Ok(())
    }

    pub async fn terminate(&self) -> Result<()> {
        let supports_terminate = self
            .capabilities
            .get()
            .and_then(|c| c.supports_terminate_request)
            .unwrap_or(false);
        if supports_terminate {
            let _ = self.send_request(Self::C_TERMINATE, None).await;
        }
        self.disconnect(true).await
    }
}
