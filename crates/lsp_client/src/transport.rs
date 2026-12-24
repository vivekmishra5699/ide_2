//! LSP message I/O. Framing is shared with DAP via `ide_jsonrpc`; only the
//! JSON-RPC envelope helpers (`make_request`, `make_notification`) live here.

use anyhow::Result;
use serde_json::Value;
use tokio::process::{ChildStdin, ChildStdout};
use tokio::sync::mpsc;

pub async fn read_messages(stdout: ChildStdout, tx: mpsc::Sender<Value>) {
    ide_jsonrpc::read_messages(stdout, tx, "LSP").await
}

pub async fn send_message(stdin: &mut ChildStdin, msg: &Value) -> Result<()> {
    ide_jsonrpc::send_message(stdin, msg).await
}

/// Builds a JSON-RPC request message.
pub fn make_request(id: i64, method: &str, params: Value) -> Value {
    serde_json::json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": method,
        "params": params
    })
}

/// Builds a JSON-RPC notification message (no id).
pub fn make_notification(method: &str, params: Value) -> Value {
    serde_json::json!({
        "jsonrpc": "2.0",
        "method": method,
        "params": params
    })
}
