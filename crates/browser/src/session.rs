//! High-level browser / page sessions built on the CDP client.
//!
//! A [`Browser`] owns the WebSocket connection and the captured event history
//! (console, network). A [`Page`] is a convenience handle for a specific CDP
//! session (tab) exposing the operations an AI agent cares about: navigate,
//! evaluate JS, screenshot, inspect the DOM, list console/network traffic.

use crate::cdp::{CdpClient, CdpEvent};
use crate::endpoint::{self, Endpoint};
use crate::error::{BrowserError, BrowserResult};
use crate::launch::{LaunchConfig, LaunchedBrowser, launch};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::process::Child;
use tokio::sync::Mutex;

/// Per-session cap on captured console/network events. Prevents a verbose dev
/// page that the frontend stops draining from accumulating forever.
const MAX_PER_SESSION: usize = 1000;

/// Push `item` into `map[sid]`, dropping the oldest entry once the per-session
/// vector reaches `cap`. Holding the mutex across `.push`/`.remove` is fine —
/// no `.await` inside the critical section.
async fn push_capped<T: Send>(
    map: &Arc<Mutex<HashMap<String, Vec<T>>>>,
    sid: String,
    item: T,
    cap: usize,
) {
    let mut guard = map.lock().await;
    let v = guard.entry(sid).or_default();
    if v.len() >= cap {
        v.remove(0);
    }
    v.push(item);
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TargetInfo {
    #[serde(rename = "targetId")]
    pub target_id: String,
    #[serde(rename = "type")]
    pub ty: String,
    pub title: String,
    pub url: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ConsoleMessage {
    pub level: String,
    pub text: String,
    pub url: Option<String>,
    pub line_number: Option<u32>,
    pub timestamp_ms: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct NetworkEvent {
    pub kind: &'static str, // "request" | "response" | "failed" | "finished"
    pub request_id: String,
    pub url: Option<String>,
    pub method: Option<String>,
    pub status: Option<i64>,
    pub mime_type: Option<String>,
    pub error_text: Option<String>,
    pub timestamp_ms: f64,
}

pub struct Browser {
    client: Arc<CdpClient>,
    /// Keep the child process handle so the browser is torn down when this
    /// struct is dropped.
    _process: Mutex<Option<Child>>,
    pub debug_port: u16,
    pub ws_url: String,
    /// Captured console messages per session (page).
    console: Arc<Mutex<HashMap<String, Vec<ConsoleMessage>>>>,
    /// Captured network events per session (page).
    network: Arc<Mutex<HashMap<String, Vec<NetworkEvent>>>>,
}

impl Browser {
    /// Launch a new browser and connect its CDP WebSocket. Also publishes
    /// `<data_local>/ide2/browser/endpoint.json` so the CLI (used by external
    /// agents via Bash) can attach to the same browser.
    pub async fn launch(cfg: LaunchConfig) -> BrowserResult<Arc<Self>> {
        let LaunchedBrowser {
            ws_url,
            debug_port,
            process,
            ..
        } = launch(cfg).await?;
        let client = CdpClient::connect(&ws_url).await?;
        if let Err(e) = endpoint::write(&Endpoint {
            ws_url: ws_url.clone(),
            debug_port,
        }) {
            tracing::warn!("could not publish browser endpoint: {e}");
        }
        let me = Arc::new(Self {
            client,
            _process: Mutex::new(Some(process)),
            debug_port,
            ws_url,
            console: Arc::new(Mutex::new(HashMap::new())),
            network: Arc::new(Mutex::new(HashMap::new())),
        });
        me.clone().spawn_event_pump();
        Ok(me)
    }

    /// Attach to a browser that is already running at `ws_url` (no child
    /// process owned). Used by the short-lived `ide2 browser` CLI so the
    /// agent's commands act on the same Chrome the UI launched.
    pub async fn attach_existing(ws_url: &str) -> BrowserResult<Arc<Self>> {
        let client = CdpClient::connect(ws_url).await?;
        let me = Arc::new(Self {
            client,
            _process: Mutex::new(None),
            debug_port: 0,
            ws_url: ws_url.to_string(),
            console: Arc::new(Mutex::new(HashMap::new())),
            network: Arc::new(Mutex::new(HashMap::new())),
        });
        me.clone().spawn_event_pump();
        Ok(me)
    }

    fn spawn_event_pump(self: Arc<Self>) {
        let mut rx = self.client.subscribe();
        let console = self.console.clone();
        let network = self.network.clone();
        tokio::spawn(async move {
            while let Ok(ev) = rx.recv().await {
                let Some(sid) = ev.session_id.clone() else { continue };
                match ev.method.as_str() {
                    "Runtime.consoleAPICalled" => {
                        if let Some(msg) = parse_console_api(&ev) {
                            push_capped(&console, sid, msg, MAX_PER_SESSION).await;
                        }
                    }
                    "Log.entryAdded" => {
                        if let Some(msg) = parse_log_entry(&ev) {
                            push_capped(&console, sid, msg, MAX_PER_SESSION).await;
                        }
                    }
                    "Network.requestWillBeSent" => {
                        push_capped(&network, sid, parse_request(&ev), MAX_PER_SESSION).await;
                    }
                    "Network.responseReceived" => {
                        push_capped(&network, sid, parse_response(&ev), MAX_PER_SESSION).await;
                    }
                    "Network.loadingFailed" => {
                        push_capped(&network, sid, parse_failed(&ev), MAX_PER_SESSION).await;
                    }
                    _ => {}
                }
            }
        });
    }

    pub async fn list_targets(&self) -> BrowserResult<Vec<TargetInfo>> {
        let res = self.client.send("Target.getTargets", json!({}), None).await?;
        let list = res["targetInfos"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        Ok(list
            .into_iter()
            .filter_map(|v| serde_json::from_value(v).ok())
            .collect())
    }

    /// Attach to (or create) a page and return a [`Page`] handle.
    pub async fn new_page(self: &Arc<Self>, url: Option<&str>) -> BrowserResult<Page> {
        let target = self
            .client
            .send(
                "Target.createTarget",
                json!({ "url": url.unwrap_or("about:blank") }),
                None,
            )
            .await?;
        let target_id = target["targetId"]
            .as_str()
            .ok_or_else(|| BrowserError::Other("Target.createTarget missing targetId".into()))?
            .to_string();
        self.attach(target_id).await
    }

    pub async fn attach(self: &Arc<Self>, target_id: String) -> BrowserResult<Page> {
        self.attach_with(target_id, true).await
    }

    /// Attach to a target. `enable_all_domains = false` skips the bulk
    /// `Page/Runtime/Log/Network/DOM .enable` calls which on a live HMR dev
    /// page can stall under the current-thread CLI runtime. Short-lived CLI
    /// commands should enable only what they need.
    pub async fn attach_with(
        self: &Arc<Self>,
        target_id: String,
        enable_all_domains: bool,
    ) -> BrowserResult<Page> {
        let res = self
            .client
            .send(
                "Target.attachToTarget",
                json!({ "targetId": target_id, "flatten": true }),
                None,
            )
            .await?;
        let session_id = res["sessionId"]
            .as_str()
            .ok_or_else(|| BrowserError::Other("attachToTarget missing sessionId".into()))?
            .to_string();
        let page = Page {
            browser: self.clone(),
            target_id,
            session_id,
        };
        if enable_all_domains {
            page.enable_default_domains().await?;
        }
        Ok(page)
    }

    /// Close the browser (terminates the child process).
    pub async fn close(&self) {
        let _ = self
            .client
            .send("Browser.close", json!({}), None)
            .await;
        if let Some(mut child) = self._process.lock().await.take() {
            let _ = child.kill().await;
            endpoint::clear();
        }
    }

    /// Drain captured console messages for a session.
    pub async fn take_console(&self, session_id: &str) -> Vec<ConsoleMessage> {
        self.console
            .lock()
            .await
            .get_mut(session_id)
            .map(std::mem::take)
            .unwrap_or_default()
    }

    /// Drain captured network events for a session.
    pub async fn take_network(&self, session_id: &str) -> Vec<NetworkEvent> {
        self.network
            .lock()
            .await
            .get_mut(session_id)
            .map(std::mem::take)
            .unwrap_or_default()
    }
}

#[derive(Clone)]
pub struct Page {
    browser: Arc<Browser>,
    pub target_id: String,
    pub session_id: String,
}

impl Page {
    async fn send(&self, method: &str, params: Value) -> BrowserResult<Value> {
        self.browser
            .client
            .send(method, params, Some(&self.session_id))
            .await
    }

    pub async fn enable_default_domains(&self) -> BrowserResult<()> {
        // Page, Runtime, Log, Network, DOM — anything an AI devtools agent
        // needs to see events from.
        self.send("Page.enable", json!({})).await?;
        self.send("Runtime.enable", json!({})).await?;
        self.send("Log.enable", json!({})).await?;
        self.send("Network.enable", json!({})).await?;
        self.send("DOM.enable", json!({})).await?;
        Ok(())
    }

    pub async fn enable_log(&self) -> BrowserResult<()> {
        self.send("Runtime.enable", json!({})).await?;
        self.send("Log.enable", json!({})).await?;
        Ok(())
    }

    pub async fn enable_network(&self) -> BrowserResult<()> {
        self.send("Network.enable", json!({})).await?;
        Ok(())
    }

    pub async fn navigate(&self, url: &str) -> BrowserResult<()> {
        self.send("Page.navigate", json!({ "url": url })).await?;
        Ok(())
    }

    pub async fn reload(&self) -> BrowserResult<()> {
        self.send("Page.reload", json!({})).await?;
        Ok(())
    }

    pub async fn current_url(&self) -> BrowserResult<String> {
        let v = self
            .send(
                "Runtime.evaluate",
                json!({ "expression": "window.location.href", "returnByValue": true }),
                )
            .await?;
        Ok(v["result"]["value"].as_str().unwrap_or_default().to_string())
    }

    /// Evaluate JS in the page and return the result as JSON.
    pub async fn evaluate(&self, expression: &str) -> BrowserResult<Value> {
        let v = self
            .send(
                "Runtime.evaluate",
                json!({
                    "expression": expression,
                    "returnByValue": true,
                    "awaitPromise": true,
                    "userGesture": true,
                }),
            )
            .await?;
        if let Some(exception) = v.get("exceptionDetails") {
            return Err(BrowserError::Other(format!(
                "JS exception: {}",
                exception["text"].as_str().unwrap_or("unknown")
            )));
        }
        Ok(v["result"]["value"].clone())
    }

    /// Capture a PNG screenshot of the viewport, returned as base64.
    ///
    /// `fromSurface: true` captures from the GPU surface so we don't need
    /// the tab to be frontmost — critical for headless mode and also avoids
    /// stealing focus when running headful.
    pub async fn screenshot_base64(&self) -> BrowserResult<String> {
        let v = self
            .send(
                "Page.captureScreenshot",
                json!({
                    "format": "png",
                    "fromSurface": true,
                    "captureBeyondViewport": false,
                }),
            )
            .await?;
        Ok(v["data"].as_str().unwrap_or_default().to_string())
    }

    /// Full-page DOM snapshot (outer HTML of the document).
    pub async fn outer_html(&self) -> BrowserResult<String> {
        let doc = self.send("DOM.getDocument", json!({ "depth": -1 })).await?;
        let node_id = doc["root"]["nodeId"].as_i64().unwrap_or(0);
        let v = self
            .send("DOM.getOuterHTML", json!({ "nodeId": node_id }))
            .await?;
        Ok(v["outerHTML"].as_str().unwrap_or_default().to_string())
    }

    pub async fn console(&self) -> Vec<ConsoleMessage> {
        self.browser.take_console(&self.session_id).await
    }

    pub async fn network(&self) -> Vec<NetworkEvent> {
        self.browser.take_network(&self.session_id).await
    }

    /// Forward an arbitrary CDP command to this page. This is the escape
    /// hatch that gives the AI agent full devtools access — any CDP method
    /// (Performance, Emulation, Accessibility, ...) is reachable through it.
    pub async fn raw_cdp(&self, method: &str, params: Value) -> BrowserResult<Value> {
        self.send(method, params).await
    }
}

// ─── event parsing helpers ─────────────────────────────────────────────────

fn ts_ms(ev: &CdpEvent) -> f64 {
    ev.params["timestamp"].as_f64().unwrap_or(0.0) * 1000.0
}

fn parse_console_api(ev: &CdpEvent) -> Option<ConsoleMessage> {
    let level = ev.params["type"].as_str().unwrap_or("log").to_string();
    let mut text = String::new();
    if let Some(args) = ev.params["args"].as_array() {
        for a in args {
            if !text.is_empty() {
                text.push(' ');
            }
            if let Some(s) = a["value"].as_str() {
                text.push_str(s);
            } else if let Some(d) = a["description"].as_str() {
                text.push_str(d);
            } else {
                text.push_str(&a.to_string());
            }
        }
    }
    Some(ConsoleMessage {
        level,
        text,
        url: ev.params["stackTrace"]["callFrames"][0]["url"]
            .as_str()
            .map(ToOwned::to_owned),
        line_number: ev.params["stackTrace"]["callFrames"][0]["lineNumber"]
            .as_u64()
            .map(|n| n as u32),
        timestamp_ms: ev.params["timestamp"].as_f64().unwrap_or(0.0),
    })
}

fn parse_log_entry(ev: &CdpEvent) -> Option<ConsoleMessage> {
    let entry = &ev.params["entry"];
    Some(ConsoleMessage {
        level: entry["level"].as_str().unwrap_or("log").to_string(),
        text: entry["text"].as_str().unwrap_or_default().to_string(),
        url: entry["url"].as_str().map(ToOwned::to_owned),
        line_number: entry["lineNumber"].as_u64().map(|n| n as u32),
        timestamp_ms: entry["timestamp"].as_f64().unwrap_or(0.0),
    })
}

fn parse_request(ev: &CdpEvent) -> NetworkEvent {
    NetworkEvent {
        kind: "request",
        request_id: ev.params["requestId"].as_str().unwrap_or("").to_string(),
        url: ev.params["request"]["url"].as_str().map(ToOwned::to_owned),
        method: ev.params["request"]["method"].as_str().map(ToOwned::to_owned),
        status: None,
        mime_type: None,
        error_text: None,
        timestamp_ms: ts_ms(ev),
    }
}

fn parse_response(ev: &CdpEvent) -> NetworkEvent {
    NetworkEvent {
        kind: "response",
        request_id: ev.params["requestId"].as_str().unwrap_or("").to_string(),
        url: ev.params["response"]["url"].as_str().map(ToOwned::to_owned),
        method: None,
        status: ev.params["response"]["status"].as_i64(),
        mime_type: ev.params["response"]["mimeType"].as_str().map(ToOwned::to_owned),
        error_text: None,
        timestamp_ms: ts_ms(ev),
    }
}

fn parse_failed(ev: &CdpEvent) -> NetworkEvent {
    NetworkEvent {
        kind: "failed",
        request_id: ev.params["requestId"].as_str().unwrap_or("").to_string(),
        url: None,
        method: None,
        status: None,
        mime_type: None,
        error_text: ev.params["errorText"].as_str().map(ToOwned::to_owned),
        timestamp_ms: ts_ms(ev),
    }
}
