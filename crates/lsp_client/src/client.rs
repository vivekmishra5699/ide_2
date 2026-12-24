use anyhow::{Context, Result, bail};
use lsp_types::*;
use serde_json::Value;
use std::collections::HashMap;
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, oneshot, Mutex};
use tokio::task::JoinHandle;
use tracing::info;
use url::Url;

/// Callback for server-initiated notifications (e.g. diagnostics).
pub type NotificationHandler = Arc<dyn Fn(String, Value) + Send + Sync>;

/// Answers server *requests* the client can't answer by itself
/// (`workspace/applyEdit` needs the editor). Return `Some(receiver)` to
/// answer with whatever is sent on it later, `None` for the built-in reply.
pub type RequestHandler = Arc<dyn Fn(&str, &Value) -> Option<oneshot::Receiver<Value>> + Send + Sync>;

/// Request timeout duration.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Bounded channel capacity for message dispatch.
const CHANNEL_CAPACITY: usize = 256;

/// Keeps messages on the wire in the order the caller issued them.
///
/// Each call the app makes runs as its own task, and tasks don't start in
/// spawn order — so "document changed" could reach the server after the
/// completion request that depended on it, or two edits could swap. A caller
/// takes a `Ticket` synchronously (that fixes its place in line), runs its
/// task under `with_ticket`, and the first message that task sends waits for
/// every earlier ticket to have been sent (or dropped unused).
struct SendGate {
    next_ticket: std::sync::atomic::AtomicU64,
    state: std::sync::Mutex<GateState>,
    advanced: tokio::sync::Notify,
}

struct GateState {
    /// Lowest ticket that has not been used yet.
    frontier: u64,
    /// Tickets above the frontier that are already used.
    done: std::collections::BTreeSet<u64>,
}

impl SendGate {
    fn new() -> Self {
        Self {
            next_ticket: std::sync::atomic::AtomicU64::new(0),
            state: std::sync::Mutex::new(GateState { frontier: 0, done: Default::default() }),
            advanced: tokio::sync::Notify::new(),
        }
    }

    fn finish(&self, n: u64) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.done.insert(n);
        loop {
            let frontier = st.frontier;
            if !st.done.remove(&frontier) {
                break;
            }
            st.frontier += 1;
        }
        drop(st);
        self.advanced.notify_waiters();
    }

    /// Wait until every ticket before `n` has been used.
    async fn turn(&self, n: u64) {
        loop {
            let waiting = self.advanced.notified();
            tokio::pin!(waiting);
            // Register before checking, so an advance in between isn't lost.
            waiting.as_mut().enable();
            if self.state.lock().unwrap_or_else(|e| e.into_inner()).frontier >= n {
                return;
            }
            waiting.await;
        }
    }
}

/// A place in the outgoing order (see `LspClient::ticket`).
pub struct Ticket(Arc<TicketInner>);

struct TicketInner {
    n: u64,
    gate: Arc<SendGate>,
    used: AtomicBool,
}

impl TicketInner {
    /// Wait for this ticket's turn, once. Later sends from the same task go
    /// straight through.
    async fn turn(&self) {
        if !self.used.load(Ordering::Acquire) {
            self.gate.turn(self.n).await;
        }
    }

    fn done(&self) {
        if !self.used.swap(true, Ordering::AcqRel) {
            self.gate.finish(self.n);
        }
    }
}

impl Drop for TicketInner {
    fn drop(&mut self) {
        // A task that ended without sending anything must not hold up the
        // ones behind it.
        self.done();
    }
}

tokio::task_local! {
    static TICKET: Arc<TicketInner>;
}

/// Run `fut` holding `ticket`: its first message to the server is sent in
/// ticket order.
pub async fn with_ticket<F: std::future::Future>(ticket: Ticket, fut: F) -> F::Output {
    TICKET.scope(ticket.0, fut).await
}

/// `settings[a][b]…` for a dotted `section` (`"css.lint"`); the whole
/// object for an empty one. `Null` when absent.
pub fn settings_section(settings: &Value, section: &str) -> Value {
    if section.is_empty() {
        return settings.clone();
    }
    let mut v = settings;
    for part in section.split('.') {
        match v.get(part) {
            Some(x) => v = x,
            None => return Value::Null,
        }
    }
    v.clone()
}

