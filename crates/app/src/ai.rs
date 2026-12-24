//! Chat panel state + LLM client. Streams conversation history to Anthropic's
//! `/v1/messages` endpoint (SSE) when `ANTHROPIC_API_KEY` is set, otherwise
//! falls back to a stub responder.
//!
//! Calls happen in a `std::thread::spawn` with `reqwest::blocking` so the
//! winit thread never stalls. Tokens stream back to the App via
//! `UserEvent::ChatAssistantDelta`, terminated by `ChatAssistantDone`.

/// Which backend answers the chat.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Provider {
    /// Anthropic's API directly, keyed by `ANTHROPIC_API_KEY`.
    Claude,
    /// GitHub Copilot via `ide_ai::CopilotClient` (device-code OAuth).
    Copilot,
}

impl Provider {
    pub fn label(self) -> &'static str {
        match self {
            Provider::Claude => "Claude",
            Provider::Copilot => "Copilot",
        }
    }

    /// Cycle through providers for the header toggle.
    pub fn next(self) -> Provider {
        match self {
            Provider::Claude => Provider::Copilot,
            Provider::Copilot => Provider::Claude,
        }
    }
}

/// Copilot sign-in state, as far as the UI is concerned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CopilotAuth {
    SignedOut,
    /// Device-code flow in progress: show the code and the URL to visit.
    AwaitingUser {
        user_code: String,
        verification_uri: String,
    },
    SignedIn {
        username: String,
        plan: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChatRole {
    System,
    User,
    Assistant,
    /// A tool-activity line (Claude read/edited a file, ran a search…).
    Tool,
}

#[derive(Debug, Clone)]
pub struct ChatMessage {
    pub role: ChatRole,
    pub content: String,
}

/// State of one tool call Claude made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolStatus {
    Running,
    Done,
    Failed,
}

/// A tool call shown as a card in the transcript.
#[derive(Debug, Clone)]
pub struct ToolCard {
    pub id: String,
    pub name: String,
    pub summary: String,
    /// What it does: the command, or a `-` / `+` diff for edits.
    pub detail: Vec<String>,
    pub output: String,
    pub status: ToolStatus,
    pub expanded: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AskState {
    Pending,
    Allowed,
    AlwaysAllowed,
    Denied,
    Cancelled,
}

/// Claude asking to use a tool that needs the user's approval.
#[derive(Debug, Clone)]
pub struct PermissionAsk {
    pub request_id: String,
    pub tool: String,
    pub summary: String,
    pub detail: Vec<String>,
    pub input: serde_json::Value,
    /// The CLI's suggested standing rule ("allow edits this session").
    pub suggestion: Option<serde_json::Value>,
    pub state: AskState,
}

/// A slash command the Claude CLI offers (built-in, skill or plugin).
#[derive(Debug, Clone)]
pub struct SlashCommand {
    pub name: String,
    pub description: String,
    /// Argument placeholder, e.g. `<model>` — empty when it takes none.
    pub hint: String,
}

/// A model the signed-in account can use, as the CLI reports it.
#[derive(Debug, Clone)]
pub struct ClaudeModel {
    /// What `--model` / `set_model` takes (`default`, `opus`, `sonnet`, …).
    pub value: String,
    pub name: String,
    pub description: String,
    /// The concrete model id behind an alias.
    pub resolved: String,
    /// Reasoning-effort levels the model accepts (empty: not adjustable).
    pub efforts: Vec<String>,
}

/// Display name of a reasoning-effort level.
pub fn effort_label(level: &str) -> &'static str {
    match level {
        "low" => "Low",
        "medium" => "Medium",
        "high" => "High",
        "xhigh" => "Extra high",
        "max" => "Max",
        _ => "Default",
    }
}

/// What a reasoning-effort level trades off.
pub fn effort_description(level: &str) -> &'static str {
    match level {
        "low" => "Quick answers, minimal reasoning",
        "medium" => "Balanced speed and depth",
        "high" => "Thorough reasoning for real work",
        "xhigh" => "Deeper reasoning; slower, uses more of your limit",
        "max" => "Maximum reasoning; slowest, uses the most",
        _ => "",
    }
}

/// A picture in the transcript. The pixels live in a GPU texture the
/// renderer holds under `key`.
#[derive(Debug, Clone)]
pub struct ChatImage {
    pub key: u64,
    pub caption: String,
}

