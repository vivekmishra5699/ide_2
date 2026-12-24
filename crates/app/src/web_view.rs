//! Embedded browser panel: a native web view (WKWebView on macOS, WebView2
//! on Windows, WebKitGTK on Linux via `wry`) placed as a child of the IDE
//! window over the browser panel's page area.
//!
//! This replaces mirroring an external Chrome through DevTools screenshots:
//! the page is live (scrolling, typing, video), needs no installed Chrome,
//! and the web content runs in the OS's own out-of-process engine.
//!
//! Console output and network activity for the Console / Network strips are
//! captured by a small script injected into every page, which reports back
//! over the `ipc` channel.

use std::time::{SystemTime, UNIX_EPOCH};

use winit::event_loop::EventLoopProxy;
use winit::window::Window;
use wry::dpi::{PhysicalPosition, PhysicalSize};
use wry::{PageLoadEvent, Rect, WebView, WebViewBuilder};

use crate::UserEvent;

/// Mirrors console.* / errors / network activity to the host, and gives
/// the console's input line a way to evaluate and format values
/// (`window.__ide2eval`).
const CAPTURE_JS: &str = r#"
(() => {
  if (window.__ide2) return; window.__ide2 = true;
  const post = (o) => { try { window.ipc.postMessage(JSON.stringify(o)); } catch (_) {} };
  const short = (u) => { try { const x = new URL(u, location.href); return (x.pathname.split('/').pop() || x.host) + ':'; } catch (_) { return ''; } };
  // A value as text, the way a console shows it.
  const fmt1 = (x, depth) => {
    if (typeof x === 'string') return depth ? JSON.stringify(x) : x;
    if (x === undefined) return 'undefined';
    if (x === null) return 'null';
    if (typeof x === 'function') return 'ƒ ' + (x.name || 'anonymous') + '()';
    if (typeof x === 'symbol' || typeof x === 'bigint') return String(x);
    if (x instanceof Error) return (x.name || 'Error') + ': ' + x.message + (x.stack ? '\n' + x.stack : '');
    if (typeof Element !== 'undefined' && x instanceof Element) return '<' + x.tagName.toLowerCase() + (x.id ? '#' + x.id : '') + (x.className && typeof x.className === 'string' ? '.' + x.className.trim().split(/\s+/).join('.') : '') + '>';
    if (typeof x === 'object') {
      try {
        const seen = new WeakSet();
        const s = JSON.stringify(x, (k, v) => { if (typeof v === 'object' && v !== null) { if (seen.has(v)) return '[Circular]'; seen.add(v); } if (typeof v === 'function') return 'ƒ ' + (v.name || '') + '()'; if (v === undefined) return 'undefined'; return v; });
        const name = x.constructor && x.constructor.name && x.constructor.name !== 'Object' && x.constructor.name !== 'Array' ? x.constructor.name + ' ' : '';
        return name + s;
      } catch (_) { return String(x); }
    }
    return String(x);
  };
  const fmt = (a) => a.map(x => fmt1(x, false)).join(' ');
  window.__ide2fmt = (x) => fmt1(x, true);
  // Where a console call came from: the first stack frame outside this script.
  const where = () => {
    const st = (new Error().stack || '').split('\n');
    for (const f of st.slice(2)) {
      const m = f.match(/(?:@|\()?((?:https?|file|blob):[^\s)]+):(\d+):\d+\)?$/);
      if (m) return short(m[1]) + m[2];
    }
    return '';
  };
  for (const level of ['log', 'info', 'warn', 'error', 'debug', 'trace']) {
    const orig = console[level];
    console[level] = function (...args) {
      let text = fmt(args);
      if (level === 'trace') text += '\n' + (new Error().stack || '').split('\n').slice(1).join('\n');
      post({ k: 'console', level: level === 'trace' ? 'log' : level, text, src: where() });
      return orig.apply(this, args);
    };
  }
  const oassert = console.assert;
  console.assert = function (cond, ...args) { if (!cond) post({ k: 'console', level: 'error', text: 'Assertion failed: ' + fmt(args), src: where() }); return oassert.apply(this, arguments); };
  const otable = console.table;
  console.table = function (d) { post({ k: 'console', level: 'log', text: fmt1(d, true), src: where() }); return otable.apply(this, arguments); };
  const oclear = console.clear;
  console.clear = function () { post({ k: 'clear' }); return oclear.apply(this, arguments); };
  window.addEventListener('error', e => {
    if (e.target && e.target !== window && (e.target.src || e.target.href)) {
      post({ k: 'console', level: 'error', text: 'Failed to load resource: ' + (e.target.src || e.target.href) });
      return;
    }
    const st = e.error && e.error.stack ? '\n' + e.error.stack : '';
    post({ k: 'console', level: 'error', text: 'Uncaught ' + (e.error && e.error.name ? e.error.name + ': ' : '') + (e.message || 'Error').replace(/^[A-Za-z]*Error: /, '') + st, src: e.filename ? short(e.filename) + e.lineno : '' });
  }, true);
  window.addEventListener('unhandledrejection', e => {
    const r = e.reason;
    post({ k: 'console', level: 'error', text: 'Unhandled promise rejection: ' + (r instanceof Error ? fmt1(r, false) : fmt1(r, true)) });
  });
  // Network.
  let nid = 0;
  const hdrs = (h) => { const out = []; try { h.forEach((v, k) => out.push([k, v])); } catch (_) {} return out; };
  const texty = (t) => /json|text|javascript|xml|html|css|svg|x-www-form-urlencoded/.test(t || '');
  const of = window.fetch;
  if (of) window.fetch = function (input, init) {
    const id = ++nid, t0 = performance.now();
    const url = typeof input === 'string' ? input : (input && input.url) || String(input);
    const method = ((init && init.method) || (input && input.method) || 'GET').toUpperCase();
    let reqHeaders = [];
    try { reqHeaders = hdrs(new Headers((init && init.headers) || (input && input.headers) || {})); } catch (_) {}
    const reqBody = init && typeof init.body === 'string' ? init.body.slice(0, 4000) : '';
    return of.apply(this, arguments).then(r => {
      const type = r.headers.get('content-type') || '';
      const len = r.headers.get('content-length');
      const base = { k: 'net', id, method, url: r.url || url, status: r.status, type, init: 'fetch', ms: performance.now() - t0, size: len ? +len : null, reqHeaders, reqBody, resHeaders: hdrs(r.headers) };
      if (texty(type)) {
        r.clone().text().then(t => post(Object.assign(base, { size: base.size == null ? t.length : base.size, body: t.slice(0, 20000) })), () => post(base));
      } else post(base);
      return r;
    }, err => { post({ k: 'net', id, method, url, status: 0, init: 'fetch', ms: performance.now() - t0, error: String(err), reqHeaders, reqBody }); throw err; });
  };
  const oo = XMLHttpRequest.prototype.open, os = XMLHttpRequest.prototype.send, osh = XMLHttpRequest.prototype.setRequestHeader;
  XMLHttpRequest.prototype.open = function (m, u) { this.__m = String(m || 'GET').toUpperCase(); this.__u = u; this.__h = []; return oo.apply(this, arguments); };
  XMLHttpRequest.prototype.setRequestHeader = function (k, v) { (this.__h = this.__h || []).push([k, v]); return osh.apply(this, arguments); };
  XMLHttpRequest.prototype.send = function (body) {
    const id = ++nid, t0 = performance.now();
    this.addEventListener('loadend', () => {
      const type = this.getResponseHeader('content-type') || '';
      const resHeaders = (this.getAllResponseHeaders() || '').trim().split(/[\r\n]+/).filter(Boolean).map(l => { const i = l.indexOf(':'); return [l.slice(0, i).trim(), l.slice(i + 1).trim()]; });
      let text = '';
      try { if (this.responseType === '' || this.responseType === 'text') text = this.responseText || ''; } catch (_) {}
      post({ k: 'net', id, method: this.__m || 'GET', url: this.responseURL || this.__u, status: this.status, type, init: 'xhr', ms: performance.now() - t0, size: text ? text.length : null, reqHeaders: this.__h || [], reqBody: typeof body === 'string' ? body.slice(0, 4000) : '', resHeaders, body: texty(type) ? text.slice(0, 20000) : '', error: this.status === 0 ? 'network error' : undefined });
    });
    return os.apply(this, arguments);
  };
  // Everything else the page loads (document, scripts, styles, images…).
  try {
    const seen = new Set();
    const onEntries = (list) => {
      for (const e of list.getEntries()) {
        if (['fetch', 'xmlhttprequest'].includes(e.initiatorType)) continue;
        const key = e.name + '@' + e.startTime;
        if (seen.has(key)) continue; seen.add(key);
        const init = e.entryType === 'navigation' ? 'document' : e.initiatorType;
        post({ k: 'net', id: ++nid, method: 'GET', url: e.name, status: e.responseStatus || (e.transferSize === 0 && e.decodedBodySize === 0 && e.duration === 0 ? 0 : 200), type: init, init, ms: e.duration, size: e.transferSize || e.encodedBodySize || e.decodedBodySize || null });
      }
    };
    new PerformanceObserver(onEntries).observe({ type: 'resource', buffered: true });
    new PerformanceObserver(onEntries).observe({ type: 'navigation', buffered: true });
  } catch (_) {}
  // The console's input line: evaluate, format, and follow promises.
  window.__ide2eval = (src, rid) => {
    try {
      const v = (0, eval)(src);
      if (v && typeof v.then === 'function') {
        v.then(r => post({ k: 'repl', rid, text: fmt1(r, true) }), e => post({ k: 'repl', rid, error: true, text: 'Uncaught (in promise) ' + (e && e.name ? e.name + ': ' + e.message : fmt1(e, true)) }));
        return { pending: true };
      }
      return { text: fmt1(v, true) };
    } catch (e) { return { error: true, text: 'Uncaught ' + (e && e.name ? e.name + ': ' + e.message : fmt1(e, true)) }; }
  };
})();
"#;