/// The reply to a request the server sent us.
fn server_request_reply(id: &Value, method: &str, params: &Value, settings: &Value) -> Value {
    let result = match method {
        // One settings value per requested section, from the settings the
        // IDE gave this server (`null` = "use your defaults").
        "workspace/configuration" => {
            let items = params.get("items").and_then(Value::as_array).cloned().unwrap_or_default();
            if items.is_empty() {
                Some(Value::Array(vec![Value::Null]))
            } else {
                Some(Value::Array(
                    items
                        .iter()
                        .map(|it| settings_section(settings, it.get("section").and_then(Value::as_str).unwrap_or("")))
                        .collect(),
                ))
            }
        }
        // Server-specific requests that only want an acknowledgement
        // (ESLint's `eslint/noLibrary`, `eslint/probeFailed`…).
        m if m.starts_with("eslint/") => Some(serde_json::json!({})),
        "client/registerCapability"
        | "client/unregisterCapability"
        | "window/workDoneProgress/create"
        | "window/showMessageRequest"
        | "workspace/workspaceFolders"
        | "workspace/inlayHint/refresh"
        | "workspace/semanticTokens/refresh"
        | "workspace/codeLens/refresh"
        | "workspace/diagnostic/refresh" => Some(Value::Null),
        "workspace/applyEdit" => Some(serde_json::json!({ "applied": false })),
        "window/showDocument" => Some(serde_json::json!({ "success": false })),
        _ => None,
    };
    match result {
        Some(result) => serde_json::json!({ "jsonrpc": "2.0", "id": id, "result": result }),
        None => serde_json::json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": -32601, "message": format!("method not supported: {method}") }
        }),
    }
}

/// What this client can do, as sent in `initialize`. Only what the app
/// really handles is claimed: servers change behaviour on these (Tailwind
/// and ESLint stay silent for features a client doesn't announce, and
/// TypeScript only sends auto-import edits to clients that resolve items).
pub fn client_capabilities() -> Value {
    let markup = serde_json::json!(["markdown", "plaintext"]);
    serde_json::json!({
        "general": { "positionEncodings": ["utf-16"] },
        "window": { "workDoneProgress": true, "showMessage": {}, "showDocument": { "support": false } },
        "workspace": {
            "workspaceFolders": true,
            "configuration": true,
            "applyEdit": true,
            "workspaceEdit": { "documentChanges": true, "failureHandling": "abort" },
            "didChangeConfiguration": { "dynamicRegistration": false },
            "executeCommand": { "dynamicRegistration": false },
            "symbol": { "dynamicRegistration": false },
            // Renaming a file in the explorer asks the servers for the
            // import updates first (`willRenameFiles`), then tells them.
            "fileOperations": { "dynamicRegistration": false, "willRename": true, "didRename": true },
            "inlayHint": { "refreshSupport": false },
            // Pull-model servers (the native TypeScript server, ESLint) ask
            // for diagnostics to be pulled again after a config change.
            "diagnostics": { "refreshSupport": true },
        },
        "textDocument": {
            "synchronization": { "dynamicRegistration": false, "didSave": true, "willSave": false, "willSaveWaitUntil": false },
            "completion": {
                "dynamicRegistration": false,
                "contextSupport": true,
                "completionItem": {
                    "snippetSupport": true,
                    "documentationFormat": markup,
                    "deprecatedSupport": true,
                    "insertReplaceSupport": true,
                    "labelDetailsSupport": true,
                    "resolveSupport": { "properties": ["documentation", "detail", "additionalTextEdits"] },
                    "insertTextModeSupport": { "valueSet": [1] },
                },
                "completionItemKind": { "valueSet": (1..=25).collect::<Vec<u32>>() },
            },
            "hover": { "dynamicRegistration": false, "contentFormat": markup },
            "definition": { "dynamicRegistration": false, "linkSupport": true },
            "typeDefinition": { "dynamicRegistration": false, "linkSupport": true },
            "implementation": { "dynamicRegistration": false, "linkSupport": true },
            "declaration": { "dynamicRegistration": false, "linkSupport": true },
            "documentHighlight": { "dynamicRegistration": false },
            "references": { "dynamicRegistration": false },
            "rename": { "dynamicRegistration": false, "prepareSupport": true },
            "publishDiagnostics": {
                "relatedInformation": true,
                "tagSupport": { "valueSet": [1, 2] },
                "codeDescriptionSupport": true,
                "dataSupport": true,
            },
            "signatureHelp": {
                "dynamicRegistration": false,
                "signatureInformation": {
                    "documentationFormat": markup,
                    "parameterInformation": { "labelOffsetSupport": true },
                    "activeParameterSupport": true,
                },
            },
            "codeAction": {
                "dynamicRegistration": false,
                "isPreferredSupport": true,
                "dataSupport": true,
                "resolveSupport": { "properties": ["edit"] },
                "codeActionLiteralSupport": {
                    "codeActionKind": { "valueSet": ["", "quickfix", "refactor", "refactor.extract", "refactor.inline", "refactor.rewrite", "source", "source.organizeImports", "source.fixAll"] },
                },
            },
            "documentSymbol": { "dynamicRegistration": false, "hierarchicalDocumentSymbolSupport": true },
            "callHierarchy": { "dynamicRegistration": false },
            "foldingRange": { "dynamicRegistration": false, "lineFoldingOnly": true },
            "formatting": { "dynamicRegistration": false },
            "inlayHint": { "dynamicRegistration": false },
            "colorProvider": { "dynamicRegistration": false },
        },
    })
}

