//! Locate and launch the user's installed Chrome / Edge / Chromium with
//! `--remote-debugging-port` enabled.
//!
//! We intentionally use the user's existing browser (not a bundled one) so
//! they see an embedded view of their real browser. The DevTools
//! WebSocket endpoint is discovered by polling `http://127.0.0.1:<port>/json/version`.

use crate::error::{BrowserError, BrowserResult};
use serde::Deserialize;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;
use tokio::process::{Child, Command};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrowserKind {
    Chrome,
    Edge,
    Chromium,
    Brave,
}

impl BrowserKind {
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Chrome => "Google Chrome",
            Self::Edge => "Microsoft Edge",
            Self::Chromium => "Chromium",
            Self::Brave => "Brave",
        }
    }
}

#[derive(Debug, Clone)]
pub struct LaunchConfig {
    /// Debug port to ask Chrome for. `None` = let the OS pick a free one
    /// (Chrome writes the chosen port to the user-data dir's `DevToolsActivePort`).
    pub port: u16,
    /// Isolated user-data dir so the browser we spawn doesn't touch the
    /// user's normal profile. Defaults to `<data_local>/ide2/browser`.
    pub user_data_dir: Option<PathBuf>,
    /// Start headless if true. Full devtools access works either way.
    pub headless: bool,
    /// Preferred browser kind; first match wins.
    pub preferred: Option<BrowserKind>,
    /// Initial URL (optional).
    pub initial_url: Option<String>,
    /// Extra command-line flags.
    pub extra_args: Vec<String>,
}

impl Default for LaunchConfig {
    fn default() -> Self {
        Self {
            port: 9222,
            user_data_dir: None,
            headless: false,
            preferred: None,
            initial_url: None,
            extra_args: vec![],
        }
    }
}

pub struct LaunchedBrowser {
    pub kind: BrowserKind,
    pub binary: PathBuf,
    pub debug_port: u16,
    pub ws_url: String,
    pub user_data_dir: PathBuf,
    pub process: Child,
}

pub async fn launch(cfg: LaunchConfig) -> BrowserResult<LaunchedBrowser> {
    let (kind, binary) = find_browser(cfg.preferred).ok_or(BrowserError::NoBrowserFound)?;
    let user_data_dir = cfg.user_data_dir.unwrap_or_else(default_user_data_dir);
    std::fs::create_dir_all(&user_data_dir)?;

    let mut args: Vec<String> = vec![
        format!("--remote-debugging-port={}", cfg.port),
        format!("--user-data-dir={}", user_data_dir.display()),
        // Quiet down first-run UI that would otherwise block the window.
        "--no-first-run".into(),
        "--no-default-browser-check".into(),
        "--disable-features=Translate,OptimizationHints".into(),
    ];
    if cfg.headless {
        args.push("--headless=new".into());
        args.push("--disable-gpu".into());
    }
    args.extend(cfg.extra_args.iter().cloned());
    if let Some(url) = &cfg.initial_url {
        args.push(url.clone());
    }

    tracing::info!(?binary, port = cfg.port, "spawning browser");

    let process = Command::new(&binary)
        .args(&args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .stdin(Stdio::null())
        .spawn()
        .map_err(BrowserError::Spawn)?;

    let ws_url = wait_for_devtools(cfg.port, Duration::from_secs(15)).await?;

    Ok(LaunchedBrowser {
        kind,
        binary,
        debug_port: cfg.port,
        ws_url,
        user_data_dir,
        process,
    })
}

fn default_user_data_dir() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_default()
        .join("ide2")
        .join("browser")
}

/// Search in preferred order across the common install paths for each OS.
/// We return the *first* matching browser; callers can force a specific one
/// via `LaunchConfig::preferred`.
pub fn find_browser(preferred: Option<BrowserKind>) -> Option<(BrowserKind, PathBuf)> {
    let order = match preferred {
        Some(k) => vec![k],
        None => vec![
            BrowserKind::Chrome,
            BrowserKind::Edge,
            BrowserKind::Brave,
            BrowserKind::Chromium,
        ],
    };
    for kind in order {
        if let Some(p) = find_kind(kind) {
            return Some((kind, p));
        }
    }
    None
}

