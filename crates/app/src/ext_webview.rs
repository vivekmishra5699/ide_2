//! Webviews of extensions: one OS web view (wry — WKWebView on macOS) per
//! `vscode.Webview`, placed over the side bar (a webview view) or over the
//! editor area (a webview panel), the way the browser panel's page is.
//!
//! The page gets what VS Code gives a webview: `acquireVsCodeApi()`
//! (`postMessage`, `getState`, `setState`), messages from the extension as
//! `message` events on `window`, the `--vscode-*` colour and font variables,
//! the `vscode-dark` / `vscode-light` body class and the default styles.
//! Its document and the files it refers to (`webview.asWebviewUri`) are
//! served over the `ide2res:` scheme, files only from the folders the
//! extension allowed (`localResourceRoots`).

use std::borrow::Cow;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde_json::Value;
use winit::event_loop::EventLoopProxy;
use winit::window::Window;
use wry::dpi::{PhysicalPosition, PhysicalSize};
use wry::http::{Request, Response};
use wry::{Rect, WebView, WebViewBuilder};

use crate::theme::Theme;
use crate::UserEvent;

pub const SCHEME: &str = "ide2res";
/// Path under which a webview's own document is served (never a real file).
const DOC_PREFIX: &str = "/.ide2-webview/";

/// What the protocol handler needs, shared with the web view's thread.
struct Shared {
    html: String,
    roots: Vec<PathBuf>,
}

struct Entry {
    view: WebView,
    shared: Arc<Mutex<Shared>>,
    rect: Option<(i32, i32, u32, u32)>,
    visible: bool,
    /// Bumped per document so each `html` assignment is a fresh load.
    loads: u32,
}

#[derive(Default)]
pub struct ExtWebviews {
    map: HashMap<u32, Entry>,
}

fn css(c: [f32; 4]) -> String {
    let b = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    if c[3] >= 0.999 {
        format!("#{:02x}{:02x}{:02x}", b(c[0]), b(c[1]), b(c[2]))
    } else {
        format!("rgba({}, {}, {}, {:.3})", b(c[0]), b(c[1]), b(c[2]), c[3])
    }
}

fn mix(a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4] {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t, 1.0]
}