/// An LSP client that communicates with a language server over JSON-RPC/stdio.
pub struct LspClient {
    server_name: String,
    language_id: String,
    child: Mutex<Option<Child>>,
    stdin: Arc<Mutex<Option<tokio::process::ChildStdin>>>,
    next_id: AtomicI64,
    pending: Arc<Mutex<HashMap<i64, oneshot::Sender<Value>>>>,
    notification_handler: Arc<Mutex<Option<NotificationHandler>>>,
    /// Server's workspace root, set in `spawn_and_dispatch` and read by
    /// `initialize` to populate the LSP initialize request.
    root_uri: OnceLock<String>,
    initialized: AtomicBool,
    /// Track spawned tasks so we can abort on shutdown.
    tasks: Mutex<Vec<JoinHandle<()>>>,
    gate: Arc<SendGate>,
    /// What `workspace/configuration` answers and
    /// `workspace/didChangeConfiguration` sends.
    settings: Arc<std::sync::Mutex<Value>>,
    request_handler: Arc<std::sync::Mutex<Option<RequestHandler>>>,
    /// `capabilities` from the `initialize` result.
    capabilities: Arc<std::sync::RwLock<Value>>,
    /// Methods the server registered dynamically
    /// (`client/registerCapability`), with their options.
    registrations: Arc<std::sync::RwLock<HashMap<String, Value>>>,
    /// Set when the server process ends (crash or exit).
    exited: Arc<AtomicBool>,
    /// Workspace folders (`{uri, name}`): the opened folder, then the
    /// sub-projects added as their files open (monorepos).
    folders: Arc<std::sync::Mutex<Vec<Value>>>,
    /// The server process (0 until spawned), for the Resource Meter.
    pid: AtomicU32,
    /// When a message last went to or came from the server (`io_clock`
    /// milliseconds): how long it has been idle.
    last_io: Arc<AtomicU64>,
}

/// Milliseconds since the first call (a monotonic clock for `last_io`).
fn io_clock() -> u64 {
    static START: OnceLock<std::time::Instant> = OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64
}

impl LspClient {
    pub fn new(server_name: &str, language_id: &str) -> Self {
        Self {
            server_name: server_name.to_string(),
            language_id: language_id.to_string(),
            child: Mutex::new(None),
            stdin: Arc::new(Mutex::new(None)),
            next_id: AtomicI64::new(1),
            pending: Arc::new(Mutex::new(HashMap::new())),
            notification_handler: Arc::new(Mutex::new(None)),
            root_uri: OnceLock::new(),
            initialized: AtomicBool::new(false),
            tasks: Mutex::new(Vec::new()),
            gate: Arc::new(SendGate::new()),
            settings: Arc::new(std::sync::Mutex::new(Value::Null)),
            request_handler: Arc::new(std::sync::Mutex::new(None)),
            capabilities: Arc::new(std::sync::RwLock::new(Value::Null)),
            registrations: Arc::new(std::sync::RwLock::new(HashMap::new())),
            exited: Arc::new(AtomicBool::new(false)),
            folders: Arc::new(std::sync::Mutex::new(Vec::new())),
            pid: AtomicU32::new(0),
            last_io: Arc::new(AtomicU64::new(io_clock())),
        }
    }

    /// The server's process id, once it was spawned.
    pub fn pid(&self) -> Option<u32> {
        Some(self.pid.load(Ordering::Acquire)).filter(|&p| p != 0)
    }

    /// How long since anything was sent to or received from the server.
    pub fn idle_for(&self) -> Duration {
        Duration::from_millis(io_clock().saturating_sub(self.last_io.load(Ordering::Acquire)))
    }

    /// Requests sent and not answered yet (a busy lock counts as one).
    pub fn in_flight(&self) -> usize {
        self.pending.try_lock().map(|p| p.len()).unwrap_or(1)
    }

    /// Add a workspace folder (a sub-project's root) and tell the server.
    /// Returns false when it was already known.
    pub async fn add_workspace_folder(&self, uri: &str, name: &str) -> Result<bool> {
        {
            let mut f = self.folders.lock().unwrap_or_else(|e| e.into_inner());
            if f.iter().any(|v| v["uri"] == uri) {
                return Ok(false);
            }
            f.push(serde_json::json!({ "uri": uri, "name": name }));
        }
        self.send_notification("workspace/didChangeWorkspaceFolders", serde_json::json!({
            "event": { "added": [{ "uri": uri, "name": name }], "removed": [] }
        })).await?;
        Ok(true)
    }

    /// Whether the server takes more workspace folders after start.
    pub fn supports_workspace_folders(&self) -> bool {
        let caps = self.capabilities.read().unwrap_or_else(|e| e.into_inner());
        let wf = &caps["workspace"]["workspaceFolders"];
        wf["supported"].as_bool().unwrap_or(false) && !wf["changeNotifications"].is_null() && wf["changeNotifications"] != Value::Bool(false)
    }

    /// Settings this server reads with `workspace/configuration`.
    pub fn set_settings(&self, settings: Value) {
        *self.settings.lock().unwrap_or_else(|e| e.into_inner()) = settings;
    }

