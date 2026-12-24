use thiserror::Error;

#[derive(Debug, Error)]
pub enum BrowserError {
    #[error("no Chrome/Edge/Chromium binary found on this machine")]
    NoBrowserFound,

    #[error("failed to spawn browser: {0}")]
    Spawn(#[source] std::io::Error),

    #[error("browser DevTools endpoint did not become ready within timeout")]
    DevtoolsTimeout,

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("http error: {0}")]
    Http(#[from] reqwest::Error),

    #[error("websocket error: {0}")]
    WebSocket(#[from] tokio_tungstenite::tungstenite::Error),

    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("CDP error: {code} {message}")]
    Cdp { code: i64, message: String },

    #[error("CDP channel closed")]
    Closed,

    #[error("no active page/target")]
    NoActivePage,

    #[error("{0}")]
    Other(String),
}

pub type BrowserResult<T> = Result<T, BrowserError>;
