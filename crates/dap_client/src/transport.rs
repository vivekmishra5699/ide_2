//! DAP message I/O. Framing is shared with LSP via `ide_jsonrpc`.
//!
//! DAP messages don't carry the JSON-RPC envelope (no `jsonrpc` field) — the
//! caller builds bare `seq`/`command`/`arguments` objects, so there are no
//! envelope helpers here, just framing. Adapters talk over a child's stdio or
//! a TCP socket; both are plain byte streams.

use anyhow::Result;
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc;

pub async fn read_messages<R: AsyncRead + Unpin>(reader: R, tx: mpsc::Sender<Value>) {
    ide_jsonrpc::read_messages(reader, tx, "DAP").await
}

pub async fn send_message<W: AsyncWrite + Unpin + ?Sized>(writer: &mut W, msg: &Value) -> Result<()> {
    ide_jsonrpc::send_message(writer, msg).await
}