    pub fn settings(&self) -> Value {
        self.settings.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Push the current settings (`workspace/didChangeConfiguration`). Some
    /// servers (JSON, TypeScript) only read settings this way.
    pub async fn did_change_configuration(&self) -> Result<()> {
        let settings = self.settings();
        self.send_notification("workspace/didChangeConfiguration", serde_json::json!({ "settings": settings })).await
    }

    pub fn set_request_handler(&self, handler: RequestHandler) {
        *self.request_handler.lock().unwrap_or_else(|e| e.into_inner()) = Some(handler);
    }

    /// The server's `capabilities` (from `initialize`).
    pub fn capabilities(&self) -> Value {
        self.capabilities.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Whether the server provides `method` (`textDocument/completion`…),
    /// statically or through a dynamic registration.
    pub fn supports(&self, method: &str) -> bool {
        if self.registrations.read().unwrap_or_else(|e| e.into_inner()).contains_key(method) {
            return true;
        }
        let key = match method {
            "textDocument/completion" => "completionProvider",
            "textDocument/hover" => "hoverProvider",
            "textDocument/definition" => "definitionProvider",
            "textDocument/typeDefinition" => "typeDefinitionProvider",
            "textDocument/implementation" => "implementationProvider",
            "textDocument/references" => "referencesProvider",
            "textDocument/rename" => "renameProvider",
            "textDocument/codeAction" => "codeActionProvider",
            "textDocument/signatureHelp" => "signatureHelpProvider",
            "textDocument/documentSymbol" => "documentSymbolProvider",
            "textDocument/formatting" => "documentFormattingProvider",
            "textDocument/rangeFormatting" => "documentRangeFormattingProvider",
            "textDocument/inlayHint" => "inlayHintProvider",
            "textDocument/documentColor" => "colorProvider",
            "textDocument/linkedEditingRange" => "linkedEditingRangeProvider",
            "textDocument/documentHighlight" => "documentHighlightProvider",
            "textDocument/prepareCallHierarchy" => "callHierarchyProvider",
            "textDocument/foldingRange" => "foldingRangeProvider",
            "textDocument/codeLens" => "codeLensProvider",
            "workspace/executeCommand" => "executeCommandProvider",
            "completionItem/resolve" => return self.capability("/completionProvider/resolveProvider").and_then(|v| v.as_bool()).unwrap_or(false),
            "codeAction/resolve" => return self.capability("/codeActionProvider/resolveProvider").and_then(|v| v.as_bool()).unwrap_or(false),
            _ => return false,
        };
        // Read in place: this runs on every keystroke and frame tick, and
        // a server's capabilities are a large tree (rust-analyzer's).
        let caps = self.capabilities.read().unwrap_or_else(|e| e.into_inner());
        match caps.get(key) {
            Some(Value::Bool(b)) => *b,
            Some(Value::Null) | None => false,
            Some(_) => true,
        }
    }

    /// One value of the capabilities (`/diagnosticProvider`), copied alone.
    pub fn capability(&self, pointer: &str) -> Option<Value> {
        self.capabilities.read().unwrap_or_else(|e| e.into_inner()).pointer(pointer).cloned()
    }

    /// Options of a dynamic registration of `method`, if there is one.
    pub fn registration(&self, method: &str) -> Option<Value> {
        self.registrations.read().unwrap_or_else(|e| e.into_inner()).get(method).cloned()
    }

    /// Characters that should open completion (`.`, `"`, `-`…), from the
    /// server's capabilities and dynamic registrations.
    pub fn completion_triggers(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        let mut add = |v: Option<&Value>| {
            for t in v.and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str) {
                if !out.iter().any(|o| o == t) {
                    out.push(t.to_string());
                }
            }
        };
        add(self.capabilities().pointer("/completionProvider/triggerCharacters"));
        if let Some(r) = self.registrations.read().unwrap_or_else(|e| e.into_inner()).get("textDocument/completion") {
            add(r.get("triggerCharacters"));
        }
        out
    }

    /// Whether the server process has ended.
    pub fn has_exited(&self) -> bool {
        self.exited.load(Ordering::Acquire)
    }

    /// Reserve the next place in the outgoing message order. Call this on
    /// the thread that decides the order, then run the work under
    /// `with_ticket`.
    pub fn ticket(&self) -> Ticket {
        let n = self.gate.next_ticket.fetch_add(1, Ordering::SeqCst);
        Ticket(Arc::new(TicketInner { n, gate: self.gate.clone(), used: AtomicBool::new(false) }))
    }

    /// Write one message, in ticket order when the current task holds one.
    async fn write_message(&self, msg: &Value) -> Result<()> {
        // The task's ticket, if it runs under `with_ticket`.
        let ticket = TICKET.try_with(|t| t.clone()).ok();
        if let Some(t) = &ticket {
            t.turn().await;
        }
        let result = {
            let mut stdin = self.stdin.lock().await;
            match stdin.as_mut() {
                Some(stdin) => crate::transport::send_message(stdin, msg).await,
                None => Err(anyhow::anyhow!("LSP server not started")),
            }
        };
        self.last_io.store(io_clock(), Ordering::Release);
        if let Some(t) = &ticket {
            t.done();
        }
        result
    }

    pub fn server_name(&self) -> &str {
        &self.server_name
    }

    pub fn language_id(&self) -> &str {
        &self.language_id
    }

    pub async fn is_initialized(&self) -> bool {
        self.initialized.load(Ordering::Acquire)
    }

    /// Set a handler for server notifications (diagnostics, log messages, etc.)
    pub async fn set_notification_handler(&self, handler: NotificationHandler) {
        *self.notification_handler.lock().await = Some(handler);
    }

    /// Spawn the server process and start the message dispatcher, without
    /// sending `initialize`. Used by clients that need to send a custom
    /// `initialize` (e.g. Copilot with `editorInfo`/`editorPluginInfo`).
    pub async fn spawn_and_dispatch(
        &self,
        command: &str,
        args: &[String],
        workspace_root: Option<&str>,
    ) -> Result<()> {
        self.spawn_with_env(command, args, workspace_root, &[]).await
    }

    async fn spawn_with_env(
        &self,
        command: &str,
        args: &[String],
        workspace_root: Option<&str>,
        env: &[(String, String)],
    ) -> Result<()> {
        info!("Spawning LSP server '{}': {} {:?}", self.server_name, command, args);

        let mut cmd = Command::new(command);
        cmd.envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())));
        cmd.args(args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        // Servers resolve project files (tsconfig, node_modules, pyproject…)
        // relative to where they run.
        if let Some(root) = workspace_root.filter(|r| std::path::Path::new(r).is_dir()) {
            cmd.current_dir(root);
        }
        let mut child = cmd
            .spawn()
            .with_context(|| format!("Failed to spawn LSP server: {}", command))?;

        let stdout = child.stdout.take().context("No stdout from LSP server")?;
        let stdin = child.stdin.take().context("No stdin from LSP server")?;
        // Drain stderr. Left unread, a server that logs a lot fills the pipe
        // and then blocks forever on its next write.
        if let Some(stderr) = child.stderr.take() {
            let name = self.server_name.clone();
            tokio::spawn(async move {
                use tokio::io::AsyncBufReadExt;
                let mut lines = tokio::io::BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    tracing::debug!("[{name}] {line}");
                }
            });
        }

        self.pid.store(child.id().unwrap_or(0), Ordering::Release);
        *self.child.lock().await = Some(child);
        *self.stdin.lock().await = Some(stdin);

        if let Some(root) = workspace_root {
            if let Ok(root_url) = Url::from_file_path(root) {
                let _ = self.root_uri.set(root_url.to_string());
            }
        }

        let pending = self.pending.clone();
        let notif_handler = self.notification_handler.clone();
        let stdin_for_replies = self.stdin.clone();
        let settings = self.settings.clone();
        let folders = self.folders.clone();
        let req_handler = self.request_handler.clone();
        let registrations = self.registrations.clone();
        let (msg_tx, mut msg_rx) = mpsc::channel::<Value>(CHANNEL_CAPACITY);
        let last_io = self.last_io.clone();

        let exited = self.exited.clone();
        let exit_handler = self.notification_handler.clone();
        let pending_on_exit = self.pending.clone();
        let reader_task = tokio::spawn(async move {
            crate::transport::read_messages(stdout, msg_tx).await;
            // stdout closed: the server is gone. Fail what is waiting on it
            // now rather than after the request timeout, and tell the app.
            exited.store(true, Ordering::Release);
            pending_on_exit.lock().await.clear();
            let handler = exit_handler.lock().await.clone();
            if let Some(h) = handler {
                h("$/ide2/exited".to_string(), Value::Null);
            }
        });

        let dispatcher_task = tokio::spawn(async move {
            while let Some(msg) = msg_rx.recv().await {
                last_io.store(io_clock(), Ordering::Release);
                if let Some(id) = msg.get("id").and_then(|v| v.as_i64()) {
                    if msg.get("method").is_none() {
                        let mut pending = pending.lock().await;
                        if let Some(tx) = pending.remove(&id) {
                            let _ = tx.send(msg);
                        }
                        continue;
                    }
                }

                if let Some(method) = msg.get("method").and_then(|m| m.as_str()) {
                    let method_owned = method.to_string();
                    let params = msg.get("params").cloned().unwrap_or(Value::Null);
                    // A request from the server (it has an id): it waits for
                    // an answer. Unanswered, servers stall — tsserver holds
                    // back diagnostics until `workspace/configuration`
                    // returns, and progress never starts without a reply to
                    // `window/workDoneProgress/create`.
                    if let Some(id) = msg.get("id").filter(|id| !id.is_null()) {
                        if method == "client/registerCapability" || method == "client/unregisterCapability" {
                            let mut regs = registrations.write().unwrap_or_else(|e| e.into_inner());
                            let list = params.get("registrations").or_else(|| params.get("unregisterations"));
                            for r in list.and_then(Value::as_array).into_iter().flatten() {
                                let Some(m) = r.get("method").and_then(Value::as_str) else { continue };
                                if method == "client/registerCapability" {
                                    regs.insert(m.to_string(), r.get("registerOptions").cloned().unwrap_or(Value::Null));
                                } else {
                                    regs.remove(m);
                                }
                            }
                        }
                        let custom = req_handler.lock().unwrap_or_else(|e| e.into_inner()).clone().and_then(|h| h(method, &params));
                        match custom {
                            Some(rx) => {
                                // Answered later (the app applies an edit
                                // first); don't hold up other messages.
                                let id = id.clone();
                                let stdin = stdin_for_replies.clone();
                                tokio::spawn(async move {
                                    let result = rx.await.unwrap_or(Value::Null);
                                    let reply = serde_json::json!({ "jsonrpc": "2.0", "id": id, "result": result });
                                    let mut stdin = stdin.lock().await;
                                    if let Some(stdin) = stdin.as_mut() {
                                        let _ = crate::transport::send_message(stdin, &reply).await;
                                    }
                                });
                            }
                            None => {
                                let settings = settings.lock().unwrap_or_else(|e| e.into_inner()).clone();
                                let reply = if method == "workspace/workspaceFolders" {
                                    let f = folders.lock().unwrap_or_else(|e| e.into_inner()).clone();
                                    serde_json::json!({ "jsonrpc": "2.0", "id": id, "result": f })
                                } else {
                                    server_request_reply(id, method, &params, &settings)
                                };
                                let mut stdin = stdin_for_replies.lock().await;
                                if let Some(stdin) = stdin.as_mut() {
                                    let _ = crate::transport::send_message(stdin, &reply).await;
                                }
                            }
                        }
                    }
                    let handler = notif_handler.lock().await.clone();
                    if let Some(h) = handler {
                        h(method_owned, params);
                    }
                }
            }
        });

        {
            let mut tasks = self.tasks.lock().await;
            tasks.push(reader_task);
            tasks.push(dispatcher_task);
        }

        Ok(())
    }

    /// Send `initialize` with a caller-supplied params value, then `initialized`.
    /// Pair with `spawn_and_dispatch` when the server expects custom
    /// `initializationOptions`.
    pub async fn initialize_with_params(&self, params: Value) -> Result<Value> {
        let result = self.send_request("initialize", params).await?;
        if let Some(caps) = result.get("capabilities") {
            *self.capabilities.write().unwrap_or_else(|e| e.into_inner()) = caps.clone();
        }
        self.send_notification("initialized", serde_json::json!({})).await?;
        self.initialized.store(true, Ordering::Release);
        Ok(result)
    }

    /// Start the language server process and perform the initialize handshake.
    pub async fn start(&self, command: &str, args: &[String], workspace_root: &str) -> Result<()> {
        self.start_with(command, args, workspace_root, None, &[]).await
    }

    /// `start` with `initializationOptions` and extra environment variables
    /// for the server process.
    pub async fn start_with(
        &self,
        command: &str,
        args: &[String],
        workspace_root: &str,
        init_options: Option<Value>,
        env: &[(String, String)],
    ) -> Result<()> {
        self.spawn_with_env(command, args, Some(workspace_root), env).await?;

        let root_uri = self.root_uri.get().cloned()
            .ok_or_else(|| anyhow::anyhow!("Failed to derive workspace root URI"))?;

        // typescript-language-server (and most modern servers) treats
        // workspaceFolders as authoritative for project registration. Without
        // it, tsserver creates an "inferred project" that doesn't see the
        // workspace's node_modules, producing "Cannot find module 'react'" on
        // every import. rootUri alone is deprecated.
        let folder_uri = Uri::from_str(&root_uri)
            .map_err(|e| anyhow::anyhow!("Invalid URI: {}", e))?;
        let folder_name = std::path::Path::new(workspace_root)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("workspace")
            .to_string();

        let init_params = serde_json::json!({
            "processId": std::process::id(),
            "clientInfo": { "name": "ide2", "version": env!("CARGO_PKG_VERSION") },
            "rootUri": folder_uri.as_str(),
            "rootPath": workspace_root,
            "workspaceFolders": [{ "uri": folder_uri.as_str(), "name": folder_name.clone() }],
            "initializationOptions": init_options.unwrap_or(Value::Null),
            "capabilities": client_capabilities(),
        });

        *self.folders.lock().unwrap_or_else(|e| e.into_inner()) = vec![serde_json::json!({ "uri": folder_uri.as_str(), "name": folder_name })];
        let _result = self.initialize_with_params(init_params).await?;
        // No one reads server capabilities today — when capability gating is
        // needed, deserialize InitializeResult here and store the fields the
        // callers actually need.
        info!("LSP server '{}' initialized successfully", self.server_name);
        Ok(())
    }

    /// Send a JSON-RPC request and wait for the response (with timeout).
    pub async fn send_request(&self, method: &str, params: Value) -> Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let msg = crate::transport::make_request(id, method, params);

        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(id, tx);

        if let Err(e) = self.write_message(&msg).await {
            self.pending.lock().await.remove(&id);
            return Err(e);
        }
        // Written (and the stdin lock released) before awaiting the response.

        let response = match tokio::time::timeout(REQUEST_TIMEOUT, rx).await {
            Ok(Ok(resp)) => resp,
            Ok(Err(_)) => {
                self.pending.lock().await.remove(&id);
                bail!("LSP response channel closed for request {}", id);
            }
            Err(_) => {
                self.pending.lock().await.remove(&id);
                bail!("LSP request '{}' timed out after {}s", method, REQUEST_TIMEOUT.as_secs());
            }
        };

        if let Some(error) = response.get("error") {
            bail!("LSP error: {}", error);
        }

        Ok(response.get("result").cloned().unwrap_or(Value::Null))
    }

    /// Send a JSON-RPC notification (no response expected).
    pub async fn send_notification(&self, method: &str, params: Value) -> Result<()> {
        let msg = crate::transport::make_notification(method, params);
        self.write_message(&msg).await
    }

    // ---- High-level LSP operations ----

    // Method-name constants. Centralized so typos surface at compile time and
    // grep-for-method works without quoting.
    const M_DID_OPEN: &'static str = "textDocument/didOpen";
    const M_DID_CHANGE: &'static str = "textDocument/didChange";
    const M_DID_CLOSE: &'static str = "textDocument/didClose";
    const M_DID_SAVE: &'static str = "textDocument/didSave";
    const M_COMPLETION: &'static str = "textDocument/completion";
    const M_HOVER: &'static str = "textDocument/hover";
    const M_DEFINITION: &'static str = "textDocument/definition";
    const M_REFERENCES: &'static str = "textDocument/references";
    const M_RENAME: &'static str = "textDocument/rename";
    const M_CODE_ACTION: &'static str = "textDocument/codeAction";
    const M_SIGNATURE_HELP: &'static str = "textDocument/signatureHelp";
    const M_DOCUMENT_SYMBOL: &'static str = "textDocument/documentSymbol";
    const M_FORMATTING: &'static str = "textDocument/formatting";

    /// `{ position: { line, character } }`
    fn pos(line: u32, character: u32) -> Value {
        serde_json::json!({ "line": line, "character": character })
    }

    /// `{ textDocument: { uri }, position: { line, character } }` — the shape
    /// shared by completion / hover / definition / references / rename /
    /// signatureHelp.
    fn text_doc_pos(uri: &str, line: u32, character: u32) -> Value {
        serde_json::json!({
            "textDocument": { "uri": uri },
            "position": Self::pos(line, character),
        })
    }

    pub async fn did_open(&self, uri: &str, language_id: &str, version: i32, text: &str) -> Result<()> {
        self.send_notification(Self::M_DID_OPEN, serde_json::json!({
            "textDocument": {
                "uri": uri,
                "languageId": language_id,
                "version": version,
                "text": text
            }
        })).await
    }

    pub async fn did_change(&self, uri: &str, version: i32, text: &str) -> Result<()> {
        self.send_notification(Self::M_DID_CHANGE, serde_json::json!({
            "textDocument": { "uri": uri, "version": version },
            "contentChanges": [{ "text": text }]
        })).await
    }

    /// One ranged change (`TextDocumentSyncKind.Incremental`): positions
    /// are (line, UTF-16 column) in the document before the change.
    pub async fn did_change_range(&self, uri: &str, version: i32, start: (u32, u32), end: (u32, u32), text: &str) -> Result<()> {
        self.send_notification(Self::M_DID_CHANGE, serde_json::json!({
            "textDocument": { "uri": uri, "version": version },
            "contentChanges": [{
                "range": {
                    "start": { "line": start.0, "character": start.1 },
                    "end": { "line": end.0, "character": end.1 }
                },
                "text": text
            }]
        })).await
    }

    /// Whether the server takes ranged `didChange`s (sync kind 2) rather
    /// than the whole text each time.
    pub fn incremental_sync(&self) -> bool {
        let caps = self.capabilities.read().unwrap_or_else(|e| e.into_inner());
        let kind = match caps.get("textDocumentSync") {
            Some(Value::Number(n)) => n.as_u64(),
            Some(v) => v.get("change").and_then(Value::as_u64),
            None => None,
        };
        kind == Some(2)
    }

    pub async fn did_close(&self, uri: &str) -> Result<()> {
        self.send_notification(Self::M_DID_CLOSE, serde_json::json!({
            "textDocument": { "uri": uri }
        })).await
    }

    pub async fn did_save(&self, uri: &str, text: &str) -> Result<()> {
        self.send_notification(Self::M_DID_SAVE, serde_json::json!({
            "textDocument": { "uri": uri },
            "text": text
        })).await
    }

    pub async fn completion(&self, uri: &str, line: u32, character: u32) -> Result<Value> {
        self.send_request(Self::M_COMPLETION, Self::text_doc_pos(uri, line, character)).await
    }

    pub async fn hover(&self, uri: &str, line: u32, character: u32) -> Result<Value> {
        self.send_request(Self::M_HOVER, Self::text_doc_pos(uri, line, character)).await
    }

    pub async fn goto_definition(&self, uri: &str, line: u32, character: u32) -> Result<Value> {
        self.send_request(Self::M_DEFINITION, Self::text_doc_pos(uri, line, character)).await
    }

    pub async fn references(&self, uri: &str, line: u32, character: u32) -> Result<Value> {
        let mut params = Self::text_doc_pos(uri, line, character);
        params["context"] = serde_json::json!({ "includeDeclaration": true });
        self.send_request(Self::M_REFERENCES, params).await
    }

    pub async fn rename(&self, uri: &str, line: u32, character: u32, new_name: &str) -> Result<Value> {
        let mut params = Self::text_doc_pos(uri, line, character);
        params["newName"] = serde_json::json!(new_name);
        self.send_request(Self::M_RENAME, params).await
    }

    pub async fn code_action(&self, uri: &str, start_line: u32, start_char: u32, end_line: u32, end_char: u32, diagnostics: Value) -> Result<Value> {
        self.send_request(Self::M_CODE_ACTION, serde_json::json!({
            "textDocument": { "uri": uri },
            "range": {
                "start": Self::pos(start_line, start_char),
                "end": Self::pos(end_line, end_char),
            },
            "context": { "diagnostics": diagnostics }
        })).await
    }

    /// `code_action` asked on the editor's own initiative (`triggerKind`
    /// Automatic, as VS Code asks for its lightbulb): servers leave out the
    /// actions they offer only when asked (TypeScript's "Move to a new file"
    /// on any line).
    pub async fn code_action_auto(&self, uri: &str, start_line: u32, start_char: u32, end_line: u32, end_char: u32, diagnostics: Value) -> Result<Value> {
        self.send_request(Self::M_CODE_ACTION, serde_json::json!({
            "textDocument": { "uri": uri },
            "range": {
                "start": Self::pos(start_line, start_char),
                "end": Self::pos(end_line, end_char),
            },
            "context": { "diagnostics": diagnostics, "triggerKind": 2 }
        })).await
    }

    /// Inlay hints (inferred types, parameter names…) for a line range.
    pub async fn inlay_hints(&self, uri: &str, start_line: u32, end_line: u32, end_character: u32) -> Result<Value> {
        self.send_request("textDocument/inlayHint", serde_json::json!({
            "textDocument": { "uri": uri },
            "range": {
                "start": Self::pos(start_line, 0),
                "end": Self::pos(end_line, end_character),
            },
        })).await
    }

    pub async fn signature_help(&self, uri: &str, line: u32, character: u32) -> Result<Value> {
        self.send_request(Self::M_SIGNATURE_HELP, Self::text_doc_pos(uri, line, character)).await
    }

    pub async fn document_symbol(&self, uri: &str) -> Result<Value> {
        self.send_request(Self::M_DOCUMENT_SYMBOL, serde_json::json!({
            "textDocument": { "uri": uri }
        })).await
    }

    pub async fn formatting(&self, uri: &str, tab_size: u32, insert_spaces: bool) -> Result<Value> {
        self.send_request(Self::M_FORMATTING, serde_json::json!({
            "textDocument": { "uri": uri },
            "options": { "tabSize": tab_size, "insertSpaces": insert_spaces }
        })).await
    }

    /// `workspace/executeCommand`.
    pub async fn execute_command(&self, command: &str, arguments: Value) -> Result<Value> {
        self.send_request("workspace/executeCommand", serde_json::json!({ "command": command, "arguments": arguments })).await
    }

    /// `textDocument/codeAction` restricted to `only` kinds
    /// (`source.organizeImports`, `source.fixAll.eslint`) for the whole range.
    pub async fn code_action_only(&self, uri: &str, end_line: u32, end_char: u32, only: &[&str], diagnostics: Value) -> Result<Value> {
        self.send_request(Self::M_CODE_ACTION, serde_json::json!({
            "textDocument": { "uri": uri },
            "range": { "start": Self::pos(0, 0), "end": Self::pos(end_line, end_char) },
            "context": { "diagnostics": diagnostics, "only": only, "triggerKind": 1 }
        })).await
    }

    /// Colours written in the document (`#fff`, `rgb()`, `bg-red-500`).
    pub async fn document_color(&self, uri: &str) -> Result<Value> {
        self.send_request("textDocument/documentColor", serde_json::json!({ "textDocument": { "uri": uri } })).await
    }

    /// Shutdown the language server gracefully.
    pub async fn shutdown(&self) -> Result<()> {
        let was_initialized = self.initialized.swap(false, Ordering::AcqRel);

        if was_initialized {
            let _ = self.send_request("shutdown", Value::Null).await;
            let _ = self.send_notification("exit", Value::Null).await;
        }

        // Abort all spawned tasks
        {
            let mut tasks = self.tasks.lock().await;
            for handle in tasks.drain(..) {
                handle.abort();
            }
        }

        // Clear pending requests
        {
            let mut pending = self.pending.lock().await;
            pending.clear();
        }

        // Kill the child process
        {
            let mut child = self.child.lock().await;
            if let Some(ref mut c) = *child {
                let _ = c.kill().await;
            }
            *child = None;
        }
        *self.stdin.lock().await = None;

        info!("LSP server '{}' shut down", self.server_name);
        Ok(())
    }
}