/// The `--vscode-*` variables a webview's stylesheet may use, from the
/// editor's theme. (VS Code defines several hundred; these are the ones
/// extension pages lean on.)
pub fn theme_vars(th: &Theme, ui_font: &str, mono_font: &str, font_px: f32) -> Vec<(String, String)> {
    let ui = if ui_font.is_empty() { "-apple-system, BlinkMacSystemFont, \"Segoe UI\", sans-serif".to_string() } else { format!("\"{ui_font}\", -apple-system, BlinkMacSystemFont, sans-serif") };
    let mono = if mono_font.is_empty() { "Menlo, Monaco, \"Courier New\", monospace".to_string() } else { format!("\"{mono_font}\", Menlo, Monaco, monospace") };
    let on_accent = if th.accent[0] * 0.299 + th.accent[1] * 0.587 + th.accent[2] * 0.114 > 0.6 { [0.05, 0.05, 0.07, 1.0] } else { [1.0, 1.0, 1.0, 1.0] };
    let transparent = "transparent".to_string();
    let pairs: Vec<(&str, String)> = vec![
        ("font-family", ui.clone()),
        ("font-weight", "normal".into()),
        ("font-size", "13px".into()),
        ("editor-font-family", mono.clone()),
        ("editor-font-weight", "normal".into()),
        ("editor-font-size", format!("{}px", font_px.round())),
        ("foreground", css(th.fg_text)),
        ("disabledForeground", css(th.fg_faint)),
        ("errorForeground", css(th.error)),
        ("descriptionForeground", css(th.fg_muted)),
        ("icon-foreground", css(th.fg_muted)),
        ("focusBorder", css(th.border_focus)),
        ("contrastBorder", transparent.clone()),
        ("contrastActiveBorder", transparent.clone()),
        ("selection-background", css(th.selection)),
        ("widget-shadow", css(th.shadow)),
        ("widget-border", css(th.border)),
        ("textLink-foreground", css(th.accent)),
        ("textLink-activeForeground", css(mix(th.accent, th.fg_text, 0.25))),
        ("textPreformat-foreground", css(th.fg_code_block)),
        ("textPreformat-background", css(th.bg_code_block)),
        ("textCodeBlock-background", css(th.bg_code_block)),
        ("textBlockQuote-background", css(th.bg_hover)),
        ("textBlockQuote-border", css(th.border_strong)),
        ("textSeparator-foreground", css(th.border)),
        ("editor-background", css(th.bg_editor)),
        ("editor-foreground", css(th.fg_text)),
        ("editor-selectionBackground", css(th.selection)),
        ("editor-inactiveSelectionBackground", css(th.selection)),
        ("editor-lineHighlightBackground", css(th.line_highlight)),
        ("editor-findMatchBackground", css(th.match_current_bg)),
        ("editor-findMatchHighlightBackground", css(th.match_bg)),
        ("editorCursor-foreground", css(th.cursor)),
        ("editorLineNumber-foreground", css(th.fg_gutter)),
        ("editorLineNumber-activeForeground", css(th.fg_gutter_active)),
        ("editorWidget-background", css(th.bg_overlay)),
        ("editorWidget-foreground", css(th.fg_text)),
        ("editorWidget-border", css(th.border)),
        ("editorHoverWidget-background", css(th.bg_overlay)),
        ("editorHoverWidget-foreground", css(th.fg_text)),
        ("editorHoverWidget-border", css(th.border)),
        ("editorSuggestWidget-background", css(th.bg_overlay)),
        ("editorSuggestWidget-foreground", css(th.fg_text)),
        ("editorSuggestWidget-border", css(th.border)),
        ("editorSuggestWidget-selectedBackground", css(th.bg_selected)),
        ("editorGroup-border", css(th.border)),
        ("editorGroupHeader-tabsBackground", css(th.bg_title)),
        ("editorError-foreground", css(th.error)),
        ("editorWarning-foreground", css(th.warning)),
        ("editorInfo-foreground", css(th.info)),
        ("sideBar-background", css(th.bg_sidebar)),
        ("sideBar-foreground", css(th.fg_text)),
        ("sideBar-border", css(th.border)),
        ("sideBarTitle-foreground", css(th.fg_muted)),
        ("sideBarSectionHeader-background", css(th.bg_sidebar)),
        ("sideBarSectionHeader-foreground", css(th.fg_text)),
        ("sideBarSectionHeader-border", css(th.border)),
        ("activityBar-background", css(th.bg_sidebar)),
        ("activityBar-foreground", css(th.fg_text)),
        ("panel-background", css(th.bg_editor)),
        ("panel-border", css(th.border)),
        ("panelTitle-activeForeground", css(th.fg_text)),
        ("panelTitle-inactiveForeground", css(th.fg_muted)),
        ("panelTitle-activeBorder", css(th.accent)),
        ("statusBar-background", css(th.bg_status)),
        ("statusBar-foreground", css(th.fg_status_text)),
        ("titleBar-activeBackground", css(th.bg_menu_bar)),
        ("titleBar-activeForeground", css(th.fg_text)),
        ("tab-activeBackground", css(th.tab_active_bg)),
        ("tab-inactiveBackground", css(th.tab_inactive_bg)),
        ("tab-activeForeground", css(th.fg_text)),
        ("tab-inactiveForeground", css(th.fg_muted)),
        ("tab-border", css(th.border)),
        ("input-background", css(th.bg_input)),
        ("input-foreground", css(th.fg_text)),
        ("input-border", css(th.border)),
        ("input-placeholderForeground", css(th.fg_faint)),
        ("inputOption-activeBorder", css(th.accent)),
        ("inputOption-activeBackground", css(th.accent_soft)),
        ("inputOption-activeForeground", css(th.fg_text)),
        ("inputValidation-errorBackground", css(mix(th.bg_input, th.error, 0.25))),
        ("inputValidation-errorBorder", css(th.error)),
        ("inputValidation-warningBackground", css(mix(th.bg_input, th.warning, 0.25))),
        ("inputValidation-warningBorder", css(th.warning)),
        ("inputValidation-infoBackground", css(mix(th.bg_input, th.info, 0.25))),
        ("inputValidation-infoBorder", css(th.info)),
        ("dropdown-background", css(th.bg_input)),
        ("dropdown-foreground", css(th.fg_text)),
        ("dropdown-border", css(th.border)),
        ("checkbox-background", css(th.bg_input)),
        ("checkbox-foreground", css(th.fg_text)),
        ("checkbox-border", css(th.border_strong)),
        ("button-background", css(th.accent)),
        ("button-foreground", css(on_accent)),
        ("button-hoverBackground", css(mix(th.accent, th.fg_text, 0.14))),
        ("button-border", transparent.clone()),
        ("button-separator", css(th.border)),
        ("button-secondaryBackground", css(th.bg_active)),
        ("button-secondaryForeground", css(th.fg_text)),
        ("button-secondaryHoverBackground", css(mix(th.bg_active, th.fg_text, 0.1))),
        ("badge-background", css(th.accent)),
        ("badge-foreground", css(on_accent)),
        ("activityBarBadge-background", css(th.accent)),
        ("activityBarBadge-foreground", css(on_accent)),
        ("progressBar-background", css(th.accent)),
        ("list-hoverBackground", css(th.bg_hover)),
        ("list-hoverForeground", css(th.fg_text)),
        ("list-activeSelectionBackground", css(th.bg_selected)),
        ("list-activeSelectionForeground", css(th.fg_text)),
        ("list-inactiveSelectionBackground", css(th.bg_active)),
        ("list-inactiveSelectionForeground", css(th.fg_text)),
        ("list-focusBackground", css(th.bg_selected)),
        ("list-focusOutline", css(th.border_focus)),
        ("list-highlightForeground", css(th.accent)),
        ("list-errorForeground", css(th.error)),
        ("list-warningForeground", css(th.warning)),
        ("tree-indentGuidesStroke", css(th.indent_guide)),
        ("menu-background", css(th.bg_overlay)),
        ("menu-foreground", css(th.fg_text)),
        ("menu-border", css(th.border)),
        ("menu-selectionBackground", css(th.bg_selected)),
        ("menu-selectionForeground", css(th.fg_text)),
        ("menu-separatorBackground", css(th.border)),
        ("quickInput-background", css(th.bg_overlay)),
        ("quickInput-foreground", css(th.fg_text)),
        ("quickInputList-focusBackground", css(th.bg_selected)),
        ("quickInputList-focusForeground", css(th.fg_text)),
        ("notifications-background", css(th.bg_overlay)),
        ("notifications-foreground", css(th.fg_text)),
        ("notifications-border", css(th.border)),
        ("toolbar-hoverBackground", css(th.bg_hover)),
        ("toolbar-activeBackground", css(th.bg_active)),
        ("scrollbar-shadow", css(th.shadow)),
        ("scrollbarSlider-background", css(th.scrollbar_thumb)),
        ("scrollbarSlider-hoverBackground", css(th.scrollbar_thumb_hover)),
        ("scrollbarSlider-activeBackground", css(th.scrollbar_thumb_hover)),
        ("keybindingLabel-background", css(th.bg_hover)),
        ("keybindingLabel-foreground", css(th.fg_text)),
        ("keybindingLabel-border", css(th.border)),
        ("keybindingLabel-bottomBorder", css(th.border_strong)),
        ("charts-foreground", css(th.fg_text)),
        ("charts-lines", css(th.fg_faint)),
        ("charts-red", css(th.error)),
        ("charts-yellow", css(th.warning)),
        ("charts-blue", css(th.info)),
        ("charts-green", css(th.git_added)),
        ("charts-orange", css(th.git_modified)),
        ("charts-purple", css(th.accent)),
        ("gitDecoration-addedResourceForeground", css(th.git_added)),
        ("gitDecoration-modifiedResourceForeground", css(th.git_modified)),
        ("gitDecoration-deletedResourceForeground", css(th.git_deleted)),
        ("gitDecoration-untrackedResourceForeground", css(th.git_added)),
        ("gitDecoration-ignoredResourceForeground", css(th.git_ignored)),
        ("gitDecoration-conflictingResourceForeground", css(th.git_conflict)),
        ("diffEditor-insertedTextBackground", css([th.git_added[0], th.git_added[1], th.git_added[2], 0.2])),
        ("diffEditor-removedTextBackground", css([th.git_deleted[0], th.git_deleted[1], th.git_deleted[2], 0.2])),
        ("diffEditor-insertedLineBackground", css([th.git_added[0], th.git_added[1], th.git_added[2], 0.12])),
        ("diffEditor-removedLineBackground", css([th.git_deleted[0], th.git_deleted[1], th.git_deleted[2], 0.12])),
        ("terminal-background", css(th.bg_terminal)),
        ("terminal-foreground", css(th.fg_terminal)),
        ("terminal-ansiRed", css(th.error)),
        ("terminal-ansiGreen", css(th.git_added)),
        ("terminal-ansiYellow", css(th.warning)),
        ("terminal-ansiBlue", css(th.info)),
        ("chat-requestBackground", css(th.bg_hover)),
        ("chat-requestBorder", css(th.border)),
        ("symbolIcon-functionForeground", css(th.accent)),
        ("settings-headerForeground", css(th.fg_text)),
        ("welcomePage-tileBackground", css(th.bg_hover)),
        ("terminal-ansiBlack", css(mix(th.bg_editor, th.fg_text, 0.15))),
        ("terminal-ansiMagenta", css(th.accent)),
        ("terminal-ansiCyan", css(th.hint)),
        ("terminal-ansiWhite", css(th.fg_text)),
        ("terminal-ansiBrightBlack", css(th.fg_faint)),
        ("terminal-ansiBrightRed", css(th.error)),
        ("terminal-ansiBrightGreen", css(th.git_added)),
        ("terminal-ansiBrightYellow", css(th.warning)),
        ("terminal-ansiBrightBlue", css(th.info)),
        ("terminal-ansiBrightMagenta", css(th.accent)),
        ("terminal-ansiBrightCyan", css(th.hint)),
        ("terminal-ansiBrightWhite", css(th.fg_text)),
        ("chat-slashCommandBackground", css(th.accent_soft)),
        ("chat-slashCommandForeground", css(th.accent)),
        ("inlineChatInput-border", css(th.border)),
        ("inputOption-hoverBackground", css(th.bg_hover)),
        ("list-dropBackground", css(th.bg_selected)),
        ("list-focusHighlightForeground", css(th.accent)),
        ("sash-hoverBorder", css(th.border_focus)),
        ("editor-rangeHighlightBackground", css(th.line_highlight)),
        ("editor-symbolHighlightBackground", css(th.match_bg)),
        ("editorGutter-background", css(th.bg_gutter)),
        ("editorWhitespace-foreground", css(th.indent_guide)),
        ("editorRuler-foreground", css(th.indent_guide)),
        ("editorCodeLens-foreground", css(th.fg_faint)),
        ("editorLink-activeForeground", css(th.accent)),
        ("editorBracketMatch-background", css(th.match_bg)),
        ("editorBracketMatch-border", css(th.border_strong)),
        ("editorHoverWidget-statusBarBackground", css(th.bg_hover)),
        ("editorHint-foreground", css(th.hint)),
        ("diffEditor-border", css(th.border)),
        ("diffEditor-unchangedRegionBackground", css(th.bg_sidebar)),
        ("diffEditor-unchangedRegionForeground", css(th.fg_muted)),
        ("diffEditorGutter-insertedLineBackground", css([th.git_added[0], th.git_added[1], th.git_added[2], 0.2])),
        ("diffEditorGutter-removedLineBackground", css([th.git_deleted[0], th.git_deleted[1], th.git_deleted[2], 0.2])),
        ("multiDiffEditor-background", css(th.bg_editor)),
        ("multiDiffEditor-border", css(th.border)),
        ("multiDiffEditor-headerBackground", css(th.bg_sidebar)),
        ("minimapSlider-background", css(th.scrollbar_thumb)),
        ("symbolIcon-classForeground", css(th.warning)),
        ("symbolIcon-methodForeground", css(th.accent)),
        ("symbolIcon-variableForeground", css(th.info)),
        ("symbolIcon-arrayForeground", css(th.fg_text)),
        ("symbolIcon-booleanForeground", css(th.fg_text)),
    ];
    pairs.into_iter().map(|(k, v)| (format!("--vscode-{k}"), v)).collect()
}

