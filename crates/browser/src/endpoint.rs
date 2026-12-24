//! Shared on-disk pointer to the currently-running browser.
//!
//! The UI panel launches Chrome/Edge in the main process; the `ide2 browser`
//! CLI (used by the Claude Code agent via Bash) runs in a short-lived child
//! process. Without a handoff, the child would either launch a second Chrome
//! or be unable to reach the first.
//!
//! This file is that handoff: the launcher writes `{ws_url, debug_port}` to a
//! well-known path, and every other consumer reads it before connecting.

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Endpoint {
    pub ws_url: String,
    pub debug_port: u16,
}

pub fn endpoint_path() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_default()
        .join("ide2")
        .join("browser")
        .join("endpoint.json")
}

pub fn write(ep: &Endpoint) -> std::io::Result<()> {
    let path = endpoint_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_vec(ep).map_err(std::io::Error::other)?;
    // Write to tmp + rename so concurrent readers never observe a partial
    // file.
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, &json)?;
    fs::rename(&tmp, &path)?;
    Ok(())
}

pub fn read() -> std::io::Result<Option<Endpoint>> {
    let path = endpoint_path();
    match fs::read(&path) {
        Ok(bytes) => {
            let ep: Endpoint = serde_json::from_slice(&bytes)
                .map_err(std::io::Error::other)?;
            Ok(Some(ep))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

pub fn clear() {
    let _ = fs::remove_file(endpoint_path());
}