/// A block of facts shown in the transcript in place of a command's raw
/// text: context usage, plan usage, MCP servers.
#[derive(Debug, Clone)]
pub struct InfoCard {
    pub title: String,
    pub rows: Vec<InfoRow>,
}

#[derive(Debug, Clone)]
pub enum InfoRow {
    /// `label … value`, with a meter when `frac` is set. `tint`: 0 accent,
    /// 1 good, 2 caution, 3 bad, 4 inactive.
    Item { label: String, value: String, frac: Option<f32>, tint: u8 },
    /// A line of small print.
    Note(String),
}

/// An image waiting to be sent with the next message.
#[derive(Debug, Clone)]
pub struct ImageAttachment {
    pub name: String,
    /// `image/png`, `image/jpeg`, …
    pub media_type: String,
    /// The file's bytes, base64-encoded (what the API takes).
    pub data: String,
    /// Pixel size when known (0 otherwise).
    pub width: u32,
    pub height: u32,
}

/// Which list the popup above the prompt is showing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuKind {
    /// `/` — slash commands, filtered by what is typed after the slash.
    Slash,
    /// `@` — workspace files, filtered by what is typed after the at-sign.
    Mention,
    Model,
    /// Reasoning effort for the current model.
    Effort,
    Mode,
    /// The `+` button: attach files and images, context, history.
    Attach,
    /// Past conversations to resume.
    History,
}

#[derive(Debug, Clone, Default)]
pub struct MenuItem {
    pub label: String,
    /// Dim text right after the label (argument hint, relative time).
    pub hint: String,
    /// Second column: what the item is or does.
    pub detail: String,
    /// What picking the item acts on (command name, path, model id…).
    pub value: String,
    pub checked: bool,
}

/// The popup list above the prompt.
#[derive(Debug, Clone)]
pub struct ChatMenu {
    pub kind: MenuKind,
    pub title: &'static str,
    pub items: Vec<MenuItem>,
    pub sel: usize,
}

/// Commands this panel handles itself, offered even before the CLI has
/// reported its own list.
pub const LOCAL_COMMANDS: &[(&str, &str, &str)] = &[
    ("clear", "", "Start a new conversation"),
    ("model", "", "Switch the model"),
    ("effort", "", "Set how much the model reasons"),
    ("resume", "", "Continue a past conversation"),
    ("context", "", "Show what is using the context window"),
    ("usage", "", "Show plan usage and limits"),
    ("mcp", "", "Show MCP servers and their status"),
    ("help", "", "What this panel can do"),
    ("compact", "<instructions>", "Summarize the conversation to free up context"),
    ("init", "", "Write a CLAUDE.md describing this codebase"),
    ("review", "", "Review the current changes"),
];

/// Commands answered by this panel's own UI rather than by the CLI's text
/// (a picker, a card) — they stay listed whatever the CLI reports.
pub fn is_local_command(name: &str) -> bool {
    matches!(name, "clear" | "model" | "effort" | "resume" | "context" | "usage" | "mcp" | "help")
}