fn now_ms() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as f64).unwrap_or(0.0)
}

pub struct WebPanel {
    view: Option<WebView>,
    rect: Option<(i32, i32, u32, u32)>,
    visible: bool,
}

impl WebPanel {
    pub fn new() -> Self {
        Self { view: None, rect: None, visible: false }
    }

    pub fn is_open(&self) -> bool {
        self.view.is_some()
    }

    /// Load `url`, creating the view on first use.
    pub fn navigate(&mut self, window: &Window, proxy: &EventLoopProxy<UserEvent>, url: &str) -> Result<(), String> {
        if let Some(v) = &self.view {
            return v.load_url(url).map_err(|e| e.to_string());
        }
        let (x, y, w, h) = self.rect.unwrap_or((0, 0, 1, 1));
        let p_ipc = proxy.clone();
        let p_load = proxy.clone();
        let p_title = proxy.clone();
        let view = WebViewBuilder::new()
            .with_url(url)
            .with_bounds(Rect { position: PhysicalPosition::new(x, y).into(), size: PhysicalSize::new(w, h).into() })
            .with_initialization_script(CAPTURE_JS)
            // Live Values: call sites of console output, errors, requests;
            // React renders (`live_values.rs`).
            .with_initialization_script(crate::live_values::LIVE_JS)
            // Inspect to Source: the highlight and picking (`inspect.rs`).
            .with_initialization_script(crate::inspect::INSPECT_JS)
            .with_devtools(true)
            .with_ipc_handler(move |req| on_ipc(&p_ipc, req.body()))
            .with_on_page_load_handler(move |ev, url| {
                tracing::debug!("web view: load {} {url}", matches!(ev, PageLoadEvent::Finished));
                let (text, loading) = match ev {
                    PageLoadEvent::Started => ("Loading…".to_string(), true),
                    PageLoadEvent::Finished => (String::new(), false),
                };
                let _ = p_load.send_event(UserEvent::WebPageLoad { url, loading, status: text });
            })
            .with_document_title_changed_handler(move |title| {
                let _ = p_title.send_event(UserEvent::WebTitle { title });
            })
            .build_as_child(window)
            .map_err(|e| e.to_string())?;
        let _ = view.set_visible(self.visible);
        tracing::info!("web view created at {:?} for {url}", self.rect);
        self.view = Some(view);
        Ok(())
    }

