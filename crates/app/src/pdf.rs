//! PDF tabs: a `.pdf` opens in a tab shown by a native web view (WebKit
//! draws PDF itself: pages, scrolling, selection, pinch zoom), the way
//! image tabs show pictures. The tab is an `OpenFile` with `pdf` set and an
//! empty buffer (`is_doc()` is false), so tabs, splits and the explorer
//! treat it like any other file.
//!
//! The document is served over the `ide2pdf:` scheme (only the tab's own
//! file). Zoom In / Out / Reset (⌘= ⌘- ⌘0) set the page zoom; Find (⌘F,
//! then Enter / ⌘G) asks WebKit to find the text in the document. The view
//! sits over the editor area of the pane showing the tab and is hidden
//! while a menu, the palette or the settings page is up (nothing can be
//! drawn over a native view).

use std::borrow::Cow;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use wry::dpi::{PhysicalPosition, PhysicalSize};
use wry::http::Response;
use wry::{Rect, WebView, WebViewBuilder};

use crate::{App, OpenFile};

pub const SCHEME: &str = "ide2pdf";

/// The view id of a PDF tab made before the window existed (`open_pdf`).
const PENDING: u32 = u32::MAX - 1;

pub fn is_pdf_path(p: &Path) -> bool {
    p.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("pdf"))
}

struct Entry {
    view: WebView,
    path: PathBuf,
    rect: Option<(i32, i32, u32, u32)>,
    visible: bool,
    zoom: f64,
    /// Results the web view reported back (find, probe), shown by `dump`.
    report: Arc<Mutex<Vec<String>>>,
}

#[derive(Default)]
pub struct PdfViews {
    map: HashMap<u32, Entry>,
    next_id: u32,
}

fn serve(path: &Path) -> Response<Cow<'static, [u8]>> {
    match std::fs::read(path) {
        Ok(bytes) => Response::builder().status(200).header("Content-Type", "application/pdf").body(Cow::Owned(bytes)).unwrap(),
        Err(e) => Response::builder().status(404).header("Content-Type", "text/plain").body(Cow::Owned(e.to_string().into_bytes())).unwrap(),
    }
}

/// `-[WKWebView findString:withConfiguration:completionHandler:]`
/// (macOS 11): select the next match; the result goes to `report`.
#[cfg(target_os = "macos")]
fn wk_find(view: &WebView, query: &str, backwards: bool, report: Arc<Mutex<Vec<String>>>) {
    use objc2::runtime::{AnyObject, Bool};
    use objc2::{class, msg_send};
    use wry::WebViewExtMacOS;
    let wk = view.webview();
    let wk_ptr = objc2::rc::Retained::as_ptr(&wk) as *mut AnyObject;
    let Ok(c) = std::ffi::CString::new(query) else { return };
    let q = query.to_string();
    let block = block2::RcBlock::new(move |result: *mut AnyObject| {
        let found: bool = if result.is_null() { false } else { unsafe { msg_send![result, matchFound] } };
        if let Ok(mut r) = report.lock() {
            r.push(format!("find {q:?} found={found}"));
        }
    });
    // SAFETY: AppKit / WebKit calls on the main thread with live objects.
    unsafe {
        let s: *mut AnyObject = msg_send![class!(NSString), stringWithUTF8String: c.as_ptr()];
        let cfg: *mut AnyObject = msg_send![class!(WKFindConfiguration), new];
        if cfg.is_null() || s.is_null() {
            return;
        }
        let _: () = msg_send![cfg, setBackwards: Bool::new(backwards)];
        let _: () = msg_send![cfg, setWraps: Bool::new(true)];
        let _: () = msg_send![wk_ptr, findString: s, withConfiguration: cfg, completionHandler: &*block];
        let _: () = msg_send![cfg, release];
    }
}

#[cfg(not(target_os = "macos"))]
fn wk_find(_view: &WebView, _query: &str, _backwards: bool, _report: Arc<Mutex<Vec<String>>>) {}

impl PdfViews {
    /// A web view for `path`, hidden until `sync` places it.
    fn open(&mut self, window: &winit::window::Window, path: &Path, background: [f32; 4]) -> Result<u32, String> {
        self.next_id += 1;
        let id = self.next_id;
        let file = path.to_path_buf();
        let b = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
        let name: String = path.file_name().and_then(|n| n.to_str()).unwrap_or("document.pdf").chars().map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' { c } else { '_' }).collect();
        let view = WebViewBuilder::new()
            .with_bounds(Rect { position: PhysicalPosition::new(0, 0).into(), size: PhysicalSize::new(1u32, 1u32).into() })
            .with_visible(false)
            .with_background_color((b(background[0]), b(background[1]), b(background[2]), 255))
            .with_accept_first_mouse(true)
            .with_custom_protocol(SCHEME.to_string(), move |_view, _request| serve(&file))
            // Only the document itself: links inside a PDF open nothing.
            .with_navigation_handler(|url| url.starts_with("ide2pdf:") || url.starts_with("about:"))
            .with_url(format!("{SCHEME}://localhost/{name}"))
            .build_as_child(window)
            .map_err(|e| e.to_string())?;
        self.map.insert(id, Entry { view, path: path.to_path_buf(), rect: None, visible: false, zoom: 1.0, report: Arc::new(Mutex::new(Vec::new())) });
        Ok(id)
    }