fn find_kind(kind: BrowserKind) -> Option<PathBuf> {
    for cand in candidates_for(kind) {
        let p = PathBuf::from(&cand);
        if p.is_file() {
            return Some(p);
        }
        if let Ok(resolved) = which::which(&cand) {
            return Some(resolved);
        }
    }
    None
}

#[cfg(target_os = "macos")]
fn candidates_for(kind: BrowserKind) -> Vec<String> {
    match kind {
        BrowserKind::Chrome => vec![
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome".into(),
            format!(
                "{}/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
                dirs::home_dir().map(|h| h.display().to_string()).unwrap_or_default()
            ),
            "google-chrome".into(),
        ],
        BrowserKind::Edge => vec![
            "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge".into(),
            "microsoft-edge".into(),
        ],
        BrowserKind::Chromium => vec![
            "/Applications/Chromium.app/Contents/MacOS/Chromium".into(),
            "chromium".into(),
        ],
        BrowserKind::Brave => vec![
            "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser".into(),
            "brave".into(),
        ],
    }
}

#[cfg(target_os = "linux")]
fn candidates_for(kind: BrowserKind) -> Vec<String> {
    match kind {
        BrowserKind::Chrome => vec![
            "/usr/bin/google-chrome".into(),
            "/usr/bin/google-chrome-stable".into(),
            "google-chrome".into(),
            "google-chrome-stable".into(),
        ],
        BrowserKind::Edge => vec![
            "/usr/bin/microsoft-edge".into(),
            "microsoft-edge".into(),
        ],
        BrowserKind::Chromium => vec![
            "/usr/bin/chromium".into(),
            "/usr/bin/chromium-browser".into(),
            "chromium".into(),
            "chromium-browser".into(),
        ],
        BrowserKind::Brave => vec![
            "/usr/bin/brave-browser".into(),
            "brave-browser".into(),
        ],
    }
}

#[cfg(target_os = "windows")]
fn candidates_for(kind: BrowserKind) -> Vec<String> {
    let pf = std::env::var("ProgramFiles").unwrap_or_else(|_| "C:\\Program Files".into());
    let pfx86 = std::env::var("ProgramFiles(x86)")
        .unwrap_or_else(|_| "C:\\Program Files (x86)".into());
    let local = std::env::var("LOCALAPPDATA").unwrap_or_default();
    match kind {
        BrowserKind::Chrome => vec![
            format!("{pf}\\Google\\Chrome\\Application\\chrome.exe"),
            format!("{pfx86}\\Google\\Chrome\\Application\\chrome.exe"),
            format!("{local}\\Google\\Chrome\\Application\\chrome.exe"),
        ],
        BrowserKind::Edge => vec![
            format!("{pf}\\Microsoft\\Edge\\Application\\msedge.exe"),
            format!("{pfx86}\\Microsoft\\Edge\\Application\\msedge.exe"),
        ],
        BrowserKind::Chromium => vec![format!("{local}\\Chromium\\Application\\chrome.exe")],
        BrowserKind::Brave => vec![
            format!("{pf}\\BraveSoftware\\Brave-Browser\\Application\\brave.exe"),
            format!("{pfx86}\\BraveSoftware\\Brave-Browser\\Application\\brave.exe"),
        ],
    }
}

#[derive(Debug, Deserialize)]
struct VersionInfo {
    #[serde(rename = "webSocketDebuggerUrl")]
    web_socket_debugger_url: String,
}

async fn wait_for_devtools(port: u16, timeout: Duration) -> BrowserResult<String> {
    let url = format!("http://127.0.0.1:{port}/json/version");
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(2))
        .build()?;
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        match client.get(&url).send().await {
            Ok(r) if r.status().is_success() => {
                let v: VersionInfo = r.json().await?;
                return Ok(v.web_socket_debugger_url);
            }
            _ => {}
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(BrowserError::DevtoolsTimeout);
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
}