pub struct ChatPanel {
    pub messages: Vec<ChatMessage>,
    /// Tool cards and permission prompts, keyed by their transcript index
    /// (`messages[i]` has role `Tool`).
    pub tools: std::collections::HashMap<usize, ToolCard>,
    pub asks: std::collections::HashMap<usize, PermissionAsk>,
    /// Claude Code permission mode (`default`, `acceptEdits`, `plan`).
    pub claude_mode: String,
    /// The model is thinking (extended thinking deltas arriving).
    pub thinking: bool,
    /// Stop was pressed: whatever the interrupted turn still sends is
    /// dropped until it reports that it has ended.
    pub stopping: bool,
    pub input: String,
    /// Caret and selection in `input`.
    pub input_field: crate::field::FieldState,
    pub visible: bool,
    /// Pixel scroll offset within the message list (0 = bottom-anchored).
    /// Phase 8.0 auto-pins to bottom; no manual scroll yet.
    pub scroll: f32,
    /// Active provider. Toggled from the panel header.
    pub provider: Provider,
    pub copilot_auth: CopilotAuth,
    /// Models offered by Copilot, fetched after sign-in.
    pub copilot_models: Vec<crate::ai_bridge::ModelChoice>,
    /// Selected Copilot model id; `None` uses the server default.
    pub copilot_model: Option<String>,
    /// True while the model picker dropdown is open.
    pub model_picker_open: bool,
    /// Claude Code model override (`--model`): None = the CLI's default.
    pub claude_model: Option<String>,
    /// True when the input box owns the keyboard. Opening the panel focuses
    /// it; clicking the editor gives focus back.
    pub focused: bool,
    /// Transcript scroll, in lines up from the bottom (0 = pinned to newest).
    pub scroll_lines: usize,
    /// Attach the active file (and selection) as context to each message.
    pub include_context: bool,
    /// True while a reply is being generated.
    pub streaming: bool,
    /// The popup above the prompt (slash commands, @files, model, mode, +).
    pub menu: Option<ChatMenu>,
    /// Slash commands, models and account as the CLI reported them.
    pub claude_commands: Vec<SlashCommand>,
    pub claude_models: Vec<ClaudeModel>,
    /// `email · plan` of the signed-in account.
    pub claude_account: String,
    /// The concrete model the session is running (from its `init`).
    pub claude_active_model: String,
    /// Images to send with the next message.
    pub images: Vec<ImageAttachment>,
    /// Elements picked in the browser panel to send with the next message
    /// (Inspect to Source's "Ask Claude").
    pub elements: Vec<crate::inspect::ElementChip>,
    /// Prompts sent this session, oldest first, for ↑ / ↓ recall.
    pub prompt_history: Vec<String>,
    /// Position in `prompt_history` while recalling.
    pub history_pos: Option<usize>,
    /// Pictures in the transcript (browser screenshots, images a tool
    /// returned), keyed like `tools`.
    pub shots: std::collections::HashMap<usize, ChatImage>,
    /// Cards (context usage, plan usage, MCP servers), keyed like `tools`.
    pub cards: std::collections::HashMap<usize, InfoCard>,
    /// A card the next CLI answer should be turned into (`usage`), or that
    /// a pending control reply should produce (`context`, `mcp`).
    pub pending_card: Option<&'static str>,
    /// The turn in flight is a slash command, not a prompt.
    pub command_turn: bool,
    /// Reasoning effort in force (`low` … `max`), as the CLI reports it.
    pub claude_effort: String,
    /// How full the context window is, in percent.
    pub context_pct: Option<u32>,
    /// Queue, question forms, edited files, retry, keep-awake
    /// (`chat_extras`).
    pub extra: crate::chat_extras::ChatExtras,
    /// The conversations list, History, find and rename, as the panel shows
    /// them (`threads.rs`; the panel's, not one conversation's).
    pub threads_ui: crate::threads::ThreadsUi,
}

/// Claude Code model choices offered until the CLI reports the account's
/// real list. Aliases the CLI accepts.
pub const CLAUDE_MODELS: &[(&str, &str)] = &[
    ("default", "Default"),
    ("opus", "Opus"),
    ("sonnet", "Sonnet"),
    ("haiku", "Haiku"),
];

impl ChatPanel {
    /// Short name of the Claude model in use: "Opus 5.5", "Sonnet 5.5"…
    pub fn claude_model_name(&self) -> String {
        let chosen = self.claude_model.as_deref().unwrap_or("default");
        // With no explicit choice the session runs the model set in the
        // user's Claude settings — say which one that is.
        if chosen == "default" && !self.claude_active_model.is_empty() {
            if let Some(m) = self.claude_models.iter().find(|m| m.value != "default" && m.resolved == self.claude_active_model) {
                return m.name.clone();
            }
        }
        if let Some(m) = self.claude_models.iter().find(|m| m.value == chosen) {
            if chosen != "default" {
                return m.name.clone();
            }
            // "Default (recommended)" says nothing; its description starts
            // with the model it resolves to ("Opus 5.5 · Best for…").
            let resolved = m.description.split(" · ").next().unwrap_or("").trim();
            if !resolved.is_empty() {
                return resolved.to_string();
            }
            return "Default".to_string();
        }
        match CLAUDE_MODELS.iter().find(|(id, _)| *id == chosen) {
            Some((_, name)) => name.to_string(),
            None => chosen.to_string(),
        }
    }

    /// Effort levels the model in use accepts.
    pub fn effort_levels(&self) -> Vec<String> {
        let chosen = self.claude_model.as_deref().unwrap_or("default");
        let by_active = self.claude_models.iter().find(|m| !self.claude_active_model.is_empty() && m.resolved == self.claude_active_model);
        let model = if chosen == "default" { by_active.or_else(|| self.claude_models.iter().find(|m| m.value == chosen)) } else { self.claude_models.iter().find(|m| m.value == chosen) };
        match model {
            Some(m) => m.efforts.clone(),
            // Before the CLI has reported its models.
            None => ["low", "medium", "high", "xhigh", "max"].iter().map(|s| s.to_string()).collect(),
        }
    }