    /// Show `html` (a page built in memory: the Markdown preview), creating
    /// the view on first use.
    pub fn load_html(&mut self, window: &Window, proxy: &EventLoopProxy<UserEvent>, html: &str) -> Result<(), String> {
        if self.view.is_none() {
            self.navigate(window, proxy, "about:blank")?;
        }
        match &self.view {
            Some(v) => v.load_html(html).map_err(|e| e.to_string()),
            None => Err("no web view".into()),
        }
    }

    /// Run `js` in the page (no answer wanted).
    pub fn run_js(&self, js: &str) {
        self.eval(js);
    }

    /// Place the view over the panel's page area, or hide it (`None`: panel
    /// closed, or a menu/modal is covering that part of the window). Cheap
    /// when nothing changed.
    /// `rect` is in the app's logical pixels; `scale` is device pixels per
    /// logical pixel (the web view is placed in device pixels, which wry
    /// converts with the window's own backing scale).
    pub fn sync(&mut self, rect: Option<(f32, f32, f32, f32)>, scale: f32) {
        let want = rect.map(|(x, y, w, h)| {
            let (x, y, w, h) = (x * scale, y * scale, w * scale, h * scale);
            (x.round() as i32, y.round() as i32, w.max(1.0).round() as u32, h.max(1.0).round() as u32)
        });
        let visible = want.is_some();
        if let Some(r) = want {
            if self.rect != Some(r) {
                self.rect = Some(r);
                if let Some(v) = &self.view {
                    let _ = v.set_bounds(Rect { position: PhysicalPosition::new(r.0, r.1).into(), size: PhysicalSize::new(r.2, r.3).into() });
                }
            }
        }
        if visible != self.visible {
            self.visible = visible;
            if let Some(v) = &self.view {
                let _ = v.set_visible(visible);
                if !visible {
                    // Hand the keyboard back to the editor.
                    let _ = v.focus_parent();
                }
            }
        }
    }

