use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tokio::sync::RwLock;

// OAuth constants (from copilot-language-server / copilot.vim)
const GITHUB_CLIENT_ID: &str = "Iv1.b507a08c87ecfe98";
const GITHUB_DEVICE_CODE_URL: &str = "https://github.com/login/device/code";
const GITHUB_TOKEN_URL: &str = "https://github.com/login/oauth/access_token";
const COPILOT_TOKEN_URL: &str = "https://api.github.com/copilot_internal/v2/token";
const DEFAULT_API_ENDPOINT: &str = "https://api.githubcopilot.com";
const GITHUB_GRAPHQL_URL: &str = "https://api.github.com/graphql";
const COPILOT_COMPLETIONS_URL: &str =
    "https://copilot-proxy.githubusercontent.com/v1/engines/copilot-codex/completions";
const API_VERSION: &str = "2025-10-01";

// ---- Public types ----

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct DeviceCodeResponse {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    pub expires_in: u64,
    pub interval: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct CopilotAuthState {
    pub github_token: Option<String>,
    pub username: Option<String>,
    pub avatar_url: Option<String>,
    pub plan: Option<String>,
}

/// Model info returned from the /models endpoint
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CopilotModel {
    pub id: String,
    pub name: String,
    pub vendor: String,
    pub version: String,
    pub is_default: bool,
    pub model_picker_enabled: bool,
    pub max_context_tokens: u32,
    pub max_output_tokens: u32,
    pub supports_streaming: bool,
    pub supports_tool_calls: bool,
    pub supports_vision: bool,
    pub supports_thinking: bool,
    pub is_premium: bool,
    pub supported_endpoints: Vec<String>,
}

/// Account info
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CopilotAccountInfo {
    pub username: String,
    pub avatar_url: String,
    pub plan: String,
    pub signed_in: bool,
}

// ---- Internal types ----

#[derive(Deserialize)]
struct OAuthTokenResponse {
    access_token: Option<String>,
    error: Option<String>,
}

#[derive(Deserialize, Clone)]
struct CopilotToken {
    token: String,
    expires_at: u64,
}

#[derive(Serialize)]
struct CopilotCompletionRequest {
    prompt: String,
    suffix: String,
    max_tokens: u32,
    temperature: f32,
    top_p: f32,
    n: u32,
    stop: Vec<String>,
}

#[derive(Serialize)]
struct ChatRequest {
    model: String,
    messages: Vec<ChatMessageBody>,
    stream: bool,
    temperature: f32,
    max_tokens: u32,
    n: u32,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tools: Vec<ToolDef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_choice: Option<String>,
}

/// Chat message — only the Text variant is ever constructed.
#[derive(Serialize, Clone)]
struct ChatMessageBody {
    role: String,
    content: String,
}

#[derive(Serialize, Clone)]
struct ToolDef {
    #[serde(rename = "type")]
    tool_type: String,
    function: ToolFunctionDef,
}

#[derive(Serialize, Clone)]
struct ToolFunctionDef {
    name: String,
    description: String,
    parameters: serde_json::Value,
}

// `list_models` walks the raw JSON Value instead of using typed structs — the
// Copilot /models response is unstable enough that a relaxed parse is more
// resilient. The previous Model*/Capabilities/Limits/Supports/Billing/Policy
// types were declared but never deserialized into.

// GraphQL response for endpoint discovery
#[derive(Deserialize)]
struct GraphQLResponse {
    data: Option<GraphQLData>,
}
#[derive(Deserialize)]
struct GraphQLData {
    viewer: Option<GraphQLViewer>,
}
#[derive(Deserialize)]
struct GraphQLViewer {
    #[serde(rename = "copilotEndpoints")]
    copilot_endpoints: Option<GraphQLEndpoints>,
}
#[derive(Deserialize)]
struct GraphQLEndpoints {
    api: Option<String>,
}

// ================ CLIENT ================

pub struct CopilotClient {
    http: reqwest::Client,
    auth: Arc<RwLock<CopilotAuthState>>,
    copilot_token: Arc<RwLock<Option<CopilotToken>>>,
    api_endpoint: Arc<RwLock<String>>,
}

impl CopilotClient {
    pub fn new() -> Self {
        let http = reqwest::Client::builder()
            .user_agent("Zed/0.200.0")
            .build()
            .unwrap_or_default();

        Self {
            http,
            auth: Arc::new(RwLock::new(CopilotAuthState::default())),
            copilot_token: Arc::new(RwLock::new(None)),
            api_endpoint: Arc::new(RwLock::new(DEFAULT_API_ENDPOINT.to_string())),
        }
    }

    pub async fn set_auth(&self, state: CopilotAuthState) {
        *self.auth.write().await = state;
    }

    pub async fn get_auth(&self) -> CopilotAuthState {
        self.auth.read().await.clone()
    }

    pub async fn is_signed_in(&self) -> bool {
        self.auth.read().await.github_token.is_some()
    }

    /// Common headers for Copilot API requests (completions endpoint).
    fn copilot_headers(&self, token: &str, intent: &str) -> reqwest::header::HeaderMap {
        let mut h = reqwest::header::HeaderMap::new();
        h.insert("Authorization", format!("Bearer {}", token).parse().unwrap());
        h.insert("Content-Type", "application/json".parse().unwrap());
        h.insert("Editor-Version", "vscode/1.95.0".parse().unwrap());
        h.insert("Editor-Plugin-Version", "copilot-chat/0.22.0".parse().unwrap());
        h.insert("Copilot-Integration-Id", "vscode-chat".parse().unwrap());
        h.insert("X-GitHub-Api-Version", API_VERSION.parse().unwrap());
        h.insert("Openai-Intent", intent.parse().unwrap());
        h.insert("X-Interaction-Type", intent.parse().unwrap());
        h
    }

    // ---- Auth flow ----

    pub async fn request_device_code(&self) -> Result<DeviceCodeResponse> {
        let resp = self
            .http
            .post(GITHUB_DEVICE_CODE_URL)
            .header("Accept", "application/json")
            .form(&[("client_id", GITHUB_CLIENT_ID), ("scope", "read:user")])
            .send()
            .await
            .context("Failed to request device code")?;
        resp.json::<DeviceCodeResponse>()
            .await
            .context("Failed to parse device code response")
    }

    pub async fn poll_for_token(&self, device_code: &str, interval: u64) -> Result<String> {
        let interval = std::cmp::max(interval, 5);
        for _ in 0..60 {
            tokio::time::sleep(std::time::Duration::from_secs(interval)).await;
            let resp = self
                .http
                .post(GITHUB_TOKEN_URL)
                .header("Accept", "application/json")
                .form(&[
                    ("client_id", GITHUB_CLIENT_ID),
                    ("device_code", device_code),
                    ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                ])
                .send()
                .await?;

            let body: OAuthTokenResponse = resp.json().await?;
            if let Some(token) = body.access_token {
                let (username, avatar_url, plan) = self.fetch_account_info(&token).await;
                let mut auth = self.auth.write().await;
                auth.github_token = Some(token.clone());
                auth.username = Some(username);
                auth.avatar_url = Some(avatar_url);
                auth.plan = Some(plan);
                // Discover API endpoint
                drop(auth);
                self.discover_endpoint(&token).await;
                return Ok(token);
            }
            if let Some(err) = &body.error {
                match err.as_str() {
                    "authorization_pending" => continue,
                    "slow_down" => {
                        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                        continue;
                    }
                    "expired_token" => bail!("Device code expired. Please try again."),
                    "access_denied" => bail!("Authorization denied by user."),
                    _ => bail!("OAuth error: {}", err),
                }
            }
        }
        bail!("Timed out waiting for authorization")
    }

    async fn fetch_account_info(&self, github_token: &str) -> (String, String, String) {
        let username;
        let avatar_url;
        let mut plan = "free".to_string();

        // Fetch user profile
        match self
            .http
            .get("https://api.github.com/user")
            .header("Authorization", format!("token {}", github_token))
            .header("Accept", "application/json")
            .send()
            .await
        {
            Ok(resp) => {
                if let Ok(body) = resp.json::<serde_json::Value>().await {
                    username = body["login"].as_str().unwrap_or("user").to_string();
                    avatar_url = body["avatar_url"].as_str().unwrap_or("").to_string();
                    if let Some(p) = body["plan"]["name"].as_str() {
                        plan = p.to_string();
                    }
                } else {
                    username = "user".to_string();
                    avatar_url = String::new();
                }
            }
            Err(_) => {
                username = "user".to_string();
                avatar_url = String::new();
            }
        }

        // Check Copilot subscription status
        if let Ok(resp) = self
            .http
            .get("https://api.github.com/copilot_internal/v2/token")
            .header("Authorization", format!("token {}", github_token))
            .header("Accept", "application/json")
            .send()
            .await
        {
            if resp.status().is_success() {
                plan = "copilot".to_string(); // Has active Copilot subscription
            }
        }

        (username, avatar_url, plan)
    }

    /// Discover the actual API endpoint via GraphQL (like Zed does)
    async fn discover_endpoint(&self, github_token: &str) {
        let query = serde_json::json!({
            "query": "query { viewer { copilotEndpoints { api } } }"
        });

        if let Ok(resp) = self
            .http
            .post(GITHUB_GRAPHQL_URL)
            .header("Authorization", format!("Bearer {}", github_token))
            .header("Content-Type", "application/json")
            .json(&query)
            .send()
            .await
        {
            if let Ok(body) = resp.json::<GraphQLResponse>().await {
                if let Some(endpoint) = body
                    .data
                    .and_then(|d| d.viewer)
                    .and_then(|v| v.copilot_endpoints)
                    .and_then(|e| e.api)
                {
                    if !endpoint.is_empty() {
                        tracing::info!("Discovered Copilot API endpoint: {}", endpoint);
                        *self.api_endpoint.write().await = endpoint;
                        return;
                    }
                }
            }
        }

        tracing::info!(
            "Using default Copilot API endpoint: {}",
            DEFAULT_API_ENDPOINT
        );
    }

    // ---- Token exchange ----

    async fn get_copilot_token(&self) -> Result<String> {
        {
            let cached = self.copilot_token.read().await;
            if let Some(ref t) = *cached {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_secs();
                if t.expires_at > now + 60 {
                    return Ok(t.token.clone());
                }
            }
        }

        let github_token = self
            .auth
            .read()
            .await
            .github_token
            .clone()
            .context("Not signed in to GitHub")?;

        let resp = self
            .http
            .get(COPILOT_TOKEN_URL)
            .header("Authorization", format!("token {}", github_token))
            .header("Accept", "application/json")
            .send()
            .await
            .context("Failed to get Copilot token")?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            bail!(
                "Copilot token failed ({}): {}. Is your Copilot subscription active?",
                status,
                body
            );
        }

        let token: CopilotToken = resp.json().await?;
        let token_str = token.token.clone();
        *self.copilot_token.write().await = Some(token);
        Ok(token_str)
    }

    // ---- Model discovery (the real /models endpoint) ----

    /// Get the GitHub OAuth token for chat/models API (NOT the internal copilot token)
    async fn get_oauth_token(&self) -> Result<String> {
        self.auth
            .read()
            .await
            .github_token
            .clone()
            .context("Not signed in to GitHub")
    }

    /// Headers for chat/models API. Callers must pass the correct token:
    /// `/models` accepts the GitHub OAuth token; `/chat/completions` requires
    /// the short-lived Copilot token from get_copilot_token().
    ///
    /// `Copilot-Integration-Id: vscode-chat` is load-bearing: without it the
    /// backend routes requests as if we were a legacy editor and silently
    /// downgrades Claude/Gemini selections to GPT-4o. Matches what VSCode's
    /// Copilot Chat extension sends.
    /// Fetch raw models JSON for debugging
    pub async fn list_models_raw(&self) -> Result<String> {
        let token = self.get_oauth_token().await?;
        let endpoint = self.api_endpoint.read().await.clone();
        let url = format!("{}/models", endpoint);

        let resp = self
            .http
            .get(&url)
            .headers(self.copilot_headers(&token, "models"))
            .send()
            .await
            .context("Failed to fetch models")?;

        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();

        if !status.is_success() {
            bail!("Models request failed ({}): {}", status, body);
        }

        Ok(body)
    }

    pub async fn list_models(&self) -> Result<Vec<CopilotModel>> {
        let raw = self.list_models_raw().await?;

        // Parse raw JSON — use Value first to be resilient to schema changes
        let json: serde_json::Value = serde_json::from_str(&raw)
            .context("Failed to parse models response")?;

        let data = json["data"].as_array().context("No 'data' array in models response")?;

        let mut models = Vec::new();
        for entry in data {
            let id = entry["id"].as_str().unwrap_or("").to_string();
            if id.is_empty() { continue; }

            // Check policy — skip explicitly disabled/blocked
            if let Some(state) = entry["policy"]["state"].as_str() {
                if state == "disabled" || state == "blocked" { continue; }
            }

            let name = entry["name"].as_str().unwrap_or(&id).to_string();
            let vendor = entry["vendor"].as_str().unwrap_or("").to_string();
            let version = entry["version"].as_str().unwrap_or("").to_string();
            let is_default = entry["is_chat_default"].as_bool().unwrap_or(false);
            let picker = entry["model_picker_enabled"].as_bool().unwrap_or(false);

            let caps = &entry["capabilities"];
            let limits = &caps["limits"];
            let supports = &caps["supports"];
            let billing = &entry["billing"];

            let endpoints: Vec<String> = entry["supported_endpoints"]
                .as_array()
                .map(|a| a.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect())
                .unwrap_or_default();

            models.push(CopilotModel {
                id,
                name,
                vendor,
                version,
                is_default,
                model_picker_enabled: picker,
                max_context_tokens: limits["max_context_window_tokens"].as_u64().unwrap_or(128000) as u32,
                max_output_tokens: limits["max_output_tokens"].as_u64().unwrap_or(4096) as u32,
                supports_streaming: supports["streaming"].as_bool().unwrap_or(true),
                supports_tool_calls: supports["tool_calls"].as_bool().unwrap_or(false),
                supports_vision: supports["vision"].as_bool().unwrap_or(false),
                supports_thinking: supports["thinking"].as_bool().unwrap_or(false),
                is_premium: billing["is_premium"].as_bool().unwrap_or(false),
                supported_endpoints: endpoints,
            });
        }

        // Sort: default first, then picker-enabled, then alphabetical
        models.sort_by(|a, b| {
            b.is_default.cmp(&a.is_default)
                .then(b.model_picker_enabled.cmp(&a.model_picker_enabled))
                .then(a.name.cmp(&b.name))
        });

        Ok(models)
    }

    // ---- Completions ----

    pub async fn complete(&self, prefix: &str, suffix: &str, _language: &str) -> Result<String> {
        let token = self.get_copilot_token().await?;

        let req = CopilotCompletionRequest {
            prompt: prefix.to_string(),
            suffix: suffix.to_string(),
            max_tokens: 500,
            temperature: 0.0,
            top_p: 1.0,
            n: 1,
            stop: vec!["\n\n".to_string()],
        };

        let resp = self
            .http
            .post(COPILOT_COMPLETIONS_URL)
            .headers(self.copilot_headers(&token, "copilot-ghost"))
            .json(&req)
            .send()
            .await?;

        if !resp.status().is_success() {
            let body = resp.text().await.unwrap_or_default();
            bail!("Completion failed: {}", body);
        }

        let body: serde_json::Value = resp.json().await?;
        Ok(body["choices"][0]["text"]
            .as_str()
            .unwrap_or("")
            .to_string())
    }

    // ---- Agent tools (Zed-style) ----

    /// Returns the agent tool catalog. The Vec is built once via OnceLock and
    /// then cloned — `ToolDef` is small (~3 String fields + a `serde_json::Value`),
    /// so cloning is cheap compared to rebuilding the 200-line `vec!{}` of
    /// nested `json!{}` macros every chat request.
    pub fn agent_tools() -> Vec<ToolDef> {
        static CACHE: std::sync::OnceLock<Vec<ToolDef>> = std::sync::OnceLock::new();
        CACHE.get_or_init(Self::agent_tools_uncached).clone()
    }

    fn agent_tools_uncached() -> Vec<ToolDef> {
        vec![
            ToolDef {
                tool_type: "function".into(),
                function: ToolFunctionDef {
                    name: "read_file".into(),
                    description: "Read the contents of a file. For large files, use start_line and end_line to read a range.".into(),
                    parameters: serde_json::json!({
                        "type": "object",
                        "properties": {
                            "path": { "type": "string", "description": "File path relative to workspace root" },
                            "start_line": { "type": "integer", "description": "1-based start line (optional)" },
                            "end_line": { "type": "integer", "description": "1-based end line, inclusive (optional)" }
                        },
                        "required": ["path"]
                    }),
                },
            },
            ToolDef {
                tool_type: "function".into(),
                function: ToolFunctionDef {
                    name: "edit_file".into(),
                    description: "Edit a file by replacing old_text with new_text, or create a new file. Use mode 'edit' to replace text, 'create' to create new file, 'overwrite' to overwrite entirely.".into(),
                    parameters: serde_json::json!({
                        "type": "object",
                        "properties": {
                            "path": { "type": "string", "description": "File path relative to workspace root" },
                            "mode": { "type": "string", "enum": ["edit", "create", "overwrite"], "description": "Edit mode" },
                            "old_text": { "type": "string", "description": "Text to find and replace (for edit mode)" },
                            "new_text": { "type": "string", "description": "Replacement text (for edit mode) or full content (for create/overwrite)" }
                        },
                        "required": ["path", "mode", "new_text"]
                    }),
                },
            },
            ToolDef {
                tool_type: "function".into(),
                function: ToolFunctionDef {
                    name: "terminal".into(),
                    description: "Run a shell command in the terminal. Returns stdout, stderr, and exit code.".into(),
                    parameters: serde_json::json!({
                        "type": "object",
                        "properties": {
                            "command": { "type": "string", "description": "Shell command to execute" },
                            "cd": { "type": "string", "description": "Working directory (optional)" }
                        },
                        "required": ["command"]
                    }),
                },
            },
            ToolDef {
                tool_type: "function".into(),
                function: ToolFunctionDef {
                    name: "grep".into(),
                    description: "Search for text/regex patterns in files across the workspace. Returns matching lines with file paths and line numbers.".into(),
                    parameters: serde_json::json!({
                        "type": "object",
                        "properties": {
                            "pattern": { "type": "string", "description": "Search pattern (regex supported)" },
                            "include_glob": { "type": "string", "description": "File glob filter, e.g. '**/*.rs' (optional)" },
                            "path": { "type": "string", "description": "Directory to search in (optional, defaults to workspace root)" }
                        },
                        "required": ["pattern"]
                    }),
                },
            },
            ToolDef {
                tool_type: "function".into(),
                function: ToolFunctionDef {
                    name: "find_path".into(),
                    description: "Search for files by name/glob pattern in the workspace. Returns matching file paths.".into(),
                    parameters: serde_json::json!({
                        "type": "object",
                        "properties": {
                            "glob": { "type": "string", "description": "Glob pattern to match file paths, e.g. '**/*.tsx'" }
                        },
                        "required": ["glob"]
                    }),
                },
            },
            ToolDef {
                tool_type: "function".into(),
                function: ToolFunctionDef {
                    name: "list_directory".into(),
                    description: "List the contents of a directory, showing folders and files separately.".into(),
                    parameters: serde_json::json!({
                        "type": "object",
                        "properties": {
                            "path": { "type": "string", "description": "Directory path relative to workspace root" }
                        },
                        "required": ["path"]
                    }),
                },
            },
            ToolDef {
                tool_type: "function".into(),
                function: ToolFunctionDef {
                    name: "fetch".into(),
                    description: "Fetch the content of a web page URL. Returns the main text content.".into(),
                    parameters: serde_json::json!({
                        "type": "object",
                        "properties": {
                            "url": { "type": "string", "description": "URL to fetch" }
                        },
                        "required": ["url"]
                    }),
                },
            },
            // ─── Embedded-browser devtools tools ─────────────────────────
            //
            // Backed by CDP against the user's installed Chrome/Edge. The
            // browser auto-launches on first use and `target_id` is
            // optional — omit it to act on the most recently used page.
            ToolDef {
                tool_type: "function".into(),
                function: ToolFunctionDef {
                    name: "browser_navigate".into(),
                    description: "Open or navigate the embedded browser to a URL. Launches Chrome/Edge if not already running.".into(),
                    parameters: serde_json::json!({
                        "type": "object",
                        "properties": {
                            "url": { "type": "string", "description": "URL to navigate to" },
                            "target_id": { "type": "string", "description": "Optional CDP target id (defaults to the active page)" }
                        },
                        "required": ["url"]
                    }),
                },
            },
            ToolDef {
                tool_type: "function".into(),
                function: ToolFunctionDef {
                    name: "browser_evaluate".into(),
                    description: "Evaluate a JavaScript expression in the page and return its JSON result. Supports awaiting Promises. Use this for DOM queries, extracting data, or triggering user actions.".into(),
                    parameters: serde_json::json!({
                        "type": "object",
                        "properties": {
                            "expression": { "type": "string", "description": "JavaScript expression to evaluate (can be an IIFE)" },
                            "target_id": { "type": "string", "description": "Optional CDP target id" }
                        },
                        "required": ["expression"]
                    }),
                },
            },
            ToolDef {
                tool_type: "function".into(),
                function: ToolFunctionDef {
                    name: "browser_console".into(),
                    description: "Drain captured console messages (log/info/warn/error) emitted by the page since the last call. Use this to diagnose errors while developing a site.".into(),
                    parameters: serde_json::json!({
                        "type": "object",
                        "properties": {
                            "target_id": { "type": "string", "description": "Optional CDP target id" }
                        }
                    }),
                },
            },
            ToolDef {
                tool_type: "function".into(),
                function: ToolFunctionDef {
                    name: "browser_network".into(),
                    description: "Drain captured network events (requests/responses/failures) for the active page. Returns method, URL, status, MIME type and timing.".into(),
                    parameters: serde_json::json!({
                        "type": "object",
                        "properties": {
                            "target_id": { "type": "string", "description": "Optional CDP target id" }
                        }
                    }),
                },
            },
            ToolDef {
                tool_type: "function".into(),
                function: ToolFunctionDef {
                    name: "browser_dom".into(),
                    description: "Return the full outerHTML of the active page. Prefer browser_evaluate with a targeted querySelector for small extracts.".into(),
                    parameters: serde_json::json!({
                        "type": "object",
                        "properties": {
                            "target_id": { "type": "string", "description": "Optional CDP target id" }
                        }
                    }),
                },
            },
            ToolDef {
                tool_type: "function".into(),
                function: ToolFunctionDef {
                    name: "browser_cdp".into(),
                    description: "Escape hatch: send any Chrome DevTools Protocol command directly (Performance.*, Emulation.*, Debugger.*, Profiler.*, HeapProfiler.*, Accessibility.*, Security.*, etc). Returns the raw JSON result.".into(),
                    parameters: serde_json::json!({
                        "type": "object",
                        "properties": {
                            "method": { "type": "string", "description": "CDP method, e.g. 'Performance.getMetrics'" },
                            "params": { "type": "object", "description": "Method parameters as a JSON object" },
                            "target_id": { "type": "string", "description": "Optional CDP target id" }
                        },
                        "required": ["method"]
                    }),
                },
            },
        ]
    }

    // ---- Chat (streaming) with tool support ----

    pub async fn chat_stream(
        &self,
        messages: Vec<(String, String)>,
        model: Option<String>,
        enable_tools: bool,
    ) -> Result<reqwest::Response> {
        let token = self.get_copilot_token().await?;
        let endpoint = self.api_endpoint.read().await.clone();
        let url = format!("{}/chat/completions", endpoint);

        let chat_messages: Vec<ChatMessageBody> = messages
            .into_iter()
            .map(|(role, content)| ChatMessageBody { role, content })
            .collect();

        let tools = if enable_tools { Self::agent_tools() } else { vec![] };

        let req = ChatRequest {
            model: model.unwrap_or_else(|| "gpt-4o".to_string()),
            messages: chat_messages,
            stream: true,
            temperature: 0.1,
            max_tokens: 16384,
            n: 1,
            tools,
            tool_choice: if enable_tools { Some("auto".to_string()) } else { None },
        };

        let resp = self
            .http
            .post(&url)
            .headers(self.copilot_headers(&token, "conversation-panel"))
            .json(&req)
            .send()
            .await?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            bail!("Chat failed ({}): {}", status, body);
        }

        Ok(resp)
    }

    /// Send a continuation with tool results
    pub async fn chat_stream_with_tool_results(
        &self,
        messages: Vec<serde_json::Value>,
        model: Option<String>,
    ) -> Result<reqwest::Response> {
        let token = self.get_copilot_token().await?;
        let endpoint = self.api_endpoint.read().await.clone();
        let url = format!("{}/chat/completions", endpoint);

        let body = serde_json::json!({
            "model": model.unwrap_or_else(|| "gpt-4o".to_string()),
            "messages": messages,
            "stream": true,
            "temperature": 0.1,
            "max_tokens": 16384,
            "n": 1,
            "tools": Self::agent_tools(),
            "tool_choice": "auto",
        });

        let resp = self
            .http
            .post(&url)
            .headers(self.copilot_headers(&token, "conversation-panel"))
            .json(&body)
            .send()
            .await?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            bail!("Chat continuation failed ({}): {}", status, body);
        }

        Ok(resp)
    }

    // ---- Account info ----

    pub async fn get_account_info(&self) -> CopilotAccountInfo {
        let auth = self.auth.read().await;
        CopilotAccountInfo {
            username: auth.username.clone().unwrap_or_default(),
            avatar_url: auth.avatar_url.clone().unwrap_or_default(),
            plan: auth.plan.clone().unwrap_or_else(|| "free".to_string()),
            signed_in: auth.github_token.is_some(),
        }
    }

    pub async fn sign_out(&self) {
        *self.auth.write().await = CopilotAuthState::default();
        *self.copilot_token.write().await = None;
        *self.api_endpoint.write().await = DEFAULT_API_ENDPOINT.to_string();
    }
}
