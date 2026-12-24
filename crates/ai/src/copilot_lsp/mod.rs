//! GitHub Copilot integration via the official `@github/copilot-language-server`
//! binary. Owns the process lifecycle, wraps typed requests, and streams
//! `didChangeStatus` notifications to the outer app via a user-supplied handler.
//!
//! Philosophy: this module *is* the protocol client. It does not render UI,
//! keep track of Monaco models, or emit Tauri events — that lives in
//! `src-tauri/src/commands/copilot_lsp.rs`. Keep this file transport-pure.

pub mod cache;

use anyhow::{Context, Result, bail};
use ide_lsp_client::LspClient;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::RwLock;

pub use cache::{SuggestionCache, CachedSuggestion};

// ---- Editor identification sent with `initialize` ----

const EDITOR_NAME: &str = "IDE2";
const EDITOR_VERSION: &str = env!("CARGO_PKG_VERSION");
const PLUGIN_NAME: &str = "ide2-copilot";
const PLUGIN_VERSION: &str = env!("CARGO_PKG_VERSION");

// ---- Protocol types ----

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SignInInitiateResponse {
    /// If already signed in, server returns `status == "AlreadySignedIn"` and
    /// omits the device-flow fields.
    pub status: String,
    #[serde(default)]
    pub user: Option<String>,
    #[serde(default)]
    pub user_code: Option<String>,
    #[serde(default)]
    pub verification_uri: Option<String>,
    #[serde(default)]
    pub expires_in: Option<u64>,
    #[serde(default)]
    pub interval: Option<u64>,
    #[serde(default)]
    pub command: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckStatusResponse {
    /// One of "OK" (authorized), "NotAuthorized" (no subscription),
    /// "NotSignedIn", or rarely "MaybeOk".
    pub status: String,
    #[serde(default)]
    pub user: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StatusNotification {
    #[serde(default)]
    pub busy: bool,
    #[serde(default)]
    pub message: Option<String>,
    /// "Normal" | "Error" | "Warning" | "Inactive"
    #[serde(default)]
    pub kind: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InlineCompletionItem {
    pub insert_text: String,
    #[serde(default)]
    pub range: Option<Value>,
    /// Command to run on accept — forward the whole blob back to the server
    /// unchanged (it typically calls `github.copilot.didAcceptCompletionItem`
    /// with an opaque uuid).
    #[serde(default)]
    pub command: Option<Value>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
enum InlineCompletionResponse {
    List { items: Vec<InlineCompletionItem> },
    /// Some server versions return a bare array.
    Array(Vec<InlineCompletionItem>),
}

impl InlineCompletionResponse {
    fn into_items(self) -> Vec<InlineCompletionItem> {
        match self {
            Self::List { items } => items,
            Self::Array(v) => v,
        }
    }
}

// ---- Service ----

/// Handler invoked for every `didChangeStatus` notification. The outer app
/// (Tauri command module) forwards these to the frontend as IPC events.
pub type StatusHandler = Arc<dyn Fn(StatusNotification) + Send + Sync>;

/// Handler for `window/showDocument` so the frontend can open the device-flow
/// URL in the user's browser.
pub type ShowDocumentHandler = Arc<dyn Fn(String) + Send + Sync>;

pub struct CopilotLsp {
    client: Arc<LspClient>,
    workspace_root: RwLock<Option<String>>,
}

impl CopilotLsp {
    pub fn new() -> Self {
        Self {
            client: Arc::new(LspClient::new("copilot-language-server", "copilot")),
            workspace_root: RwLock::new(None),
        }
    }

    pub fn is_running(&self) -> bool {
        // LspClient::is_initialized is async; expose a sync cheap check via
        // trying a no-op. Easier: just ask directly.
        futures::executor::block_on(self.client.is_initialized())
    }

    /// Locate the `copilot-language-server` executable shipped with the
    /// `@github/copilot-language-server-<platform>` optional-dep npm package.
    ///
    /// The real layout (as of 1.47x) is:
    ///   node_modules/@github/copilot-language-server-<platform>/copilot-language-server[.exe]
    ///
    /// We also accept the JS entrypoint `dist/language-server.js` as a fallback
    /// (invoked via `node`) and a hand-dropped binary in `src-tauri/binaries/`
    /// for Tauri sidecar builds.
    pub fn resolve_binary(app_dir: Option<&std::path::Path>) -> Option<PathBuf> {
        let platform_dir = match (std::env::consts::OS, std::env::consts::ARCH) {
            ("macos", "aarch64") => "copilot-language-server-darwin-arm64",
            ("macos", "x86_64")  => "copilot-language-server-darwin-x64",
            ("linux", "x86_64")  => "copilot-language-server-linux-x64",
            ("linux", "aarch64") => "copilot-language-server-linux-arm64",
            ("windows", "x86_64")  => "copilot-language-server-win32-x64",
            ("windows", "aarch64") => "copilot-language-server-win32-arm64",
            _ => return None,
        };
        let exe = if cfg!(windows) { "copilot-language-server.exe" } else { "copilot-language-server" };

        // All directories we'll check for a `node_modules/@github/...` tree.
        let mut roots: Vec<PathBuf> = Vec::new();
        if let Some(dir) = app_dir {
            // Walk up from the provided directory so a nested subfolder
            // (e.g. the user opened a subdir of the repo) still finds
            // node_modules at the workspace root.
            let mut cur = Some(dir.to_path_buf());
            for _ in 0..8 {
                match cur {
                    Some(p) => { roots.push(p.clone()); cur = p.parent().map(|x| x.to_path_buf()); }
                    None => break,
                }
            }
        }
        if let Ok(cwd) = std::env::current_dir() {
            roots.push(cwd.clone());
            if let Some(parent) = cwd.parent() { roots.push(parent.to_path_buf()); }
            if let Some(parent) = cwd.parent().and_then(|p| p.parent()) { roots.push(parent.to_path_buf()); }
        }
        // Packaged macOS .app launches with cwd=/. Walk up from the running
        // executable to locate a sibling node_modules (useful in dev builds
        // where the user runs target/release/bundle/.../ide2 directly).
        if let Ok(exe) = std::env::current_exe() {
            let mut cur = exe.parent().map(|p| p.to_path_buf());
            for _ in 0..10 {
                match cur {
                    Some(p) => { roots.push(p.clone()); cur = p.parent().map(|x| x.to_path_buf()); }
                    None => break,
                }
            }
        }
        // Home-relative dev path (uncommon, but cheap to check).
        if let Some(home) = dirs::home_dir() { roots.push(home); }

        let mut candidates: Vec<PathBuf> = Vec::new();
        for r in &roots {
            // Bundled sidecar (production).
            candidates.push(r.join("binaries").join(exe));
            candidates.push(r.join("src-tauri").join("binaries").join(exe));
            // npm install layout.
            candidates.push(r.join("node_modules").join("@github").join(platform_dir).join(exe));
            // Legacy / wrong path left here for defensive-recovery if a user
            // followed an older guide.
            candidates.push(r.join("node_modules").join("@github").join("copilot-language-server").join("native").join(platform_dir).join(exe));
        }

        candidates.into_iter().find(|p| p.exists())
    }

    /// Spawn the language server, send `initialize` with `editorInfo` /
    /// `editorPluginInfo`, and install the notification router. Idempotent —
    /// calling twice without a prior `shutdown()` is a hard error.
    pub async fn start(
        &self,
        binary: &std::path::Path,
        workspace_root: &str,
        status_handler: StatusHandler,
        show_document_handler: ShowDocumentHandler,
    ) -> Result<()> {
        if self.client.is_initialized().await {
            bail!("Copilot LSP already running");
        }

        let cmd = binary.to_string_lossy().to_string();
        let args = vec!["--stdio".to_string()];

        self.client
            .spawn_and_dispatch(&cmd, &args, Some(workspace_root))
            .await
            .with_context(|| format!("Failed to spawn copilot-language-server at {}", cmd))?;

        // Install notification router. Captured into an Arc<dyn Fn> per the
        // LspClient contract. We clone status + show_document handlers.
        let status_handler_inner = status_handler.clone();
        let show_doc_inner = show_document_handler.clone();
        let client_for_notif = self.client.clone();

        self.client
            .set_notification_handler(Arc::new(move |method, params| {
                match method.as_str() {
                    "didChangeStatus" => {
                        if let Ok(n) = serde_json::from_value::<StatusNotification>(params.clone()) {
                            // The frontend gets the status via this handler; we
                            // used to mirror into self.status but no one reads it.
                            status_handler_inner(n);
                        }
                    }
                    "window/showDocument" => {
                        if let Some(uri) = params.get("uri").and_then(|v| v.as_str()) {
                            show_doc_inner(uri.to_string());
                            // Reply to the server: takeFocus succeeded.
                            let client_for_notif = client_for_notif.clone();
                            let params = params.clone();
                            tokio::spawn(async move {
                                if let Some(id) = params.get("requestId").cloned() {
                                    let _ = client_for_notif
                                        .send_notification("window/showDocument/response",
                                            json!({ "id": id, "success": true })).await;
                                }
                            });
                        }
                    }
                    "window/logMessage" => {
                        if let Some(msg) = params.get("message").and_then(|v| v.as_str()) {
                            tracing::info!("[copilot-lsp] {}", msg);
                        }
                    }
                    _ => {
                        tracing::debug!("[copilot-lsp] unhandled notification: {}", method);
                    }
                }
            }))
            .await;

        let init_params = json!({
            "processId": std::process::id(),
            "rootUri": url::Url::from_file_path(workspace_root)
                .map_err(|_| anyhow::anyhow!("Invalid workspace root path"))?.to_string(),
            "capabilities": {
                "textDocument": {
                    "synchronization": { "dynamicRegistration": false },
                    "inlineCompletion": { "dynamicRegistration": false }
                },
                "workspace": {
                    "workspaceFolders": true,
                    "configuration": true
                }
            },
            "initializationOptions": {
                "editorInfo":       { "name": EDITOR_NAME,  "version": EDITOR_VERSION },
                "editorPluginInfo": { "name": PLUGIN_NAME, "version": PLUGIN_VERSION }
            },
            "workspaceFolders": [{
                "uri": url::Url::from_file_path(workspace_root)
                    .map_err(|_| anyhow::anyhow!("Invalid workspace root path"))?.to_string(),
                "name": std::path::Path::new(workspace_root)
                    .file_name().and_then(|n| n.to_str()).unwrap_or("workspace")
            }]
        });

        self.client
            .initialize_with_params(init_params)
            .await
            .context("Copilot LSP initialize failed")?;

        *self.workspace_root.write().await = Some(workspace_root.to_string());

        // Push default configuration (proxy/enterprise can be overridden later
        // via `update_configuration`).
        let _ = self.client
            .send_notification("workspace/didChangeConfiguration", json!({
                "settings": {
                    "http": { "proxy": "", "proxyStrictSSL": true },
                    "telemetry": { "telemetryLevel": "all" },
                    "github-enterprise": { "uri": "" }
                }
            }))
            .await;

        tracing::info!("Copilot LSP initialized");
        Ok(())
    }

    pub async fn shutdown(&self) -> Result<()> {
        self.client.shutdown().await
    }

    // ---- Auth ----

    pub async fn sign_in_initiate(&self) -> Result<SignInInitiateResponse> {
        let res = self.client.send_request("signIn", json!({})).await?;
        Ok(serde_json::from_value(res).context("signIn response parse failed")?)
    }

    /// Call after the user has completed the browser step. Server polls GitHub
    /// and returns the final auth state.
    pub async fn sign_in_confirm(&self, user_code: &str) -> Result<CheckStatusResponse> {
        let res = self.client
            .send_request("signInConfirm", json!({ "userCode": user_code }))
            .await?;
        Ok(serde_json::from_value(res).unwrap_or(CheckStatusResponse {
            status: "NotSignedIn".into(),
            user: None,
        }))
    }

    pub async fn sign_out(&self) -> Result<()> {
        let _ = self.client.send_request("signOut", json!({})).await?;
        Ok(())
    }

    pub async fn check_status(&self) -> Result<CheckStatusResponse> {
        let res = self.client
            .send_request("checkStatus", json!({ "options": { "localChecksOnly": false } }))
            .await?;
        Ok(serde_json::from_value(res).unwrap_or(CheckStatusResponse {
            status: "NotSignedIn".into(),
            user: None,
        }))
    }

    // ---- Configuration ----

    pub async fn update_configuration(&self, settings: Value) -> Result<()> {
        self.client
            .send_notification("workspace/didChangeConfiguration", json!({ "settings": settings }))
            .await
    }

    // ---- Document sync ----

    pub async fn did_open(&self, uri: &str, language_id: &str, version: i32, text: &str) -> Result<()> {
        self.client.did_open(uri, language_id, version, text).await
    }

    pub async fn did_change(&self, uri: &str, version: i32, text: &str) -> Result<()> {
        self.client.did_change(uri, version, text).await
    }

    pub async fn did_close(&self, uri: &str) -> Result<()> {
        self.client.did_close(uri).await
    }

    pub async fn did_focus(&self, uri: &str) -> Result<()> {
        self.client
            .send_notification("textDocument/didFocus", json!({
                "textDocument": { "uri": uri }
            }))
            .await
    }

    // ---- Inline completion ----

    pub async fn inline_completion(
        &self,
        uri: &str,
        line: u32,
        character: u32,
        tab_size: u32,
        insert_spaces: bool,
        automatic: bool,
    ) -> Result<Vec<InlineCompletionItem>> {
        let params = json!({
            "textDocument": { "uri": uri },
            "position": { "line": line, "character": character },
            "context": { "triggerKind": if automatic { 2 } else { 1 } },
            "formattingOptions": { "tabSize": tab_size, "insertSpaces": insert_spaces }
        });
        let res = self.client
            .send_request("textDocument/inlineCompletion", params)
            .await?;
        if res.is_null() {
            return Ok(vec![]);
        }
        let parsed: InlineCompletionResponse = serde_json::from_value(res)
            .context("inlineCompletion response parse failed")?;
        Ok(parsed.into_items())
    }

    // ---- Next Edit Suggestions (NES) ----

    pub async fn inline_edit(&self, uri: &str, line: u32, character: u32) -> Result<Value> {
        self.client
            .send_request("textDocument/copilotInlineEdit", json!({
                "textDocument": { "uri": uri },
                "position": { "line": line, "character": character }
            }))
            .await
    }

    pub async fn did_show_inline_edit(&self, uri: &str, edit_id: &str) -> Result<()> {
        self.client
            .send_notification("textDocument/didShowInlineEdit", json!({
                "textDocument": { "uri": uri },
                "editId": edit_id
            }))
            .await
    }

    // ---- Panel completions (multiple suggestions, streaming) ----

    pub async fn panel_completion(
        &self,
        uri: &str,
        line: u32,
        character: u32,
        partial_result_token: Option<&str>,
    ) -> Result<Value> {
        let mut params = json!({
            "textDocument": { "uri": uri },
            "position": { "line": line, "character": character }
        });
        if let Some(tok) = partial_result_token {
            params["partialResultToken"] = json!(tok);
        }
        self.client
            .send_request("textDocument/copilotPanelCompletion", params)
            .await
    }

    // ---- Telemetry ----

    pub async fn notify_shown(&self, uri: &str, command: Option<Value>) -> Result<()> {
        let mut params = json!({ "textDocument": { "uri": uri } });
        if let Some(cmd) = command {
            params["command"] = cmd;
        }
        self.client
            .send_notification("textDocument/didShowCompletion", params)
            .await
    }

    pub async fn notify_accepted(&self, command: Option<Value>) -> Result<()> {
        // The server asks us to run the `command` it attached to the item; that
        // call is how the server learns the item was accepted.
        if let Some(cmd) = command {
            let _ = self.client
                .send_request("workspace/executeCommand", cmd)
                .await?;
        }
        Ok(())
    }

    pub async fn notify_partial_accept(&self, uri: &str, accepted_length: u32) -> Result<()> {
        self.client
            .send_notification("textDocument/didPartiallyAcceptCompletion", json!({
                "textDocument": { "uri": uri },
                "acceptedLength": accepted_length
            }))
            .await
    }

    pub async fn notify_rejected(&self, uri: &str) -> Result<()> {
        self.client
            .send_notification("textDocument/didDismissCompletion", json!({
                "textDocument": { "uri": uri }
            }))
            .await
    }

    // ---- Cancellation ----

    /// Fire-and-forget cancellation of an in-flight request by id. Matches
    /// JSON-RPC `$/cancelRequest`.
    pub async fn cancel_request(&self, id: i64) -> Result<()> {
        self.client
            .send_notification("$/cancelRequest", json!({ "id": id }))
            .await
    }

    /// Expose raw send for cases not yet abstracted.
    pub async fn send_request(&self, method: &str, params: Value) -> Result<Value> {
        self.client.send_request(method, params).await
    }

    pub async fn send_notification(&self, method: &str, params: Value) -> Result<()> {
        self.client.send_notification(method, params).await
    }
}

impl Default for CopilotLsp {
    fn default() -> Self {
        Self::new()
    }
}

impl Default for StatusNotification {
    fn default() -> Self {
        Self { busy: false, message: None, kind: Some("Normal".into()) }
    }
}