    pub fn back(&self) {
        self.eval("history.back()");
    }
    pub fn forward(&self) {
        self.eval("history.forward()");
    }
    pub fn reload(&self) {
        if let Some(v) = &self.view {
            let _ = v.reload();
        }
    }
    /// Open WebKit's Web Inspector in a window of its own (closing it again
    /// when it is already open). WebKit's default is to dock it inside the
    /// page's window — here, over the whole IDE.
    pub fn devtools(&self) {
        let Some(v) = &self.view else { return };
        if v.is_devtools_open() {
            v.close_devtools();
            return;
        }
        // Detached by the app shortly after (WebKit ignores `detach` until
        // the inspector has loaded).
        v.open_devtools();
    }

    /// Test hook: open the inspector the way the page's "Inspect Element"
    /// does (docked, nothing else).
    pub fn open_devtools_raw(&self) {
        if let Some(v) = &self.view {
            v.open_devtools();
        }
    }

    /// Move an open Web Inspector out of the IDE window into its own.
    pub fn detach_devtools(&self) {
        let Some(v) = &self.view else { return };
        #[cfg(target_os = "macos")]
        {
            use objc2::runtime::AnyObject;
            use objc2::msg_send;
            use wry::WebViewExtMacOS;
            let wk = v.webview();
            let wk_ptr = objc2::rc::Retained::as_ptr(&wk) as *mut AnyObject;
            // SAFETY: `_inspector` is WKWebView's (long-standing, private)
            // accessor for its `_WKInspector`; both calls are guarded by
            // `respondsToSelector:` and run on the main thread.
            unsafe {
                let sel = objc2::sel!(_inspector);
                let has: bool = msg_send![wk_ptr, respondsToSelector: sel];
                if has {
                    let inspector: *mut AnyObject = msg_send![wk_ptr, _inspector];
                    if !inspector.is_null() {
                        let detach = objc2::sel!(detach);
                        let can: bool = msg_send![inspector, respondsToSelector: detach];
                        if can {
                            let _: () = msg_send![inspector, detach];
                        }
                    }
                }
            }
        }
    }
    /// The WebKit content process that renders the page (Resource Meter).
    /// WebKit starts it outside the IDE's process tree; the web view knows
    /// it as `_webProcessIdentifier` (private, long-standing, guarded).
    pub fn content_pid(&self) -> Option<i32> {
        let v = self.view.as_ref()?;
        #[cfg(target_os = "macos")]
        {
            use objc2::msg_send;
            use objc2::runtime::AnyObject;
            use wry::WebViewExtMacOS;
            let wk = v.webview();
            let wk_ptr = objc2::rc::Retained::as_ptr(&wk) as *mut AnyObject;
            // SAFETY: main thread; the selector is checked before the call.
            let pid: i32 = unsafe {
                let sel = objc2::sel!(_webProcessIdentifier);
                let has: bool = msg_send![wk_ptr, respondsToSelector: sel];
                if !has {
                    return None;
                }
                msg_send![wk_ptr, _webProcessIdentifier]
            };
            return (pid > 0).then_some(pid);
        }
        #[allow(unreachable_code)]
        {
            let _ = v;
            None
        }
    }