    /// The slash commands to offer: the CLI's list once known, with this
    /// panel's own commands always present.
    pub fn slash_commands(&self) -> Vec<SlashCommand> {
        let mut out: Vec<SlashCommand> = Vec::new();
        for (name, hint, desc) in LOCAL_COMMANDS {
            // Before the CLI has answered, offer the usual built-ins;
            // afterwards only the ones handled here stay hard-coded.
            let local_only = is_local_command(name);
            if local_only || self.claude_commands.is_empty() {
                out.push(SlashCommand { name: name.to_string(), description: desc.to_string(), hint: hint.to_string() });
            }
        }
        for c in &self.claude_commands {
            if !out.iter().any(|o| o.name == c.name) {
                out.push(c.clone());
            }
        }
        out
    }

    /// Human-readable name of the model in use, for the header.
    pub fn model_label(&self) -> String {
        match self.provider {
            Provider::Claude => {
                if crate::claude_cli::available() {
                    self.claude_model_name()
                } else {
                    std::env::var("IDE2_LLM_MODEL").unwrap_or_else(|_| "claude-sonnet-4-6".to_string())
                }
            }
            Provider::Copilot => match &self.copilot_model {
                Some(id) => self
                    .copilot_models
                    .iter()
                    .find(|m| &m.id == id)
                    .map(|m| m.name.clone())
                    .unwrap_or_else(|| id.clone()),
                None => self
                    .copilot_models
                    .iter()
                    .find(|m| m.is_default)
                    .map(|m| m.name.clone())
                    .unwrap_or_else(|| "default".to_string()),
            },
        }
    }

    /// True when the active provider can actually answer.
    pub fn provider_ready(&self) -> bool {
        match self.provider {
            Provider::Claude => {
                crate::claude_cli::available() || std::env::var("ANTHROPIC_API_KEY").is_ok()
            }
            Provider::Copilot => matches!(self.copilot_auth, CopilotAuth::SignedIn { .. }),
        }
    }

    /// Why the provider can't answer, for the empty/blocked state.
    pub fn blocked_reason(&self) -> Option<&'static str> {
        if self.provider_ready() {
            return None;
        }
        Some(match self.provider {
            Provider::Claude => "Install Claude Code (claude.ai/code) and sign in, or set ANTHROPIC_API_KEY.",
            Provider::Copilot => "Sign in to GitHub Copilot to continue.",
        })
    }
}

impl ChatPanel {
    pub fn new() -> Self {
        Self {
            // Start with an empty transcript; the panel's own empty/blocked
            // state explains what to do next.
            messages: Vec::new(),
            tools: Default::default(),
            asks: Default::default(),
            claude_mode: "default".into(),
            thinking: false,
            stopping: false,
            input: String::new(),
            input_field: Default::default(),
            visible: false,
            scroll: 0.0,
            provider: Provider::Claude,
            copilot_auth: CopilotAuth::SignedOut,
            copilot_models: Vec::new(),
            copilot_model: None,
            model_picker_open: false,
            claude_model: None,
            focused: false,
            scroll_lines: 0,
            include_context: true,
            streaming: false,
            menu: None,
            claude_commands: Vec::new(),
            claude_models: Vec::new(),
            claude_account: String::new(),
            claude_active_model: String::new(),
            images: Vec::new(),
            elements: Vec::new(),
            prompt_history: Vec::new(),
            history_pos: None,
            shots: Default::default(),
            cards: Default::default(),
            pending_card: None,
            command_turn: false,
            claude_effort: String::new(),
            context_pct: None,
            extra: Default::default(),
            threads_ui: Default::default(),
        }
    }

