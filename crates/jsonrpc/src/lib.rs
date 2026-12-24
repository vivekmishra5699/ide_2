//! Content-Length JSON-RPC framing shared by `ide-lsp-client` and
//! `ide-dap-client`. Both protocols frame messages identically:
//!
//! ```text
//! Content-Length: <n>\r\n\r\n<n bytes of JSON>
//! ```
//!
//! This crate owns the I/O loop. Higher-level request/response correlation,
//! `jsonrpc` field handling, and method dispatch live in the protocol-specific
//! crates because LSP and DAP disagree on the message envelope shape.

use anyhow::{Context, Result};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;
use tracing::{debug, error};

/// Hard cap on a single message. Prevents OOM if the peer sends a malformed
/// (or attacker-controlled) Content-Length header.
pub const MAX_MESSAGE_SIZE: usize = 64 * 1024 * 1024;

/// Read framed messages from `stdout` and forward them on `tx`.
///
/// Returns when stdout closes, the channel closes, or a fatal I/O error
/// occurs. Per-message JSON errors are logged and skipped — a single bad
/// payload should not tear down the whole connection.
///
/// `proto_label` is purely for log readability ("LSP" / "DAP").
pub async fn read_messages<R: tokio::io::AsyncRead + Unpin>(
    stdout: R,
    tx: mpsc::Sender<Value>,
    proto_label: &'static str,
) {
    let mut reader = BufReader::new(stdout);
    let mut header_buf = String::new();

    loop {
        let mut content_length: Option<usize> = None;
        loop {
            header_buf.clear();
            match reader.read_line(&mut header_buf).await {
                Ok(0) => {
                    debug!("{} stdout closed", proto_label);
                    return;
                }
                Ok(_) => {
                    let line = header_buf.trim();
                    if line.is_empty() {
                        break;
                    }
                    if let Some(len_str) = line.strip_prefix("Content-Length: ") {
                        if let Ok(len) = len_str.trim().parse::<usize>() {
                            content_length = Some(len);
                        }
                    }
                }
                Err(e) => {
                    error!("Error reading {} header: {}", proto_label, e);
                    return;
                }
            }
        }

        let content_length = match content_length {
            Some(len) if len <= MAX_MESSAGE_SIZE => len,
            Some(len) => {
                error!("{} message too large: {} bytes (max {})", proto_label, len, MAX_MESSAGE_SIZE);
                continue;
            }
            None => {
                error!("Missing Content-Length header from {}", proto_label);
                continue;
            }
        };

        let mut body = vec![0u8; content_length];
        if let Err(e) = reader.read_exact(&mut body).await {
            error!("Error reading {} body: {}", proto_label, e);
            return;
        }

        match serde_json::from_slice::<Value>(&body) {
            Ok(msg) => {
                if tx.send(msg).await.is_err() {
                    debug!("{} message channel closed", proto_label);
                    return;
                }
            }
            Err(e) => {
                error!("Invalid JSON from {}: {}", proto_label, e);
            }
        }
    }
}

/// Write a framed message to `stdin`. Caller owns the JSON envelope.
pub async fn send_message<W: tokio::io::AsyncWrite + Unpin + ?Sized>(stdin: &mut W, msg: &Value) -> Result<()> {
    let body = serde_json::to_string(msg).context("Failed to serialize JSON-RPC message")?;
    let header = format!("Content-Length: {}\r\n\r\n", body.len());
    stdin.write_all(header.as_bytes()).await.context("Failed to write JSON-RPC header")?;
    stdin.write_all(body.as_bytes()).await.context("Failed to write JSON-RPC body")?;
    stdin.flush().await.context("Failed to flush JSON-RPC stdin")?;
    Ok(())
}
