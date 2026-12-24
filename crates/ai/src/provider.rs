use anyhow::Result;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};

/// Request for an inline code completion.
#[derive(Debug, Clone, Serialize)]
pub struct CompletionRequest {
    pub prefix: String,
    pub suffix: String,
    pub language: Option<String>,
    pub file_path: Option<String>,
    pub max_tokens: u32,
}

/// A message in a chat conversation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: Role,
    pub content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    System,
    User,
    Assistant,
}

/// A streamed chunk of a completion or chat response.
#[derive(Debug, Clone)]
pub struct StreamChunk {
    pub text: String,
    pub done: bool,
}

/// Trait for LLM providers (Claude, GPT, Ollama, etc.).
#[async_trait]
pub trait LlmProvider: Send + Sync {
    /// Get inline code completions.
    async fn complete(&self, request: CompletionRequest) -> Result<String>;

    /// Send a chat message and get a streaming response.
    async fn chat(
        &self,
        messages: Vec<ChatMessage>,
    ) -> Result<futures::stream::BoxStream<'static, Result<StreamChunk>>>;

    /// Provider name.
    fn name(&self) -> &str;
}