/// The script every webview page starts with.
fn init_script(vars: &[(String, String)], dark: bool, background: &str) -> String {
    let vars_json = serde_json::to_string(&vars.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect::<Vec<_>>()).unwrap_or_else(|_| "[]".into());
    let kind = if dark { "vscode-dark" } else { "vscode-light" };
    format!(
        r#"(() => {{
  if (window.__ide2wv) return; window.__ide2wv = true;
  const send = (o) => {{ try {{ window.ipc.postMessage(JSON.stringify(o)); }} catch (_) {{}} }};
  // --- what VS Code gives a webview page --------------------------------
  const stateKey = 'ide2-webview-state:' + location.pathname.split('/').slice(0, 3).join('/');
  let state;
  try {{ const s = sessionStorage.getItem(stateKey); if (s) state = JSON.parse(s); }} catch (_) {{}}
  let acquired = false;
  const api = Object.freeze({{
    postMessage: (message, _transfer) => {{ send({{ t: 'message', d: message }}); }},
    setState: (s) => {{ state = s; try {{ sessionStorage.setItem(stateKey, JSON.stringify(s)); }} catch (_) {{}} return s; }},
    getState: () => state,
  }});
  window.acquireVsCodeApi = () => {{
    if (acquired) throw new Error('An instance of the VS Code API has already been acquired');
    acquired = true;
    return api;
  }};
  // Messages from the extension arrive as `message` events on `window`.
  window.__ide2deliver = (data) => {{
    try {{ window.dispatchEvent(new MessageEvent('message', {{ data, origin: location.origin }})); }} catch (e) {{ console.error(e); }}
  }};
  // --- theme ------------------------------------------------------------
  const applyVars = (vars) => {{ const st = document.documentElement.style; for (const [k, v] of vars) st.setProperty(k, v); }};
  const applyKind = (kind) => {{
    const b = document.body; if (!b) return;
    b.classList.remove('vscode-light', 'vscode-dark', 'vscode-high-contrast');
    b.classList.add(kind);
    b.dataset.vscodeThemeKind = kind;
    b.dataset.vscodeThemeName = kind === 'vscode-dark' ? 'Dark' : 'Light';
  }};
  let kind = {kind:?};
  window.__ide2theme = (vars, k) => {{ applyVars(vars); kind = k; applyKind(k); }};
  const defaults = `
    html {{ background-color: {background}; scrollbar-color: var(--vscode-scrollbarSlider-background) transparent; }}
    body {{ background-color: transparent; color: var(--vscode-foreground); font-family: var(--vscode-font-family); font-weight: var(--vscode-font-weight); font-size: var(--vscode-font-size); margin: 0; padding: 0 20px; }}
    img, video {{ max-width: 100%; max-height: 100%; }}
    a, a code {{ color: var(--vscode-textLink-foreground); }}
    a:hover {{ color: var(--vscode-textLink-activeForeground); }}
    a:focus, input:focus, select:focus, textarea:focus {{ outline: 1px solid -webkit-focus-ring-color; outline-offset: -1px; }}
    code {{ font-family: var(--vscode-editor-font-family); color: var(--vscode-textPreformat-foreground); }}
    blockquote {{ background: var(--vscode-textBlockQuote-background); border-color: var(--vscode-textBlockQuote-border); }}
    kbd {{ background-color: var(--vscode-keybindingLabel-background); color: var(--vscode-keybindingLabel-foreground); border: 1px solid var(--vscode-keybindingLabel-border); border-bottom-color: var(--vscode-keybindingLabel-bottomBorder); border-radius: 3px; padding: 1px 3px; }}
    ::-webkit-scrollbar {{ width: 10px; height: 10px; }}
    ::-webkit-scrollbar-corner {{ background-color: transparent; }}
    ::-webkit-scrollbar-thumb {{ background-color: var(--vscode-scrollbarSlider-background); }}
    ::-webkit-scrollbar-thumb:hover {{ background-color: var(--vscode-scrollbarSlider-hoverBackground); }}
  `;
  const install = () => {{
    const root = document.documentElement; if (!root) return false;
    applyVars({vars_json});
    if (!document.getElementById('_defaultStyles')) {{
      const style = document.createElement('style'); style.id = '_defaultStyles'; style.textContent = defaults;
      (document.head || root).prepend(style);
    }}
    applyKind(kind);
    return !!document.body;
  }};
  if (!install()) {{
    const obs = new MutationObserver(() => {{ if (install()) obs.disconnect(); }});
    obs.observe(document, {{ childList: true, subtree: true }});
    document.addEventListener('DOMContentLoaded', () => {{ install(); obs.disconnect(); }});
  }}
  // --- the rest of the window ---------------------------------------------
  // Links leave through the editor (the system browser), not this view.
  document.addEventListener('click', (e) => {{
    const a = e.target && e.target.closest ? e.target.closest('a[href]') : null;
    if (!a) return;
    const href = a.getAttribute('href') || '';
    if (/^(https?:|mailto:|command:|vscode:)/i.test(href)) {{ e.preventDefault(); send({{ t: 'link', d: a.href }}); }}
  }}, true);
  window.addEventListener('focus', () => send({{ t: 'focus', d: true }}));
  window.addEventListener('blur', () => send({{ t: 'focus', d: false }}));
  window.addEventListener('error', (e) => send({{ t: 'error', d: String(e.message || e.error || 'error') + (e.filename ? ' (' + e.filename.split('/').pop() + ':' + e.lineno + ')' : '') }}));
  window.addEventListener('unhandledrejection', (e) => send({{ t: 'error', d: 'Unhandled promise rejection: ' + String(e.reason && e.reason.message || e.reason) }}));
}})();"#
    )
}