    /// Place each view over its rect (logical px) and hide the others.
    fn sync(&mut self, rects: &[(u32, (f32, f32, f32, f32))], scale: f32) {
        for (id, e) in self.map.iter_mut() {
            let want = rects.iter().find(|(i, _)| i == id).map(|(_, (x, y, w, h))| {
                let (x, y, w, h) = (x * scale, y * scale, w * scale, h * scale);
                (x.round() as i32, y.round() as i32, w.max(1.0).round() as u32, h.max(1.0).round() as u32)
            });
            if let Some(r) = want {
                if e.rect != Some(r) {
                    e.rect = Some(r);
                    let _ = e.view.set_bounds(Rect { position: PhysicalPosition::new(r.0, r.1).into(), size: PhysicalSize::new(r.2, r.3).into() });
                }
            }
            let visible = want.is_some();
            if visible != e.visible {
                e.visible = visible;
                let _ = e.view.set_visible(visible);
                if !visible {
                    let _ = e.view.focus_parent();
                }
            }
        }
    }

    fn close(&mut self, id: u32) {
        if let Some(e) = self.map.remove(&id) {
            let _ = e.view.set_visible(false);
            let _ = e.view.focus_parent();
        }
    }
}

impl App {
    /// Open `path` in a PDF tab (or switch to the one showing it).
    pub(crate) fn open_pdf(&mut self, path: PathBuf) {
        self.note_recent(&path);
        let g = self.focused_group();
        let existing = self.files.iter().position(|f| f.path == path && f.pdf.is_some() && f.group == g).or_else(|| self.files.iter().position(|f| f.path == path && f.pdf.is_some()));
        if let Some(idx) = existing {
            self.switch_tab(idx);
            self.request_redraw();
            return;
        }
        let bg = self.renderer.as_ref().map(|r| r.theme.bg_editor).unwrap_or([0.0, 0.0, 0.0, 1.0]);
        // Before the window exists (the session coming back at startup):
        // the tab now, its view from the first `pdf_sync`.
        let id = match self.window.clone() {
            None => PENDING,
            Some(window) => match self.pdfs.open(&window, &path, bg) {
                Ok(id) => id,
                Err(e) => {
                    self.toast(crate::ToastKind::Error, format!("Could not show {}: {e}", path.display()));
                    return;
                }
            },
        };
        let buf_id = self.next_buffer_id;
        self.next_buffer_id += 1;
        let mut f = OpenFile::new(path, String::new(), buf_id);
        f.pdf = Some(id);
        f.group = g;
        self.files.push(f);
        self.active_idx = self.files.len() - 1;
        self.dismiss_overlays();
        self.on_active_file_changed();
        self.save_session();
        self.request_redraw();
    }

    /// A web view for a second view of `path` (split): its id (a dead id if
    /// the view cannot be made, so the tab still is no text document).
    pub(crate) fn pdf_view_for(&mut self, path: &Path) -> u32 {
        let bg = self.renderer.as_ref().map(|r| r.theme.bg_editor).unwrap_or([0.0, 0.0, 0.0, 1.0]);
        match self.window.clone() {
            Some(w) => self.pdfs.open(&w, path, bg).unwrap_or(u32::MAX),
            None => PENDING,
        }
    }

    /// After drawing: each PDF tab on screen gets its web view over its
    /// pane's editor area; hidden ones (and all, under a modal) are hidden.
    pub(crate) fn pdf_sync(&mut self, modal: bool) {
        // Tabs restored before the window existed get their views now.
        if let (true, Some(w)) = (self.files.iter().any(|f| f.pdf == Some(PENDING)), self.window.clone()) {
            let bg = self.renderer.as_ref().map(|r| r.theme.bg_editor).unwrap_or([0.0, 0.0, 0.0, 1.0]);
            for i in 0..self.files.len() {
                if self.files[i].pdf == Some(PENDING) {
                    let path = self.files[i].path.clone();
                    self.files[i].pdf = Some(self.pdfs.open(&w, &path, bg).unwrap_or(u32::MAX));
                }
            }
            self.request_redraw();
        }
        if self.pdfs.map.is_empty() {
            return;
        }
        // Tabs closed since: their views go.
        let live: Vec<u32> = self.files.iter().filter_map(|f| f.pdf).collect();
        let dead: Vec<u32> = self.pdfs.map.keys().copied().filter(|id| !live.contains(id)).collect();
        for id in dead {
            self.pdfs.close(id);
        }
        let mut rects = Vec::new();
        let menus = self.menu_bar.open.is_some() || self.ctx_menu.is_some() || self.tabs.popup.is_some();
        if let (false, false, Some(r)) = (modal, menus, self.renderer.as_ref()) {
            for g in (0..self.group_count).filter(|&g| r.pane_visible(g)) {
                let idx = if g == self.focused_group() { Some(self.active_idx) } else { self.group_active_idx(g) };
                let Some(id) = idx.and_then(|i| self.files.get(i)).and_then(|f| f.pdf) else { continue };
                // The pane below its tab strip and breadcrumbs.
                let mut v = r.image_view_rect(g);
                // Below the find bar while it shows over this pane (it is
                // drawn on the GPU surface, under the native view).
                if self.find.visible && g == self.focused_group() {
                    let b = r.find_bar_bottom(self.find.replace_mode) + 4.0;
                    v.h = (v.h - (b - v.y)).max(1.0);
                    v.y = b;
                }
                rects.push((id, (v.x, v.y, v.w, v.h)));
            }
        }
        let scale = self.renderer.as_ref().map(|r| r.scale).unwrap_or(1.0);
        self.pdfs.sync(&rects, scale);
    }