    /// WebKit's GPU and networking processes serving the app's web views,
    /// as the web view's process pool and data store name them (private,
    /// guarded; empty where this WebKit doesn't say).
    pub fn helper_pids(&self) -> Vec<i32> {
        let Some(v) = self.view.as_ref() else { return Vec::new() };
        let mut out = Vec::new();
        #[cfg(target_os = "macos")]
        {
            use objc2::msg_send;
            use objc2::runtime::AnyObject;
            use wry::WebViewExtMacOS;
            let wk = v.webview();
            let wk_ptr = objc2::rc::Retained::as_ptr(&wk) as *mut AnyObject;
            // SAFETY: main thread; every object is checked for nil and every
            // private selector with `respondsToSelector:` before the call.
            unsafe {
                let responds = |obj: *mut AnyObject, sel: objc2::runtime::Sel| -> bool {
                    if obj.is_null() {
                        return false;
                    }
                    msg_send![obj, respondsToSelector: sel]
                };
                let config: *mut AnyObject = msg_send![wk_ptr, configuration];
                if !config.is_null() {
                    let pool: *mut AnyObject = msg_send![config, processPool];
                    let store: *mut AnyObject = msg_send![config, websiteDataStore];
                    let mut found: Vec<i32> = Vec::new();
                    if responds(pool, objc2::sel!(_gpuProcessIdentifier)) {
                        found.push(msg_send![pool, _gpuProcessIdentifier]);
                    }
                    if responds(pool, objc2::sel!(_networkProcessIdentifier)) {
                        found.push(msg_send![pool, _networkProcessIdentifier]);
                    }
                    if responds(store, objc2::sel!(_networkProcessIdentifier)) {
                        found.push(msg_send![store, _networkProcessIdentifier]);
                    }
                    for pid in found {
                        if pid > 0 && !out.contains(&pid) {
                            out.push(pid);
                        }
                    }
                }
            }
        }
        let _ = v;
        out
    }

    /// Test hook: close the Web Inspector, and whether it is open.
    pub fn close_devtools(&self) {
        if let Some(v) = &self.view {
            v.close_devtools();
        }
    }
    pub fn devtools_open(&self) -> bool {
        self.view.as_ref().is_some_and(|v| v.is_devtools_open())
    }
    pub fn zoom(&self, scale: f64) {
        if let Some(v) = &self.view {
            let _ = v.zoom(scale);
        }
    }
    fn eval(&self, js: &str) {
        if let Some(v) = &self.view {
            let _ = v.evaluate_script(js);
        }
    }