pub fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let (Some(h), Some(l)) = ((b[i + 1] as char).to_digit(16), b.get(i + 2).and_then(|c| (*c as char).to_digit(16))) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn mime(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase().as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "js" | "mjs" | "cjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "ico" => "image/x-icon",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "wasm" => "application/wasm",
        "txt" | "md" => "text/plain; charset=utf-8",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "mp4" => "video/mp4",
        _ => "application/octet-stream",
    }
}

fn respond(status: u16, content_type: &str, body: Vec<u8>) -> Response<Cow<'static, [u8]>> {
    Response::builder()
        .status(status)
        .header("Content-Type", content_type)
        .header("Access-Control-Allow-Origin", "*")
        .header("Cache-Control", "no-cache")
        .body(Cow::Owned(body))
        .unwrap_or_else(|_| Response::new(Cow::Borrowed(&[][..])))
}

/// Answer one `ide2res:` request: the webview's document, or a file from
/// one of the folders it may read.
fn serve(shared: &Arc<Mutex<Shared>>, request: &Request<Vec<u8>>) -> Response<Cow<'static, [u8]>> {
    let path = percent_decode(request.uri().path());
    if path.starts_with(DOC_PREFIX) {
        let html = shared.lock().map(|s| s.html.clone()).unwrap_or_default();
        return respond(200, "text/html; charset=utf-8", html.into_bytes());
    }
    let wanted = PathBuf::from(&path);
    let Ok(real) = wanted.canonicalize() else { return respond(404, "text/plain", b"not found".to_vec()) };
    let allowed = shared.lock().map(|s| s.roots.iter().any(|r| real.starts_with(r))).unwrap_or(false);
    if !allowed {
        tracing::warn!("webview: {} is outside the folders this webview may read", real.display());
        return respond(403, "text/plain", b"outside localResourceRoots".to_vec());
    }
    match std::fs::read(&real) {
        Ok(bytes) => respond(200, mime(&real), bytes),
        Err(_) => respond(404, "text/plain", b"not found".to_vec()),
    }
}

