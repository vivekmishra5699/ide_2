//! Bridge to `crates/browser`: launches the user's Chrome/Edge with the
//! DevTools protocol enabled and mirrors the active tab into the IDE as a
//! live screenshot stream, with console and network capture alongside.
//!
//! Same shape as the LSP/AI bridges: a tokio runtime, commands in over a
//! channel, results out as `UserEvent`s. While the panel is open the worker
//! captures a frame every ~350 ms; PNGs are decoded on the worker so the
//! winit thread only ever uploads ready RGBA.

use std::sync::Arc;
use std::time::Duration;

use ide_browser::{Browser, ConsoleMessage, LaunchConfig, NetworkEvent, Page};
use tokio::sync::{mpsc, Mutex};
use winit::event_loop::EventLoopProxy;

use crate::UserEvent;

/// A decoded frame ready for the GPU.
#[derive(Debug)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

enum Cmd {
    /// Launch (if needed) and open `url` in the active tab.
    Open(String),
    Navigate(String),
    Back,
    Forward,
    Reload,
    /// Start / stop the periodic screenshot capture.
    SetLive(bool),
    Evaluate(String),
    Close,
}

pub struct BrowserBridge {
    tx: mpsc::UnboundedSender<Cmd>,
}

impl BrowserBridge {
    pub fn new(proxy: EventLoopProxy<UserEvent>) -> anyhow::Result<Self> {

        let (tx, rx) = mpsc::unbounded_channel();
        crate::rt::rt().spawn(worker(proxy, rx));
        Ok(Self {
            tx,
        })
    }

    pub fn open(&self, url: String) {
        let _ = self.tx.send(Cmd::Open(url));
    }
    pub fn navigate(&self, url: String) {
        let _ = self.tx.send(Cmd::Navigate(url));
    }
    pub fn back(&self) {
        let _ = self.tx.send(Cmd::Back);
    }
    pub fn forward(&self) {
        let _ = self.tx.send(Cmd::Forward);
    }
    pub fn reload(&self) {
        let _ = self.tx.send(Cmd::Reload);
    }
    pub fn set_live(&self, live: bool) {
        let _ = self.tx.send(Cmd::SetLive(live));
    }
    pub fn evaluate(&self, js: String) {
        let _ = self.tx.send(Cmd::Evaluate(js));
    }
    pub fn close(&self) {
        let _ = self.tx.send(Cmd::Close);
    }
}

struct State {
    browser: Option<Arc<Browser>>,
    page: Option<Page>,
    live: bool,
}

async fn worker(proxy: EventLoopProxy<UserEvent>, mut rx: mpsc::UnboundedReceiver<Cmd>) {
    let state = Arc::new(Mutex::new(State {
        browser: None,
        page: None,
        live: false,
    }));

    // Capture loop: independent of the command loop so a slow screenshot
    // never blocks navigation.
    {
        let state = state.clone();
        let proxy = proxy.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_millis(350));
            loop {
                ticker.tick().await;
                let (live, page) = {
                    let s = state.lock().await;
                    (s.live, s.page.clone())
                };
                if !live {
                    continue;
                }
                let Some(page) = page else { continue };
                match page.screenshot_base64().await {
                    Ok(b64) => {
                        if let Some(frame) = decode_png_b64(&b64) {
                            let _ = proxy.send_event(UserEvent::BrowserFrame(Arc::new(frame)));
                        }
                    }
                    Err(e) => tracing::debug!("screenshot failed: {e}"),
                }
                // Console + network + URL ride along at the same cadence.
                let url = page.current_url().await.unwrap_or_default();
                let console = page.console().await;
                let network = page.network().await;
                if !console.is_empty() || !network.is_empty() || !url.is_empty() {
                    let _ = proxy.send_event(UserEvent::BrowserActivity {
                        url,
                        console,
                        network,
                    });
                }
            }
        });
    }

    while let Some(cmd) = rx.recv().await {
        let mut s = state.lock().await;
        match cmd {
            Cmd::Open(url) => {
                if s.browser.is_none() {
                    let _ = proxy.send_event(UserEvent::BrowserStatus {
                        text: "Launching browser…".into(),
                        error: false,
                    });
                    let cfg = LaunchConfig {
                        initial_url: Some(url.clone()),
                        // Kept off-screen-ish: the IDE shows the mirror.
                        extra_args: vec!["--window-size=1280,800".into()],
                        ..LaunchConfig::default()
                    };
                    match Browser::launch(cfg).await {
                        Ok(b) => {
                            // Attach to the tab Chrome opened with the URL,
                            // else make one.
                            let page = match b.list_targets().await {
                                Ok(targets) => {
                                    let t = targets.into_iter().find(|t| t.ty == "page");
                                    match t {
                                        Some(t) => b.attach(t.target_id).await.ok(),
                                        None => None,
                                    }
                                }
                                Err(_) => None,
                            };
                            let page = match page {
                                Some(p) => Some(p),
                                None => b.new_page(Some(&url)).await.ok(),
                            };
                            if let Some(p) = &page {
                                let _ = p.enable_default_domains().await;
                                let _ = p.enable_log().await;
                                let _ = p.enable_network().await;
                            }
                            s.browser = Some(b);
                            s.page = page;
                            s.live = true;
                            let _ = proxy.send_event(UserEvent::BrowserStatus {
                                text: "Connected".into(),
                                error: false,
                            });
                        }
                        Err(e) => {
                            let _ = proxy.send_event(UserEvent::BrowserStatus {
                                text: format!("Could not launch a browser: {e}"),
                                error: true,
                            });
                        }
                    }
                } else if let Some(p) = &s.page {
                    if let Err(e) = p.navigate(&url).await {
                        let _ = proxy.send_event(UserEvent::BrowserStatus {
                            text: format!("Navigate failed: {e}"),
                            error: true,
                        });
                    }
                }
            }
            Cmd::Navigate(url) => {
                if let Some(p) = &s.page {
                    if let Err(e) = p.navigate(&url).await {
                        let _ = proxy.send_event(UserEvent::BrowserStatus {
                            text: format!("Navigate failed: {e}"),
                            error: true,
                        });
                    }
                }
            }
            Cmd::Back => {
                if let Some(p) = &s.page {
                    let _ = p.evaluate("history.back()").await;
                }
            }
            Cmd::Forward => {
                if let Some(p) = &s.page {
                    let _ = p.evaluate("history.forward()").await;
                }
            }
            Cmd::Reload => {
                if let Some(p) = &s.page {
                    let _ = p.reload().await;
                }
            }
            Cmd::SetLive(live) => {
                s.live = live && s.page.is_some();
            }
            Cmd::Evaluate(js) => {
                if let Some(p) = &s.page {
                    let out = match p.evaluate(&js).await {
                        Ok(v) => serde_json::to_string_pretty(&v).unwrap_or_default(),
                        Err(e) => format!("error: {e}"),
                    };
                    let _ = proxy.send_event(UserEvent::BrowserEvalResult { text: out });
                }
            }
            Cmd::Close => {
                if let Some(b) = s.browser.take() {
                    b.close().await;
                }
                s.page = None;
                s.live = false;
                let _ = proxy.send_event(UserEvent::BrowserStatus {
                    text: "Closed".into(),
                    error: false,
                });
            }
        }
    }
}