    /// Test hook (Inspect to Source): hand the page view a mouse event as
    /// AppKit would — `move`, `down` or `up` at (`x`, `y`) in the view's
    /// points from its top-left — without moving the real pointer.
    #[cfg(target_os = "macos")]
    pub fn native_mouse(&self, kind: &str, x: f64, y: f64, alt: bool) -> Result<(), String> {
        use objc2::runtime::AnyObject;
        use objc2::{class, msg_send};
        use wry::WebViewExtMacOS;
        let Some(v) = &self.view else { return Err("no page".into()) };
        #[repr(C)]
        #[derive(Clone, Copy)]
        struct P {
            x: f64,
            y: f64,
        }
        unsafe impl objc2::encode::Encode for P {
            const ENCODING: objc2::encode::Encoding = objc2::encode::Encoding::Struct("CGPoint", &[f64::ENCODING, f64::ENCODING]);
        }
        let ty: usize = match kind {
            "move" => 5,
            "down" => 1,
            "up" => 2,
            _ => return Err(format!("unknown mouse event {kind}")),
        };
        let wk = v.webview();
        let view = objc2::rc::Retained::as_ptr(&wk) as *mut AnyObject;
        // SAFETY: AppKit calls on the main thread on the live WKWebView;
        // the event is made for its window and handed to it directly.
        unsafe {
            let window: *mut AnyObject = msg_send![view, window];
            if window.is_null() {
                return Err("the page view has no window".into());
            }
            let flipped: bool = msg_send![view, isFlipped];
            #[repr(C)]
            #[derive(Clone, Copy)]
            struct R {
                o: P,
                s: P,
            }
            unsafe impl objc2::encode::Encode for R {
                const ENCODING: objc2::encode::Encoding = objc2::encode::Encoding::Struct("CGRect", &[P::ENCODING, P::ENCODING]);
            }
            let bounds: R = msg_send![view, bounds];
            let local = P { x, y: if flipped { y } else { bounds.s.y - y } };
            let null: *mut AnyObject = std::ptr::null_mut();
            let in_window: P = msg_send![view, convertPoint: local, toView: null];
            let num: isize = msg_send![window, windowNumber];
            let info: *mut AnyObject = msg_send![class!(NSProcessInfo), processInfo];
            let now: f64 = msg_send![info, systemUptime];
            let flags: usize = if alt { 1 << 19 } else { 0 };
            let ev: *mut AnyObject = msg_send![class!(NSEvent), mouseEventWithType: ty, location: in_window, modifierFlags: flags, timestamp: now, windowNumber: num, context: null, eventNumber: 0isize, clickCount: 1isize, pressure: 1.0f32];
            if ev.is_null() {
                return Err("NSEvent could not be made".into());
            }
            match ty {
                5 => {
                    let _: () = msg_send![view, mouseMoved: ev];
                }
                1 => {
                    let _: () = msg_send![view, mouseDown: ev];
                }
                _ => {
                    let _: () = msg_send![view, mouseUp: ev];
                }
            }
        }
        Ok(())
    }
    #[cfg(not(target_os = "macos"))]
    pub fn native_mouse(&self, _kind: &str, _x: f64, _y: f64, _alt: bool) -> Result<(), String> {
        Err("only on macOS".into())
    }

    /// Give the keyboard back to the IDE window (after a pick in the page).
    pub fn focus_parent(&self) {
        if let Some(v) = &self.view {
            let _ = v.focus_parent();
        }
    }

    /// True when a page is on screen (the view exists and is shown).
    pub fn is_showing(&self) -> bool {
        self.view.is_some() && self.visible
    }

    /// Run `js` in the page and hand its value — JSON-encoded, as WebKit
    /// returns it — to `done`. Returns false when no page is open.
    pub fn eval_with(&self, js: &str, done: impl Fn(String) + Send + 'static) -> bool {
        match &self.view {
            Some(v) => v.evaluate_script_with_callback(js, done).is_ok(),
            None => false,
        }
    }

    /// Capture what the page currently shows as PNG bytes. `done` runs on
    /// the main thread once WebKit has rendered the snapshot.
    #[cfg(target_os = "macos")]
    pub fn snapshot(&self, done: impl Fn(Result<Vec<u8>, String>) + 'static) {
        let Some(v) = &self.view else {
            done(Err("no page is open".into()));
            return;
        };
        Self::snapshot_of(v, done);
    }