    /// Consume the input box and push the user message. If the Anthropic
    /// key is set, fire an async request via `submit_to_llm`; the reply
    /// arrives later via `UserEvent::ChatAssistantReply`. Without a key,
    /// push a stub reply synchronously.
    ///
    /// `submit_async` lets the caller pass a closure that schedules the
    /// real API call (decoupled so this module doesn't pull in winit).
    pub fn submit_with<F>(&mut self, on_llm_call: F) -> bool
    where
        F: FnOnce(Vec<ChatMessage>),
    {
        let text = std::mem::take(&mut self.input).trim().to_string();
        if text.is_empty() && self.images.is_empty() && self.elements.is_empty() {
            return false;
        }
        // What the transcript shows: the prompt, then one line per image.
        let mut shown = text.clone();
        for img in &self.images {
            if !shown.is_empty() {
                shown.push('\n');
            }
            shown.push_str(&format!("▣ {}", img.name));
        }
        for el in &self.elements {
            if !shown.is_empty() {
                shown.push('\n');
            }
            shown.push_str(&format!("⌖ <{}>", el.label));
        }
        self.messages.push(ChatMessage {
            role: ChatRole::User,
            content: shown,
        });
        // The caller owns provider dispatch; if the active provider isn't
        // usable, answer locally rather than firing a request that must fail.
        if self.provider_ready() {
            on_llm_call(self.messages.clone());
        } else {
            let reason = self.blocked_reason().unwrap_or("Provider unavailable.");
            self.messages.push(ChatMessage {
                role: ChatRole::System,
                content: reason.to_string(),
            });
        }
        true
    }
}

/// Stream a completion from Anthropic's messages API, invoking `on_delta` for
/// each text chunk as it arrives. Returns `Err(message)` on failure. Runs on a
/// worker thread (blocking I/O).
pub fn anthropic_stream<F: FnMut(&str)>(
    messages: &[ChatMessage],
    mut on_delta: F,
) -> Result<(), String> {
    use std::io::BufRead;

    let api_key = std::env::var("ANTHROPIC_API_KEY").map_err(|_| "ANTHROPIC_API_KEY not set".to_string())?;
    let model = std::env::var("IDE2_LLM_MODEL").unwrap_or_else(|_| "claude-sonnet-4-6".to_string());

    let api_messages: Vec<serde_json::Value> = messages
        .iter()
        .filter(|m| matches!(m.role, ChatRole::User | ChatRole::Assistant))
        .map(|m| {
            let role = match m.role {
                ChatRole::Assistant => "assistant",
                _ => "user",
            };
            serde_json::json!({ "role": role, "content": m.content })
        })
        .collect();

    let body = serde_json::json!({
        "model": model,
        "max_tokens": 2048,
        "stream": true,
        "messages": api_messages,
    });

    let client = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(120))
        .build()
        .map_err(|e| format!("HTTP client init failed: {e}"))?;
    let resp = client
        .post("https://api.anthropic.com/v1/messages")
        .header("x-api-key", api_key)
        .header("anthropic-version", "2023-06-01")
        .header("content-type", "application/json")
        .json(&body)
        .send()
        .map_err(|e| format!("API request failed: {e}"))?;

    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().unwrap_or_default();
        let msg = serde_json::from_str::<serde_json::Value>(&body)
            .ok()
            .and_then(|v| v["error"]["message"].as_str().map(|s| s.to_string()))
            .unwrap_or(body);
        return Err(format!("API error ({status}): {msg}"));
    }

    // Anthropic streams Server-Sent Events: `data: {json}` lines, where
    // `content_block_delta` events carry `delta.text` chunks.
    let reader = std::io::BufReader::new(resp);
    for line in reader.lines() {
        let Ok(line) = line else { break };
        let Some(data) = line.strip_prefix("data: ") else {
            continue;
        };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(data) else {
            continue;
        };
        if v["type"] == "content_block_delta" {
            if let Some(t) = v["delta"]["text"].as_str() {
                on_delta(t);
            }
        }
    }
    Ok(())
}

#[allow(dead_code)] // kept as the offline fallback responder
fn stub_reply(prompt: &str) -> String {
    let trimmed = prompt.trim();
    if trimmed.eq_ignore_ascii_case("help") {
        return [
            "**ide_2 chat — stub responder.**",
            "",
            "Wire a real backend in `crates/ai` to get useful answers. Until then:",
            "- Type any message and press Enter; you'll get this echo.",
            "- `Cmd+L` toggles the panel.",
            "- Triple-backtick `code` blocks render in a different color.",
        ]
        .join("\n");
    }
    format!(
        "(stub) Received: \"{}\"\n\nA real reply will come from `crates/ai` once you wire an LLM \
         (Copilot / OpenAI / Anthropic). The chat-panel rendering, input, and history are working.",
        trimmed
    )
}