/// What a page told the editor (`window.ipc.postMessage`).
pub fn parse_ipc(body: &str) -> Option<(String, Value)> {
    let v: Value = serde_json::from_str(body).ok()?;
    Some((v.get("t")?.as_str()?.to_string(), v.get("d").cloned().unwrap_or(Value::Null)))
}

impl ExtWebviews {
    pub fn contains(&self, id: u32) -> bool {
        self.map.contains_key(&id)
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    /// Create the web view for webview `id` (hidden until `sync` places it).
    #[allow(clippy::too_many_arguments)]
    pub fn open(&mut self, window: &Window, proxy: &EventLoopProxy<UserEvent>, id: u32, roots: Vec<PathBuf>, vars: &[(String, String)], dark: bool, background: [f32; 4]) -> Result<(), String> {
        if self.map.contains_key(&id) {
            return Ok(());
        }
        let roots: Vec<PathBuf> = roots.into_iter().filter_map(|r| r.canonicalize().ok()).collect();
        let shared = Arc::new(Mutex::new(Shared { html: String::new(), roots }));
        let for_protocol = shared.clone();
        let p_ipc = proxy.clone();
        let b = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
        let view = WebViewBuilder::new()
            .with_bounds(Rect { position: PhysicalPosition::new(0, 0).into(), size: PhysicalSize::new(1u32, 1u32).into() })
            .with_visible(false)
            .with_background_color((b(background[0]), b(background[1]), b(background[2]), 255))
            .with_initialization_script(init_script(vars, dark, &css(background)))
            .with_devtools(true)
            .with_accept_first_mouse(true)
            .with_custom_protocol(SCHEME.to_string(), move |_view, request| serve(&for_protocol, &request))
            .with_navigation_handler(|url| url.starts_with("ide2res:") || url.starts_with("about:") || url.starts_with("blob:") || url.starts_with("data:"))
            .with_ipc_handler(move |req| {
                let _ = p_ipc.send_event(UserEvent::ExtWebview { id, body: req.body().clone() });
            })
            .with_url("about:blank")
            .build_as_child(window)
            .map_err(|e| e.to_string())?;
        self.map.insert(id, Entry { view, shared, rect: None, visible: false, loads: 0 });
        Ok(())
    }

    /// Show `html` as webview `id`'s document.
    pub fn set_html(&mut self, id: u32, html: &str) {
        let Some(e) = self.map.get_mut(&id) else { return };
        if let Ok(mut s) = e.shared.lock() {
            s.html = html.to_string();
        }
        e.loads += 1;
        let url = format!("{SCHEME}://file{DOC_PREFIX}{id}/{}", e.loads);
        if let Err(err) = e.view.load_url(&url) {
            tracing::warn!("webview {id}: {err}");
        }
    }

    /// Deliver a message from the extension to the page.
    pub fn post(&self, id: u32, message: &Value) {
        if let Some(e) = self.map.get(&id) {
            let _ = e.view.evaluate_script(&format!("window.__ide2deliver && window.__ide2deliver({message})"));
        }
    }

    /// Run `js` in the page (tests).
    pub fn post_script(&self, id: u32, js: &str) {
        if let Some(e) = self.map.get(&id) {
            let _ = e.view.evaluate_script(js);
        }
    }

    /// Write what webview `id` shows to `path` as a PNG (tests: the app's
    /// own screenshots do not include native views).
    pub fn snapshot(&self, id: u32, path: std::path::PathBuf) {
        let Some(e) = self.map.get(&id) else {
            eprintln!("STATE surface-snap {id} no such webview");
            return;
        };
        #[cfg(target_os = "macos")]
        crate::web_view::WebPanel::snapshot_of(&e.view, move |png| match png {
            Ok(bytes) => {
                let ok = std::fs::write(&path, &bytes).is_ok();
                eprintln!("STATE surface-snap {id} {} bytes written={ok} {}", bytes.len(), path.display());
            }
            Err(err) => eprintln!("STATE surface-snap {id} failed: {err}"),
        });
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (e, path);
        }
    }

