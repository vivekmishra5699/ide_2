//! Minimal Chrome DevTools Protocol client.
//!
//! CDP is JSON-RPC-ish over a single WebSocket:
//!   * Commands: `{id, method, params, sessionId?}` → `{id, result | error, sessionId?}`
//!   * Events:   `{method, params, sessionId?}` (no id)
//!
//! We multiplex commands by numeric id and fan events out via a broadcast
//! channel. A [`CdpClient`] represents the browser-wide connection; to drive
//! a specific page, attach to its target and pass the resulting `session_id`
//! on each command.

use crate::error::{BrowserError, BrowserResult};
use dashmap::DashMap;
use futures::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use tokio::sync::{broadcast, oneshot};
use tokio_tungstenite::tungstenite::Message;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CdpEvent {
    pub method: String,
    #[serde(default)]
    pub params: Value,
    #[serde(rename = "sessionId", skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RawIncoming {
    #[serde(default)]
    id: Option<i64>,
    #[serde(default)]
    method: Option<String>,
    #[serde(default)]
    params: Value,
    #[serde(default)]
    result: Option<Value>,
    #[serde(default)]
    error: Option<RawError>,
    #[serde(default, rename = "sessionId")]
    session_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RawError {
    code: i64,
    message: String,
}

type PendingMap = DashMap<i64, oneshot::Sender<Result<Value, BrowserError>>>;

pub struct CdpClient {
    next_id: AtomicI64,
    pending: Arc<PendingMap>,
    tx: tokio::sync::mpsc::UnboundedSender<Message>,
    events_tx: broadcast::Sender<CdpEvent>,
}

impl CdpClient {
    /// Connect to a DevTools WebSocket endpoint.
    pub async fn connect(ws_url: &str) -> BrowserResult<Arc<Self>> {
        let (ws, _) = tokio_tungstenite::connect_async(ws_url).await?;
        let (mut write, mut read) = ws.split();

        let (outbox_tx, mut outbox_rx) = tokio::sync::mpsc::unbounded_channel::<Message>();
        let (events_tx, _) = broadcast::channel::<CdpEvent>(256);
        let pending: Arc<PendingMap> = Arc::new(DashMap::new());

        // Writer task: drain outbox onto the socket.
        tokio::spawn(async move {
            while let Some(msg) = outbox_rx.recv().await {
                if write.send(msg).await.is_err() {
                    break;
                }
            }
            let _ = write.close().await;
        });

        // Reader task: demux responses vs events.
        let pending_r = pending.clone();
        let events_r = events_tx.clone();
        tokio::spawn(async move {
            while let Some(next) = read.next().await {
                let text = match next {
                    Ok(Message::Text(t)) => t,
                    Ok(Message::Binary(b)) => String::from_utf8_lossy(&b).to_string(),
                    Ok(Message::Close(_)) => break,
                    Ok(_) => continue,
                    Err(e) => {
                        tracing::warn!("cdp read error: {e}");
                        break;
                    }
                };
                let incoming: RawIncoming = match serde_json::from_str(&text) {
                    Ok(v) => v,
                    Err(e) => {
                        tracing::warn!("cdp parse error: {e}");
                        continue;
                    }
                };
                if let Some(id) = incoming.id {
                    if let Some((_, sender)) = pending_r.remove(&id) {
                        let reply = if let Some(err) = incoming.error {
                            Err(BrowserError::Cdp {
                                code: err.code,
                                message: err.message,
                            })
                        } else {
                            Ok(incoming.result.unwrap_or(Value::Null))
                        };
                        let _ = sender.send(reply);
                    }
                } else if let Some(method) = incoming.method {
                    let ev = CdpEvent {
                        method,
                        params: incoming.params,
                        session_id: incoming.session_id,
                    };
                    let _ = events_r.send(ev);
                }
            }
            // Pending senders drop automatically when this task exits and
            // `pending_r` goes out of scope; outbox closure errors future
            // calls. No explicit drain needed.
        });

        Ok(Arc::new(Self {
            next_id: AtomicI64::new(1),
            pending,
            tx: outbox_tx,
            events_tx,
        }))
    }

    /// Subscribe to the firehose of CDP events. Callers typically filter by
    /// `method` / `session_id`.
    pub fn subscribe(&self) -> broadcast::Receiver<CdpEvent> {
        self.events_tx.subscribe()
    }

    /// Send a command and await its reply. Per-call timeout is 30s — CDP
    /// replies normally arrive in single-digit milliseconds, so a 30-second
    /// ceiling catches the "Chrome forgot about our message" case (which
    /// does happen on loaded dev-server pages) without hanging the caller.
    pub async fn send(
        &self,
        method: &str,
        params: Value,
        session_id: Option<&str>,
    ) -> BrowserResult<Value> {
        self.send_with_timeout(
            method,
            params,
            session_id,
            std::time::Duration::from_secs(30),
        )
        .await
    }

    pub async fn send_with_timeout(
        &self,
        method: &str,
        params: Value,
        session_id: Option<&str>,
        timeout: std::time::Duration,
    ) -> BrowserResult<Value> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let mut body = serde_json::json!({
            "id": id,
            "method": method,
            "params": params,
        });
        if let Some(sid) = session_id {
            body["sessionId"] = Value::String(sid.to_string());
        }
        let text = serde_json::to_string(&body)?;
        let (otx, orx) = oneshot::channel();
        self.pending.insert(id, otx);
        if self.tx.send(Message::Text(text.into())).is_err() {
            self.pending.remove(&id);
            return Err(BrowserError::Closed);
        }
        match tokio::time::timeout(timeout, orx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err(BrowserError::Closed),
            Err(_) => {
                self.pending.remove(&id);
                Err(BrowserError::Other(format!(
                    "CDP timeout after {:?} on {method}",
                    timeout
                )))
            }
        }
    }
}