/// Decode a base64 PNG (CDP screenshot) into tightly packed RGBA8.
fn decode_png_b64(b64: &str) -> Option<Frame> {
    let bytes = base64_decode(b64)?;
    let decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    let mut reader = decoder.read_info().ok()?;
    let mut buf = vec![0u8; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buf).ok()?;
    let (w, h) = (info.width, info.height);
    let rgba = match info.color_type {
        png::ColorType::Rgba => {
            buf.truncate((w * h * 4) as usize);
            buf
        }
        png::ColorType::Rgb => {
            let mut out = Vec::with_capacity((w * h * 4) as usize);
            for px in buf[..(w * h * 3) as usize].chunks_exact(3) {
                out.extend_from_slice(px);
                out.push(255);
            }
            out
        }
        _ => return None,
    };
    Some(Frame {
        width: w,
        height: h,
        rgba,
    })
}

/// Minimal base64 decoder (standard alphabet, padding optional). Avoids
/// pulling in a crate for one call site.
fn base64_decode(s: &str) -> Option<Vec<u8>> {
    fn val(c: u8) -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => (c - b'A') as u32,
            b'a'..=b'z' => (c - b'a') as u32 + 26,
            b'0'..=b'9' => (c - b'0') as u32 + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return None,
        })
    }
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() * 3 / 4);
    let mut acc: u32 = 0;
    let mut bits = 0u32;
    for &c in bytes {
        if c == b'=' || c == b'\n' || c == b'\r' {
            continue;
        }
        acc = (acc << 6) | val(c)?;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((acc >> bits) & 0xff) as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_roundtrip_matches_known_vectors() {
        assert_eq!(base64_decode("aGVsbG8=").unwrap(), b"hello");
        assert_eq!(base64_decode("aGVsbG8").unwrap(), b"hello");
        assert_eq!(base64_decode("").unwrap(), b"");
        assert!(base64_decode("!!!").is_none());
    }

    #[test]
    fn decodes_a_tiny_png() {
        // Encode a 2x1 RGBA image and decode it back through the same path
        // the screenshot stream uses.
        let mut png_bytes = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut png_bytes, 2, 1);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            let mut w = enc.write_header().unwrap();
            w.write_image_data(&[255, 0, 0, 255, 0, 0, 255, 255]).unwrap();
        }
        // base64-encode by hand (standard alphabet).
        const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut b64 = String::new();
        for chunk in png_bytes.chunks(3) {
            let n = chunk.len();
            let v = (chunk[0] as u32) << 16
                | (*chunk.get(1).unwrap_or(&0) as u32) << 8
                | *chunk.get(2).unwrap_or(&0) as u32;
            b64.push(T[(v >> 18) as usize & 63] as char);
            b64.push(T[(v >> 12) as usize & 63] as char);
            b64.push(if n > 1 { T[(v >> 6) as usize & 63] as char } else { '=' });
            b64.push(if n > 2 { T[v as usize & 63] as char } else { '=' });
        }
        let f = decode_png_b64(&b64).expect("decode");
        assert_eq!((f.width, f.height), (2, 1));
        assert_eq!(f.rgba, vec![255, 0, 0, 255, 0, 0, 255, 255]);
    }
}
