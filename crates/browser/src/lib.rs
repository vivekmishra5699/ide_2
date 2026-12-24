//! Chrome DevTools Protocol (CDP) client that drives the user's installed
//! Chrome or Edge as an embedded browser.
//!
//! Architecture:
//!   * [`launch`] finds Chrome/Edge on the user's machine, spawns it with
//!     `--remote-debugging-port=<n>`, and returns the WebSocket URL exposed
//!     by DevTools.
//!   * [`cdp::CdpClient`] is a minimal async JSON-RPC client over that
//!     WebSocket. It matches responses to commands by id and fans events out
//!     to subscribers.
//!   * [`session::Browser`] and [`session::Page`] wrap the raw client with
//!     high-level methods (navigate, evaluate, screenshot, ...). These are
//!     the surfaces Tauri commands and agent tools should call.

pub mod cdp;
pub mod endpoint;
pub mod error;
pub mod launch;
pub mod session;

pub use error::{BrowserError, BrowserResult};
pub use launch::{BrowserKind, LaunchConfig, LaunchedBrowser};
pub use session::{Browser, ConsoleMessage, NetworkEvent, Page, TargetInfo};