    /// The same for any web view of the app (extensions' webviews too).
    #[cfg(target_os = "macos")]
    pub fn snapshot_of(v: &WebView, done: impl Fn(Result<Vec<u8>, String>) + 'static) {
        use objc2::runtime::AnyObject;
        use objc2::{class, msg_send};
        use wry::WebViewExtMacOS;
        let wk = v.webview();
        let wk_ptr = objc2::rc::Retained::as_ptr(&wk) as *mut AnyObject;
        // -[WKWebView takeSnapshotWithConfiguration:completionHandler:]
        // hands back an NSImage; AppKit turns it into PNG data.
        let block = block2::RcBlock::new(move |image: *mut AnyObject, _error: *mut AnyObject| {
            // A panic must not unwind into WebKit (that aborts the app).
            let image = std::panic::AssertUnwindSafe(image);
            let done = std::panic::AssertUnwindSafe(&done);
            let _ = std::panic::catch_unwind(move || {
            let image = *image;
            let done = *done;
            if image.is_null() {
                done(Err("WebKit could not capture the page".into()));
                return;
            }
            // SAFETY: plain AppKit calls on objects WebKit just gave us,
            // on the main thread; every result is null-checked.
            let png: Option<Vec<u8>> = unsafe {
                let tiff: *mut AnyObject = msg_send![image, TIFFRepresentation];
                if tiff.is_null() {
                    None
                } else {
                    let rep: *mut AnyObject = msg_send![class!(NSBitmapImageRep), imageRepWithData: tiff];
                    let props: *mut AnyObject = msg_send![class!(NSDictionary), dictionary];
                    // 4 = NSBitmapImageFileTypePNG
                    let data: *mut AnyObject = if rep.is_null() { std::ptr::null_mut() } else { msg_send![rep, representationUsingType: 4usize, properties: props] };
                    if data.is_null() {
                        None
                    } else {
                        let bytes: *const std::ffi::c_void = msg_send![data, bytes];
                        let len: usize = msg_send![data, length];
                        (!bytes.is_null() && len > 0).then(|| std::slice::from_raw_parts(bytes as *const u8, len).to_vec())
                    }
                }
            };
            done(png.ok_or_else(|| "could not encode the snapshot".to_string()));
            });
        });
        // SAFETY: `wk_ptr` is the live WKWebView (kept alive by `wk` for
        // this call); a nil configuration means "the visible viewport".
        unsafe {
            let _: () = msg_send![wk_ptr, takeSnapshotWithConfiguration: std::ptr::null_mut::<AnyObject>(), completionHandler: &*block];
        }
    }

    #[cfg(not(target_os = "macos"))]
    pub fn snapshot(&self, done: impl Fn(Result<Vec<u8>, String>) + 'static) {
        done(Err("screenshots of the browser panel are only implemented on macOS".into()));
    }

    /// Tear the view down (frees the web content process).
    pub fn close(&mut self) {
        self.view = None;
        self.visible = false;
    }
}

/// Test hook: list the app's windows (class, title) and, with `close`,
/// press the close button of every window that isn't the IDE's own.
#[cfg(target_os = "macos")]
pub fn debug_windows(close: bool) {
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    // SAFETY: AppKit calls on the main thread; every object is checked.
    unsafe {
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        let windows: *mut AnyObject = msg_send![app, windows];
        let n: usize = msg_send![windows, count];
        for i in 0..n {
            let w: *mut AnyObject = msg_send![windows, objectAtIndex: i];
            let cls: *const AnyObject = msg_send![w, className];
            let title: *const AnyObject = msg_send![w, title];
            let to_s = |o: *const AnyObject| -> String {
                if o.is_null() {
                    return String::new();
                }
                let c: *const std::os::raw::c_char = msg_send![o, UTF8String];
                if c.is_null() { String::new() } else { std::ffi::CStr::from_ptr(c).to_string_lossy().into_owned() }
            };
            let visible: bool = msg_send![w, isVisible];
            let (cls, title) = (to_s(cls), to_s(title));
            eprintln!("STATE window: {i} class={cls} title={title:?} visible={visible}");
            if close && visible && !cls.contains("Winit") {
                eprintln!("STATE window: closing {i}");
                let _: () = msg_send![w, performClose: std::ptr::null_mut::<AnyObject>()];
            }
        }
    }
}

#[cfg(not(target_os = "macos"))]
pub fn debug_windows(_close: bool) {}