    /// The PDF tab in front, if any: its web view id.
    fn active_pdf(&self) -> Option<u32> {
        self.files.get(self.active_idx).and_then(|f| f.pdf)
    }

    /// Zoom In / Out / Reset on a PDF tab: the page zoom. True when used.
    pub(crate) fn pdf_zoom_command(&mut self, dir: i32) -> bool {
        let Some(id) = self.active_pdf() else { return false };
        let Some(e) = self.pdfs.map.get_mut(&id) else { return false };
        e.zoom = match dir {
            0 => 1.0,
            d if d > 0 => (e.zoom * 1.25).min(5.0),
            _ => (e.zoom / 1.25).max(0.25),
        };
        let _ = e.view.zoom(e.zoom);
        self.request_redraw();
        true
    }

    /// Find next / previous on a PDF tab (the find bar's query): WebKit
    /// selects the match. True when used.
    pub(crate) fn pdf_find(&mut self, backwards: bool) -> bool {
        let Some(id) = self.active_pdf() else { return false };
        let query = self.find.query.clone();
        if query.is_empty() {
            return true;
        }
        if let Some(e) = self.pdfs.map.get(&id) {
            wk_find(&e.view, &query, backwards, e.report.clone());
        }
        true
    }

    /// Test hooks: `pdf:probe` (the document's type and text length, from
    /// the page), `pdf:shot:PATH` (what the view shows, as PNG),
    /// `pdf:find:TEXT`.
    pub(crate) fn pdf_test_hook(&mut self, rest: &str) {
        let (verb, arg) = rest.split_once(':').unwrap_or((rest, ""));
        let Some(id) = self.active_pdf() else {
            eprintln!("STATE pdf: no PDF tab in front");
            return;
        };
        let Some(e) = self.pdfs.map.get(&id) else { return };
        match verb {
            "probe" => {
                let report = e.report.clone();
                let js = "JSON.stringify({type: document.contentType, url: location.href, title: document.title, embeds: document.embeds.length})";
                let _ = e.view.evaluate_script_with_callback(js, move |out| {
                    if let Ok(mut r) = report.lock() {
                        r.push(format!("probe {out}"));
                    }
                });
            }
            "shot" => {
                #[cfg(target_os = "macos")]
                {
                    let path = PathBuf::from(arg);
                    let report = e.report.clone();
                    crate::web_view::WebPanel::snapshot_of(&e.view, move |png| {
                        let line = match png {
                            Ok(bytes) => format!("shot {} bytes written={}", bytes.len(), std::fs::write(&path, &bytes).is_ok()),
                            Err(err) => format!("shot failed: {err}"),
                        };
                        if let Ok(mut r) = report.lock() {
                            r.push(line);
                        }
                    });
                }
            }
            "find" => {
                self.find.query = arg.to_string();
                self.pdf_find(false);
            }
            _ => eprintln!("SCRIPT ! unknown pdf hook {rest:?}"),
        }
    }

    /// `STATE pdf: …` for `dump`.
    pub(crate) fn pdf_state_lines(&self) -> Vec<String> {
        let mut out = Vec::new();
        for f in self.files.iter().filter(|f| f.pdf.is_some()) {
            let id = f.pdf.unwrap_or(0);
            let Some(e) = self.pdfs.map.get(&id) else { continue };
            let report = e.report.lock().map(|r| r.join(" | ")).unwrap_or_default();
            out.push(format!(
                "STATE pdf: id={id} file={} visible={} rect={:?} zoom={:.2} doc={} report=[{report}]",
                e.path.file_name().and_then(|n| n.to_str()).unwrap_or(""),
                e.visible,
                e.rect,
                e.zoom,
                f.is_doc()
            ));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pdf_paths() {
        assert!(is_pdf_path(Path::new("/a/Report.PDF")));
        assert!(is_pdf_path(Path::new("x.pdf")));
        assert!(!is_pdf_path(Path::new("x.pdf.txt")));
        assert!(!is_pdf_path(Path::new("pdf")));
    }
}
