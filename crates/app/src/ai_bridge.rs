//! Bridge between the sync winit event loop and the async AI clients in
//! `crates/ai`.
//!
//! Mirrors `lsp::LspBridge`: owns a small tokio runtime, spawns work onto it,
//! and reports results back to the main thread as `UserEvent`s. Nothing here
//! blocks the winit thread.
//!
//! Two providers are supported. **Claude** talks to Anthropic directly (see
//! `ai::anthropic_stream`) and needs only `ANTHROPIC_API_KEY`. **Copilot** uses
//! `ide_ai::CopilotClient`, which authenticates through GitHub's device-code
//! flow — the user is shown a short code to enter at a URL, and we poll until
//! GitHub confirms. The resulting token is kept in the macOS Keychain
//! (`secrets.rs`) so sign-in survives a restart.

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use ide_ai::copilot::CopilotAuthState;
use ide_ai::CopilotClient;
use winit::event_loop::EventLoopProxy;

use crate::ai::{ChatMessage, ChatRole};
use crate::UserEvent;

/// A model offered by a provider, in the form the picker needs.
#[derive(Debug, Clone)]
pub struct ModelChoice {
    pub id: String,
    pub name: String,
    pub is_default: bool,
}

pub struct AiBridge {
    copilot: Arc<CopilotClient>,
}

impl AiBridge {
    pub fn new() -> Result<Self> {

        Ok(Self {
            copilot: Arc::new(CopilotClient::new()),
        })
    }

    /// Name of the GitHub sign-in in the secret store (the macOS Keychain;
    /// a file for test runs, see `secrets.rs`).
    const SECRET: &'static str = "copilot-auth";

    /// Where older versions kept the token in plain text, beside
    /// `settings.json`. Moved into the secret store on first read.
    fn legacy_auth_path() -> PathBuf {
        crate::settings::config_dir().join("copilot-auth.json")
    }

    /// Blocking (the Keychain may ask the user): call off the UI thread.
    fn load_auth() -> Option<CopilotAuthState> {
        let store = crate::secrets::store();
        let raw = crate::secrets::get_migrating(store.as_ref(), Self::SECRET, &Self::legacy_auth_path())?;
        serde_json::from_str(&raw).ok()
    }

    fn store_auth(state: &CopilotAuthState) {
        match serde_json::to_string(state) {
            Ok(json) => {
                if let Err(e) = crate::secrets::store().set(Self::SECRET, &json) {
                    tracing::warn!("could not keep the Copilot sign-in: {e}");
                }
            }
            Err(e) => tracing::warn!("could not serialize Copilot auth: {e}"),
        }
    }

    fn clear_auth() {
        crate::secrets::store().delete(Self::SECRET);
        let _ = std::fs::remove_file(Self::legacy_auth_path());
    }

    /// Reload a cached token at startup. Emits `CopilotSignedIn` if one is
    /// present so the UI comes up already authenticated.
    pub fn restore_copilot_auth(&self, proxy: EventLoopProxy<UserEvent>) {
        let copilot = self.copilot.clone();
        crate::rt::rt().spawn(async move {
            let Ok(Some(state)) = tokio::task::spawn_blocking(Self::load_auth).await else { return };
            if state.github_token.is_none() {
                return;
            }
            copilot.set_auth(state).await;
            let info = copilot.get_account_info().await;
            let _ = proxy.send_event(UserEvent::CopilotSignedIn {
                username: info.username,
                plan: info.plan,
            });
        });
    }

    /// Begin GitHub's device-code flow. Emits `CopilotDeviceCode` with the code
    /// to display, then polls until the user authorizes (or it expires) and
    /// finally emits `CopilotSignedIn`.
    pub fn copilot_sign_in(&self, proxy: EventLoopProxy<UserEvent>) {
        let copilot = self.copilot.clone();
        crate::rt::rt().spawn(async move {
            let device = match copilot.request_device_code().await {
                Ok(d) => d,
                Err(e) => {
                    let _ = proxy.send_event(UserEvent::CopilotError {
                        message: format!("Could not start sign-in: {e}"),
                    });
                    return;
                }
            };
            let _ = proxy.send_event(UserEvent::CopilotDeviceCode {
                user_code: device.user_code.clone(),
                verification_uri: device.verification_uri.clone(),
            });

            // Blocks until the user completes the browser step or it expires.
            match copilot
                .poll_for_token(&device.device_code, device.interval)
                .await
            {
                Ok(_token) => {
                    let state = copilot.get_auth().await;
                    Self::store_auth(&state);
                    let info = copilot.get_account_info().await;
                    let _ = proxy.send_event(UserEvent::CopilotSignedIn {
                        username: info.username,
                        plan: info.plan,
                    });
                }
                Err(e) => {
                    let _ = proxy.send_event(UserEvent::CopilotError {
                        message: format!("Sign-in did not complete: {e}"),
                    });
                }
            }
        });
    }

    pub fn copilot_sign_out(&self, proxy: EventLoopProxy<UserEvent>) {
        let copilot = self.copilot.clone();
        crate::rt::rt().spawn(async move {
            copilot.sign_out().await;
            Self::clear_auth();
            let _ = proxy.send_event(UserEvent::CopilotSignedOut);
        });
    }