/// Put the project's name at the front of the Web Inspector window's
/// title ("site — Web Inspector — localhost — index.html"), so inspectors
/// from several IDE windows can be told apart. WebKit rewrites the title on
/// navigation; calling this again restores the prefix. Cheap when there is
/// nothing to change.
#[cfg(target_os = "macos")]
pub fn retitle_inspector(project: &str) {
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    if project.is_empty() {
        return;
    }
    let prefix = format!("{project} — ");
    // SAFETY: AppKit calls on the main thread; objects are null-checked.
    unsafe {
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        let windows: *mut AnyObject = msg_send![app, windows];
        let n: usize = msg_send![windows, count];
        for i in 0..n {
            let w: *mut AnyObject = msg_send![windows, objectAtIndex: i];
            let cls: *const AnyObject = msg_send![w, className];
            let title: *const AnyObject = msg_send![w, title];
            let to_s = |o: *const AnyObject| -> String {
                if o.is_null() {
                    return String::new();
                }
                let c: *const std::os::raw::c_char = msg_send![o, UTF8String];
                if c.is_null() { String::new() } else { std::ffi::CStr::from_ptr(c).to_string_lossy().into_owned() }
            };
            if !to_s(cls).contains("Inspector") {
                continue;
            }
            let t = to_s(title);
            if t.starts_with(&prefix) {
                continue;
            }
            let Ok(c) = std::ffi::CString::new(format!("{prefix}{t}")) else { continue };
            let ns: *mut AnyObject = msg_send![class!(NSString), stringWithUTF8String: c.as_ptr()];
            if !ns.is_null() {
                let _: () = msg_send![w, setTitle: ns];
            }
        }
    }
}

#[cfg(not(target_os = "macos"))]
pub fn retitle_inspector(_project: &str) {}

fn on_ipc(proxy: &EventLoopProxy<UserEvent>, body: &str) {
    tracing::trace!("web view ipc: {body}");
    let Ok(v) = serde_json::from_str::<serde_json::Value>(body) else { return };
    let s = |k: &str| v[k].as_str().map(str::to_string).filter(|x| !x.is_empty());
    let pairs = |k: &str| -> Vec<(String, String)> {
        v[k].as_array()
            .into_iter()
            .flatten()
            .filter_map(|p| Some((p.get(0)?.as_str()?.to_string(), p.get(1)?.as_str()?.to_string())))
            .collect()
    };
    match v["k"].as_str() {
        Some("console") => {
            let _ = proxy.send_event(UserEvent::WebConsole {
                level: s("level").unwrap_or_else(|| "log".into()),
                text: v["text"].as_str().unwrap_or("").to_string(),
                source: s("src"),
            });
        }
        Some("clear") => {
            let _ = proxy.send_event(UserEvent::WebConsoleCleared);
        }
        Some("lv") => {
            let _ = proxy.send_event(UserEvent::LiveValues(body.to_string()));
        }
        Some("insp") => {
            let _ = proxy.send_event(UserEvent::Inspect(Box::new(crate::inspect::Msg::Ipc(body.to_string()))));
        }
        Some("repl") => {
            let _ = proxy.send_event(UserEvent::WebReplResult {
                text: v["text"].as_str().unwrap_or("").to_string(),
                error: v["error"].as_bool().unwrap_or(false),
            });
        }
        Some("net") => {
            let status = v["status"].as_i64();
            let error = s("error");
            let failed = status == Some(0) || error.is_some();
            let ev = crate::NetEntry {
                id: 0,
                kind: if failed { "failed" } else { "response" },
                method: s("method"),
                url: s("url"),
                status: if status == Some(0) { None } else { status },
                mime_type: s("type"),
                initiator: s("init").unwrap_or_default(),
                duration_ms: v["ms"].as_f64(),
                size: v["size"].as_f64().map(|x| x as u64),
                error_text: error,
                request_headers: pairs("reqHeaders"),
                request_body: s("reqBody"),
                response_headers: pairs("resHeaders"),
                body: s("body"),
                timestamp_ms: now_ms(),
            };
            let _ = proxy.send_event(UserEvent::WebNet(Box::new(ev)));
        }
        _ => {}
    }
}