    /// The theme changed: give every page the new variables.
    pub fn set_theme(&self, vars: &[(String, String)], dark: bool) {
        let json = serde_json::to_string(&vars.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect::<Vec<_>>()).unwrap_or_else(|_| "[]".into());
        let kind = if dark { "vscode-dark" } else { "vscode-light" };
        for e in self.map.values() {
            let _ = e.view.evaluate_script(&format!("window.__ide2theme && window.__ide2theme({json}, {kind:?})"));
        }
    }

    /// Place each web view over the area drawn for it this frame (`rects`,
    /// logical pixels) and hide the others. Returns the ids whose
    /// visibility changed, with the new value.
    pub fn sync(&mut self, rects: &[(u32, (f32, f32, f32, f32))], scale: f32) -> Vec<(u32, bool)> {
        let mut changed = Vec::new();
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
                    // Hand the keyboard back to the editor.
                    let _ = e.view.focus_parent();
                }
                changed.push((*id, visible));
            }
        }
        changed
    }

    pub fn focus(&self, id: u32) {
        if let Some(e) = self.map.get(&id) {
            let _ = e.view.focus();
        }
    }

    pub fn focus_editor(&self) {
        if let Some(e) = self.map.values().find(|e| e.visible) {
            let _ = e.view.focus_parent();
        }
    }

    pub fn devtools(&self, id: u32) {
        if let Some(e) = self.map.get(&id) {
            e.view.open_devtools();
        }
    }

    pub fn close(&mut self, id: u32) {
        if let Some(e) = self.map.remove(&id) {
            let _ = e.view.set_visible(false);
            let _ = e.view.focus_parent();
        }
    }

    pub fn clear(&mut self) {
        let ids: Vec<u32> = self.map.keys().copied().collect();
        for id in ids {
            self.close(id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_are_decoded_and_confined_to_the_allowed_folders() {
        assert_eq!(percent_decode("/a%20b/c%2Fd.js"), "/a b/c/d.js");
        assert_eq!(percent_decode("/plain"), "/plain");
        assert_eq!(percent_decode("/bad%zz"), "/bad%zz");
        let dir = std::env::temp_dir().join(format!("ide2-webview-test-{}", std::process::id()));
        let inside = dir.join("ext");
        std::fs::create_dir_all(&inside).unwrap();
        std::fs::write(inside.join("main.js"), "ok").unwrap();
        std::fs::write(dir.join("secret.txt"), "no").unwrap();
        let shared = Arc::new(Mutex::new(Shared { html: "<p>doc</p>".into(), roots: vec![inside.canonicalize().unwrap()] }));
        let get = |path: &str| {
            let req = Request::builder().uri(format!("ide2res://file{path}")).body(Vec::new()).unwrap();
            let res = serve(&shared, &req);
            (res.status().as_u16(), res.body().to_vec())
        };
        assert_eq!(get("/.ide2-webview/3/1"), (200, b"<p>doc</p>".to_vec()));
        assert_eq!(get(&format!("{}/main.js", inside.display())), (200, b"ok".to_vec()));
        assert_eq!(get(&format!("{}/secret.txt", dir.display())).0, 403);
        assert_eq!(get(&format!("{}/../secret.txt", inside.display())).0, 403);
        assert_eq!(get(&format!("{}/missing.js", inside.display())).0, 404);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn theme_variables_cover_the_basics() {
        let th = crate::theme::Theme::dark();
        let vars = theme_vars(&th, "", "", 14.0);
        for k in ["--vscode-foreground", "--vscode-editor-background", "--vscode-button-background", "--vscode-font-family", "--vscode-sideBar-background"] {
            assert!(vars.iter().any(|(n, v)| n == k && !v.is_empty()), "{k}");
        }
        let script = init_script(&vars, true, "#000000");
        assert!(script.contains("acquireVsCodeApi") && script.contains("vscode-dark"));
        assert_eq!(parse_ipc(r#"{"t":"message","d":{"a":1}}"#).unwrap().0, "message");
    }
}