    /// Fetch the account's available models for the picker.
    pub fn copilot_list_models(&self, proxy: EventLoopProxy<UserEvent>) {
        let copilot = self.copilot.clone();
        crate::rt::rt().spawn(async move {
            match copilot.list_models().await {
                Ok(models) => {
                    let models = models
                        .into_iter()
                        // Only models the picker is meant to offer.
                        .filter(|m| m.model_picker_enabled && m.supports_streaming)
                        .map(|m| ModelChoice {
                            id: m.id,
                            name: m.name,
                            is_default: m.is_default,
                        })
                        .collect();
                    let _ = proxy.send_event(UserEvent::CopilotModels { models });
                }
                Err(e) => {
                    let _ = proxy.send_event(UserEvent::CopilotError {
                        message: format!("Could not list models: {e}"),
                    });
                }
            }
        });
    }

    /// Request an inline (ghost-text) completion at a cursor position. The
    /// reply carries the buffer version and offset it was computed for so the
    /// app can discard it if the user has since typed. `req` comes from
    /// `inline_policy::build_request`, which has already refused files that
    /// must not be sent.
    pub fn copilot_inline_complete(&self, proxy: EventLoopProxy<UserEvent>, file_uri: String, version: u64, offset: usize, req: crate::inline_policy::InlineRequest) {
        crate::inline_policy::record(true);
        if let Some(capture) = crate::settings_app::copilot_stub() {
            // Test runs: write down what would have been sent; answer with
            // a fixed suggestion.
            use std::io::Write;
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&capture) {
                let _ = writeln!(f, "{}", serde_json::to_string(&req).unwrap_or_default());
            }
            let _ = proxy.send_event(UserEvent::InlineCompletionResult { file_uri, version, offset, text: "stub_suggestion()".into() });
            return;
        }
        let copilot = self.copilot.clone();
        crate::rt::rt().spawn(async move {
            match copilot.complete(&req.prefix, &req.suffix, &req.language).await {
                Ok(text) => {
                    let text = text.trim_end().to_string();
                    if text.is_empty() {
                        return;
                    }
                    let _ = proxy.send_event(UserEvent::InlineCompletionResult {
                        file_uri,
                        version,
                        offset,
                        text,
                    });
                }
                Err(e) => tracing::debug!("inline completion failed: {e}"),
            }
        });
    }

    /// Stream a chat reply from Copilot, emitting `ChatAssistantDelta` per
    /// chunk and `ChatAssistantDone` at the end.
    pub fn copilot_chat(
        &self,
        proxy: EventLoopProxy<UserEvent>,
        model: Option<String>,
        messages: Vec<ChatMessage>,
    ) {
        let copilot = self.copilot.clone();
        let wire: Vec<(String, String)> = messages
            .iter()
            .filter(|m| !matches!(m.role, ChatRole::System))
            .map(|m| {
                let role = match m.role {
                    ChatRole::Assistant => "assistant",
                    _ => "user",
                };
                (role.to_string(), m.content.clone())
            })
            .collect();

        crate::rt::rt().spawn(async move {
            // Tools are off for now: accepting a tool call means executing file
            // and terminal actions, which needs its own review path first.
            let resp = match copilot.chat_stream(wire, model, false).await {
                Ok(r) => r,
                Err(e) => {
                    let _ = proxy.send_event(UserEvent::ChatAssistantDelta {
                        content: format!("\n**Copilot error:** {e}\n"),
                    });
                    let _ = proxy.send_event(UserEvent::ChatAssistantDone);
                    return;
                }
            };
            stream_openai_sse(resp, &proxy).await;
            let _ = proxy.send_event(UserEvent::ChatAssistantDone);
        });
    }
}

/// Consume an OpenAI-style SSE stream, forwarding each content delta.
///
/// Chunks arrive on arbitrary byte boundaries, so a partial trailing line is
/// held back and completed by the next chunk.
async fn stream_openai_sse(mut resp: reqwest::Response, proxy: &EventLoopProxy<UserEvent>) {
    let mut pending = String::new();
    loop {
        let chunk = match resp.chunk().await {
            Ok(Some(c)) => c,
            Ok(None) => break,
            Err(e) => {
                tracing::warn!("Copilot stream error: {e}");
                break;
            }
        };
        pending.push_str(&String::from_utf8_lossy(&chunk));
        // Process only whole lines; keep the remainder for the next chunk.
        while let Some(nl) = pending.find('\n') {
            let line = pending[..nl].trim_end_matches('\r').to_string();
            pending.drain(..=nl);
            let Some(data) = line.strip_prefix("data: ") else {
                continue;
            };
            if data.trim() == "[DONE]" {
                return;
            }
            let Ok(v) = serde_json::from_str::<serde_json::Value>(data) else {
                continue;
            };
            if let Some(text) = v["choices"][0]["delta"]["content"].as_str() {
                if !text.is_empty() {
                    let _ = proxy.send_event(UserEvent::ChatAssistantDelta {
                        content: text.to_string(),
                    });
                }
            }
        }
    }
}
